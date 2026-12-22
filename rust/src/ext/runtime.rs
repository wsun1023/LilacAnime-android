//! Where an extension's JavaScript runs: a QuickJS engine of its own, on a thread of its own, with nothing but what
//! `host_call` and `host_start` answer. It has 64 MB, a 4 MB stack and 30 seconds a call; one that goes over any of
//! these is thrown away whole and begins anew with the next call. An engine left alone for five minutes ends.
//!
//! JavaScript waits for the network through `__start(name, args)`: the request runs on the server's tokio runtime, and
//! the thread sleeps on `done` until it (or another) is back, then hands the answer to the promise. So `Promise.all` is
//! as parallel as it looks.

use super::dom::{Dialect, Dom};
use super::http::{self, Jar};
use super::{crypto, prefs, utils, Kind};
use crate::server::App;
use rquickjs::{context::EvalOptions, CatchResultExt, Context, Function, Object, Runtime};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

pub const MEMORY_LIMIT: usize = 64 * 1024 * 1024;
pub const STACK_LIMIT: usize = 4 * 1024 * 1024;
pub const CALL_TIME: Duration = Duration::from_secs(30);
pub const IDLE: Duration = Duration::from_secs(5 * 60);
/// Requests one extension has on the way at once; the others wait their turn.
const PARALLEL: usize = 8;

const COMMON: &str = include_str!("shims/common.js");
const MANGAYOMI: &str = include_str!("shims/mangayomi.js");
const LNREADER: &str = include_str!("shims/lnreader.js");
const CHEERIO: &str = include_str!("shims/cheerio.js");
const HTMLPARSER2: &str = include_str!("shims/htmlparser2.js");
const DAYJS: &str = include_str!("shims/dayjs.min.js");
const DAYJS_FORMAT: &str = include_str!("shims/dayjs-custom-parse-format.js");
const DAYJS_RELATIVE: &str = include_str!("shims/dayjs-relative-time.js");

/// What an engine is made from.
#[derive(Clone)]
pub struct Source {
    /// my:<id> or ln:<id>
    pub id: String,
    pub kind: Kind,
    pub code: Arc<String>,
    /// The repository's entry, which Mangayomi's sources read as `this.source`.
    pub entry: Value,
}

pub struct Job {
    pub call: String,
    pub args: Value,
    pub time: Duration,
    pub reply: tokio::sync::oneshot::Sender<Result<Value, String>>,
}

pub type Worker = mpsc::Sender<Job>;

enum Failure {
    /// The extension's own error: its engine is fine.
    Script(String),
    /// Out of time or memory: the engine goes with it.
    Fatal(String),
}

struct Done {
    id: u32,
    result: Result<Value, String>,
}

struct Host {
    app: Arc<App>,
    source: Source,
    tokio: tokio::runtime::Handle,
    dom: RefCell<Dom>,
    jar: Arc<Jar>,
    gate: Arc<tokio::sync::Semaphore>,
    done: mpsc::Sender<Done>,
    next: Cell<u32>,
    /// What the running call waits for; stopped when it ends.
    tasks: RefCell<Vec<(u32, tokio::task::AbortHandle)>>,
}

/// Starts an engine's thread. The jar outlives it, so a site's session is kept when the engine is made again.
pub fn spawn(app: &Arc<App>, source: Source, jar: Arc<Jar>) -> Result<Worker, String> {
    let (sender, jobs) = mpsc::channel::<Job>();
    let (app, tokio) = (app.clone(), tokio::runtime::Handle::current());
    std::thread::Builder::new()
        .name("LilacExt".into())
        // The engine stops itself at STACK_LIMIT; what Rust needs under it comes on top.
        .stack_size(STACK_LIMIT * 4)
        .spawn(move || {
            let (done, arrived) = mpsc::channel();
            let host = Rc::new(Host {
                app,
                source,
                tokio,
                dom: RefCell::default(),
                jar,
                gate: Arc::new(tokio::sync::Semaphore::new(PARALLEL)),
                done,
                next: Cell::new(0),
                tasks: RefCell::default(),
            });
            work(host, jobs, arrived);
        })
        .map_err(|e| e.to_string())?;
    Ok(sender)
}

fn work(host: Rc<Host>, jobs: mpsc::Receiver<Job>, arrived: mpsc::Receiver<Done>) {
    let deadline = Rc::new(Cell::new(Instant::now() + CALL_TIME));
    let mut engine: Option<(Runtime, Context)> = None;
    while let Ok(job) = jobs.recv_timeout(IDLE) {
        if job.reply.is_closed() {
            continue;
        }
        deadline.set(Instant::now() + job.time);
        let result = match &engine {
            Some(_) => Ok(()),
            None => make(&host, &deadline).map(|made| engine = Some(made)),
        };
        let result = result.and_then(|_| {
            let (_, context) = engine.as_ref().expect("made above");
            run(context, &host, &arrived, &deadline, &job)
        });
        for (_, task) in host.tasks.borrow_mut().drain(..) {
            task.abort();
        }
        while arrived.try_recv().is_ok() {}
        host.dom.borrow_mut().clear();
        let answer = match result {
            Ok(value) => Ok(value),
            Err(Failure::Script(error)) => Err(error),
            Err(Failure::Fatal(error)) => {
                log::warn!("[ext] {} thrown away: {error}", host.source.id);
                engine = None;
                Err(error)
            }
        };
        if let Err(error) = &answer {
            log::warn!("[ext] {} {}: {}", host.source.id, job.call, error.chars().take(300).collect::<String>());
        }
        let _ = job.reply.send(answer);
    }
}

fn fail(error: rquickjs::CaughtError, deadline: &Cell<Instant>) -> Failure {
    let text = match &error {
        rquickjs::CaughtError::Exception(e) => e.message().unwrap_or_else(|| e.to_string()),
        rquickjs::CaughtError::Value(value) => value.as_string().and_then(|s| s.to_string().ok()).unwrap_or_else(|| "알 수 없는 오류".into()),
        rquickjs::CaughtError::Error(e) => e.to_string(),
    };
    classify(text, deadline)
}

fn classify(text: String, deadline: &Cell<Instant>) -> Failure {
    if Instant::now() >= deadline.get() {
        return Failure::Fatal("확장이 제한 시간 안에 끝나지 않아 중단했어요.".into());
    }
    if text.contains("out of memory") || text.contains("Allocation failed") {
        return Failure::Fatal("확장이 쓸 수 있는 메모리(64MB)를 넘어 중단했어요.".into());
    }
    Failure::Script(text)
}

fn make(host: &Rc<Host>, deadline: &Rc<Cell<Instant>>) -> Result<(Runtime, Context), Failure> {
    let fatal = |e: rquickjs::Error| Failure::Fatal(format!("확장 엔진을 만들지 못했어요: {e}"));
    let runtime = Runtime::new().map_err(fatal)?;
    runtime.set_memory_limit(MEMORY_LIMIT);
    runtime.set_max_stack_size(STACK_LIMIT);
    let until = deadline.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= until.get())));
    let context = Context::full(&runtime).map_err(fatal)?;
    context.with(|ctx| -> Result<(), Failure> {
        let globals = ctx.globals();
        let (sync, start) = (host.clone(), host.clone());
        let sync = Function::new(ctx.clone(), move |name: String, args: String| sync.answer(&name, &args)).map_err(fatal)?;
        let start = Function::new(ctx.clone(), move |name: String, args: String| start.start(&name, &args)).map_err(fatal)?;
        globals.set("__sync", sync).map_err(fatal)?;
        globals.set("__start", start).map_err(fatal)?;
        let eval = |code: String| {
            let mut options = EvalOptions::default();
            // Sources are written as sloppy scripts, and some only run as such.
            options.strict = false;
            ctx.eval_with_options::<(), _>(code, options).catch(&ctx).map_err(|e| fail(e, deadline))
        };
        eval(COMMON.into())?;
        match host.source.kind {
            Kind::Mangayomi => {
                eval(format!("globalThis.__source={};", host.source.entry))?;
                eval(MANGAYOMI.into())?;
                // DefaultExtension is a class of the script itself, seen by the scripts after it.
                eval(host.source.code.to_string())?;
                eval("Object.defineProperty(globalThis,'__extension',{value:new DefaultExtension()});".into())
            }
            Kind::LnReader => {
                eval(format!(
                    "globalThis.__libs={{cheerio:{CHEERIO},htmlparser2:{HTMLPARSER2},dayjs:function(module,exports){{{DAYJS}\n}},customParseFormat:function(module,exports){{{DAYJS_FORMAT}\n}},relativeTime:function(module,exports){{{DAYJS_RELATIVE}\n}}}};"
                ))?;
                eval(LNREADER.into())?;
                eval(format!("(function(require,module,exports){{{}\n}})(__commonjs.require,__commonjs.module,__commonjs.module.exports);", host.source.code))?;
                eval("{const e=__commonjs.module.exports,x=e?.default??e;if(!x||typeof x.popularNovels!=='function')throw new Error('LNReader 플러그인이 아니에요');Object.defineProperty(globalThis,'__extension',{value:x})}".into())
            }
        }
    })?;
    // A source may start something while it loads; the first call goes on with it.
    context.with(|ctx| drain(&ctx, deadline))?;
    Ok((runtime, context))
}

fn drain(ctx: &rquickjs::Ctx, deadline: &Cell<Instant>) -> Result<(), Failure> {
    // A job that throws ends drain_jobs early: the rest still run, until time is up.
    while ctx.drain_jobs().is_err() {
        if Instant::now() >= deadline.get() {
            break;
        }
    }
    if Instant::now() >= deadline.get() {
        return Err(classify(String::new(), deadline));
    }
    Ok(())
}

fn run(context: &Context, host: &Rc<Host>, arrived: &mpsc::Receiver<Done>, deadline: &Cell<Instant>, job: &Job) -> Result<Value, Failure> {
    let ask = |name: &str, args: (String, Option<String>)| -> Result<Option<String>, Failure> {
        context.with(|ctx| {
            let call = || -> rquickjs::Result<Option<String>> {
                let runner: Object = ctx.globals().get("__runner")?;
                let function: Function = runner.get(name)?;
                function.call(args)
            };
            let answer = call().catch(&ctx).map_err(|e| fail(e, deadline))?;
            drain(&ctx, deadline)?;
            Ok(answer)
        })
    };
    ask("call", (job.call.clone(), Some(job.args.to_string())))?;
    loop {
        if let Some(outcome) = ask("outcome", (String::new(), None))? {
            let outcome: Value = serde_json::from_str(&outcome).map_err(|e| Failure::Script(e.to_string()))?;
            return match outcome.get("error") {
                Some(error) => Err(classify(error.as_str().unwrap_or("알 수 없는 오류").to_string(), deadline)),
                None => Ok(outcome.get("ok").cloned().unwrap_or(Value::Null)),
            };
        }
        if host.tasks.borrow().is_empty() {
            return Err(Failure::Script("확장이 결과를 주지 않고 끝났어요.".into()));
        }
        let left = deadline.get().saturating_duration_since(Instant::now());
        let Ok(done) = arrived.recv_timeout(left) else { return Err(classify(String::new(), deadline)) };
        host.tasks.borrow_mut().retain(|(id, _)| *id != done.id);
        context.with(|ctx| {
            let settle = || -> rquickjs::Result<()> {
                let runner: Object = ctx.globals().get("__runner")?;
                let function: Function = runner.get("settle")?;
                match &done.result {
                    Ok(value) => function.call((done.id, true, value.to_string())),
                    Err(error) => function.call((done.id, false, json!(error).to_string())),
                }
            };
            settle().catch(&ctx).map_err(|e| fail(e, deadline))?;
            drain(&ctx, deadline)
        })?;
    }
}

fn text(args: &[Value], i: usize) -> &str {
    args.get(i).and_then(Value::as_str).unwrap_or("")
}

fn bytes(value: Option<&Value>) -> Vec<u8> {
    value.and_then(Value::as_array).map(|list| list.iter().filter_map(|b| b.as_u64().map(|b| b as u8)).collect()).unwrap_or_default()
}

fn url_parts(url: &url::Url) -> Value {
    json!({
        "href": url.as_str(),
        "protocol": format!("{}:", url.scheme()),
        "username": url.username(),
        "password": url.password().unwrap_or(""),
        "host": match (url.host_str(), url.port()) { (Some(h), Some(p)) => format!("{h}:{p}"), (Some(h), None) => h.to_string(), _ => String::new() },
        "hostname": url.host_str().unwrap_or(""),
        "port": url.port().map(|p| p.to_string()).unwrap_or_default(),
        "pathname": url.path(),
        "search": url.query().filter(|q| !q.is_empty()).map(|q| format!("?{q}")).unwrap_or_default(),
        "hash": url.fragment().filter(|f| !f.is_empty()).map(|f| format!("#{f}")).unwrap_or_default(),
        "origin": url.origin().ascii_serialization(),
    })
}

fn url_set(href: &str, name: &str, value: &str) -> Option<url::Url> {
    let mut url = url::Url::parse(href).ok()?;
    match name {
        "href" => url = url::Url::parse(value).ok()?,
        "protocol" => url.set_scheme(value.trim_end_matches(':')).ok()?,
        "username" => url.set_username(value).ok()?,
        "password" => url.set_password((!value.is_empty()).then_some(value)).ok()?,
        "host" => {
            let (host, port) = value.rsplit_once(':').map(|(h, p)| (h, p.parse().ok())).unwrap_or((value, None));
            url.set_host(Some(host)).ok()?;
            if port.is_some() {
                url.set_port(port).ok()?;
            }
        }
        "hostname" => url.set_host(Some(value)).ok()?,
        "port" => url.set_port(value.parse().ok()).ok()?,
        "pathname" => url.set_path(value),
        "search" => url.set_query(Some(value.trim_start_matches('?')).filter(|q| !q.is_empty())),
        "hash" => url.set_fragment(Some(value.trim_start_matches('#')).filter(|f| !f.is_empty())),
        _ => return None,
    }
    Some(url)
}

fn url_encode(text: &str, label: &str) -> String {
    let encoding = encoding_rs::Encoding::for_label(label.as_bytes()).unwrap_or(encoding_rs::UTF_8);
    encoding.encode(text).0.iter().map(|b| if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(b) { (*b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn unescape(text: &str) -> String {
    let page = scraper::Html::parse_fragment(&text.replace('<', "&lt;"));
    page.tree.root().descendants().filter_map(|n| n.value().as_text().map(|t| t.to_string())).collect()
}

impl Host {
    /// A question answered at once: {"ok": …} or {"error": "…"}.
    fn answer(&self, name: &str, args: &str) -> String {
        let args: Vec<Value> = serde_json::from_str(args).unwrap_or_default();
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.sync(name, &args))) {
            Ok(Ok(value)) => json!({ "ok": value }).to_string(),
            Ok(Err(error)) => json!({ "error": error }).to_string(),
            Err(_) => json!({ "error": format!("{name}: 처리하지 못했어요") }).to_string(),
        }
    }

    fn sync(&self, name: &str, args: &[Value]) -> Result<Value, String> {
        let (app, id) = (&self.app, self.source.id.as_str());
        Ok(match name {
            "dom" => {
                let dialect = if self.source.kind == Kind::Mangayomi { Dialect::Jsoup } else { Dialect::Cheerio };
                return self.dom.borrow_mut().call(text(args, 0), args.get(1..).unwrap_or(&[]), dialect);
            }
            "log" => {
                log::debug!("[ext] {id}: {}", text(args, 0));
                Value::Null
            }
            "url" => {
                let (url, base) = (text(args, 0), args.get(1).and_then(Value::as_str));
                let parsed = match base {
                    Some(base) => url::Url::parse(base).and_then(|b| b.join(url)),
                    None => url::Url::parse(url),
                };
                parsed.map(|u| url_parts(&u)).unwrap_or(Value::Null)
            }
            "urlSet" => url_set(text(args, 0), text(args, 1), text(args, 2)).map(|u| url_parts(&u)).unwrap_or(Value::Null),
            "btoa" => json!(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes(args.first()))),
            "atob" => json!(crypto::decode_base64(text(args, 0)).ok_or("atob: 올바른 base64가 아니에요")?),
            "utf8" => json!(text(args, 0).as_bytes()),
            "decode" => json!(encoding_rs::Encoding::for_label(text(args, 1).as_bytes()).unwrap_or(encoding_rs::UTF_8).decode(&bytes(args.first())).0),
            "unescape" => json!(unescape(text(args, 0))),
            "urlencode" => json!(url_encode(text(args, 0), text(args, 1))),
            "urldecode" => {
                let raw: Vec<u8> = percent_encoding::percent_decode_str(&text(args, 0).replace('+', " ")).collect();
                json!(encoding_rs::Encoding::for_label(text(args, 1).as_bytes()).unwrap_or(encoding_rs::UTF_8).decode(&raw).0)
            }
            "cryptoHandler" => json!(crypto::handler(text(args, 0), text(args, 1), text(args, 2), args.get(3).and_then(Value::as_bool).unwrap_or(false))),
            "encryptAESCryptoJS" => json!(crypto::cryptojs_encrypt(text(args, 0), text(args, 1))?),
            "decryptAESCryptoJS" => json!(crypto::cryptojs_decrypt(text(args, 0), text(args, 1))?),
            "decryptAESGCM" => json!(crypto::gcm_decrypt(text(args, 0), text(args, 1), text(args, 2), text(args, 3))),
            "deobfuscateJsPassword" => json!(utils::deobfuscate_password(text(args, 0))),
            "unpackJs" => json!(utils::unpack(text(args, 0)).join(" ")),
            "parseDates" => json!(utils::parse_dates(args.first().and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]), text(args, 1))),
            "prefGet" => prefs::get(app, id, text(args, 0)),
            "prefSet" => prefs::set(app, id, text(args, 0), args.get(1).cloned().unwrap_or(Value::Null)).map(|_| Value::Null)?,
            "prefDelete" => prefs::delete(app, id, text(args, 0)).map(|_| Value::Null)?,
            "prefKeys" => json!(prefs::keys(app, id)),
            _ => return Err(format!("{name}: 지원하지 않아요")),
        })
    }

    /// Something that takes a while: its number now, its answer through `done`.
    fn start(&self, name: &str, args: &str) -> u32 {
        let id = self.next.get() + 1;
        self.next.set(id);
        let args: Vec<Value> = serde_json::from_str(args).unwrap_or_default();
        let (app, jar, gate, done, name) = (self.app.clone(), self.jar.clone(), self.gate.clone(), self.done.clone(), name.to_string());
        let task = self.tokio.spawn(async move {
            let options = args.first().cloned().unwrap_or(Value::Null);
            let result = match name.as_str() {
                "sleep" => {
                    let ms = options.as_f64().unwrap_or(0.0).clamp(0.0, 60_000.0);
                    tokio::time::sleep(Duration::from_millis(ms as u64)).await;
                    Ok(Value::Null)
                }
                "http" => {
                    let _turn = gate.acquire().await;
                    fetch(&app, &jar, &options).await
                }
                "webview" => super::webview::evaluate(&app, &options).await,
                "epub" => {
                    let _turn = gate.acquire().await;
                    epub(&app, &jar, &options).await
                }
                _ => Err(format!("{name}: 지원하지 않아요")),
            };
            let _ = done.send(Done { id, result });
        });
        self.tasks.borrow_mut().push((id, task.abort_handle()));
        id
    }
}

pub fn header_list(headers: Option<&Value>) -> Vec<(String, String)> {
    headers.and_then(Value::as_object).map(|map| map.iter().map(|(k, v)| (k.clone(), crate::ipc::js_string(Some(v)))).collect()).unwrap_or_default()
}

async fn fetch(app: &App, jar: &Jar, options: &Value) -> Result<Value, String> {
    let get = |key: &str| options.get(key).and_then(Value::as_str);
    let request = http::Request {
        method: get("method").unwrap_or("GET").to_string(),
        url: get("url").unwrap_or("").to_string(),
        headers: header_list(options.get("headers")),
        body: get("body").map(str::to_string),
        follow: options.get("follow").and_then(Value::as_bool).unwrap_or(true),
        max_redirects: options.get("maxRedirects").and_then(Value::as_u64).map(|n| n as usize).unwrap_or(http::MAX_REDIRECTS),
        limit: http::TEXT_LIMIT,
    };
    let response = http::fetch(app, Some(jar), request).await?;
    if response.challenged() {
        return Err(format!("{}{}", http::CHALLENGE, response.url));
    }
    let body = if options.get("base64").and_then(Value::as_bool) == Some(true) {
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &response.body)
    } else if let Some(encoding) = get("encoding").filter(|e| !e.eq_ignore_ascii_case("utf-8")).and_then(|e| encoding_rs::Encoding::for_label(e.as_bytes())) {
        encoding.decode(&response.body).0.into_owned()
    } else {
        response.text()
    };
    let mut headers = serde_json::Map::new();
    for (key, value) in &response.headers {
        match headers.get_mut(key) {
            Some(Value::String(kept)) => {
                kept.push_str(", ");
                kept.push_str(value);
            }
            _ => {
                headers.insert(key.clone(), json!(value));
            }
        }
    }
    let reason = axum::http::StatusCode::from_u16(response.status).ok().and_then(|s| s.canonical_reason()).unwrap_or("");
    Ok(json!({ "status": response.status, "reason": reason, "url": response.url, "redirected": response.redirected, "headers": headers, "body": body }))
}

async fn epub(app: &App, jar: &Jar, options: &Value) -> Result<Value, String> {
    let url = options.get("url").and_then(Value::as_str).unwrap_or("");
    let request = http::Request { headers: header_list(options.get("headers")), limit: http::IMAGE_LIMIT, ..http::Request::get(url) };
    let response = http::fetch(app, Some(jar), request).await?;
    let wanted = options.get("chapter").and_then(Value::as_str).map(str::to_string);
    tokio::task::spawn_blocking(move || {
        let mut book = crate::read::epub::Book::open(std::io::Cursor::new(response.body))?;
        Ok(match wanted {
            Some(name) => json!(book.chapters.iter().position(|c| c.title == name).and_then(|i| book.html(i).ok())),
            None => json!({ "title": book.title, "author": book.author, "chapters": book.chapters.iter().map(|c| c.title.clone()).collect::<Vec<_>>() }),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}
