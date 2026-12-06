//! The remote stream proxy (/__lilac_stream): a site's HLS or MP4 read for the player with the Referer, Origin and
//! other headers the site wants, and with CORS, which the WebView would not send or get itself (android-boot.cjs'
//! handleStreamProxy). Playlists are rewritten so that each of their addresses comes through here too.

use crate::files::encode_component;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Response, StatusCode};
use futures_util::TryStreamExt;
use serde_json::{Map, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

const DEFAULT_UA: &str =
    "Mozilla/5.0 (Linux; Android 13) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";
const MIRURO_WEB: &str = "https://www.miruro.to";
/// Marks a request the cast gateway relays (cast_gateway.rs).
pub const CAST_HEADER: &str = "x-lilac-cast";

/// The headers each wrapped address is fetched with, by the `h` of its address (at most 200 kept), and the player's
/// headers (main.cjs' playerStreamHeaders: those of the episode playing, for Miruro and 애니24, set by
/// provider:resolve, linkkf:resolve and stream:use).
#[derive(Default)]
pub struct StreamHeaders {
    by_id: HashMap<String, Map<String, Value>>,
    order: VecDeque<String>,
    next_id: u64,
    player: Option<Map<String, Value>>,
    /// Chromecast 전송: the cast stream's `h`, never dropped while casting, and the player's headers as they were when
    /// it was sent (the phone may play another episode meanwhile). Used for requests the cast gateway relays.
    cast_hid: Option<String>,
    cast_player: Option<Map<String, Value>>,
}

impl StreamHeaders {
    pub fn remember(&mut self, headers: Map<String, Value>) -> String {
        if headers.is_empty() {
            return String::new();
        }
        self.next_id += 1;
        let id = self.next_id.to_string();
        self.by_id.insert(id.clone(), headers);
        self.order.push_back(id.clone());
        if self.order.len() > 200 {
            if let Some(oldest) = self.order.pop_front() {
                if self.cast_hid.as_deref() == Some(oldest.as_str()) {
                    self.order.push_back(oldest);
                    if let Some(next) = self.order.pop_front() {
                        self.by_id.remove(&next);
                    }
                } else {
                    self.by_id.remove(&oldest);
                }
            }
        }
        id
    }

    pub fn set_player(&mut self, headers: Option<Map<String, Value>>) {
        self.player = headers.filter(|h| !h.is_empty());
    }

    /// Casting starts (Some) or ends (None).
    pub fn set_cast(&mut self, hid: Option<String>) {
        self.cast_player = if hid.is_some() { self.player.clone() } else { None };
        self.cast_hid = hid.filter(|h| !h.is_empty());
    }
}

pub struct StreamProxy {
    pub headers: Mutex<StreamHeaders>,
    client: reqwest::Client,
}

fn wrap(url: &str, hid: &str, port: u16) -> String {
    let mut out = format!("http://127.0.0.1:{port}/__lilac_stream?url={}", encode_component(url));
    if !hid.is_empty() {
        out.push_str("&h=");
        out.push_str(hid);
    }
    out
}

fn is_http(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn is_local(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.strip_prefix("http://127.0.0.1").map_or(false, |rest| {
        let rest = match rest.strip_prefix(':') {
            Some(port) if port.starts_with(|c: char| c.is_ascii_digit()) => port.trim_start_matches(|c: char| c.is_ascii_digit()),
            Some(_) => return false,
            None => rest,
        };
        rest.starts_with('/')
    })
}

/// Every address in a playlist made one through the proxy, with the same headers (android-boot.cjs' rewriteM3u8).
pub fn rewrite_m3u8(text: &str, base: &str, hid: &str, port: u16) -> String {
    let base = url::Url::parse(base).ok();
    let absolute = |reference: &str| -> Option<String> {
        match &base {
            Some(base) => base.join(reference).ok().map(|u| u.to_string()),
            None => url::Url::parse(reference).ok().map(|u| u.to_string()),
        }
    };
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            lines.push(line.to_string());
        } else if trimmed.starts_with('#') {
            lines.push(rewrite_uri_attributes(line, &|u: &str| absolute(u).map(|a| wrap(&a, hid, port)).unwrap_or_else(|| u.to_string())));
        } else {
            lines.push(absolute(trimmed).map(|a| wrap(&a, hid, port)).unwrap_or_else(|| trimmed.to_string()));
        }
    }
    lines.join("\n")
}

/// URI="…" in a tag (any case of URI), each value replaced.
fn rewrite_uri_attributes(line: &str, replace: &dyn Fn(&str) -> String) -> String {
    let lower = line.to_ascii_lowercase();
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    while let Some(found) = lower[at..].find("uri=\"") {
        let start = at + found;
        let value_start = start + 5;
        let Some(len) = line[value_start..].find('"') else { break };
        if len == 0 {
            out.push_str(&line[at..value_start + 1]);
            at = value_start + 1;
            continue;
        }
        out.push_str(&line[at..value_start]);
        out.push_str(&replace(&line[value_start..value_start + len]));
        out.push('"');
        at = value_start + len + 1;
    }
    out.push_str(&line[at..]);
    out
}

fn has_extension(url: &str, extensions: &[&str]) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
    extensions.iter().any(|ext| path.ends_with(&format!(".{ext}")))
}

fn cors(builder: axum::http::response::Builder) -> axum::http::response::Builder {
    builder.header("Access-Control-Allow-Origin", "*")
}

fn text_response(status: StatusCode, text: String) -> Response<Body> {
    cors(Response::builder().status(status)).body(Body::from(text)).unwrap()
}

/// An upstream answer: reqwest's, or one the Kotlin side fetched (OkHttp with DoH + ECH) when reqwest could not.
enum Upstream {
    Direct(reqwest::Response),
    Native { status: u16, url: String, headers: HashMap<String, String>, body: Vec<u8> },
}

impl Upstream {
    fn status(&self) -> u16 {
        match self {
            Upstream::Direct(r) => r.status().as_u16(),
            Upstream::Native { status, .. } => *status,
        }
    }
    fn url(&self) -> String {
        match self {
            Upstream::Direct(r) => r.url().to_string(),
            Upstream::Native { url, .. } => url.clone(),
        }
    }
    fn header(&self, name: &str) -> Option<String> {
        match self {
            Upstream::Direct(r) => r.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string),
            Upstream::Native { headers, .. } => {
                headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone())
            }
        }
    }
    async fn bytes(self) -> Result<Vec<u8>, String> {
        match self {
            Upstream::Direct(r) => r.bytes().await.map(|b| b.to_vec()).map_err(|e| e.to_string()),
            Upstream::Native { body, .. } => Ok(body),
        }
    }
    fn into_body(self) -> Body {
        match self {
            Upstream::Direct(r) => Body::from_stream(r.bytes_stream().map_err(std::io::Error::other)),
            Upstream::Native { body, .. } => Body::from(body),
        }
    }
}

impl StreamProxy {
    pub fn new(client: reqwest::Client) -> Self {
        Self { headers: Mutex::new(StreamHeaders::default()), client }
    }

    /// A resolved stream's address made one through the proxy (unless it is local already), its headers kept.
    pub fn wrap_url(&self, url: &str, headers: Map<String, Value>, port: u16) -> String {
        if !is_http(url) || is_local(url) {
            return url.to_string();
        }
        let hid = self.headers.lock().unwrap().remember(headers);
        wrap(url, &hid, port)
    }

    /// The request's headers: those kept for its `h`, its Range, then main.cjs' onBeforeSendHeaders hook (the player's
    /// headers over Referer, Origin, User-Agent, Cookie and Authorization), less the hop-by-hop ones.
    fn request_headers(&self, target: &str, hid: &str, range: Option<&str>, cast: bool) -> Vec<(String, String)> {
        let state = self.headers.lock().unwrap();
        let mut headers: Vec<(String, String)> = Vec::new();
        let set = |headers: &mut Vec<(String, String)>, key: &str, value: String| {
            headers.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
            headers.push((key.to_string(), value));
        };
        if let Some(stored) = state.by_id.get(hid) {
            for (key, value) in stored {
                if let Some(text) = value_text(value) {
                    set(&mut headers, key, text);
                }
            }
        }
        if let Some(range) = range {
            set(&mut headers, "Range", range.to_string());
        }
        let player = if cast { &state.cast_player } else { &state.player };
        if let Some(player) = player {
            if !target.starts_with(MIRURO_WEB) {
                for (key, value) in player {
                    let lower = key.to_ascii_lowercase();
                    if ["referer", "origin", "user-agent", "cookie", "authorization"].contains(&lower.as_str()) {
                        if let Some(text) = value_text(value) {
                            set(&mut headers, key, text);
                        }
                    }
                }
            }
        }
        headers.retain(|(k, v)| {
            !v.is_empty() && !["host", "connection", "content-length", "accept-encoding"].contains(&k.to_ascii_lowercase().as_str())
        });
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
            headers.push(("User-Agent".into(), DEFAULT_UA.into()));
        }
        headers
    }

    async fn fetch(&self, method: &Method, target: &str, headers: &[(String, String)]) -> Result<Upstream, String> {
        let method = if method == Method::HEAD { reqwest::Method::HEAD } else { reqwest::Method::GET };
        let mut request = self.client.request(method.clone(), target);
        for (key, value) in headers {
            request = request.header(key.as_str(), value.as_str());
        }
        match tokio::time::timeout(Duration::from_secs(30), request.send()).await {
            Ok(Ok(response)) => return Ok(Upstream::Direct(response)),
            Ok(Err(error)) => log::warn!("[stream] {target}: {error}; trying Rust ECH"),
            Err(_) => log::warn!("[stream] {target}: timed out; trying Rust ECH"),
        }
        let hdr_refs: Vec<(&str, String)> = headers.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let resp = crate::ech::fetch(&self.client, method.as_str(), target, &hdr_refs, None)
            .await
            .ok_or_else(|| "fetch failed".to_string())?;
        Ok(Upstream::Native { status: resp.status, url: resp.url, headers: resp.headers, body: resp.body })
    }

    pub async fn handle(&self, method: &Method, request_headers: &HeaderMap, query: &str, port: u16) -> Response<Body> {
        let params: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
        let target = params.get("url").cloned().unwrap_or_default();
        let hid = params.get("h").cloned().unwrap_or_default();
        if target.is_empty() || !is_http(&target) {
            return text_response(StatusCode::BAD_REQUEST, "Invalid url".into());
        }
        let range = request_headers.get("range").and_then(|v| v.to_str().ok());
        let cast = request_headers.contains_key(CAST_HEADER);
        let headers = self.request_headers(&target, &hid, range, cast);
        let upstream = match self.fetch(method, &target, &headers).await {
            Ok(upstream) => upstream,
            Err(error) => return text_response(StatusCode::BAD_GATEWAY, format!("Proxy error: {error}")),
        };
        let status = StatusCode::from_u16(upstream.status()).unwrap_or(StatusCode::BAD_GATEWAY);
        let content_type = upstream.header("content-type").unwrap_or_default();
        let content_length: u64 = upstream.header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
        let final_url = upstream.url();
        let segment = has_extension(&final_url, &["ts", "m4s", "mp4", "webm", "mkv", "aac", "mp3", "jpg", "jpeg", "png", "webp", "gif", "key"]);
        let lower_type = content_type.to_ascii_lowercase();
        let playlist = lower_type.contains("mpegurl")
            || lower_type.contains("m3u8")
            || has_extension(&final_url, &["m3u8"])
            || final_url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase().ends_with("/master.txt")
            || (!segment && lower_type.contains("text/plain") && (content_length == 0 || content_length < 1024 * 1024));

        if playlist && status.is_success() && method != Method::HEAD {
            let body = match upstream.bytes().await {
                Ok(body) => String::from_utf8_lossy(&body).into_owned(),
                Err(error) => return text_response(StatusCode::BAD_GATEWAY, format!("Proxy error: {error}")),
            };
            if body.trim_start().starts_with("#EXTM3U") {
                return cors(Response::builder().status(StatusCode::OK))
                    .header("Content-Type", "application/vnd.apple.mpegurl; charset=utf-8")
                    .header("Cache-Control", "no-cache")
                    .body(Body::from(rewrite_m3u8(&body, &final_url, &hid, port)))
                    .unwrap();
            }
            let kind = if content_type.is_empty() { "text/plain; charset=utf-8".to_string() } else { content_type };
            return cors(Response::builder().status(status)).header("Content-Type", kind).body(Body::from(body)).unwrap();
        }

        let mut builder = cors(Response::builder().status(status))
            .header("Access-Control-Expose-Headers", "Content-Length, Content-Range, Accept-Ranges");
        for name in ["content-type", "content-length", "content-range", "accept-ranges"] {
            if let Some(value) = upstream.header(name) {
                builder = builder.header(name, value);
            }
        }
        if method == Method::HEAD {
            return builder.body(Body::empty()).unwrap();
        }
        builder.body(upstream.into_body()).unwrap()
    }
}

pub fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        other => Some(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_rewrite() {
        let text = "#EXTM3U\r\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\r\n#EXTINF:4,\r\nseg 1.ts\r\n\r\nhttps://cdn.example/a.ts";
        let out = rewrite_m3u8(text, "https://site.example/hls/index.m3u8", "7", 38917);
        let lines: Vec<&str> = out.split('\n').collect();
        assert_eq!(lines[0], "#EXTM3U");
        assert_eq!(lines[1], "#EXT-X-KEY:METHOD=AES-128,URI=\"http://127.0.0.1:38917/__lilac_stream?url=https%3A%2F%2Fsite.example%2Fhls%2Fkey.bin&h=7\"");
        // As Node: new URL() makes the space %20, which encodeURIComponent then encodes again.
        assert_eq!(lines[3], "http://127.0.0.1:38917/__lilac_stream?url=https%3A%2F%2Fsite.example%2Fhls%2Fseg%25201.ts&h=7");
        assert_eq!(lines[4], "");
        assert_eq!(lines[5], "http://127.0.0.1:38917/__lilac_stream?url=https%3A%2F%2Fcdn.example%2Fa.ts&h=7");
    }

    #[test]
    fn local_addresses() {
        assert!(is_local("http://127.0.0.1:38917/__lilac_fs/a"));
        assert!(is_local("http://127.0.0.1/x"));
        assert!(!is_local("http://127.0.0.10/x"));
        assert!(!is_local("https://example.com/"));
    }

    #[test]
    fn header_order() {
        let proxy = StreamProxy::new(reqwest::Client::new());
        let mut stored = Map::new();
        stored.insert("Referer".into(), "https://a.example/".into());
        stored.insert("Accept-Encoding".into(), "gzip".into());
        let hid = proxy.headers.lock().unwrap().remember(stored);
        let mut player = Map::new();
        player.insert("referer".into(), "https://player.example/".into());
        player.insert("X-Other".into(), "no".into());
        proxy.headers.lock().unwrap().set_player(Some(player));
        let headers = proxy.request_headers("https://cdn.example/a.ts", &hid, Some("bytes=0-"), false);
        assert!(headers.contains(&("referer".into(), "https://player.example/".into())));
        assert!(!headers.iter().any(|(k, _)| k == "Referer" || k == "X-Other" || k == "Accept-Encoding"));
        assert!(headers.contains(&("Range".into(), "bytes=0-".into())));
        assert!(headers.iter().any(|(k, _)| k == "User-Agent"));
    }

    #[test]
    fn cast_keeps_its_headers() {
        let proxy = StreamProxy::new(reqwest::Client::new());
        let referer = |url: &str| Map::from_iter([("referer".to_string(), Value::from(url))]);
        let hid = proxy.headers.lock().unwrap().remember(referer("https://cast.example/"));
        proxy.headers.lock().unwrap().set_player(Some(referer("https://first.example/")));
        proxy.headers.lock().unwrap().set_cast(Some(hid.clone()));
        // The phone plays another episode, and 300 more streams are resolved.
        proxy.headers.lock().unwrap().set_player(Some(referer("https://second.example/")));
        for _ in 0..300 {
            proxy.headers.lock().unwrap().remember(referer("https://other.example/"));
        }
        let state = proxy.headers.lock().unwrap();
        assert!(state.by_id.contains_key(&hid));
        assert!(state.by_id.len() <= 201);
        drop(state);
        let cast = proxy.request_headers("https://cdn.example/a.ts", &hid, None, true);
        assert!(cast.contains(&("referer".into(), "https://first.example/".into())));
        let phone = proxy.request_headers("https://cdn.example/a.ts", &hid, None, false);
        assert!(phone.contains(&("referer".into(), "https://second.example/".into())));
        proxy.headers.lock().unwrap().set_cast(None);
        assert!(proxy.request_headers("https://cdn.example/a.ts", &hid, None, true).contains(&("referer".into(), "https://cast.example/".into())));
    }
}
