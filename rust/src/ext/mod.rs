//! 설정 > 확장: Mangayomi's JavaScript sources and LNReader's plugins, from repositories the person adds (the app brings
//! none). Their lists are kept in <user_data>/ext-repos.json and ext-catalog/, the installed ones in
//! ext-installed.json and ext-code/. Each runs in an engine of its own (runtime.rs), three at a time in all.

pub mod adapt;
pub mod crypto;
pub mod dom;
pub mod http;
pub mod lnreader;
pub mod mangayomi;
pub mod prefs;
pub mod repo;
pub mod runtime;
pub mod utils;
pub mod webview;

use crate::ipc::{text, truthy, Answer};
use crate::server::App;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// An extension's code.
const CODE_LIMIT: usize = 4 * 1024 * 1024;
/// The pages of chapters asked of one LNReader work.
const PART_LIMIT: u64 = 50;
/// The extensions running at once.
const RUNNING: usize = 6;
/// Pages of LNReader chapters fetched in parallel per batch.
const PART_BATCH: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Mangayomi,
    LnReader,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Mangayomi => "mangayomi",
            Kind::LnReader => "lnreader",
        }
    }
    fn of(id: &str) -> Kind {
        if id.starts_with("ln:") { Kind::LnReader } else { Kind::Mangayomi }
    }
}

pub struct Gate(tokio::sync::Semaphore);
impl Default for Gate {
    fn default() -> Self {
        Self(tokio::sync::Semaphore::new(RUNNING))
    }
}

#[derive(Default)]
pub struct State {
    pub net: http::Net,
    pub prefs: Mutex<HashMap<String, Map<String, Value>>>,
    files: Mutex<()>,
    workers: Mutex<HashMap<String, runtime::Worker>>,
    jars: Mutex<HashMap<String, Arc<http::Jar>>>,
    /// The headers a source's pictures are asked with.
    image_headers: Mutex<HashMap<String, Vec<(String, String)>>>,
    gate: Gate,
}

// --- files ----------------------------------------------------------------------------------------------------------

pub fn read_json(file: &Path) -> Value {
    std::fs::read(file).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or(Value::Null)
}

pub fn write_json(file: &Path, value: &Value) -> Result<(), String> {
    crate::files::write_atomic(file, serde_json::to_vec(value).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

/// An id as a file's name: its letters and digits, and a hash so no two ids share one.
pub fn file_name(id: &str) -> String {
    let plain: String = id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(60).collect();
    format!("{plain}-{}", &crypto::sha256_hex(id.as_bytes())[..10])
}

fn data(app: &App, name: &str) -> PathBuf {
    app.config.user_data.join(name)
}

fn catalog_file(app: &App, url: &str) -> PathBuf {
    data(app, "ext-catalog").join(format!("{}.json", &crypto::sha256_hex(url.as_bytes())[..24]))
}

fn code_file(app: &App, id: &str) -> PathBuf {
    data(app, "ext-code").join(format!("{}.js", file_name(id)))
}

fn repos(app: &App) -> Vec<Value> {
    read_json(&data(app, "ext-repos.json")).as_array().cloned().unwrap_or_default()
}

fn installed(app: &App) -> Map<String, Value> {
    read_json(&data(app, "ext-installed.json")).as_object().cloned().unwrap_or_default()
}

/// The installed list changed by `f` and kept.
fn change_installed(app: &App, f: impl FnOnce(&mut Map<String, Value>)) -> Result<(), String> {
    let _guard = app.ipc.ext.files.lock();
    let mut all = installed(app);
    f(&mut all);
    write_json(&data(app, "ext-installed.json"), &Value::Object(all))
}

pub fn info(app: &App, id: &str) -> Option<Value> {
    installed(app).get(id).cloned()
}

// --- repositories ---------------------------------------------------------------------------------------------------

/// The repository asked again and its list kept: its entry of ext-repos.json.
async fn load_repo(app: &App, url: &str) -> Result<Value, String> {
    let response = http::fetch(app, None, http::Request::get(url)).await?;
    if !response.ok() {
        return Err(format!("저장소가 {} 상태로 응답했어요.", response.status));
    }
    let (kind, entries) = repo::parse(&response.text())?;
    if entries.is_empty() {
        return Err("이 저장소에는 만화·소설 확장이 없어요.".into());
    }
    write_json(&catalog_file(app, url), &Value::Array(entries.iter().map(repo::Entry::json).collect()))?;
    Ok(json!({ "url": url, "kind": kind.name(), "count": entries.len(), "at": utils::now_ms() }))
}

fn keep_repo(app: &App, entry: Value) -> Result<(), String> {
    let _guard = app.ipc.ext.files.lock();
    let mut all = repos(app);
    match all.iter_mut().find(|r| r["url"] == entry["url"]) {
        Some(old) => *old = entry,
        None => all.push(entry),
    }
    write_json(&data(app, "ext-repos.json"), &Value::Array(all))
}

async fn repo_add(app: &App, address: &str) -> Answer {
    let url = url::Url::parse(address.trim()).map_err(|_| "저장소 주소(https://…)를 입력해 주세요.".to_string())?;
    app.ipc.ext.net.allowed(&url)?;
    let url = repo::raw_url(url.as_str());
    keep_repo(app, load_repo(app, &url).await?)?;
    Ok(json!(repos(app)))
}

fn repo_remove(app: &App, url: &str) -> Answer {
    let _guard = app.ipc.ext.files.lock();
    let mut all = repos(app);
    all.retain(|r| r["url"] != url);
    write_json(&data(app, "ext-repos.json"), &Value::Array(all.clone()))?;
    let _ = std::fs::remove_file(catalog_file(app, url));
    Ok(json!(all))
}

async fn repo_refresh(app: &App, only: &str) -> Answer {
    for repo in repos(app) {
        let url = text(&repo["url"]);
        if !only.is_empty() && url != only {
            continue;
        }
        let mut entry = match load_repo(app, &url).await {
            Ok(entry) => entry,
            Err(error) => {
                // The list from before stays usable.
                let mut old = repo.clone();
                old["error"] = json!(error);
                old
            }
        };
        if let Some(name) = repo.get("name") {
            entry["name"] = name.clone();
        }
        keep_repo(app, entry)?;
    }
    Ok(json!(repos(app)))
}

fn catalog(app: &App) -> Vec<Value> {
    let here = installed(app);
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for repo in repos(app) {
        for mut entry in read_json(&catalog_file(app, &text(&repo["url"]))).as_array().cloned().unwrap_or_default() {
            let id = text(&entry["id"]);
            if !seen.insert(id.clone()) {
                continue;
            }
            let have = here.get(&id);
            entry["repo"] = repo["url"].clone();
            entry["installed"] = json!(have.is_some());
            entry["update"] = json!(have.is_some_and(|h| repo::newer(&text(&entry["version"]), &text(&h["version"]))));
            if let Some(entry) = entry.as_object_mut() {
                entry.shift_remove("raw");
            }
            out.push(entry);
        }
    }
    out
}

// --- installing -----------------------------------------------------------------------------------------------------

async fn install(app: &Arc<App>, id: &str, repo: &str) -> Answer {
    let from = repos(app).into_iter().map(|r| text(&r["url"])).find(|url| {
        (repo.is_empty() || url == repo) && read_json(&catalog_file(app, url)).as_array().is_some_and(|list| list.iter().any(|e| e["id"] == id))
    });
    let from = from.ok_or("저장소에서 이 확장을 찾지 못했어요.")?;
    let entry = read_json(&catalog_file(app, &from)).as_array().and_then(|list| list.iter().find(|e| e["id"] == id).cloned()).unwrap_or_default();
    if truthy(&entry["unsupported"]) {
        return Err(format!("{}: 이 앱에서는 쓸 수 없는 확장이에요.", text(&entry["unsupported"])));
    }
    let response = http::fetch(app, None, http::Request { limit: CODE_LIMIT, ..http::Request::get(&text(&entry["codeUrl"])) }).await?;
    if !response.ok() {
        return Err(format!("확장 파일을 받지 못했어요 ({}).", response.status));
    }
    let code = response.text();
    // Tried before it is kept: an extension that does not load is not installed, and an update that does not leaves the
    // one before.
    let kind = Kind::of(id);
    let source = runtime::Source { id: id.to_string(), kind, code: Arc::new(code.clone()), entry: entry["raw"].clone() };
    let worker = runtime::spawn(app, source, jar(app, id))?;
    ask(&worker, "supportsLatest", json!([]), runtime::CALL_TIME).await.map_err(|e| e.unwrap_or_else(|| "확장이 응답하지 않아요.".into())).map_err(|e| format!("확장을 불러오지 못했어요: {e}"))?;
    crate::files::write_atomic(&code_file(app, id), code).map_err(|e| e.to_string())?;
    change_installed(app, |all| {
        let enabled = all.get(id).and_then(|h| h["enabled"].as_bool()).unwrap_or(true);
        let mut entry = entry.clone();
        entry["repo"] = json!(from);
        entry["enabled"] = json!(enabled);
        entry["installedAt"] = json!(utils::now_ms());
        all.insert(id.to_string(), entry);
    })?;
    reset(app, id);
    Ok(json!(list_installed(app)))
}

fn uninstall(app: &App, id: &str) -> Answer {
    change_installed(app, |all| {
        all.shift_remove(id);
    })?;
    reset(app, id);
    app.ipc.ext.jars.lock().remove(id);
    prefs::forget(app, id);
    let _ = std::fs::remove_file(code_file(app, id));
    Ok(json!(list_installed(app)))
}

fn toggle(app: &App, id: &str, on: bool) -> Answer {
    change_installed(app, |all| {
        if let Some(entry) = all.get_mut(id) {
            entry["enabled"] = json!(on);
        }
    })?;
    reset(app, id);
    Ok(json!(list_installed(app)))
}

pub fn list_installed(app: &App) -> Vec<Value> {
    let mut later: HashMap<String, String> = HashMap::new();
    for entry in catalog(app).iter().filter(|e| truthy(&e["update"])) {
        later.insert(text(&entry["id"]), text(&entry["version"]));
    }
    installed(app)
        .into_iter()
        .map(|(id, mut entry)| {
            entry["update"] = json!(later.get(&id));
            if let Some(entry) = entry.as_object_mut() {
                entry.shift_remove("raw");
            }
            entry
        })
        .collect()
}

/// The engine let go: the next call makes it again from what is installed now.
fn reset(app: &App, id: &str) {
    app.ipc.ext.workers.lock().remove(id);
    app.ipc.ext.image_headers.lock().remove(id);
}

// --- calling --------------------------------------------------------------------------------------------------------

fn jar(app: &App, id: &str) -> Arc<http::Jar> {
    app.ipc.ext.jars.lock().entry(id.to_string()).or_default().clone()
}

/// Err(None) when the engine's thread had just ended.
async fn ask(worker: &runtime::Worker, call: &str, args: Value, time: Duration) -> Result<Value, Option<String>> {
    let (reply, answer) = tokio::sync::oneshot::channel();
    worker.send(runtime::Job { call: call.to_string(), args, time, reply }).map_err(|_| None)?;
    answer.await.map_err(|_| None)?.map_err(Some)
}

fn worker(app: &Arc<App>, id: &str) -> Result<runtime::Worker, String> {
    if let Some(worker) = app.ipc.ext.workers.lock().get(id) {
        return Ok(worker.clone());
    }
    let entry = info(app, id).ok_or("설치되지 않은 확장이에요. 설정 > 확장에서 설치해 주세요.")?;
    if entry["enabled"] == json!(false) {
        return Err("꺼 둔 확장이에요. 설정 > 확장에서 켜 주세요.".into());
    }
    let code = std::fs::read_to_string(code_file(app, id)).map_err(|_| "확장 파일이 없어요. 다시 설치해 주세요.")?;
    let source = runtime::Source { id: id.to_string(), kind: Kind::of(id), code: Arc::new(code), entry: entry["raw"].clone() };
    let made = runtime::spawn(app, source, jar(app, id))?;
    // Two calls at once: the first engine kept is the one both use.
    Ok(app.ipc.ext.workers.lock().entry(id.to_string()).or_insert(made).clone())
}

/// One of the extension's methods (`__adapter` in its shim), what it gives as JSON.
pub async fn run(app: &Arc<App>, id: &str, call: &str, args: Value) -> Result<Value, String> {
    let _turn = app.ipc.ext.gate.0.acquire().await.map_err(|e| e.to_string())?;
    for _ in 0..2 {
        let worker = worker(app, id)?;
        match ask(&worker, call, args.clone(), runtime::CALL_TIME).await {
            Ok(value) => return Ok(value),
            Err(Some(error)) => return Err(error),
            // Idle too long and gone: once more with a new one.
            Err(None) => {
                app.ipc.ext.workers.lock().remove(id);
            }
        }
    }
    Err("확장이 응답하지 않아요.".into())
}

pub fn site(app: &App, id: &str) -> String {
    info(app, id).map(|e| text(&e["site"])).unwrap_or_default()
}

/// One of the lists: "popular", "latest" or "search".
pub async fn page(app: &Arc<App>, id: &str, list: &str, query: &str, number: u64, filters: &Value) -> Result<Value, String> {
    let (kind, number) = (Kind::of(id), number.max(1));
    let args = match (list, kind) {
        ("search", _) => json!([query, number, filters]),
        // Mangayomi's filters belong to its search.
        ("popular", Kind::Mangayomi) if filters.as_array().is_some_and(|f| !f.is_empty()) => return Box::pin(page(app, id, "search", "", number, filters)).await,
        _ => json!([number, filters]),
    };
    let value = run(app, id, list, args).await?;
    let site = site(app, id);
    Ok(match kind {
        Kind::Mangayomi => mangayomi::page(&value, &site),
        Kind::LnReader => lnreader::page(&value, &site),
    })
}

pub async fn detail(app: &Arc<App>, id: &str, url: &str) -> Result<Value, String> {
    let value = run(app, id, "detail", json!([url])).await?;
    let site = site(app, id);
    if Kind::of(id) == Kind::Mangayomi {
        return Ok(mangayomi::detail(&value, url, &site));
    }
    let mut chapters = lnreader::chapters(&value["chapters"]);
    let total = value["totalPages"].as_u64().or_else(|| value["totalPages"].as_str().and_then(|s| s.trim().parse().ok()));
    if chapters.is_empty() || total.is_some_and(|n| n > 1) {
        let mut seen: std::collections::HashSet<String> = chapters.iter().map(|c| text(&c["url"])).collect();
        let mut start = if chapters.is_empty() { 1 } else { 2 };
        let last = total.unwrap_or(PART_LIMIT).min(PART_LIMIT);
        // When totalPages is unknown and page 1 wasn't returned, probe page 1 alone first so plugins without parsePage stop immediately.
        if total.is_none() && start == 1 {
            if let Ok(part) = run(app, id, "part", json!([url, "1"])).await {
                let more: Vec<Value> = lnreader::chapters(&part["chapters"]).into_iter().filter(|c| seen.insert(text(&c["url"]))).collect();
                if more.is_empty() {
                    return Ok(lnreader::detail(&value, url, &site, chapters));
                }
                chapters.extend(more);
                start = 2;
            } else {
                return Ok(lnreader::detail(&value, url, &site, chapters));
            }
        }
        let page_nums: Vec<u64> = (start..=last).collect();
        let step = if total.is_some() { PART_BATCH } else { 4 };
        for chunk in page_nums.chunks(step) {
            let pages: Vec<String> = chunk.iter().map(|n| n.to_string()).collect();
            let Ok(parts) = run(app, id, "parts", json!([url, pages])).await else { break };
            let Some(list) = parts.as_array() else { break };
            let mut stopped = false;
            for part in list {
                if part.is_null() {
                    stopped = true;
                    break;
                }
                let more: Vec<Value> = lnreader::chapters(&part["chapters"]).into_iter().filter(|c| seen.insert(text(&c["url"]))).collect();
                if more.is_empty() {
                    stopped = true;
                    break;
                }
                chapters.extend(more);
            }
            if stopped || list.len() < chunk.len() {
                break;
            }
        }
    }
    Ok(lnreader::detail(&value, url, &site, chapters))
}

/// A manga chapter's pictures, with the headers each is asked with.
///
/// The headers are empty where the source gives none for that picture: `image_headers` has the ones it is asked with.
pub async fn pages(app: &Arc<App>, id: &str, url: &str) -> Result<Vec<(String, Vec<(String, String)>)>, String> {
    if Kind::of(id) == Kind::LnReader {
        return Err("소설 확장에는 만화 페이지가 없어요.".into());
    }
    let value = run(app, id, "pages", json!([url])).await?;
    let pages = mangayomi::pages(&value, &site(app, id));
    if pages.is_empty() {
        return Err("이 회차의 페이지를 찾지 못했어요.".into());
    }
    Ok(pages)
}

/// A novel chapter's HTML as the source gives it (read/sanitize.rs cleans it before anything shows it).
pub async fn chapter(app: &Arc<App>, id: &str, name: &str, url: &str) -> Result<String, String> {
    let html = text(&run(app, id, "chapter", json!([name, url])).await?);
    if html.trim().is_empty() {
        return Err("이 회차의 본문이 비어 있어요.".into());
    }
    Ok(html)
}

/// What a source's pictures are asked with: its getHeaders / imageRequestInit, else its own site as the referer.
pub async fn image_headers(app: &Arc<App>, id: &str) -> Vec<(String, String)> {
    if let Some(known) = app.ipc.ext.image_headers.lock().get(id) {
        return known.clone();
    }
    let site = site(app, id);
    let Ok(given) = run(app, id, "headers", json!([site])).await else { return if site.is_empty() { Vec::new() } else { vec![("referer".into(), site)] } };
    let mut headers = runtime::header_list(Some(&given));
    if !site.is_empty() && !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("referer")) {
        headers.push(("referer".into(), site));
    }
    app.ipc.ext.image_headers.lock().insert(id.to_string(), headers.clone());
    headers
}

/// A picture of the source's: asked with its cookies as well, and its usual headers when it has none of its own.
pub async fn picture(app: &Arc<App>, id: &str, url: &str, headers: Vec<(String, String)>) -> Result<http::Response, String> {
    let headers = if headers.is_empty() && !id.is_empty() { image_headers(app, id).await } else { headers };
    let jar = (!id.is_empty()).then(|| jar(app, id));
    http::fetch(app, jar.as_deref(), http::Request { headers, limit: http::IMAGE_LIMIT, ..http::Request::get(url) }).await
}

pub async fn filters(app: &Arc<App>, id: &str) -> Answer {
    let latest = run(app, id, "supportsLatest", json!([])).await?;
    Ok(json!({ "kind": Kind::of(id).name(), "filters": run(app, id, "filters", json!([])).await?, "latest": truthy(&latest) }))
}

// --- an extension's settings ----------------------------------------------------------------------------------------

/// Both kinds' settings as {key, title, summary, type, options: [{label, value}], value}.
async fn settings(app: &Arc<App>, id: &str) -> Answer {
    let list = run(app, id, "settings", json!([])).await?;
    let list = list.as_array().cloned().unwrap_or_default();
    let strings = |v: &Value| v.as_array().map(|a| a.iter().map(text).collect::<Vec<_>>()).unwrap_or_default();
    let out: Vec<Value> = list
        .iter()
        .filter_map(|item| {
            let key = text(&item["key"]);
            if key.is_empty() {
                return None;
            }
            let (kind, title, summary, options) = if Kind::of(id) == Kind::LnReader {
                let kind = match text(&item["type"]).as_str() {
                    "Switch" => "switch",
                    "Select" => "list",
                    "CheckboxGroup" => "multi",
                    _ if item["value"].is_boolean() => "switch",
                    _ => "text",
                };
                let options = item["options"].as_array().into_iter().flatten().map(|o| json!({ "label": text(&o["label"]), "value": text(&o["value"]) })).collect::<Vec<_>>();
                (kind, text(&item["label"]), String::new(), options)
            } else {
                let (kind, body) = [("switch", "switchPreferenceCompat"), ("switch", "checkBoxPreference"), ("list", "listPreference"), ("multi", "multiSelectListPreference"), ("text", "editTextPreference")]
                    .into_iter()
                    .find_map(|(kind, name)| item.get(name).filter(|b| b.is_object()).map(|b| (kind, b)))?;
                let options = strings(&body["entries"]).into_iter().zip(strings(&body["entryValues"])).map(|(label, value)| json!({ "label": label, "value": value })).collect();
                (kind, text(&body["title"]), text(&body["summary"]), options)
            };
            Some(json!({ "key": key, "type": kind, "title": if title.is_empty() { key.clone() } else { title }, "summary": summary, "options": options, "value": item["current"] }))
        })
        .collect();
    Ok(json!(out))
}

fn set_setting(app: &App, id: &str, key: &str, value: &Value) -> Answer {
    info(app, id).ok_or("설치되지 않은 확장이에요.")?;
    let value = if Kind::of(id) == Kind::LnReader { json!({ "value": value, "created": utils::now_ms() }) } else { value.clone() };
    prefs::set(app, id, key, value)?;
    // Many sources read their settings once, as they begin.
    reset(app, id);
    Ok(Value::Bool(true))
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
    let id = text(arg(0));
    Some(match channel {
        "ext:repos" => Ok(json!(repos(app))),
        "ext:repo-add" => repo_add(app, &id).await,
        "ext:repo-remove" => repo_remove(app, &id),
        "ext:repo-refresh" => repo_refresh(app, &id).await,
        "ext:catalog" => Ok(json!(catalog(app))),
        "ext:installed" => Ok(json!(list_installed(app))),
        "ext:install" => install(app, &id, &text(arg(1))).await,
        "ext:uninstall" => uninstall(app, &id),
        "ext:toggle" => toggle(app, &id, truthy(arg(1))),
        "ext:prefs-get" => settings(app, &id).await,
        "ext:prefs-set" => set_setting(app, &id, &text(arg(1)), arg(2)),
        "ext:verify" => webview::verify(app, &id).await,
        _ => return None,
    })
}

#[cfg(test)]
pub(crate) mod testing {
    //! A site of the test's own on this machine: the one local address `Net::allowed` lets a test reach.
    use super::*;
    use std::sync::atomic::Ordering;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    pub struct Dir(pub PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub fn app(name: &str) -> (Arc<App>, Dir) {
        let dir = std::env::temp_dir().join(format!("lilac-ext-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (App::test_app(0, dir.clone()), Dir(dir))
    }

    pub struct Asked {
        pub method: String,
        pub headers: String,
        pub body: String,
        pub query: String,
    }

    pub struct Reply {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        wait: u64,
    }
    impl Reply {
        pub fn html(body: &str) -> Self {
            Self { status: 200, headers: vec![("content-type".into(), "text/html; charset=utf-8".into())], body: body.as_bytes().to_vec(), wait: 0 }
        }
        pub fn bytes(kind: &str, body: &[u8]) -> Self {
            Self { status: 200, headers: vec![("content-type".into(), kind.into())], body: body.to_vec(), wait: 0 }
        }
        pub fn status(status: u16) -> Self {
            Self { status, ..Self::html("") }
        }
        pub fn redirect(to: &str) -> Self {
            Self::status(302).with("location", to)
        }
        pub fn with(mut self, name: &str, value: &str) -> Self {
            self.headers.push((name.into(), value.into()));
            self
        }
        pub fn after(mut self, ms: u64) -> Self {
            self.wait = ms;
            self
        }
    }

    /// Serves `answer(path, request)` and gives the address.
    pub async fn site(app: &App, answer: impl Fn(&str, &Asked) -> Reply + Send + Sync + 'static) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        app.ipc.ext.net.test_port.store(port, Ordering::Relaxed);
        let answer = Arc::new(answer);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let answer = answer.clone();
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buffer = [0u8; 4096];
                    let (head, start) = loop {
                        let n = socket.read(&mut buffer).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&buffer[..n]);
                        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break (String::from_utf8_lossy(&raw[..at]).into_owned(), at + 4);
                        }
                    };
                    let length = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
                    while raw.len() < start + length {
                        let n = socket.read(&mut buffer).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&buffer[..n]);
                    }
                    let mut first = head.lines().next().unwrap_or("").split(' ');
                    let (method, target) = (first.next().unwrap_or(""), first.next().unwrap_or("/"));
                    let (path, query) = target.split_once('?').unwrap_or((target, ""));
                    let asked = Asked { method: method.into(), headers: head.clone(), body: String::from_utf8_lossy(&raw[start..]).into_owned(), query: query.into() };
                    let reply = answer(path, &asked);
                    tokio::time::sleep(Duration::from_millis(reply.wait)).await;
                    let mut out = format!("HTTP/1.1 {} X\r\ncontent-length: {}\r\nconnection: close\r\n", reply.status, reply.body.len());
                    for (name, value) in &reply.headers {
                        out.push_str(&format!("{name}: {value}\r\n"));
                    }
                    out.push_str("\r\n");
                    let _ = socket.write_all(out.as_bytes()).await;
                    let _ = socket.write_all(&reply.body).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    /// An installed extension with this code, without its repository.
    pub fn put(app: &App, id: &str, site: &str, media: &str, code: &str) {
        crate::files::write_atomic(&code_file(app, id), code).unwrap();
        change_installed(app, |all| {
            all.insert(id.into(), json!({ "id": id, "name": "시험", "site": site, "media": media, "enabled": true, "version": "1.0.0", "raw": { "id": 7, "name": "시험", "baseUrl": site, "lang": "ko", "dateFormat": "yyyy-MM-dd", "dateFormatLocale": "ko" } }));
        })
        .unwrap();
        reset(app, id);
    }
}

#[cfg(test)]
mod tests;
