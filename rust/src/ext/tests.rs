//! The two kinds of extension run whole against a site of the test's own: list, search, detail, pages, chapter,
//! settings, and what an engine must not do.

use super::testing::{app, put, site, Reply};
use super::*;
use std::time::Instant;

const SOURCE: &str = r##"
const mangayomiSources = [{ "name": "시험", "id": 7 }];
class DefaultExtension extends MProvider {
  constructor() { super(); this.client = new Client(); }
  get supportsLatest() { return true; }
  getHeaders(url) { return { Referer: this.source.baseUrl + "/", "X-Source": "1" }; }
  async list(path) {
    const res = await this.client.get(this.source.baseUrl + path, this.getHeaders());
    const doc = new Document(res.body);
    const list = doc.select("div.item:has(a)").map(e => ({ name: e.selectFirst("h3").text.trim(), link: e.selectFirst("a").getHref, imageUrl: e.selectFirst("img").attr("data-src") || e.selectFirst("img").getSrc }));
    return { list, hasNextPage: doc.selectFirst("a.next").attr("href") !== "" };
  }
  getPopular(page) { return this.list(`/list?page=${page}`); }
  getLatestUpdates(page) { return this.list(`/list?latest=1&page=${page}`); }
  async search(query, page, filters) {
    const sort = filters[0].values[filters[0].state].value;
    const res = await this.client.post(this.source.baseUrl + "/search", { "Content-Type": "application/x-www-form-urlencoded" }, { q: query, page, sort });
    return { list: JSON.parse(res.body).map(x => ({ name: x.n, link: x.u, imageUrl: "" })), hasNextPage: false };
  }
  async getDetail(url) {
    const doc = new Document((await this.client.get(this.source.baseUrl + url)).body);
    const rows = doc.select("li.chapter");
    const dates = parseDates(rows.map(r => r.selectFirst("time").text), "yyyy-MM-dd", "en");
    return {
      name: doc.xpathFirst("//h1/text()"), author: doc.selectFirst("p:contains(작가)").text.substringAfter(":").trim(), status: 0, genre: doc.select(".tag").map(t => t.text),
      chapters: rows.map((r, i) => ({ name: r.selectFirst("a").text, url: r.selectFirst("a").attr("href"), dateUpload: dates[i] })),
    };
  }
  async getPageList(url) {
    const body = (await this.client.get(this.source.baseUrl + url)).body;
    const pages = JSON.parse(cryptoHandler(body.substringBetween("data='", "'"), "abcdef9876543210", "0123456789abcdef", false));
    // Two at once, as sources do.
    const more = await Promise.all([1, 2].map(n => this.client.get(`${this.source.baseUrl}/slow?n=${n}`)));
    return [...pages, pages[0], ...more.map(m => ({ url: m.body, headers: { Referer: "https://own.example/" } }))];
  }
  getFilterList() { return [{ type_name: "SelectFilter", name: "정렬", state: new SharedPreferences().get("order") === "new" ? 1 : 0, values: [{ type_name: "SelectOption", name: "인기", value: "hot" }, { type_name: "SelectOption", name: "최신", value: "new" }] }]; }
  getSourcePreferences() { return [{ key: "order", listPreference: { title: "순서", summary: "", valueIndex: 0, entries: ["인기", "최신"], entryValues: ["hot", "new"] } }, { key: "wide", switchPreferenceCompat: { title: "넓게", value: true } }]; }
}
"##;

const PLUGIN: &str = r##"
"use strict";
var __awaiter = this && this.__awaiter || function (t, a, P, g) { return new (P || (P = Promise))(function (res, rej) { function f(v) { try { s(g.next(v)); } catch (e) { rej(e); } } function r(v) { try { s(g["throw"](v)); } catch (e) { rej(e); } } function s(x) { x.done ? res(x.value) : new P(function (y) { y(x.value); }).then(f, r); } s((g = g.apply(t, a || [])).next()); }); };
Object.defineProperty(exports, "__esModule", { value: true });
var cheerio_1 = require("cheerio"), htmlparser2_1 = require("htmlparser2"), fetch_1 = require("@libs/fetch"), novelStatus_1 = require("@libs/novelStatus"), storage_1 = require("@libs/storage"), filterInputs_1 = require("@libs/filterInputs"), defaultCover_1 = require("@libs/defaultCover"), urlencode_1 = require("urlencode"), isAbs = require("@libs/isAbsoluteUrl");
var dayjs_1 = { default: require("dayjs") };
var Plugin = function () {
  function P() {
    this.id = "test"; this.name = "시험 소설"; this.site = "SITE/"; this.version = "1.0.0";
    this.filters = { order: { type: filterInputs_1.FilterTypes.Picker, label: "정렬", value: "hot", options: [{ label: "인기", value: "hot" }] } };
    this.pluginSettings = { hide: { label: "숨기기", type: "Switch", value: false }, lang: { label: "언어", type: "Select", value: "en", options: [{ label: "영어", value: "en" }, { label: "한국어", value: "ko" }] } };
    this.imageRequestInit = { headers: { Referer: "https://novel.example/" } };
  }
  P.prototype.popularNovels = function (page, opts) {
    return __awaiter(this, void 0, void 0, function* () {
      var body = yield fetch_1.fetchApi(this.site + "novels?page=" + page + "&order=" + opts.filters.order.value + "&latest=" + opts.showLatestNovels).then(r => r.text());
      var $ = cheerio_1.load(body), novels = [];
      $(".novel").each(function (i, el) { novels.push({ name: $(el).find("a").text(), path: $(el).find("a").attr("href"), cover: $(el).find("img").attr("src") || defaultCover_1.defaultCover }); });
      return novels;
    });
  };
  P.prototype.searchNovels = async function (q, page) {
    var form = new FormData(); form.append("q", q); form.append("page", page);
    var res = await fetch_1.fetchApi(this.site + "find", { method: "POST", body: form });
    return (await res.json()).map(n => ({ name: n + (res.headers.get("x-kind") || ""), path: "n/" + urlencode_1.encode(n) }));
  };
  P.prototype.parseNovel = async function (path) {
    var $ = cheerio_1.load(await fetch_1.fetchText(this.site + path)), date = dayjs_1.default("03/02/2024", "DD/MM/YYYY");
    $("h1 small").remove();
    var info = $("dl dt").map(function (_, e) { return $(e).text() + "=" + $(e).next().text(); }).get();
    return { path, name: $("h1").text().trim(), genres: info.join(","), summary: $(".s").html(), status: novelStatus_1.NovelStatus.OnHiatus, totalPages: 2, chapters: [{ name: "1화", path: "c/1", releaseTime: date.toISOString() }] };
  };
  P.prototype.parsePage = async function (path, page) { return { chapters: page === "2" ? [{ name: "2화", path: "c/2", releaseTime: null }] : [] }; };
  P.prototype.parseChapter = async function (path) {
    var html = await fetch_1.fetchText(this.site + path), out = "", inside = 0;
    var parser = new htmlparser2_1.Parser({ onopentag: function (name, a) { if (a.id === "text") inside = 1; else if (inside && name === "p") out += "<p>"; }, ontext: function (t) { if (inside) out += t; }, onclosetag: function (name) { if (name === "div") inside = 0; else if (inside && name === "p") out += "</p>"; } });
    parser.write(html); parser.end();
    storage_1.storage.set("last", path); storage_1.storage.set("gone", 1, Date.now() - 1000);
    return out + storage_1.storage.get("last") + storage_1.storage.get("gone") + storage_1.storage.get("lang") + isAbs.isUrlAbsolute(this.site + "a.b") + storage_1.storage.getAllKeys().length;
  };
  return P;
}();
exports.default = new Plugin();
"##;

#[tokio::test(flavor = "multi_thread")]
async fn a_mangayomi_source_from_list_to_pages() {
    let (app, _dir) = app("my-flow");
    let sealed = crypto::handler(r#"["/1.jpg","https://cdn.example/2.jpg"]"#, "abcdef9876543210", "0123456789abcdef", true);
    let site = site(&app, move |path, asked| match path {
        "/list" => Reply::html(&format!("<div class=item><a href='/w/1'><img data-src='/c.jpg'></a><h3> 작품 {} </h3></div><div class=item>빈칸</div><a class=next href='?'>다음</a>", asked.query)),
        "/search" => Reply::bytes("application/json", json!([{ "n": format!("{}|{}", asked.method, asked.body), "u": "/w/2" }]).to_string().as_bytes()),
        "/w/1" => Reply::html("<h1>제목<b>x</b></h1><p>작가: 홍길동</p><i class=tag>액션</i><i class=tag>판타지</i><ul><li class=chapter><a href='/ch/2'>2화</a><time>2024-02-03</time></li><li class=chapter><a href='/ch/1'>1화</a><time>?</time></li></ul>"),
        "/ch/1" => Reply::html(&format!("<script>var data='{sealed}'</script>")),
        "/slow" => Reply::html(&format!("https://img.example/{}.png", asked.query)).after(400),
        _ => Reply::status(404),
    })
    .await;
    put(&app, "my:7", &site, "manga", SOURCE);

    let popular = page(&app, "my:7", "popular", "", 2, &Value::Null).await.unwrap();
    assert_eq!(popular["items"], json!([{ "title": "작품 page=2", "url": "/w/1", "coverUrl": format!("{site}/c.jpg") }]));
    assert_eq!(popular["hasNext"], true);
    // The filters of the source itself when none are chosen, and what is chosen otherwise.
    let found = page(&app, "my:7", "search", "가 &", 1, &Value::Null).await.unwrap();
    assert_eq!(found["items"][0]["title"], "POST|q=%EA%B0%80+%26&page=1&sort=hot");
    set_setting(&app, "my:7", "order", &json!("new")).unwrap();
    assert!(page(&app, "my:7", "search", "x", 1, &Value::Null).await.unwrap()["items"][0]["title"].as_str().unwrap().ends_with("sort=new"));

    let detail = detail(&app, "my:7", "/w/1").await.unwrap();
    assert_eq!((detail["title"].as_str(), detail["author"].as_str(), detail["status"].as_str()), (Some("제목"), Some("홍길동"), Some("ongoing")));
    assert_eq!(detail["genres"], json!(["액션", "판타지"]));
    assert_eq!((detail["chapters"][0]["number"].as_i64(), detail["chapters"][0]["date"].as_i64()), (Some(2), Some(1_706_918_400_000)));

    let started = Instant::now();
    let pages = pages(&app, "my:7", "/ch/1").await.unwrap();
    assert!(started.elapsed() < Duration::from_millis(780), "the two slow requests run together: {:?}", started.elapsed());
    let urls: Vec<&str> = pages.iter().map(|(u, _)| u.as_str()).collect();
    assert_eq!(urls, [format!("{site}/1.jpg").as_str(), "https://cdn.example/2.jpg", "https://img.example/n=1.png", "https://img.example/n=2.png"]);
    assert!(pages[0].1.is_empty() && image_headers(&app, "my:7").await.contains(&("X-Source".into(), "1".into())));
    assert_eq!(pages[2].1, [("Referer".to_string(), "https://own.example/".to_string())]);

    let settings = settings(&app, "my:7").await.unwrap();
    assert_eq!((settings[0]["type"].as_str(), settings[0]["value"].as_str(), settings[1]["value"].as_bool()), (Some("list"), Some("new"), Some(true)));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_lnreader_plugin_from_list_to_chapter() {
    let (app, _dir) = app("ln-flow");
    let site = site(&app, |path, asked| match path {
        "/novels" => Reply::html(&format!("<ul><li class=novel><a href='n/1'>소설 {}</a></li></ul>", asked.query)),
        "/find" => Reply::bytes("application/json", json!([asked.body]).to_string().as_bytes()).with("X-Kind", "!"),
        "/n/1" => Reply::html("<h1>제목 <small>연재</small></h1><dl><dt>장르</dt><dd>무협</dd><dt>나이</dt><dd>12</dd></dl><div class=s>줄거리<br>둘째</div>"),
        "/c/1" => Reply::html("<div>광고</div><div id='text'><p>첫 &amp; 줄<p>둘째 줄</div>끝"),
        _ => Reply::status(404),
    })
    .await;
    put(&app, "ln:test", &format!("{site}/"), "novel", &PLUGIN.replace("SITE", &site));

    let latest = page(&app, "ln:test", "latest", "", 3, &Value::Null).await.unwrap();
    assert_eq!(latest["items"], json!([{ "title": "소설 page=3&order=hot&latest=true", "url": "n/1", "coverUrl": "" }]));
    let popular = page(&app, "ln:test", "popular", "", 1, &json!({ "order": { "value": "new" } })).await.unwrap();
    assert!(popular["items"][0]["title"].as_str().unwrap().contains("order=new&latest=false"));
    let found = page(&app, "ln:test", "search", "검색", 1, &Value::Null).await.unwrap();
    assert_eq!(found["items"][0]["title"], "q=%EA%B2%80%EC%83%89&page=1!");

    let detail = detail(&app, "ln:test", "n/1").await.unwrap();
    assert_eq!((detail["title"].as_str(), detail["status"].as_str()), (Some("제목"), Some("hiatus")));
    assert_eq!(detail["genres"], json!(["장르=무협", "나이=12"]));
    let names: Vec<&str> = detail["chapters"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["2화", "1화"]);
    assert!(detail["chapters"][1]["date"].as_i64().unwrap() > 1_706_800_000_000);

    set_setting(&app, "ln:test", "lang", &json!("ko")).unwrap();
    let html = chapter(&app, "ln:test", "1화", "c/1").await.unwrap();
    assert_eq!(html, "<p>첫 & 줄</p><p>둘째 줄</p>c/1undefinedkotrue2");
    assert_eq!(image_headers(&app, "ln:test").await[0], ("Referer".to_string(), "https://novel.example/".to_string()));
    let settings = settings(&app, "ln:test").await.unwrap();
    assert_eq!((settings[0]["type"].as_str(), settings[1]["value"].as_str()), (Some("switch"), Some("ko")));
}

async fn engine(app: &Arc<App>, code: &str) -> runtime::Worker {
    let source = runtime::Source { id: "my:x".into(), kind: Kind::Mangayomi, code: Arc::new(format!("class DefaultExtension extends MProvider {{ async getDetail(url) {{ {code} }} }}")), entry: json!({}) };
    runtime::spawn(app, source, Arc::default()).unwrap()
}

/// Sources that call Mangayomi's bridge themselves, under its functions (sendMessage is not defined, v0.0.23).
#[tokio::test(flavor = "multi_thread")]
async fn a_source_may_call_send_message_itself() {
    let (app, _dir) = app("send-message");
    let site = site(&app, |_, asked| Reply::html(&format!("{}|{}|{}", asked.method, asked.body, asked.headers.to_ascii_lowercase().contains("x-own: 1")))).await;
    let run = |code: String| {
        let app = app.clone();
        async move { ask(&engine(&app, &code).await, "detail", json!([""]), runtime::CALL_TIME).await }
    };
    let http = |channel: &str, rest: &str| format!("const r = JSON.parse(await sendMessage('{channel}', JSON.stringify([null, null, '{site}/a', {{ 'X-Own': 1 }}{rest}]))); return [r.statusCode, r.body];");
    assert_eq!(run(http("http_get", "")).await.unwrap(), json!([200, "GET||true"]));
    assert_eq!(run(http("http_post", ", { q: 'a b' }")).await.unwrap(), json!([200, "POST|q=a+b|true"]));
    // What answers at once does so here too, with no promise between.
    let sync = "const send = (name, ...args) => sendMessage(name, JSON.stringify(args)); send('log', 'x'); send('setString', 'k', 'v');
        return [send('getString', 'k', ''), send('getString', 'none', 'd'), send('get', 'k'), send('decryptAESCryptoJS', send('encryptAESCryptoJS', '글', 'p'), 'p'), send('parseDates', ['2024-02-03'], 'yyyy-MM-dd', 'en')[0] === parseDates(['2024-02-03'], 'yyyy-MM-dd', 'en')[0]];";
    assert_eq!(run(sync.into()).await.unwrap(), json!(["v", "d", "v", "글", true]));
    // The WebView is the app's: here it is reached, and says it is not there. A private address is still refused.
    let web = |url: &str| format!("return await sendMessage('evaluateJavascriptViaWebview', JSON.stringify(['{url}', {{}}, ['1']]));");
    assert!(run(web(&site)).await.unwrap_err().unwrap().contains("앱에서만"));
    assert!(run(web("http://192.168.0.1/")).await.unwrap_err().unwrap().contains("사설 네트워크"));
    for name in ["nothing", "constructor", "__proto__"] {
        let error = run(format!("return sendMessage('{name}', '[]')")).await.unwrap_err().unwrap();
        assert!(error.contains("지원하지 않아요"), "{name}: {error}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_engine_that_goes_over_its_limits_is_stopped_and_made_again() {
    let (app, _dir) = app("limits");
    let time = Duration::from_millis(700);
    let run = |code: &'static str| {
        let app = app.clone();
        async move {
            let worker = engine(&app, &format!("if(url==='ok')return 'fine'; globalThis.kept=(globalThis.kept||0)+1; if(url==='kept')return kept; {code}")).await;
            let started = Instant::now();
            let error = ask(&worker, "detail", json!(["x"]), time).await.unwrap_err().unwrap();
            let took = started.elapsed();
            // The thread is alive and answers the next call.
            assert_eq!(ask(&worker, "detail", json!(["ok"]), Duration::from_secs(10)).await.unwrap(), "fine");
            let kept = ask(&worker, "detail", json!(["kept"]), Duration::from_secs(10)).await.unwrap();
            (error, took, kept)
        }
    };
    for code in ["while(true){}", "while(true)await 0;", "await new Promise(r=>setTimeout(r,60000))", "for(;;){try{for(;;);}catch(e){}}"] {
        let (error, took, kept) = run(code).await;
        assert!(error.contains("제한 시간"), "{code}: {error}");
        assert!(took < Duration::from_secs(4), "{code}: {took:?}");
        assert_eq!(kept, 1, "{code}: a new engine");
    }
    let memory = engine(&app, "const a=[];for(;;)a.push(new Uint8Array(1<<20).fill(1));").await;
    let error = ask(&memory, "detail", json!([""]), Duration::from_secs(20)).await.unwrap_err().unwrap();
    assert!(error.contains("메모리"), "{error}");
    let (error, _, kept) = run("const f=()=>f()+1;return f();").await;
    assert!(error.contains("stack"), "{error}");
    assert_eq!(kept, 2, "an ordinary error keeps the engine");
    assert!(run("return new Promise(()=>{})").await.0.contains("결과를 주지 않고"));
    assert!(run("throw new Error('사이트 오류')").await.0.contains("사이트 오류"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_extension_finds_nothing_of_the_app() {
    let (app, _dir) = app("sandbox");
    let worker = engine(&app, "return ['localStorage','document','lilac','XMLHttpRequest','process','Deno','std','os','importScripts','__sync','__start','__kit','__source','require','fetch'].filter(n=>typeof globalThis[n]!=='undefined')").await;
    assert_eq!(ask(&worker, "detail", json!([""]), runtime::CALL_TIME).await.unwrap(), json!([]));
    for url in ["http://127.0.0.1:38917/__lilac_ipc/x", "http://192.168.0.1/", "file:///data/data/com.lilac.anime.android/files/x"] {
        let code = format!("return (await new Client().get('{url}')).body");
        let worker = engine(&app, &code).await;
        assert!(ask(&worker, "detail", json!([""]), runtime::CALL_TIME).await.is_err(), "{url}");
    }
    assert!(ask(&engine(&app, "return await import('fs')").await, "detail", json!([""]), runtime::CALL_TIME).await.is_err());
    // One extension's prefs are its own file, whatever its id says.
    prefs::set(&app, "ln:../../evil", "a", json!(1)).unwrap();
    assert_eq!(std::fs::read_dir(app.config.user_data.join("ext-prefs")).unwrap().count(), 1);
    assert!(prefs::set(&app, "ln:a", "big", json!("x".repeat(70_000))).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn only_listed_packages_can_be_required() {
    let (app, _dir) = app("require");
    for name in ["fs", "child_process", "@libs/none", "constructor", "__proto__"] {
        let code = format!("exports.default={{popularNovels:()=>{{}},x:require('{name}')}};");
        let source = runtime::Source { id: "ln:x".into(), kind: Kind::LnReader, code: Arc::new(code), entry: json!({}) };
        let worker = runtime::spawn(&app, source, Arc::default()).unwrap();
        let error = ask(&worker, "supportsLatest", json!([]), runtime::CALL_TIME).await.unwrap_err().unwrap();
        assert!(error.contains("Module not allowed"), "{name}: {error}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cloudflare_is_reported_not_passed() {
    let (app, _dir) = app("challenge");
    let site = site(&app, |_, _| Reply::status(403).with("cf-mitigated", "challenge")).await;
    put(&app, "my:7", &site, "manga", SOURCE);
    let error = page(&app, "my:7", "popular", "", 1, &Value::Null).await.unwrap_err();
    assert!(error.contains(http::CHALLENGE) && error.contains("/list?page=1"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn repositories_installing_and_updating() {
    let (app, _dir) = app("install");
    let port = Arc::new(Mutex::new(String::new()));
    let version = Arc::new(Mutex::new("1.0.0".to_string()));
    let (own, now) = (port.clone(), version.clone());
    let site = site(&app, move |path, _| match path {
        "/index.json" => {
            let (own, version) = (own.lock().clone(), now.lock().clone());
            let entry = |id: i64, file: &str, language: i64| json!({ "id": id, "name": format!("소스 {id}"), "baseUrl": own, "lang": "ko", "sourceCodeUrl": format!("{own}/{file}"), "typeSource": "single", "itemType": 0, "sourceCodeLanguage": language, "version": version });
            Reply::bytes("application/json", json!([entry(1, "good.js", 1), entry(2, "bad.js", 1), entry(3, "a.dart", 0)]).to_string().as_bytes())
        }
        "/good.js" if *now.lock() == "2.0.0" => Reply::html("this is not a script"),
        "/good.js" => Reply::html(SOURCE),
        "/bad.js" => Reply::html("class Other {}"),
        _ => Reply::status(404),
    })
    .await;
    *port.lock() = site.clone();
    let ask = |channel: &'static str, args: Vec<Value>| {
        let app = app.clone();
        async move { call(&app, channel, &args).await.unwrap() }
    };
    let index = format!("{site}/index.json");
    assert_eq!(ask("ext:repo-add", vec![json!(index)]).await.unwrap()[0]["count"], 3);
    assert!(ask("ext:repo-add", vec![json!("http://127.0.0.1:1/index.json")]).await.is_err());
    assert_eq!(ask("ext:catalog", vec![]).await.unwrap()[2]["unsupported"], "미지원(Dart)");

    let list = ask("ext:install", vec![json!("my:1"), json!(index)]).await.unwrap();
    assert_eq!((list[0]["name"].as_str(), list[0]["enabled"].as_bool()), (Some("소스 1"), Some(true)));
    assert!(ask("ext:install", vec![json!("my:2"), json!(index)]).await.unwrap_err().contains("불러오지 못했어요"));
    assert!(ask("ext:install", vec![json!("my:3"), json!(index)]).await.unwrap_err().contains("미지원"));
    assert_eq!(ask("ext:installed", vec![]).await.unwrap().as_array().unwrap().len(), 1);

    // A new version is seen after a refresh, and one that does not load leaves what is there.
    *version.lock() = "2.0.0".into();
    ask("ext:repo-refresh", vec![]).await.unwrap();
    assert_eq!(ask("ext:installed", vec![]).await.unwrap()[0]["update"], "2.0.0");
    assert!(ask("ext:install", vec![json!("my:1"), json!(index)]).await.is_err());
    assert_eq!(run(&app, "my:1", "supportsLatest", json!([])).await.unwrap(), true);

    ask("ext:toggle", vec![json!("my:1"), json!(false)]).await.unwrap();
    assert!(run(&app, "my:1", "supportsLatest", json!([])).await.unwrap_err().contains("꺼 둔"));
    assert_eq!(ask("ext:uninstall", vec![json!("my:1")]).await.unwrap(), json!([]));
    assert_eq!(ask("ext:repo-remove", vec![json!(index)]).await.unwrap(), json!([]));
    assert_eq!(ask("ext:catalog", vec![]).await.unwrap(), json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn htmlparser2_handles_large_chapters_and_edge_cases_fast() {
    let (app, _dir) = app("htmlparser2-perf");
    let mut big = String::with_capacity(320_000);
    big.push_str("<!DOCTYPE html><html><body><script>var a = '</p><div id=\"text\">fake</div>';</script>");
    big.push_str("<div id=\"text\" data-x=it's data-expr=\"a > b\">");
    for i in 0..4000 {
        big.push_str(&format!("<p class=\"line\">문단 {i} &mdash; don&#8217;t stop &amp; go&nbsp;caf&eacute;</p>"));
    }
    big.push_str("</div></body></html>");
    let broken = "<div title=\"unclosed><div id='text'><p>복구된 본문</p></div>";
    let (big_body, broken_body) = (Arc::new(big), Arc::new(broken.to_string()));
    let site = site(&app, move |path, _| match path {
        "/big" => Reply::html(&big_body),
        "/broken" => Reply::html(&broken_body),
        "/cf" => Reply::status(403).with("server", "cloudflare").with("content-type", "text/html"),
        "/cf-html" => Reply::html("<html><head><title>Just a moment...</title></head><body>/cdn-cgi/challenge-platform/</body></html>"),
        _ => Reply::status(404),
    })
    .await;
    // Also verify Response::challenged() on 403 Cloudflare HTML without cf-mitigated.
    let cf_resp = http::Response {
        status: 403,
        url: format!("{site}/cf-html"),
        headers: vec![("server".into(), "cloudflare".into())],
        body: b"<html><head><title>Just a moment...</title></head><body>/cdn-cgi/challenge-platform/</body></html>".to_vec(),
        redirected: false,
    };
    assert!(cf_resp.challenged());
    let plain_403 = http::Response { status: 403, url: String::new(), headers: vec![("server".into(), "nginx".into())], body: b"Forbidden".to_vec(), redirected: false };
    assert!(!plain_403.challenged());

    let code = format!(
        r##"
        const {{ Parser }} = require("htmlparser2");
        const {{ fetchText }} = require("@libs/fetch");
        const {{ localStorage, sessionStorage }} = require("@libs/storage");
        exports.default = {{
          id: "perf", name: "성능", site: "{site}/", version: "1.0.0",
          async popularNovels() {{ return []; }},
          async searchNovels() {{ return []; }},
          async parseNovel(path) {{ return {{ path, name: "n", totalPages: "2", chapters: [{{ name: "1화", path: "c/1" }}] }}; }},
          async parsePage(path, page) {{ return {{ chapters: page === "2" ? [{{ name: "2화", path: "c/2" }}] : [] }}; }},
          async parseChapter(path) {{
            localStorage.set("k", "v");
            sessionStorage.set("s", 1);
            if (localStorage.get("k") !== "v" || sessionStorage.get("s") !== 1) throw new Error("storage failed");
            const html = await fetchText("{site}" + path);
            let out = "", inside = 0, depth = 0, count = 0;
            const parser = new Parser({{
              onopentag(name, a) {{
                if (a.id === "text") {{ inside = 1; depth = 1; }}
                else if (inside) {{
                  if (name === "div") depth++;
                  if (name === "p") {{ out += "<p>"; count++; }}
                }}
              }},
              ontext(t) {{ if (inside) out += t; }},
              onclosetag(name) {{
                if (!inside) return;
                if (name === "div") {{ depth--; if (depth <= 0) inside = 0; }}
                else if (name === "p") out += "</p>";
              }},
            }});
            // Feed in chunks to exercise streaming boundaries too.
            const step = 17_000;
            for (let i = 0; i < html.length; i += step) parser.write(html.slice(i, i + step));
            parser.end();
            return count + ":" + out.slice(0, 120);
          }},
        }};
        "##
    );
    put(&app, "ln:perf", &format!("{site}/"), "novel", &code);

    let started = Instant::now();
    let res = chapter(&app, "ln:perf", "1화", "/big").await.unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(4), "4000-paragraph htmlparser2 chapter took {elapsed:?}");
    assert!(res.starts_with("4000:<p>문단 0 — don’t stop & go\u{00a0}café</p>"), "{res}");

    let recovered = chapter(&app, "ln:perf", "2화", "/broken").await.unwrap();
    assert_eq!(recovered, "1:<p>복구된 본문</p>");

    // String totalPages ("2") triggers parsePage for page 2.
    let d = detail(&app, "ln:perf", "n/1").await.unwrap();
    assert_eq!(d["chapters"].as_array().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn lnreader_fetch_text_reports_cloudflare_and_mangayomi_clean_html_falls_back() {
    let (app, _dir) = app("cf-and-clean");
    let site = site(&app, |path, _| match path {
        "/cf" => Reply::status(403).with("server", "cloudflare").with("cf-ray", "abc").with("content-type", "text/html").with("cf-mitigated", "challenge"),
        "/novel" => Reply::html("<p>소설 본문입니다.</p>"),
        _ => Reply::status(404),
    })
    .await;

    let ln_code = format!(
        r##"
        const {{ fetchText }} = require("@libs/fetch");
        exports.default = {{
          id: "cf", name: "cf", site: "{site}/", version: "1.0.0",
          async popularNovels() {{ return []; }},
          async parseChapter(path) {{ return await fetchText("{site}" + path); }},
        }};
        "##
    );
    put(&app, "ln:cf", &format!("{site}/"), "novel", &ln_code);
    let err = chapter(&app, "ln:cf", "1화", "/cf").await.unwrap_err();
    assert!(err.contains(http::CHALLENGE), "expected CLOUDFLARE_CHALLENGE, got: {err}");

    let my_code = format!(
        r##"
        class DefaultExtension extends MProvider {{
          async getHtmlContent(name, url) {{ return (await new Client().get("{site}" + url)).body; }}
          async cleanHtmlContent(html) {{ throw new Error("clean failed"); }}
        }}
        "##
    );
    put(&app, "my:clean", &site, "novel", &my_code);
    let body = chapter(&app, "my:clean", "1화", "/novel").await.unwrap();
    assert_eq!(body, "<p>소설 본문입니다.</p>");
}

#[tokio::test(flavor = "multi_thread")]
async fn lnreader_chapter_pages_load_in_parallel_batches() {
    let (app, _dir) = app("ln-parallel-parts");
    let site = site(&app, |path, asked| match path {
        "/novel" => Reply::html("ok"),
        "/page" => Reply::bytes("application/json", json!([{ "name": format!("{}화", asked.query), "path": format!("c/{}", asked.query) }]).to_string().as_bytes()).after(250),
        _ => Reply::status(404),
    })
    .await;
    let code = format!(
        r##"
        const {{ fetchText }} = require("@libs/fetch");
        exports.default = {{
          id: "par", name: "병렬", site: "{site}/", version: "1.0.0",
          async popularNovels() {{ return []; }},
          async parseNovel(path) {{ return {{ path, name: "병렬 소설", totalPages: 6, chapters: [{{ name: "1화", path: "c/1" }}] }}; }},
          async parsePage(path, page) {{ return {{ chapters: JSON.parse(await fetchText("{site}/page?" + page)) }}; }},
        }};
        "##
    );
    put(&app, "ln:par", &format!("{site}/"), "novel", &code);
    let started = Instant::now();
    let d = detail(&app, "ln:par", "novel").await.unwrap();
    let elapsed = started.elapsed();
    let names: Vec<&str> = d["chapters"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["6화", "5화", "4화", "3화", "2화", "1화"]);
    // 5 pages × 250ms sequentially would be >= 1250ms; one parallel batch of 5 finishes in ~250-500ms.
    assert!(elapsed < Duration::from_millis(950), "expected parallel parsePage batch, took {elapsed:?}");
}
