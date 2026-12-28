//! Hidden WebView pages for playing (the app's HiddenWebViewManager, as main.cjs' hidden BrowserWindows through
//! android-electron-shim.cjs): a player page is opened and its requests are watched for the video's address
//! (resolveStreamPage), FlixCloud's key read from its frame. Window ids from 2,000,000: apart from Node's (from 1) and
//! the Miruro catalog pages' (from 1,000,000).

use super::flix;
use crate::ipc::sites::{js_text, now_ms};
use crate::ipc::subfile::{self, TrackOptions, ANDROID_WEBVIEW_UA, LINKKF_UA};
use crate::ipc::{js_number, truthy};
use crate::server::App;
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

const FIRST_WINDOW: i64 = 2_000_000;

/// A request the page made, as the app reports it (observed only: its headers cannot be changed).
#[derive(Clone)]
pub struct Request {
    pub url: String,
    pub resource_type: String,
    pub headers: Map<String, Value>,
}

#[derive(Default)]
struct Shared {
    requests: Mutex<Vec<Request>>,
    /// Child frames by id, with their address; the main frame's address apart.
    frames: Mutex<IndexMap<String, String>>,
    main_url: Mutex<String>,
    finished: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
}

#[derive(Default)]
pub struct State {
    pages: Mutex<HashMap<i64, Arc<Shared>>>,
    next: AtomicI64,
}

/// A hidden WebView event (POST /__lilac_wv_event): taken when it is one of these pages.
pub fn webview_event(app: &App, raw: &[u8]) -> bool {
    let Ok(event) = serde_json::from_slice::<Value>(raw) else { return false };
    let id = js_number(event.get("id"));
    if !(id >= FIRST_WINDOW as f64) {
        return false;
    }
    let Some(page) = app.ipc.play.pages.pages.lock().get(&(id as i64)).cloned() else { return true };
    let text = |key: &str| event.get(key).map(js_text).unwrap_or_default();
    match event.get("type").and_then(Value::as_str) {
        Some("request") => {
            let request = Request {
                url: text("url"),
                resource_type: event.get("resourceType").map(js_text).unwrap_or_else(|| "other".into()),
                headers: event.get("headers").and_then(Value::as_object).cloned().unwrap_or_default(),
            };
            page.requests.lock().push(request);
            page.notify.notify_waiters();
        }
        Some("frame-update") => {
            let (frame, url) = (text("frameId"), text("url"));
            if truthy(event.get("isMain").unwrap_or(&Value::Null)) {
                if !url.is_empty() {
                    *page.main_url.lock() = url;
                }
            } else if !frame.is_empty() {
                let mut frames = page.frames.lock();
                if !url.is_empty() || !frames.contains_key(&frame) {
                    frames.insert(frame, url);
                }
            }
        }
        Some("dom-ready" | "page-finished") => {
            let url = text("url");
            if !url.is_empty() {
                *page.main_url.lock() = url;
            }
            if event.get("type").and_then(Value::as_str) == Some("page-finished") {
                page.finished.store(true, Ordering::Relaxed);
            }
            page.notify.notify_waiters();
        }
        _ => {}
    }
    true
}

/// A hidden page; destroyed when dropped.
pub struct Page {
    app: Arc<App>,
    pub id: i64,
    shared: Arc<Shared>,
}

impl Page {
    pub async fn open(app: &Arc<App>, partition: &str, width: u32, height: u32, user_agent: &str) -> Page {
        let state = &app.ipc.play.pages;
        let id = FIRST_WINDOW + state.next.fetch_add(1, Ordering::Relaxed);
        let shared = Arc::new(Shared::default());
        state.pages.lock().insert(id, shared.clone());
        let page = Page { app: app.clone(), id, shared };
        app.bridge.call("/webview/create", json!({ "id": id, "partition": partition, "width": width, "height": height })).await;
        if !user_agent.is_empty() {
            app.bridge.send("/webview/ua", json!({ "id": id, "userAgent": user_agent }));
        }
        page
    }

    /// loadURL, not waited for (as `resolver.loadURL(...).catch(()=>{})`).
    pub fn load(&self, url: &str, referer: &str, user_agent: &str, base_url: &str) {
        self.load_with_headers(url, referer, user_agent, base_url, &Value::Null);
    }

    /// loadURL with optional extra request headers (used by extension WebView evaluation).
    pub fn load_with_headers(&self, url: &str, referer: &str, user_agent: &str, base_url: &str, headers: &Value) {
        self.shared.frames.lock().clear();
        *self.shared.main_url.lock() = url.to_string();
        let mut body = json!({ "id": self.id, "url": url, "referer": referer, "userAgent": user_agent, "baseURLForDataURL": base_url });
        if headers.is_object() {
            body["headers"] = headers.clone();
        }
        self.app.bridge.send("/webview/load", body);
    }

    /// The requests made since the last call.
    pub fn take_requests(&self) -> Vec<Request> {
        std::mem::take(&mut *self.shared.requests.lock())
    }

    /// Waits until the page has news (a request, a load) or `time` passes.
    pub async fn wait(&self, time: Duration) {
        let notified = self.shared.notify.notified();
        if !self.shared.requests.lock().is_empty() {
            return;
        }
        let _ = tokio::time::timeout(time, notified).await;
    }

    /// Every frame, the page's own first: (frame id, address).
    pub fn frames(&self) -> Vec<(String, String)> {
        let mut all = vec![(String::new(), self.shared.main_url.lock().clone())];
        all.extend(self.shared.frames.lock().iter().map(|(k, v)| (k.clone(), v.clone())));
        all
    }

    pub fn eval_in(&self, frame: &str, code: &str) -> impl std::future::Future<Output = Result<Value, String>> + Send + 'static {
        eval(self.app.clone(), self.id, frame.to_string(), code.to_string())
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.app.ipc.play.pages.pages.lock().remove(&self.id);
        self.app.bridge.send("/webview/destroy", json!({ "id": self.id }));
    }
}

async fn eval(app: Arc<App>, id: i64, frame: String, code: String) -> Result<Value, String> {
    let answer = app.bridge.call("/webview/eval", json!({ "id": id, "frameId": frame, "code": code })).await.ok_or("WebView eval bridge failed")?;
    if let Some(error) = answer.get("error").filter(|e| truthy(e)) {
        return Err(js_text(error));
    }
    Ok(answer.get("result").cloned().unwrap_or(Value::Null))
}

// --- resolveStreamPage ---------------------------------------------------------------------------------------------

/// An ad's video: a known ad network, or "ad"/"ads"/"adserver"/"advert…" as a word of its host or path (the query is
/// not looked at: a stream's random token often holds "ad").
pub fn is_ad_media(url: &str) -> bool {
    static NETWORK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)runative|magsrv|juneworewyjyna|pxltag").unwrap());
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[./_-])ad(?:s|server|vert\w*)?(?:[./_-]|$)").unwrap());
    let place = url::Url::parse(url).map(|u| format!("{}{}", u.host_str().unwrap_or(""), u.path())).unwrap_or_else(|_| url.to_string());
    NETWORK.is_match(url) || WORD.is_match(&place)
}

fn path_of(url: &str) -> String {
    url::Url::parse(url).map(|u| u.path().to_string()).unwrap_or_default()
}

fn is_flix_frame(url: &str) -> bool {
    static FLIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^https://(?:[\w-]+\.)?flixcloud\.cc/").unwrap());
    FLIX.is_match(url)
}

/// The FlixCloud player's frame, None until it is there.
fn flix_frame(page: &Page) -> Option<String> {
    page.frames().into_iter().find(|(_, url)| is_flix_frame(url)).map(|(id, _)| id)
}

/// The decryption key the player sets (window.__pk), '' while it has not.
async fn flix_key(page: &Page) -> String {
    let Some(frame) = flix_frame(page) else { return String::new() };
    match page.eval_in(&frame, "window.__pk||''").await {
        Ok(value) if truthy(&value) => js_text(&value),
        _ => String::new(),
    }
}

const STATE_SCRIPT: &str = r#"(()=>{const text=(document.title+' '+(document.body?.innerText||'')).toLowerCase();return {ready:document.readyState==='complete',blocked:text.includes('you have been blocked'),missing:/404|file could not be found|file not found/.test(document.title.toLowerCase())||text.includes('this file could not be found')}})()"#;
const NUDGE_SCRIPT: &str = r#"(()=>{document.querySelectorAll('video').forEach(v=>{v.muted=true;v.play().catch(()=>{})});const els=[...document.querySelectorAll('button,[role=button],.play,.vjs-big-play-button,.jw-display-icon-container,.jw-icon-display,.jwplayer')];const play=els.find(e=>/play|재생|watch|jw-display|jw-icon-display/i.test((e.innerText||e.getAttribute('aria-label')||e.className||'')));if(play&&!play.dataset.lilacClicked){play.dataset.lilacClicked='1';play.click()}let jw=[];try{const api=window.jwplayer?.();const item=api?.getPlaylistItem?.();jw=[item?.file,...(item?.sources||[]).map(x=>x.file)].filter(Boolean);api?.play?.()}catch{}const resources=performance.getEntriesByType('resource').map(e=>e.name);return {urls:[...jw,...resources].filter(u=>/\.(m3u8|mp4|webm)(?:\?|$)/i.test(u)&&!/runative|magsrv|juneworewyjyna|pxltag/i.test(u)),pk:window.__pk||''}})()"#;

pub struct StreamOptions {
    /// A session of its own (several pages resolved at once); '' for the usual one.
    pub partition: String,
    /// Linkkf pages carry a Korean subtitle requested after the video.
    pub wait_subtitle: bool,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self { partition: String::new(), wait_subtitle: true }
    }
}

#[derive(Default)]
struct Found {
    stream: Option<String>,
    pk: String,
}

/// resolveStreamPage: a player page opened hidden and its video's address taken from its requests (FlixCloud's put
/// behind the local proxy with the player's key), with its subtitle tracks. Dropping the future closes the page.
pub async fn resolve_stream_page(app: &Arc<App>, target: &str, referer: &str, timeout_ms: u64, options: StreamOptions) -> Result<Map<String, Value>, String> {
    let is_flix = target.to_ascii_lowercase().contains("flixcloud.cc");
    let partition = if !options.partition.is_empty() {
        options.partition.clone()
    } else if is_flix {
        "persist:lilac-android-webview-v2".to_string()
    } else {
        "persist:lilac-provider".to_string()
    };
    let browser_ua = if is_flix { ANDROID_WEBVIEW_UA } else { LINKKF_UA };
    let page = Page::open(app, &partition, 960, 640, browser_ua).await;
    let origin_of = |url: &str| url::Url::parse(url).map(|u| format!("{}/", u.origin().ascii_serialization())).unwrap_or_default();

    let found = Arc::new(Mutex::new(Found::default()));
    let mut streams: IndexMap<String, Map<String, Value>> = IndexMap::new();
    let mut last_headers: Map<String, Value> = Map::new();
    let mut subtitle: Option<String> = None;
    // The page's requests, as main.cjs' request hook sees them (FlixCloud's with the headers it sets).
    let take = |page: &Page, streams: &mut IndexMap<String, Map<String, Value>>, last_headers: &mut Map<String, Value>, subtitle: &mut Option<String>| {
        for request in page.take_requests() {
            let lower = request.url.to_ascii_lowercase();
            let mut headers = request.headers.clone();
            if is_flix {
                headers.insert("User-Agent".into(), json!(ANDROID_WEBVIEW_UA));
                headers.insert("sec-ch-ua".into(), json!("\"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\""));
                headers.insert("sec-ch-ua-mobile".into(), json!("?1"));
                headers.insert("sec-ch-ua-platform".into(), json!("\"Android\""));
                headers.insert("Accept-Language".into(), json!("en-US,en;q=0.9,ko;q=0.7"));
            }
            static MEDIA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(mp4|webm)(?:\?|$)").unwrap());
            let media = lower.contains(".m3u8") || MEDIA.is_match(&lower);
            if media && !is_ad_media(&request.url) {
                streams.insert(request.url.clone(), headers.clone());
                let mut found = found.lock();
                if found.stream.is_none() {
                    found.stream = Some(request.url.clone());
                    *last_headers = headers.clone();
                }
            }
            if !is_flix && lower.contains(".vtt") && !lower.contains("thumbnail") && subtitle.is_none() {
                *subtitle = Some(request.url.clone());
            }
        }
    };

    // A FlixCloud player is an embed: it plays only inside a frame of a page on the referring site's address.
    if is_flix {
        let embedder = origin_of(if referer.is_empty() { "https://reanime.cz/" } else { referer });
        let src = target.replace('&', "&amp;").replace('"', "&quot;");
        let html = format!("<!doctype html><html><head><meta name=\"referrer\" content=\"origin\"><style>html,body{{margin:0;height:100%;background:#000}}iframe{{border:0;width:100%;height:100%}}</style></head><body><iframe src=\"{src}\" allow=\"autoplay; fullscreen; encrypted-media\" allowfullscreen></iframe></body></html>");
        page.load(&format!("data:text/html;charset=utf-8,{}", crate::ipc::sites::enc(&html)), "", browser_ua, &embedder);
    } else {
        let referer = if referer.is_empty() { origin_of(target) } else { referer.to_string() };
        page.load(target, &referer, browser_ua, "");
    }

    let stream_deadline = now_ms() + timeout_ms as f64;
    let mut block_checked = false;
    let mut next_nudge = 0.0;
    loop {
        take(&page, &mut streams, &mut last_headers, &mut subtitle);
        if found.lock().stream.is_some() || now_ms() >= stream_deadline {
            break;
        }
        let now = now_ms();
        if now >= next_nudge {
            next_nudge = now + 350.0;
            if is_flix && !block_checked {
                if let Some(frame) = flix_frame(&page) {
                    if let Ok(state) = page.eval_in(&frame, STATE_SCRIPT).await {
                        if state.get("ready").is_some_and(truthy) {
                            block_checked = true;
                            if state.get("blocked").is_some_and(truthy) {
                                return Err("FlixCloud가 이 앱 세션을 차단했습니다. 다른 영상 서버로 전환합니다.".into());
                            }
                            if state.get("missing").is_some_and(truthy) {
                                return Err("FlixCloud에서 이 영상을 찾지 못했습니다. 다른 영상 서버로 전환합니다.".into());
                            }
                        }
                    }
                }
            }
            // Every frame, the page's own included: a player waiting for a click is started, and its addresses read.
            for (frame, _) in page.frames() {
                let (work, found, shared) = (page.eval_in(&frame, NUDGE_SCRIPT), found.clone(), page.shared.clone());
                tokio::spawn(async move {
                    if let Ok(result) = work.await {
                        let mut woke = false;
                        {
                            let mut found = found.lock();
                            if let Some(first) = result.get("urls").and_then(Value::as_array).and_then(|u| u.first()).filter(|u| truthy(u)) {
                                if found.stream.is_none() {
                                    found.stream = Some(js_text(first));
                                    woke = true;
                                }
                            }
                            if let Some(pk) = result.get("pk").filter(|p| truthy(p)) {
                                found.pk = js_text(pk);
                            }
                        }
                        if woke {
                            shared.notify.notify_waiters();
                        }
                    }
                });
            }
        }
        let left = (stream_deadline - now_ms()).max(0.0);
        if left == 0.0 {
            break;
        }
        let wait_ms = (next_nudge - now_ms()).min(left).clamp(10.0, 350.0) as u64;
        page.wait(Duration::from_millis(wait_ms)).await;
    }
    let mut stream = found.lock().stream.clone();
    let mut flix_video = String::new();
    let mut flix_audio = String::new();
    if is_flix && stream.is_some() {
        // Done as soon as the playlists (a master, or video and audio) and the key are there; otherwise once the
        // addresses have stopped coming for 1.5 s (10 s at most).
        static MASTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)master").unwrap());
        static VIDEO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)/video(?:/|\.|$)").unwrap());
        static AUDIO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)/audio(?:/|\.|$)").unwrap());
        let has = |streams: &IndexMap<String, Map<String, Value>>, pattern: &Regex| streams.keys().any(|url| pattern.is_match(&path_of(url)));
        let ready_deadline = now_ms() + 10_000.0;
        let (mut previous, mut stable_since) = (usize::MAX, now_ms());
        while now_ms() < ready_deadline {
            take(&page, &mut streams, &mut last_headers, &mut subtitle);
            if found.lock().pk.is_empty() {
                let pk = flix_key(&page).await;
                found.lock().pk = pk;
            }
            if streams.len() != previous {
                previous = streams.len();
                stable_since = now_ms();
            }
            let complete = has(&streams, &MASTER) || (has(&streams, &VIDEO) && has(&streams, &AUDIO));
            if !found.lock().pk.is_empty() && (complete || now_ms() - stable_since >= 1500.0) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let urls: Vec<&String> = streams.keys().collect();
        flix_video = urls.iter().find(|u| VIDEO.is_match(&path_of(u))).map(|u| u.to_string()).unwrap_or_default();
        flix_audio = urls.iter().find(|u| AUDIO.is_match(&path_of(u))).map(|u| u.to_string()).unwrap_or_default();
        let lower = |u: &str| path_of(u).to_ascii_lowercase();
        let selected = urls
            .iter()
            .find(|u| lower(u).ends_with("master.m3u8") || lower(u).contains("/master"))
            .map(|u| u.to_string())
            .or_else(|| (!flix_video.is_empty()).then(|| flix_video.clone()))
            .or_else(|| urls.iter().find(|u| !lower(u).contains("/audio/") && !lower(u).ends_with("/audio.m3u8")).map(|u| u.to_string()))
            .or_else(|| urls.iter().find(|u| !lower(u).ends_with("/audio.m3u8")).map(|u| u.to_string()))
            .or_else(|| urls.first().map(|u| u.to_string()));
        if let Some(selected) = selected {
            if let Some(headers) = streams.get(&selected) {
                last_headers = headers.clone();
            }
            stream = Some(selected);
        }
    }
    let mut subtitle_tracks: Vec<Value> = Vec::new();
    if is_flix {
        // FlixCloud lists every track in the player's HTML: all are offered, a Korean one applied.
        let frame = flix_frame(&page).unwrap_or_default();
        let html = page.eval_in(&frame, "document.documentElement.innerHTML||''").await.map(|v| js_text(&v)).unwrap_or_default();
        subtitle_tracks = subfile::flix_tracks(&html);
        subtitle = subtitle_tracks.iter().find(|t| subfile::is_korean(t)).and_then(|t| t.get("url")).map(js_text);
    }
    if stream.is_some() && subtitle.is_none() && !is_flix && options.wait_subtitle {
        let deadline = now_ms() + 2500.0;
        while now_ms() < deadline && subtitle.is_none() {
            tokio::time::sleep(Duration::from_millis(200)).await;
            take(&page, &mut streams, &mut last_headers, &mut subtitle);
        }
    }
    let Some(mut stream) = stream else { return Err("영상 주소를 찾지 못했습니다 (응답 시간 초과).".into()) };
    if is_flix {
        // The key appears with the player; a page that never sets it is given up after 15 s.
        let deadline = now_ms() + 15_000.0;
        while found.lock().pk.is_empty() && now_ms() < deadline {
            let pk = flix_key(&page).await;
            if pk.is_empty() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            } else {
                found.lock().pk = pk;
            }
        }
        let pk = found.lock().pk.clone();
        if pk.is_empty() {
            return Err("FlixCloud 복호화 키를 찾지 못했습니다.".into());
        }
        let mut headers = last_headers.clone();
        headers.insert("Referer".into(), json!(target));
        headers.insert("User-Agent".into(), json!(ANDROID_WEBVIEW_UA));
        stream = if !flix_video.is_empty() && !flix_audio.is_empty() {
            flix::create_av_url(app, &flix_video, &flix_audio, &pk, headers)
        } else {
            flix::create_url(app, &stream, &pk, headers)
        };
    }
    drop(page);
    let mut result = Map::new();
    let (mut subtitle_url, mut subtitle_path, mut subtitle_ass) = (subtitle.clone().map(Value::String).unwrap_or(Value::Null), Value::Null, Value::Null);
    if let Some(subtitle) = &subtitle {
        let options = TrackOptions { referer: target.to_string(), user_agent: browser_ua.to_string(), headers: last_headers.clone() };
        if let Ok(file) = subfile::save_remote(app, subtitle, &options).await {
            let saved = subfile::result(app, &file);
            subtitle_url = saved.get("url").cloned().unwrap_or(Value::Null);
            subtitle_path = saved.get("path").cloned().unwrap_or(Value::Null);
            if saved.get("assUrl").is_some_and(truthy) {
                subtitle_ass = json!({ "url": saved["assUrl"], "path": saved["assPath"] });
            }
        }
    }
    result.insert("url".into(), json!(stream));
    result.insert("subtitleUrl".into(), subtitle_url);
    result.insert("subtitlePath".into(), subtitle_path);
    result.insert("subtitleAss".into(), subtitle_ass);
    result.insert("subtitleTracks".into(), Value::Array(subtitle_tracks));
    result.insert("headers".into(), Value::Object(last_headers));
    result.insert("referer".into(), json!(target));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::is_ad_media;

    #[test]
    fn ads() {
        assert!(is_ad_media("https://cdn.example.com/ads/v.mp4"));
        assert!(is_ad_media("https://x.magsrv.com/a.mp4"));
        assert!(!is_ad_media("https://cdn.example.com/hls/v.m3u8?token=a87cad42"));
        assert!(!is_ad_media("https://cdn.example.com/load/v.m3u8"));
    }
}
