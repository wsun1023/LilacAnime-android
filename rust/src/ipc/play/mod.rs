//! Playing an episode (main.cjs): provider:resolve / provider:prepare / linkkf:resolve find an episode's stream on its
//! site, stream:warm fetches the first segments of the next one ahead, subtitle:remote saves a remote subtitle track and
//! oped:get asks AniSkip for an online episode's OP/ED (a downloaded one's audio analysis stays Node's). Downloads
//! resolve their episodes here too.

pub mod flix;
pub mod page;

use crate::ipc::meta::titles::has_hangul;
use crate::ipc::sites::{absolute_url, animenosub, enc, js_text, linkani, linkkf, miruro, now_ms, ohli24, provider_fetch, reanime};
use crate::ipc::subfile::{self, TrackOptions, ANDROID_WEBVIEW_UA, LINKKF_UA};
use crate::ipc::{js_number, js_number_format, js_string, truthy, Answer};
use crate::server::App;
use futures_util::stream::{FuturesUnordered, StreamExt};
use page::{resolve_stream_page, StreamOptions};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

#[derive(Default)]
pub struct State {
    pub flix: flix::State,
    pub pages: page::State,
    /// Request headers of Miruro subtitle files by address: their hosts want the video server's Referer and Origin.
    track_headers: Mutex<HashMap<String, Map<String, Value>>>,
    /// The Miruro provider that worked last.
    miruro_working: Mutex<String>,
    resolver_slot: AtomicUsize,
    mal_ids: Mutex<HashMap<i64, i64>>,
}

fn play(app: &App) -> &State {
    &app.ipc.play
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
    Some(match channel {
        "provider:resolve" => resolve_provider(app, arg(0)).await,
        "provider:prepare" => {
            if arg(0).get("resolveKind").and_then(Value::as_str) == Some("linkkf") {
                resolve_linkkf(app, arg(0), StreamOptions::default()).await
            } else {
                resolve_provider(app, arg(0)).await
            }
        }
        "linkkf:resolve" => resolve_linkkf(app, arg(0), StreamOptions::default()).await,
        "stream:warm" => Ok(json!(warm(app, &js_string(args.first()), args.get(1)).await)),
        "subtitle:remote" => remote_subtitle(app, &js_string(args.first()), args.get(1)).await,
        "oped:get" => return oped(app, arg(0)).await,
        _ => return None,
    })
}

/// String(value||''): a field as text, '' when it is falsy.
fn s(value: Option<&Value>) -> String {
    match value {
        Some(v) if truthy(v) => js_string(Some(v)),
        _ => String::new(),
    }
}

fn origin_slash(url: &str) -> Result<String, String> {
    url::Url::parse(url).map(|u| format!("{}/", u.origin().ascii_serialization())).map_err(|_| "Invalid URL".to_string())
}

fn is_http(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// The site's error when it has one; anything else as JavaScript's Error would read.
fn first_error(errors: Vec<String>) -> String {
    errors.into_iter().next().unwrap_or_else(|| "모든 영상 서버 연결에 실패했습니다.".into())
}

// --- Sites ---------------------------------------------------------------------------------------------------------

pub async fn resolve_provider(app: &Arc<App>, episode: &Value) -> Answer {
    match episode.get("provider").and_then(Value::as_str).unwrap_or("") {
        "miruro" => return resolve_miruro(app, episode).await,
        "ohli24" => return resolve_ohli(app, episode).await,
        "moeni" => return crate::ipc::sites::moeni::resolve(app, episode).await,
        "linkani" => return resolve_linkani(app, episode).await,
        "reanime" => {
            let ordered = reanime_servers(app, episode).await?;
            if ordered.is_empty() {
                return Err("이 작품은 현재 RE:Anime에서 재생할 수 없습니다. 다른 콘텐츠 소스를 선택해주세요.".into());
            }
            // A server whose segments this app cannot read is passed over for the next one.
            return first_answering(ordered, 6000, |server: Server| {
                let app = app.clone();
                async move {
                    let stream = resolve_stream_page(&app, &server.url, &format!("{}/", reanime::WEB), 30_000, StreamOptions::default()).await?;
                    let url = js_text(&stream["url"]);
                    match flix::readable(&app, &url).await {
                        Ok(false) => return Err(format!("RE:Anime {} 서버의 영상을 읽을 수 없습니다. 다른 서버도 안 되면 다른 콘텐츠 소스로 재생해 주세요.", server.name)),
                        // The CDN blocks the whole device, so the other servers would be turned away too.
                        Err(error) if flix::is_blocked(&error) => return Err(error),
                        _ => {}
                    }
                    Ok(Value::Object(stream))
                }
            })
            .await;
        }
        "animenosub" => {
            let url = s(episode.get("url"));
            let html = provider_fetch(app, &url, false, Some(&format!("{}/", animenosub::WEB))).await?;
            let servers = animenosub_servers(&js_text(&html), &url);
            // The server picked in the player first, then the preferred kind, then SUB; the servers of one kind are
            // tried at once (each in a session of its own) and the first that answers is used.
            let (picked, prefer) = (s(episode.get("server")), episode.get("prefer").map(js_text).unwrap_or_default());
            let tier_of = |server: &Server| -> u8 {
                if server.name == picked {
                    0
                } else if server.kind == prefer {
                    1
                } else {
                    match server.kind.as_str() {
                        "sub" => 2,
                        "raw" => 3,
                        _ => 4,
                    }
                }
            };
            let mut tiers: Vec<u8> = servers.iter().map(tier_of).collect();
            tiers.sort_unstable();
            tiers.dedup();
            let listed: Vec<Value> = servers.iter().map(|server| json!({ "label": server.name, "kind": server.kind })).collect();
            let mut last_error: Option<String> = None;
            for tier in tiers {
                let mut attempts: FuturesUnordered<_> = servers
                    .iter()
                    .filter(|server| tier_of(server) == tier)
                    .enumerate()
                    .map(|(index, server)| {
                        let slot = (play(app).resolver_slot.fetch_add(1, Ordering::Relaxed) + 1) % 8;
                        let options = StreamOptions { partition: format!("lilac-resolve-{slot}"), wait_subtitle: false };
                        let (app, server, referer) = (app.clone(), server.clone(), url.clone());
                        async move { (index, server.name.clone(), resolve_stream_page(&app, &server.url, &referer, 15_000, options).await) }
                    })
                    .collect();
                let mut errors: Vec<(usize, String)> = Vec::new();
                while let Some((index, label, result)) = attempts.next().await {
                    match result {
                        Ok(mut stream) => {
                            stream.insert("servers".into(), Value::Array(listed.clone()));
                            stream.insert("server".into(), json!(label));
                            return Ok(Value::Object(stream));
                        }
                        Err(error) => errors.push((index, error)),
                    }
                }
                errors.sort_by_key(|(index, _)| *index);
                last_error = Some(first_error(errors.into_iter().map(|(_, e)| e).collect()));
            }
            if !servers.is_empty() {
                return Err(last_error.unwrap_or_else(|| "모든 영상 서버 연결에 실패했습니다.".into()));
            }
        }
        _ => {}
    }
    let url = s(episode.get("url"));
    let referer = match episode.get("referer").filter(|r| truthy(r)) {
        Some(referer) => js_string(Some(referer)),
        None => origin_slash(&url)?,
    };
    resolve_stream_page(app, &url, &referer, 30_000, StreamOptions::default()).await.map(Value::Object)
}

/// A Linkkf episode's stream: the NR-HD player link from its API (the episode page when there is none).
pub async fn resolve_linkkf(app: &Arc<App>, episode: &Value, options: StreamOptions) -> Answer {
    let api = std::env::var("LILAC_LINKKF_PLAYER_API").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "https://emdlinkkf.5imgdarr.top".into());
    let mut player = String::new();
    if let Ok(root) = linkkf::fetch(app, &format!("{api}/apilink2.php?data={}", enc(&js_string(episode.get("token"))))).await {
        let links = root.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
        let link = links.iter().find(|x| js_string(x.get("server")).to_uppercase() == "NR-HD").or(links.first());
        player = link.map(|l| s(l.get("link"))).unwrap_or_default();
    }
    if player.is_empty() {
        player = format!("{}/up/{}/watch/?slug={}", linkkf::LINKKF_WEB, enc(&js_string(episode.get("postId"))), enc(&js_string(episode.get("slug"))));
    }
    resolve_stream_page(app, &player, &format!("{}/", linkkf::LINKKF_WEB), 15_000, options).await.map(Value::Object)
}

#[derive(Clone)]
pub(crate) struct Server {
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) kind: String,
}

/// RE:Anime's FlixCloud servers of an episode from /api/flix (by the work's AniList id), of the asked audio, HD-2
/// first.
pub(crate) async fn reanime_servers(app: &Arc<App>, episode: &Value) -> Result<Vec<Server>, String> {
    let url = s(episode.get("url"));
    let parsed = if url.is_empty() { None } else { Some(url::Url::parse(&url).map_err(|_| "Invalid URL".to_string())?) };
    let slug = parsed.as_ref().and_then(|u| u.path().split('/').rfind(|p| !p.is_empty()).map(str::to_string)).unwrap_or_default();
    let ep = parsed.as_ref().and_then(|u| u.query_pairs().find(|(k, _)| k == "ep").map(|(_, v)| v.into_owned())).filter(|v| !v.is_empty());
    let number = match ep {
        Some(ep) => js_number(Some(&json!(ep))),
        None => episode.get("number").filter(|n| truthy(n)).map_or(1.0, |n| js_number(Some(n))),
    };
    let mut anilist = js_number(episode.get("anilistId"));
    if !(anilist != 0.0 && !anilist.is_nan()) {
        anilist = f64::NAN;
        if !slug.is_empty() {
            if let Ok(root) = provider_fetch(app, &format!("{}/api/v1/anime/{}", reanime::WEB, enc(&slug)), true, Some(&format!("{}/", reanime::WEB))).await {
                anilist = js_number(root.get("anilist_id"));
            }
        }
    }
    let servers = if anilist != 0.0 && !anilist.is_nan() {
        let root = provider_fetch(app, &format!("{}/api/flix/{}/{}", reanime::WEB, js_number_format(anilist), js_number_format(number)), true, Some(&format!("{}/", reanime::WEB))).await?;
        root.get("servers").and_then(Value::as_array).cloned().unwrap_or_default()
    } else {
        Vec::new()
    };
    static DUB_TYPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^dub(?:bed)?$").unwrap());
    static DUB_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bdub(?:bed)?\b").unwrap());
    static FLIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^https://flixcloud\.cc/e/").unwrap());
    static HD2: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)HD-?2").unwrap());
    static HD1: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)HD-?1").unwrap());
    let dub = episode.get("dub").is_some_and(truthy);
    let candidates: Vec<Server> = servers
        .iter()
        .map(|item| {
            let name = s(item.get("serverName"));
            let url = s(item.get("dataLink").filter(|v| truthy(v)).or(item.get("link")));
            let is_dub = DUB_TYPE.is_match(&s(item.get("dataType"))) || DUB_NAME.is_match(&name);
            Server { name, url, kind: if is_dub { "dub".into() } else { "sub".into() } }
        })
        .filter(|item| (item.kind == "dub") == dub && FLIX.is_match(&item.url))
        .collect();
    let mut ordered: Vec<Server> = candidates.iter().filter(|i| HD2.is_match(&i.name)).cloned().collect();
    ordered.extend(candidates.iter().filter(|i| HD1.is_match(&i.name)).cloned());
    ordered.extend(candidates.iter().cloned());
    let mut seen = std::collections::HashSet::new();
    ordered.retain(|item| seen.insert(item.url.clone()));
    Ok(ordered)
}

/// The servers in their order of preference, each started `stagger` ms after the one before it unless that one has
/// answered (or at once when it fails). The first answer is used; the others are dropped (their pages closed).
async fn first_answering<F, Fut>(items: Vec<Server>, stagger: u64, attempt: F) -> Answer
where
    F: Fn(Server) -> Fut,
    Fut: std::future::Future<Output = Answer>,
{
    let total = items.len();
    let mut items = items.into_iter();
    let mut running = FuturesUnordered::new();
    let (mut started, mut failed) = (0, 0);
    let mut last_error;
    let mut timer = tokio::time::Instant::now() + Duration::from_millis(stagger);
    if let Some(item) = items.next() {
        running.push(attempt(item));
        started += 1;
    }
    loop {
        tokio::select! {
            Some(result) = running.next() => match result {
                Ok(value) => return Ok(value),
                Err(error) => {
                    last_error = error;
                    failed += 1;
                    if failed >= total {
                        return Err(if last_error.is_empty() { "모든 영상 서버 연결에 실패했습니다.".into() } else { last_error });
                    }
                    if failed >= started {
                        if let Some(item) = items.next() {
                            running.push(attempt(item));
                            started += 1;
                            timer = tokio::time::Instant::now() + Duration::from_millis(stagger);
                        }
                    }
                }
            },
            _ = tokio::time::sleep_until(timer), if started < total => {
                if let Some(item) = items.next() {
                    running.push(attempt(item));
                    started += 1;
                }
                timer = tokio::time::Instant::now() + Duration::from_millis(stagger);
            }
        }
    }
}

/// Animenosub's server menu: base64 <iframe> snippets labelled "SUB - Moon", "RAW - Omega"…; a page without it has
/// a single embedded player.
fn animenosub_servers(html: &str, page_url: &str) -> Vec<Server> {
    use scraper::{Html, Selector};
    let document = Html::parse_document(html);
    let option = Selector::parse("option[value]").unwrap();
    let iframe = Selector::parse("iframe").unwrap();
    static RAW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^raw\b").unwrap());
    static DUB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^dub\b").unwrap());
    let mut servers: Vec<Server> = Vec::new();
    for item in document.select(&option) {
        let value = item.value().attr("value").unwrap_or("");
        if value.is_empty() {
            continue;
        }
        let snippet = String::from_utf8_lossy(&flix::lenient_base64(value)).into_owned();
        let fragment = Html::parse_document(&snippet);
        let src = fragment.select(&iframe).next().and_then(|f| f.value().attr("src")).unwrap_or("").to_string();
        let label = item.text().collect::<String>().trim().to_string();
        if !src.is_empty() && !label.is_empty() && !servers.iter().any(|s| s.name == label) {
            let kind = if RAW.is_match(&label) { "raw" } else if DUB.is_match(&label) { "dub" } else { "sub" };
            servers.push(Server { url: absolute_url(&src, Some(page_url)), name: label, kind: kind.into() });
        }
    }
    let with_src = Selector::parse("iframe[src]").unwrap();
    let with_data = Selector::parse("iframe[data-src]").unwrap();
    let embedded = document
        .select(&with_src)
        .next()
        .and_then(|f| f.value().attr("src"))
        .filter(|v| !v.is_empty())
        .or_else(|| document.select(&with_data).next().and_then(|f| f.value().attr("data-src")))
        .unwrap_or("");
    let embedded = absolute_url(embedded, Some(page_url));
    if servers.is_empty() && !embedded.is_empty() {
        servers.push(Server { name: "기본".into(), kind: "sub".into(), url: embedded });
    }
    servers
}

// --- Miruro --------------------------------------------------------------------------------------------------------

#[derive(Clone)]
struct MiruroServer {
    label: String,
    kind: String,
    provider: String,
    url: String,
    headers: Map<String, Value>,
    tracks: Vec<Value>,
}

pub(crate) const MIRURO_PROVIDERS: [&str; 4] = ["anikoto", "kickassanime", "icarus", "aniwaves"];

pub(crate) fn miruro_kind(track: &str) -> Option<&'static str> {
    match track {
        "sub" => Some("sub"),
        "ssub" => Some("soft"),
        "raw" => Some("raw"),
        "dub" => Some("dub"),
        _ => None,
    }
}

pub(crate) fn known(provider: &str) -> usize {
    MIRURO_PROVIDERS.iter().position(|p| *p == provider).unwrap_or(MIRURO_PROVIDERS.len())
}

/// A server's headers, with the Origin of its Referer when the list leaves it out.
pub(crate) fn with_origin(headers: Option<&Value>) -> Map<String, Value> {
    let mut headers = headers.and_then(Value::as_object).cloned().unwrap_or_default();
    if let Some(referer) = headers.get("Referer").filter(|r| truthy(r)).map(js_text) {
        if !headers.get("Origin").is_some_and(truthy) {
            if let Ok(url) = url::Url::parse(&referer) {
                headers.insert("Origin".into(), json!(url.origin().ascii_serialization()));
            }
        }
    }
    headers
}

fn miruro_tracks(provider: &Value) -> Vec<Value> {
    static EXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(?:vtt|srt|ass)$").unwrap());
    provider
        .get("subtitles")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter(|item| s(item.get("file")).to_ascii_lowercase().starts_with("https://"))
                .map(|item| {
                    let language = item.get("language").filter(|v| truthy(v)).map_or("und".into(), |v| js_string(Some(v)));
                    let label = EXT.replace(&s(item.get("label").filter(|v| truthy(v)).or(item.get("language"))), "").trim().to_string();
                    let format = item.get("format").filter(|v| truthy(v)).map_or("vtt".into(), |v| js_string(Some(v))).to_lowercase();
                    json!({ "url": item["file"], "language": language, "label": if label.is_empty() { "자막".to_string() } else { label }, "format": format })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn store_tracks(app: &App, tracks: &[Value], headers: &Map<String, Value>) {
    if tracks.is_empty() {
        return;
    }
    let mut kept = play(app).track_headers.lock();
    for track in tracks {
        let url = js_text(&track["url"]);
        kept.insert(url, headers.clone());
    }
}


/// remoteTrackOptions: Miruro's headers for its files; FlixCloud's otherwise.
pub fn track_options(app: &App, url: &str, referer: &str) -> TrackOptions {
    match play(app).track_headers.lock().get(url) {
        Some(headers) => TrackOptions { referer: s(headers.get("Referer")), user_agent: LINKKF_UA.into(), headers: headers.clone() },
        None => TrackOptions {
            referer: if referer.to_ascii_lowercase().starts_with("https://") { referer.to_string() } else { "https://flixcloud.cc/".into() },
            user_agent: ANDROID_WEBVIEW_UA.into(),
            headers: Map::new(),
        },
    }
}

/// subtitle:remote: a subtitle track saved (subtitleResult).
pub async fn remote_subtitle(app: &App, url: &str, referer: Option<&Value>) -> Answer {
    if !url.to_ascii_lowercase().starts_with("https://") {
        return Err("올바른 자막 주소가 아닙니다.".into());
    }
    let referer = referer.map(|r| js_string(Some(r))).unwrap_or_default();
    let file = subfile::save_remote(app, url, &track_options(app, url, &referer)).await?;
    Ok(Value::Object(subfile::result(app, &file)))
}

/// The best variant of an HLS playlist and the speed of one of its segments (KB/s).
struct Probe {
    program: Option<usize>,
    speed: f64,
    required: f64,
}

async fn hls_probe(app: &App, url: &str, headers: &Map<String, Value>) -> Result<Probe, String> {
    let get = |target: String| async move {
        let actual = crate::ipc::sites::test_target(&target);
        let mut request = app.local_auth(app.web.get(&actual), &actual);
        if !headers.keys().any(|k| k.eq_ignore_ascii_case("user-agent")) {
            request = request.header("User-Agent", LINKKF_UA);
        }
        for (key, value) in headers {
            if let Some(text) = crate::stream::value_text(value) {
                request = request.header(key.as_str(), text);
            }
        }
        let response = tokio::time::timeout(Duration::from_secs(6), request.send()).await.map_err(|_| "The operation was aborted due to timeout".to_string())?.map_err(|_| "fetch failed".to_string())?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status().as_u16()));
        }
        Ok(response)
    };
    let text = |response: reqwest::Response| async move {
        let url = response.url().to_string();
        tokio::time::timeout(Duration::from_secs(6), response.text()).await.map_err(|_| "The operation was aborted due to timeout".to_string())?.map(|t| (url, t)).map_err(|_| "fetch failed".to_string())
    };
    let (url, master) = text(get(url.to_string()).await?).await?;
    if !master.trim_start().starts_with("#EXTM3U") {
        return Err("올바른 HLS 재생목록이 아닙니다.".into());
    }
    static VARIANT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"#EXT-X-STREAM-INF:([^\r\n]*)\r?\n\s*([^\r\n#][^\r\n]*)").unwrap());
    static HEIGHT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"RESOLUTION=\d+x(\d+)").unwrap());
    static BANDWIDTH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"BANDWIDTH=(\d+)").unwrap());
    static SEGMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"#EXTINF:([\d.]+)[^\r\n]*\r?\n(?:#[^\r\n]*\r?\n)*([^#\r\n]+)").unwrap());
    let number = |re: &Regex, text: &str| re.captures(text).and_then(|c| c[1].parse::<f64>().ok()).unwrap_or(0.0);
    let variants: Vec<(f64, f64, String)> = VARIANT.captures_iter(&master).map(|c| (number(&HEIGHT, &c[1]), number(&BANDWIDTH, &c[1]), c[2].trim().to_string())).collect();
    let program = (!variants.is_empty()).then(|| {
        let mut best = 0;
        for (index, item) in variants.iter().enumerate() {
            let height = item.0 - variants[best].0;
            let difference = if height != 0.0 { height } else { item.1 - variants[best].1 };
            if difference > 0.0 {
                best = index;
            }
        }
        best
    });
    let join = |base: &str, value: &str| url::Url::parse(base).and_then(|b| b.join(value)).map(|u| u.to_string()).unwrap_or_else(|_| value.to_string());
    let (mut base, mut media) = (url.clone(), master.clone());
    if let Some(program) = program {
        let (final_url, text) = text(get(join(&url, &variants[program].2)).await?).await?;
        base = final_url;
        media = text;
    }
    if !media.trim_start().starts_with("#EXTM3U") {
        return Err("올바른 영상 재생목록이 아닙니다.".into());
    }
    let segments: Vec<(f64, String)> = SEGMENT.captures_iter(&media).map(|c| (c[1].parse().unwrap_or(f64::NAN), c[2].trim().to_string())).collect();
    if segments.is_empty() {
        return Err("빈 재생목록".into());
    }
    let first = if segments.len() > 4 { 3 } else { 0 };
    let (mut size, mut duration, mut speeds) = (0.0, 0.0, Vec::new());
    for (length, uri) in segments.iter().skip(first).take(2) {
        let started = now_ms();
        let response = get(join(&base, uri)).await?;
        let bytes = tokio::time::timeout(Duration::from_secs(6), response.bytes()).await.map_err(|_| "The operation was aborted due to timeout".to_string())?.map_err(|_| "fetch failed".to_string())?.len() as f64;
        if bytes == 0.0 {
            return Err("빈 영상 조각".into());
        }
        size += bytes;
        duration += length;
        speeds.push(bytes / 1024.0 / ((now_ms() - started) / 1000.0).max(0.05));
    }
    let bitrate = program.map_or(0.0, |p| variants[p].1);
    let per_second = if duration != 0.0 && !duration.is_nan() { size / 1024.0 / duration } else { 0.0 };
    Ok(Probe { program: if variants.len() > 1 { program } else { None }, speed: speeds.iter().copied().fold(f64::INFINITY, f64::min), required: (bitrate / 8.0 / 1024.0).max(per_second) * 1.5 })
}

/// selectMiruroServer (miruro-playback.cjs): the picked server when it answers, else by priority, three probed at once,
/// the first fast enough; the fastest slow one when none is.
async fn select_miruro(app: &App, servers: &[MiruroServer], preferred: &str, excluded: &[String], priority: &(dyn Fn(&MiruroServer) -> f64 + Sync)) -> Result<(MiruroServer, Probe), String> {
    let available: Vec<&MiruroServer> = servers.iter().filter(|s| !excluded.contains(&s.label)).collect();
    let picked = available.iter().find(|s| s.label == preferred).copied();
    let dub = servers.iter().find(|s| s.label == preferred).is_some_and(|s| s.kind == "dub");
    let candidates: Vec<&MiruroServer> = available.iter().copied().filter(|s| if dub { s.kind == "dub" } else { s.kind != "dub" }).collect();
    if candidates.is_empty() {
        return Err("사용 가능한 영상 서버가 없습니다. 다른 서버를 선택해 주세요.".into());
    }
    if let Some(picked) = picked {
        if let Ok(probe) = hls_probe(app, &picked.url, &picked.headers).await {
            return Ok((picked.clone(), probe));
        }
    }
    let mut groups: Vec<f64> = candidates.iter().map(|s| priority(s)).collect();
    groups.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    groups.dedup();
    let mut slow: Vec<(MiruroServer, Probe)> = Vec::new();
    let mut last_error: Option<String> = None;
    for group in groups {
        let list: Vec<&MiruroServer> = candidates.iter().copied().filter(|s| !picked.is_some_and(|p| std::ptr::eq(p, *s)) && priority(s) == group).collect();
        let mut queue = list.into_iter();
        let mut running = FuturesUnordered::new();
        let start = |server: &MiruroServer| {
            let server = server.clone();
            async move {
                let result = hls_probe(app, &server.url, &server.headers).await;
                (server, result)
            }
        };
        for server in queue.by_ref().take(3) {
            running.push(start(server));
        }
        while let Some((server, result)) = running.next().await {
            match result {
                Ok(probe) if probe.speed >= probe.required.max(300.0) => return Ok((server, probe)),
                Ok(probe) => slow.push((server, probe)),
                Err(error) => last_error = Some(error),
            }
            if let Some(server) = queue.next() {
                running.push(start(server));
            }
        }
    }
    slow.sort_by(|a, b| b.1.speed.partial_cmp(&a.1.speed).unwrap_or(std::cmp::Ordering::Equal));
    if let Some(fastest) = slow.into_iter().next() {
        return Ok(fastest);
    }
    Err(format!("모든 영상 서버 연결에 실패했습니다.{}", last_error.map(|e| format!(" ({e})")).unwrap_or_default()))
}

/// Miruro's play route lists every track: "sub" (English burned in), "ssub" (SOFT, clean with subtitle files), "raw",
/// "dub". Servers without a direct HLS stream are left out.
async fn resolve_miruro(app: &Arc<App>, episode: &Value) -> Answer {
    let root = miruro::api(app, &format!("anime/{}/episodes/{}/play", js_string(episode.get("animeId")), js_string(episode.get("number"))), &[]).await?;
    let mut servers: Vec<MiruroServer> = Vec::new();
    for track in root.get("tracks").and_then(Value::as_array).into_iter().flatten() {
        let Some(track_kind) = miruro_kind(&js_string(track.get("track"))) else { continue };
        for provider in track.get("providers").and_then(Value::as_array).into_iter().flatten() {
            for server in provider.get("servers").and_then(Value::as_array).into_iter().flatten() {
                let tracks = miruro_tracks(provider);
                // An "ssub" video without any subtitle file has English burned in after all.
                let kind = if track_kind == "soft" && tracks.is_empty() { "sub" } else { track_kind };
                let stream = server.get("streams").and_then(Value::as_array).into_iter().flatten().find(|item| item.get("format").and_then(Value::as_str) == Some("hls") && s(item.get("url")).to_ascii_lowercase().starts_with("https:"));
                let name = js_string(provider.get("provider"));
                let label = format!("{} - {} {}", kind.to_uppercase(), name, js_string(server.get("server")));
                let headers = with_origin(server.get("headers"));
                store_tracks(app, &tracks, &headers);
                if let Some(stream) = stream {
                    if !servers.iter().any(|s| s.label == label) {
                        servers.push(MiruroServer { label, kind: kind.into(), provider: name, url: js_text(&stream["url"]), headers, tracks });
                    }
                }
            }
        }
    }
    if servers.is_empty() {
        return Err("이 회차는 Miruro에서 재생할 수 있는 영상이 없습니다.".into());
    }
    let prefer = episode.get("prefer").map(js_text).unwrap_or_default();
    let picked = s(episode.get("server"));
    let working = play(app).miruro_working.lock().clone();
    let english = |server: &MiruroServer| server.kind == "soft" && server.tracks.iter().any(subfile::is_english);
    let korean = |server: &MiruroServer| server.kind == "soft" && server.tracks.iter().any(subfile::is_korean);
    let clean = |server: &MiruroServer| server.kind == "raw" || server.kind == "soft";
    let kind_rank = |server: &MiruroServer| -> f64 {
        if korean(server) {
            0.5
        } else if prefer == "raw" {
            if clean(server) { 1.0 } else if server.kind == "sub" { 2.0 } else { 3.0 }
        } else if english(server) {
            1.0
        } else if server.kind == "sub" {
            2.0
        } else if clean(server) {
            3.0
        } else {
            4.0
        }
    };
    let rank = |server: &MiruroServer| -> f64 { (if server.label == picked { 0.0 } else { kind_rank(server) * 100.0 }) + if server.provider == working { 0.0 } else { 10.0 } + known(&server.provider) as f64 };
    let mut sorted = servers.clone();
    sorted.sort_by(|a, b| rank(a).partial_cmp(&rank(b)).unwrap_or(std::cmp::Ordering::Equal));
    let excluded: Vec<String> = episode.get("failedServers").and_then(Value::as_array).map(|l| l.iter().map(|v| js_string(Some(v))).collect()).unwrap_or_default();
    let (server, probe) = match select_miruro(app, &sorted, &picked, &excluded, &kind_rank).await {
        Ok(selected) => selected,
        Err(error) => {
            return Err(error);
        }
    };
    *play(app).miruro_working.lock() = server.provider.clone();
    store_tracks(app, &server.tracks, &server.headers);
    let mut stream = Map::new();
    stream.insert("url".into(), json!(server.url));
    stream.insert("headers".into(), Value::Object(server.headers.clone()));
    stream.insert("referer".into(), json!(s(server.headers.get("Referer"))));
    stream.insert("servers".into(), Value::Array(servers.iter().map(|s| json!({ "label": s.label, "kind": s.kind })).collect()));
    stream.insert("server".into(), json!(server.label));
    stream.insert("subtitleTracks".into(), Value::Array(server.tracks.clone()));
    if episode.get("download").is_some_and(truthy) {
        stream.insert("program".into(), probe.program.map_or(Value::Null, |p| json!(p)));
        stream.insert("mirror".into(), json!(true));
    } else {
        stream.insert("hls".into(), json!(true));
    }
    // Only a Korean file is applied by itself; other languages wait in the track list.
    if server.kind == "soft" {
        if let Some(track) = server.tracks.iter().find(|t| subfile::is_korean(t)) {
            let url = js_text(&track["url"]);
            if let Ok(file) = subfile::save_remote(app, &url, &track_options(app, &url, "")).await {
                let saved = subfile::result(app, &file);
                apply_subtitle(&mut stream, &saved, &format!("Miruro {} 자막", js_text(&track["label"])));
                stream.insert("subtitleTrack".into(), json!(url));
            }
        }
    }
    Ok(Value::Object(stream))
}

/// A saved subtitle as the stream's own (subtitleUrl, subtitlePath, subtitleAss, subtitleLabel).
fn apply_subtitle(stream: &mut Map<String, Value>, saved: &Map<String, Value>, label: &str) {
    stream.insert("subtitleUrl".into(), saved.get("url").cloned().unwrap_or(Value::Null));
    stream.insert("subtitlePath".into(), saved.get("path").cloned().unwrap_or(Value::Null));
    stream.insert("subtitleAss".into(), if saved.get("assUrl").is_some_and(truthy) { json!({ "url": saved["assUrl"], "path": saved["assPath"] }) } else { Value::Null });
    stream.insert("subtitleLabel".into(), json!(label));
}

// --- 애니24 ---------------------------------------------------------------------------------------------------------

/// The best variant of a master playlist; a download fetches its segments itself (mirror).
fn ohli_variant(text: &str, base: &str, user_agent: &str) -> Result<Map<String, Value>, String> {
    if !text.starts_with("#EXTM3U") {
        return Err("애니24 영상 재생목록을 받지 못했습니다.".into());
    }
    static VARIANT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"#EXT-X-STREAM-INF:([^\r\n]*)\r?\n\s*([^\r\n#][^\r\n]*)").unwrap());
    static BANDWIDTH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"BANDWIDTH=(\d+)").unwrap());
    let mut variants: Vec<(f64, String)> = VARIANT
        .captures_iter(text)
        .map(|c| (BANDWIDTH.captures(&c[1]).and_then(|b| b[1].parse().ok()).unwrap_or(0.0), absolute_url(c[2].trim(), Some(base))))
        .collect();
    if variants.is_empty() {
        return Err("애니24 영상 화질 목록이 없습니다.".into());
    }
    variants.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut stream = Map::new();
    stream.insert("url".into(), json!(variants[0].1));
    stream.insert("headers".into(), json!({ "User-Agent": user_agent }));
    stream.insert("referer".into(), json!(""));
    stream.insert("hls".into(), json!(true));
    stream.insert("mirror".into(), json!(true));
    Ok(stream)
}

/// The subtitle files listed in a player page (var playerjsSubtitle = "[name]https://…,…").
pub(crate) fn listed_subtitles(html: &str) -> Vec<String> {
    static LIST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"playerjsSubtitle\s*=\s*"([^"]*)""#).unwrap());
    static FILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:\[[^\]]*\])?\s*(https?://[^,\s]+)").unwrap());
    let listed = LIST.captures(html).map(|c| c[1].to_string()).unwrap_or_default();
    FILE.captures_iter(&listed).map(|c| c[1].to_string()).collect()
}

/// A page session's fetch: the WebView's cookies for the address with it (the shim's session.fetch).
async fn session_fetch(app: &App, url: &str, headers: &[(&str, String)]) -> Result<crate::ipc::sites::Page, String> {
    let mut request = app.web.get(url).timeout(Duration::from_secs(20));
    for (key, value) in headers {
        request = request.header(*key, value);
    }
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie")) {
        if let Some(cookie) = app.bridge.call("/cookies", json!({ "url": url })).await.and_then(|c| c.get("cookie").filter(|v| truthy(v)).map(js_text)) {
            request = request.header("cookie", cookie);
        }
    }
    let response = request.send().await.map_err(|_| "fetch failed".to_string())?;
    let status = response.status().as_u16();
    let body = response.bytes().await.map_err(|_| "fetch failed".to_string())?.to_vec();
    Ok(crate::ipc::sites::Page { status, body })
}

/// The first of these subtitle files that comes, as (data, ext).
pub(crate) async fn ohli_subtitle_file(app: &App, files: &[String], player: &str, session: bool) -> Option<(Vec<u8>, &'static str)> {
    static SCRIPT_INFO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\[script info\]").unwrap());
    static SAMI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<sami").unwrap());
    static HTML: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^<(?:!doctype|html|head)").unwrap());
    let mut seen = std::collections::HashSet::new();
    for file in files.iter().filter(|f| seen.insert(f.to_string())) {
        let url = absolute_url(file, Some(player));
        if url.is_empty() {
            continue;
        }
        let headers = [("User-Agent", LINKKF_UA.to_string())];
        let page = if session { session_fetch(app, &url, &headers).await } else { crate::ipc::sites::net_fetch(app, &url, &headers, Duration::from_secs(20)).await };
        let Ok(page) = page else { continue };
        if !page.ok() {
            continue;
        }
        let data = page.body;
        let head = String::from_utf8_lossy(&data[..data.len().min(4096)]).into_owned();
        let head = head.strip_prefix('\u{feff}').unwrap_or(&head).trim_start().to_string();
        if data.is_empty() || data.len() >= 20 * 1024 * 1024 || HTML.is_match(&head) {
            continue;
        }
        let ext = if head.to_ascii_lowercase().starts_with("webvtt") {
            ".vtt"
        } else if SCRIPT_INFO.is_match(&head) {
            ".ass"
        } else if SAMI.is_match(&head) {
            ".smi"
        } else if head.contains("-->") {
            ".srt"
        } else {
            continue;
        };
        return Some((data, ext));
    }
    None
}

/// The player (cdndania / michealcdn, FirePlayer) read without opening it: its page names the subtitle file, its
/// getVideo answer has a signed master playlist.
async fn ohli_stream_direct(app: &App, player: &str) -> Result<(Map<String, Value>, Option<(Vec<u8>, &'static str)>), String> {
    let parsed = url::Url::parse(player).map_err(|_| "Invalid URL".to_string())?;
    let origin = parsed.origin().ascii_serialization();
    let hash = parsed.path().split('/').rfind(|p| !p.is_empty()).unwrap_or("").to_string();
    let work = async {
        let web = format!("{}/", ohli24::WEB);
        let page_headers = [("User-Agent", LINKKF_UA.to_string()), ("Referer", web.clone())];
        let page = crate::ipc::sites::net_fetch(app, player, &page_headers, Duration::from_secs(20));
        let body = format!("hash={}&r={}", enc(&hash), enc(&web));
        let headers = [
            ("User-Agent", LINKKF_UA.to_string()),
            ("X-Requested-With", "XMLHttpRequest".to_string()),
            ("Content-Type", "application/x-www-form-urlencoded; charset=UTF-8".to_string()),
            ("Referer", player.to_string()),
            ("Origin", origin.clone()),
        ];
        let info_url = format!("{origin}/player/index.php?data={}&do=getVideo", enc(&hash));
        let info = crate::ipc::sites::net_request(app, "POST", &info_url, &headers, Some(&body), Duration::from_secs(20));
        let (page, info) = tokio::join!(page, info);
        let html = page.map(|p| if p.ok() { p.text() } else { String::new() })?;
        let info: Value = serde_json::from_slice(&info?.body).map_err(|e| e.to_string())?;
        let secured = s(info.get("securedLink"));
        if !info.get("hls").is_some_and(truthy) || !is_http(&secured) {
            return Err("애니24 플레이어가 재생목록을 주지 않았습니다.".to_string());
        }
        let master = crate::ipc::sites::net_fetch(app, &secured, &[("User-Agent", LINKKF_UA.into())], Duration::from_secs(20)).await?;
        let stream = ohli_variant(&master.text(), &secured, LINKKF_UA)?;
        Ok((stream, html))
    };
    let (stream, html) = tokio::time::timeout(Duration::from_secs(20), work).await.unwrap_or_else(|_| Err("The operation was aborted due to timeout".into()))?;
    let subtitle = ohli_subtitle_file(app, &listed_subtitles(&html), player, false).await;
    Ok((stream, subtitle))
}

/// The player page opened hidden, when it cannot be read directly: its master playlist is handed only to the page.
async fn ohli_stream_from_page(app: &Arc<App>, player: &str) -> Result<(Map<String, Value>, Option<(Vec<u8>, &'static str)>), String> {
    static MASTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)/master\.txt(?:$|\?)|\.m3u8(?:$|\?)").unwrap());
    static MP4: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.mp4(?:$|\?)").unwrap());
    const NUDGE: &str = "try{window.jwplayer?.().play?.()}catch{};document.querySelectorAll('video').forEach(v=>{v.muted=true;v.play().catch(()=>{})})";
    const CAPTIONS: &str = "(()=>{try{const item=window.jwplayer?.().getPlaylist?.()?.[0]||{};return [...(item.tracks||[]),...(item.sources||[]).flatMap(source=>source.tracks||[])].filter(track=>/^(captions|subtitles)$/i.test(track.kind||'')&&track.file).map(track=>String(track.file))}catch{return []}})()";
    let page = page::Page::open(app, "persist:lilac-ohli24", 960, 640, "").await;
    page.load(player, &format!("{}/", ohli24::WEB), LINKKF_UA, "");
    let (mut master, mut master_headers, mut media) = (None::<String>, Map::new(), None::<String>);
    let deadline = now_ms() + 30_000.0;
    let mut next_nudge = now_ms() + 2000.0;
    while master.is_none() && media.is_none() && now_ms() < deadline {
        for request in page.take_requests() {
            if master.is_none() && MASTER.is_match(&request.url) {
                master = Some(request.url.clone());
                master_headers = request.headers.clone();
            } else if media.is_none() && request.resource_type == "media" && MP4.is_match(&request.url) {
                media = Some(request.url.clone());
            }
        }
        if master.is_some() || media.is_some() {
            break;
        }
        if now_ms() >= next_nudge {
            next_nudge = now_ms() + 2000.0;
            let nudge = page.eval_in("", NUDGE);
            tokio::spawn(async move {
                let _ = nudge.await;
            });
        }
        page.wait(Duration::from_millis(250)).await;
    }
    if master.is_none() && media.is_none() {
        return Err("애니24 영상 주소를 찾지 못했습니다.".into());
    }
    let files: Vec<String> = page.eval_in("", CAPTIONS).await.ok().and_then(|v| v.as_array().map(|l| l.iter().map(js_text).collect())).unwrap_or_default();
    let subtitle = ohli_subtitle_file(app, &files, player, true).await;
    let Some(master) = master else {
        let mut stream = Map::new();
        stream.insert("url".into(), json!(media));
        stream.insert("headers".into(), json!({ "User-Agent": LINKKF_UA, "Referer": player }));
        stream.insert("referer".into(), json!(player));
        return Ok((stream, subtitle));
    };
    let user_agent = master_headers.get("User-Agent").filter(|v| truthy(v)).map_or(LINKKF_UA.to_string(), js_text);
    let language = master_headers.get("Accept-Language").filter(|v| truthy(v)).map_or("ko".to_string(), js_text);
    let text = session_fetch(app, &master, &[("User-Agent", user_agent.clone()), ("Accept", "*/*".into()), ("Accept-Language", language)]).await?.text();
    Ok((ohli_variant(&text, &master, &user_agent)?, subtitle))
}

/// An episode's player: from its page's data, or the iframe of a www.ohli24.net page (saved before 애니24 moved).
async fn resolve_ohli(app: &Arc<App>, episode: &Value) -> Answer {
    static OLD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^https?://(?:www\.)?ohli24\.net/").unwrap());
    let url = s(episode.get("url"));
    let player = if OLD.is_match(&url) {
        use scraper::{Html, Selector};
        let html = ohli24::fetch(app, &url).await?;
        let document = Html::parse_document(&html);
        let attr = |css: &str| Selector::parse(css).ok().and_then(|sel| document.select(&sel).next().and_then(|e| e.value().attr("src")).map(str::to_string)).filter(|v| !v.is_empty());
        let src = attr("iframe#video").or_else(|| attr("iframe[src*=\"cdndania\"]")).or_else(|| attr("iframe[src]")).unwrap_or_default();
        absolute_url(&src, Some(&url))
    } else {
        let root = ohli24::page(app, &url).await?;
        s(root.get("playing").and_then(|p| p.get("body")).and_then(|b| b.get("url")))
    };
    if !is_http(&player) {
        return Err("이 회차의 영상 플레이어를 찾지 못했습니다.".into());
    }
    let (mut stream, subtitle) = match ohli_stream_direct(app, &player).await {
        Ok(found) => found,
        Err(_) => ohli_stream_from_page(app, &player).await?,
    };
    match subtitle {
        None => {
            stream.insert("burnedKorean".into(), json!(true));
            stream.insert("subtitleTracks".into(), json!([]));
        }
        Some((data, ext)) => {
            let saved = subfile::save_provider(app, "ohli24", &data, ext);
            stream.insert("burnedKorean".into(), json!(false));
            stream.insert("subtitleTracks".into(), json!([]));
            apply_subtitle(&mut stream, &saved, "애니24 한국어 자막");
        }
    }
    Ok(Value::Object(stream))
}

// --- 링크애니 ------------------------------------------------------------------------------------------------------

/// The address of an episode's own subtitle file (player_aaaa's subtitle_url), '' when it has none or it belongs to
/// another video (a file made from the video carries its id).
pub(crate) fn linkani_own_subtitle(player: &Value) -> String {
    static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)/[hs]/[0-9a-f]{2}/[0-9a-f]{2}/([0-9a-f]{16,})/").unwrap());
    let url = s(player.get("url").filter(|v| truthy(v)).or(player.get("actual_url")));
    let subtitle = s(player.get("subtitle_url"));
    let subtitle = if is_http(&subtitle) { subtitle } else { String::new() };
    let id = |value: &str| ID.captures(value).map(|c| c[1].to_string()).unwrap_or_default();
    if !subtitle.is_empty() && (id(&url).is_empty() || id(&subtitle).is_empty() || id(&url) == id(&subtitle)) {
        subtitle
    } else {
        String::new()
    }
}

pub(crate) async fn linkani_save_subtitle(app: &App, subtitle: &str) -> Result<Map<String, Value>, String> {
    static SCRIPT_INFO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\[script info\]").unwrap());
    let page = crate::ipc::sites::net_fetch(app, subtitle, &[("User-Agent", LINKKF_UA.into()), ("Referer", format!("{}/", linkani::WEB))], Duration::from_secs(20)).await?;
    if !page.ok() {
        return Err(format!("자막 HTTP {}", page.status));
    }
    let text = page.text();
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
    let ext = if text.trim_start().to_ascii_lowercase().starts_with("webvtt") {
        ".vtt"
    } else if SCRIPT_INFO.is_match(&text) {
        ".ass"
    } else {
        ".srt"
    };
    if !text.contains("-->") && ext != ".ass" {
        return Err("자막 파일이 아닙니다.".into());
    }
    Ok(subfile::save_provider(app, "linkani", text.as_bytes(), ext))
}

async fn resolve_linkani(app: &Arc<App>, episode: &Value) -> Answer {
    static PLAYER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"var\s+player_aaaa\s*=\s*(\{[\s\S]*?\})\s*;?\s*</script>").unwrap());
    static M3U8: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.m3u8(?:$|\?)").unwrap());
    let html = linkani::fetch(app, &s(episode.get("url"))).await?;
    let player: Value = PLAYER.captures(&html).and_then(|c| serde_json::from_str(&c[1]).ok()).unwrap_or(Value::Null);
    let url = s(player.get("url").filter(|v| truthy(v)).or(player.get("actual_url")));
    if !is_http(&url) {
        return Err("이 회차의 영상 주소를 찾지 못했습니다.".into());
    }
    let web = format!("{}/", linkani::WEB);
    let mut stream = Map::new();
    stream.insert("url".into(), json!(url));
    stream.insert("headers".into(), json!({ "User-Agent": LINKKF_UA, "Referer": web }));
    stream.insert("referer".into(), json!(web));
    stream.insert("hls".into(), json!(M3U8.is_match(&url)));
    stream.insert("burnedKorean".into(), json!(true));
    stream.insert("subtitleTracks".into(), json!([]));
    let subtitle = linkani_own_subtitle(&player);
    if !subtitle.is_empty() {
        stream.insert("burnedKorean".into(), json!(false));
        // No subtitle when it does not come: the Korean subtitle is searched for as for a clean video.
        if let Ok(saved) = linkani_save_subtitle(app, &subtitle).await {
            apply_subtitle(&mut stream, &saved, "링크애니 한국어 자막");
        }
    }
    Ok(Value::Object(stream))
}

// --- The next episode made ready -----------------------------------------------------------------------------------

/// stream:warm: the first segments of a stream made ready ahead (the first one, and the three from where it will
/// start, `at` being 0-1), fetched now and held by the local proxy until it plays. The playlists read here are held
/// for the player too (x-lilac-hold).
async fn warm(app: &App, url: &str, at: Option<&Value>) -> usize {
    static LOCAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^http://127\.0\.0\.1:\d+/__flix/").unwrap());
    if !LOCAL.is_match(url) {
        return 0;
    }
    let read = |address: String| async move {
        let response = app.local_auth(app.web.get(&address), &address).header("x-lilac-hold", "1").timeout(Duration::from_secs(15)).send().await.map_err(|_| ())?;
        if !response.status().is_success() {
            return Ok(String::new());
        }
        response.text().await.map_err(|_| ())
    };
    static INF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^#EXTINF:([\d.]+)").unwrap());
    static URI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)URI="([^"]+)""#).unwrap());
    static MEDIA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^#EXT-X-MEDIA").unwrap());
    static MAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^#EXT-X-MAP").unwrap());
    static LISTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)#EXT-X-STREAM-INF|#EXT-X-MEDIA").unwrap());
    let entries = |text: &str, base: &str| {
        let (mut out, mut maps, mut duration) = (Vec::<(String, f64)>::new(), Vec::<String>::new(), 0.0);
        for line in text.split('\n') {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            if t.starts_with('#') {
                if let Some(c) = INF.captures(t) {
                    duration = c[1].parse::<f64>().ok().filter(|d| !d.is_nan()).unwrap_or(0.0);
                }
                if let Some(c) = URI.captures(t) {
                    if MEDIA.is_match(t) {
                        out.push((absolute_url(&c[1], Some(base)), 0.0));
                    }
                    if MAP.is_match(t) {
                        maps.push(absolute_url(&c[1], Some(base)));
                    }
                }
                continue;
            }
            out.push((absolute_url(t, Some(base)), duration));
            duration = 0.0;
        }
        (out, maps)
    };
    let work = async {
        let master = read(url.to_string()).await?;
        let lists: Vec<String> = if LISTS.is_match(&master) { entries(&master, url).0.into_iter().map(|(u, _)| u).collect() } else { vec![url.to_string()] };
        let at = at.map_or(0.0, |v| js_number(Some(v)));
        let start = if at.is_nan() { 0.0 } else { at.clamp(0.0, 1.0) };
        let mut segments: Vec<String> = Vec::new();
        for list in lists.iter().take(2) {
            let text = if list == url { master.clone() } else { read(list.clone()).await? };
            let (items, maps) = entries(&text, list);
            let total: f64 = items.iter().map(|(_, d)| d).sum();
            let (mut index, mut time) = (0usize, 0.0);
            while index + 1 < items.len() && time + items[index].1 <= total * start {
                time += items[index].1;
                index += 1;
            }
            segments.extend(maps);
            segments.extend(items.first().map(|(u, _)| u.clone()));
            segments.extend(items.iter().skip(index).take(3).map(|(u, _)| u.clone()));
        }
        Ok::<_, ()>(flix::prime(app, &segments.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>()))
    };
    work.await.unwrap_or(0)
}

// --- OP/ED ---------------------------------------------------------------------------------------------------------

const ANISKIP_TYPES: [&str; 5] = ["op", "ed", "mixed-op", "mixed-ed", "recap"];

async fn mal_from_anilist(app: &App, anilist: &Value) -> Option<i64> {
    let id = js_number(Some(anilist));
    if id == 0.0 || id.is_nan() {
        return None;
    }
    let id = id as i64;
    if let Some(mal) = play(app).mal_ids.lock().get(&id) {
        return Some(*mal);
    }
    let root = crate::ipc::meta::anilist(app, "query ($id: Int) { Media(id: $id, type: ANIME) { idMal } }", json!({ "id": id })).await.ok()?;
    let mal = js_number(root.get("Media").and_then(|m| m.get("idMal")));
    if mal == 0.0 || mal.is_nan() {
        return None;
    }
    play(app).mal_ids.lock().insert(id, mal as i64);
    Some(mal as i64)
}

/// androidOnlineSkipTimes: AniSkip's OP/ED of an episode, a duration-matched record first, then every known one.
/// A download's OP/ED times (findDownloadSkips): AniSkip by the episode's or the anime's ids, once more after 0.5 s.
pub(crate) async fn download_skips(app: &Arc<App>, job: &Value) -> Vec<Value> {
    let episode = job.get("episode").cloned().unwrap_or(Value::Null);
    let anime = job.get("anime").cloned().unwrap_or(Value::Null);
    // A special (OVA, SP) is not one of the series' numbered episodes, whose times these are.
    if episode.get("special").is_some_and(truthy) {
        return Vec::new();
    }
    let pick = |key: &str| episode.get(key).filter(|v| truthy(v)).or(anime.get(key).filter(|v| truthy(v))).cloned().unwrap_or(Value::Null);
    let (mut anilist, mut mal) = (pick("anilistId"), pick("malId"));
    let provider = js_string(anime.get("provider"));
    let native = js_string(anime.get("title_japanese"));
    if !truthy(&anilist) && !truthy(&mal) && matches!(provider.as_str(), "ohli24" | "linkani") && !has_hangul(&native) {
        let year = anime.get("year").filter(|v| !v.is_null()).map(|v| js_string(Some(v)));
        let ids = ohli24::anilist_ids(app.clone(), native, year).await;
        anilist = ids.as_ref().and_then(|i| i.get("anilistId")).cloned().unwrap_or(Value::Null);
        mal = ids.as_ref().and_then(|i| i.get("malId")).cloned().unwrap_or(Value::Null);
    }
    let duration = job.get("duration").filter(|v| truthy(v)).cloned().unwrap_or(json!(0));
    let segments = online_skip_times(app, job.get("episodeNumber"), &anilist, &mal, Some(&duration)).await;
    if !segments.is_empty() {
        return segments;
    }
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    online_skip_times(app, job.get("episodeNumber"), &anilist, &mal, Some(&duration)).await
}

async fn online_skip_times(app: &App, episode: Option<&Value>, anilist: &Value, mal: &Value, duration: Option<&Value>) -> Vec<Value> {
    let given = js_number(Some(mal));
    let mal = if given != 0.0 && !given.is_nan() { Some(given) } else { mal_from_anilist(app, anilist).await.map(|m| m as f64) };
    let number = js_number(episode);
    let Some(mal) = mal else { return Vec::new() };
    if number <= 0.0 {
        return Vec::new();
    }
    let api = std::env::var("LILAC_ANISKIP_API").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "https://api.aniskip.com".into());
    let request = |length: f64| {
        let query = ANISKIP_TYPES.iter().map(|t| format!("types[]={t}")).collect::<Vec<_>>().join("&");
        let length = if length.is_nan() { 0.0 } else { (length + 0.5).floor().max(0.0) };
        let url = format!("{api}/v2/skip-times/{}/{}?{query}&episodeLength={}", js_number_format(mal), js_number_format(number), js_number_format(length));
        async move {
            let work = async {
                let response = app.web.get(&url).header("Accept", "application/json").header("User-Agent", "LilacAnime Android").send().await.ok()?;
                if !response.status().is_success() {
                    return None;
                }
                response.json::<Value>().await.ok()
            };
            let Some(root) = tokio::time::timeout(Duration::from_secs(25), work).await.ok().flatten() else { return Vec::new() };
            let mut items: Vec<Value> = root
                .get("results")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|item| {
                    let interval = item.get("interval").filter(|i| truthy(i)).unwrap_or(item);
                    (js_string(item.get("skipType")), js_number(interval.get("startTime")), js_number(interval.get("endTime")))
                })
                .filter(|(kind, start, end)| ANISKIP_TYPES.contains(&kind.as_str()) && start.is_finite() && *start >= 0.0 && end > start)
                .map(|(kind, start, end)| json!({ "type": kind, "startTime": crate::ipc::json_number(start), "endTime": crate::ipc::json_number(end) }))
                .collect();
            items.sort_by(|a, b| js_number(a.get("startTime")).partial_cmp(&js_number(b.get("startTime"))).unwrap_or(std::cmp::Ordering::Equal));
            items
        }
    };
    let length = js_number(duration);
    let length = if length.is_nan() { 0.0 } else { length };
    if length > 0.0 {
        let matched = request(length).await;
        if !matched.is_empty() {
            return matched;
        }
    }
    request(0.0).await
}

/// oped:get: an online episode's AniSkip times; a downloaded one uses saved AniSkip first, then offline audio
/// fingerprint analysis (via Android MediaCodec, no FFmpeg needed) when enabled.
async fn oped(app: &Arc<App>, request: &Value) -> Option<Answer> {
    static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(https?|file):").unwrap());
    let current = request.get("currentUrl").filter(|v| truthy(v)).map(js_text).unwrap_or_default();
    if !URL.is_match(&current) || !js_number(request.get("duration")).is_finite() {
        return Some(Ok(json!([])));
    }
    if request.get("offline").is_some_and(truthy) {
        let id = request.get("jobId").cloned().unwrap_or(Value::Null);
        let job = crate::ipc::downloads::call(app, "downloads:job", &[id]).await.and_then(Result::ok).unwrap_or(Value::Null);
        if let Some(saved) = job.get("skipSegments").filter(|s| s.as_array().is_some_and(|s| !s.is_empty())) {
            return Some(Ok(saved.clone()));
        }
        if request.get("special").is_some_and(truthy) {
            return Some(Ok(json!([])));
        }
        let audio_enabled = request.get("audioAnalysis") != Some(&json!(false));
        if audio_enabled && job.is_object() {
            let duration = js_number(request.get("duration"));
            let segments = crate::ipc::oped::analyze_offline_job(app, &job, duration, true).await;
            return Some(Ok(Value::Array(segments)));
        }
        return Some(Ok(json!([])));
    }
    // A special (OVA, SP) is not one of the series' numbered episodes, whose AniSkip times these would be.
    if request.get("special").is_some_and(truthy) {
        return Some(Ok(json!([])));
    }
    let mut anilist = request.get("anilistId").cloned().unwrap_or(Value::Null);
    let mut mal = request.get("malId").cloned().unwrap_or(Value::Null);
    let native = request.get("nativeTitle").cloned().unwrap_or(json!(""));
    // 애니24 has no AniList id of its own: it is found by the original title.
    if !truthy(&anilist) && !truthy(&mal) && truthy(&native) && !has_hangul(&js_string(Some(&native))) {
        let year = request.get("year").cloned().unwrap_or(json!(""));
        let ids = ohli24::anilist_ids(app.clone(), js_string(Some(&native)), Some(js_string(Some(&year)))).await;
        anilist = ids.as_ref().and_then(|i| i.get("anilistId")).cloned().unwrap_or(Value::Null);
        mal = ids.as_ref().and_then(|i| i.get("malId")).cloned().unwrap_or(Value::Null);
    }
    app.send("oped:status", &json!("AniSkip 타임스탬프 확인 중"));
    Some(Ok(Value::Array(online_skip_times(app, request.get("episode"), &anilist, &mal, request.get("duration")).await)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animenosub_menu() {
        use base64::Engine;
        let moon = base64::engine::general_purpose::STANDARD.encode("<iframe src=\"https://moon.example/e/1\"></iframe>");
        let raw = base64::engine::general_purpose::STANDARD.encode("<iframe src=\"//omega.example/e/2\"></iframe>");
        let html = format!("<select><option value=\"\">Select</option><option value=\"{moon}\">SUB - Moon</option><option value=\"{raw}\"> RAW - Omega </option></select>");
        let servers = animenosub_servers(&html, "https://animenosub.to/ep-1/");
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[1].name, "RAW - Omega");
        assert_eq!(servers[1].kind, "raw");
        assert_eq!(servers[1].url, "https://omega.example/e/2");
        let single = animenosub_servers("<p>none</p>", "https://animenosub.to/ep-1/");
        assert_eq!(single[0].url, "https://animenosub.to/ep-1/");
    }

    #[test]
    fn linkani_subtitle_id() {
        let same = json!({ "url": "https://a.site/h/da/88/da88f9aaaaaaaaaaaa/index.m3u8", "subtitle_url": "https://a.site/s/da/88/da88f9aaaaaaaaaaaa/sub.vtt" });
        let other = json!({ "url": "https://a.site/h/da/88/da88f9aaaaaaaaaaaa/index.m3u8", "subtitle_url": "https://a.site/s/da/88/bb88f9aaaaaaaaaaaa/sub.vtt" });
        assert!(!linkani_own_subtitle(&same).is_empty());
        assert!(linkani_own_subtitle(&other).is_empty());
    }
}
