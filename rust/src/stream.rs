//! The remote stream proxy (/__lilac_stream): a site's HLS or MP4 read for the player with the Referer, Origin and
//! other headers the site wants, and with CORS, which the WebView would not send or get itself (android-boot.cjs'
//! handleStreamProxy). Playlists are rewritten so that each of their addresses comes through here too.

use crate::files::encode_component;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Response, StatusCode};
use futures_util::TryStreamExt;
use serde_json::{Map, Value};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    ech_first: Mutex<EchFirst>,
}

/// How long a host whose direct connection failed (while Rust ECH reached it) goes to ECH first.
const ECH_FIRST_FOR: Duration = Duration::from_secs(10 * 60);

/// Hosts a Korean ISP cuts off by the SNI of their TLS handshake (애니24, Linkani, RE:Anime): once the direct connection
/// failed and Rust ECH worked, the next requests (every segment of an HLS episode) go to ECH first for ECH_FIRST_FOR
/// instead of spending a connection that fails each time. When ECH fails for one, it goes back to direct first.
#[derive(Default)]
struct EchFirst {
    until: HashMap<String, Instant>,
}

impl EchFirst {
    fn wanted(&mut self, host: &str, now: Instant) -> bool {
        match self.until.get(host) {
            Some(until) if *until > now => true,
            Some(_) => {
                self.until.remove(host);
                false
            }
            None => false,
        }
    }

    fn remember(&mut self, host: &str, now: Instant) {
        // A handful of hosts at most; the expired ones are dropped as they are met (wanted) or here.
        self.until.retain(|_, until| *until > now);
        self.until.insert(host.to_string(), now + ECH_FIRST_FOR);
    }

    fn forget(&mut self, host: &str) {
        self.until.remove(host);
    }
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

/// Whether the proxy may connect to `ip`: not loopback, private (RFC 1918, ULA), link-local, CGNAT, multicast or reserved.
pub fn public_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return public_v4(&v4);
            }
            let first = v6.segments()[0];
            !(v6.is_unspecified() || v6.is_loopback() || v6.is_multicast() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80)
        }
    }
}

fn public_v4(ip: &Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    !(a == 0 || a >= 240 || ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_multicast() || ip.is_broadcast() || (a == 100 && (b & 0xc0) == 64))
}

/// A URL whose host the proxy must not reach without resolving it: an IP literal that is not public, or localhost.
/// Names are checked as they resolve (PublicResolver).
pub(crate) fn blocked_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => !public_v4(&ip),
        Some(url::Host::Ipv6(ip)) => !public_ip(&IpAddr::V6(ip)),
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        None => true,
    }
}

/// A LAN address (private IP literal, not this phone's loopback) the page and the TV can read directly, so it is not
/// proxied (설정의 직접 스트림, a NAS on the same Wi-Fi).
pub fn is_lan(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else { return false };
    let ip = match parsed.host() {
        Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip),
        Some(url::Host::Ipv6(ip)) => IpAddr::V6(ip),
        _ => return false,
    };
    !ip.is_loopback() && !ip.is_unspecified() && !public_ip(&ip)
}

/// DNS for the proxy: only public addresses, so a name (or a redirect to one) cannot lead it into the LAN or back to
/// this phone, even if its records change between a check and the connection.
pub(crate) struct PublicResolver;

impl reqwest::dns::Resolve for PublicResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let host = name.as_str().to_string();
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.filter(|a| public_ip(&a.ip())).collect();
            if addrs.is_empty() {
                log::warn!("[stream] blocked {host}: no public address");
                return Err(format!("{host}: no public address").into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// The proxy's own HTTP client (web_client() is shared with features that reach the LAN, such as sync).
pub fn client() -> reqwest::Client {
    client_builder().no_proxy().build().expect("stream client")
}

/// The proxy's HTTP client wired to the in-app DPI bypass proxy (falls back to direct when DPI toggle is OFF).
pub fn client_with_dpi(dpi: Arc<crate::dpi_proxy::DpiProxy>) -> reqwest::Client {
    client_builder().proxy(crate::dpi_proxy::reqwest_proxy(dpi)).build().expect("stream client")
}

fn client_builder() -> reqwest::ClientBuilder {
    let redirects = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            attempt.error("too many redirects")
        } else if blocked_host(attempt.url()) {
            log::warn!("[stream] blocked redirect to {}", attempt.url().host_str().unwrap_or(""));
            attempt.error("redirect to a local address")
        } else {
            attempt.follow()
        }
    });
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .redirect(redirects)
        .dns_resolver(Arc::new(PublicResolver))
}

fn is_local(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.strip_prefix("http://127.0.0.1").is_some_and(|rest| {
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

fn text_response(status: StatusCode, text: String) -> Response<Body> {
    Response::builder().status(status).body(Body::from(text)).unwrap()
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
        Self { headers: Mutex::new(StreamHeaders::default()), client, ech_first: Mutex::new(EchFirst::default()) }
    }

    pub fn clear_ech_first(&self) {
        self.ech_first.lock().until.clear();
    }

    /// A resolved stream's address made one through the proxy (unless it is local already), its headers kept.
    pub fn wrap_url(&self, url: &str, headers: Map<String, Value>, port: u16) -> String {
        if !is_http(url) || is_local(url) || is_lan(url) {
            return url.to_string();
        }
        let hid = self.headers.lock().remember(headers);
        wrap(url, &hid, port)
    }

    /// The request's headers: those kept for its `h`, its Range, then main.cjs' onBeforeSendHeaders hook (the player's
    /// headers over Referer, Origin, User-Agent, Cookie and Authorization), less the hop-by-hop ones.
    fn request_headers(&self, target: &str, hid: &str, range: Option<&str>, cast: bool) -> Vec<(String, String)> {
        let state = self.headers.lock();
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
        let hdr_refs: Vec<(&str, String)> = headers.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let native = |resp: crate::ech::EchResponse| Upstream::Native { status: resp.status, url: resp.url, headers: resp.headers, body: resp.body };
        let host = url::Url::parse(target).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase)).unwrap_or_default();
        // A host the ISP cut off a moment ago: ECH first (see EchFirst).
        let ech_first = !host.is_empty() && self.ech_first.lock().wanted(&host, Instant::now());
        if ech_first {
            if let Some(resp) = crate::ech::fetch(&self.client, method.as_str(), target, &hdr_refs, None).await {
                return Ok(native(resp));
            }
            log::warn!("[stream] {host}: Rust ECH failed; trying directly again");
            self.ech_first.lock().forget(&host);
        }
        let mut request = self.client.request(method.clone(), target);
        for (key, value) in headers {
            request = request.header(key.as_str(), value.as_str());
        }
        match tokio::time::timeout(Duration::from_secs(30), request.send()).await {
            Ok(Ok(response)) => return Ok(Upstream::Direct(response)),
            Ok(Err(error)) => log::warn!("[stream] {target}: {error}; trying Rust ECH"),
            Err(_) => log::warn!("[stream] {target}: timed out; trying Rust ECH"),
        }
        if ech_first {
            // ECH was just tried for this request.
            return Err("fetch failed".into());
        }
        let resp = crate::ech::fetch(&self.client, method.as_str(), target, &hdr_refs, None)
            .await
            .ok_or_else(|| "fetch failed".to_string())?;
        if !host.is_empty() {
            log::info!("[stream] {host}: reached over Rust ECH only; ECH first for {} min", ECH_FIRST_FOR.as_secs() / 60);
            self.ech_first.lock().remember(&host, Instant::now());
        }
        Ok(native(resp))
    }

    pub async fn handle(&self, method: &Method, request_headers: &HeaderMap, query: &str, port: u16) -> Response<Body> {
        let params: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
        let target = params.get("url").cloned().unwrap_or_default();
        let hid = params.get("h").cloned().unwrap_or_default();
        if target.is_empty() || !is_http(&target) {
            return text_response(StatusCode::BAD_REQUEST, "Invalid url".into());
        }
        match url::Url::parse(&target) {
            Ok(parsed) if !blocked_host(&parsed) => {}
            Ok(parsed) => {
                log::warn!("[stream] blocked {}", parsed.host_str().unwrap_or(""));
                return text_response(StatusCode::FORBIDDEN, "Local addresses are not proxied".into());
            }
            Err(_) => return text_response(StatusCode::BAD_REQUEST, "Invalid url".into()),
        }
        let range = request_headers.get("range").and_then(|v| v.to_str().ok());
        let cast = request_headers.contains_key(CAST_HEADER);
        let headers = self.request_headers(&target, &hid, range, cast);
        let upstream = match self.fetch(method, &target, &headers).await {
            Ok(upstream) => upstream,
            Err(error) => {
                log::warn!("[stream] {method} {target}: {error}");
                return text_response(StatusCode::BAD_GATEWAY, format!("Proxy error: {error}"));
            }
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
        log::debug!(
            "[stream] {method} {} {} {content_length} B range={} cast={cast} playlist={playlist} {final_url}",
            status.as_u16(),
            content_type,
            range.unwrap_or("-")
        );
        if !status.is_success() {
            log::warn!("[stream] upstream {} for {final_url}", status.as_u16());
        }

        if playlist && status.is_success() && method != Method::HEAD {
            let body = match upstream.bytes().await {
                Ok(body) => String::from_utf8_lossy(&body).into_owned(),
                Err(error) => return text_response(StatusCode::BAD_GATEWAY, format!("Proxy error: {error}")),
            };
            if body.trim_start().starts_with("#EXTM3U") {
                return Response::builder()
                    .status(StatusCode::OK)
                    .header("Content-Type", "application/vnd.apple.mpegurl; charset=utf-8")
                    .header("Cache-Control", "no-cache")
                    .body(Body::from(rewrite_m3u8(&body, &final_url, &hid, port)))
                    .unwrap();
            }
            let kind = if content_type.is_empty() { "text/plain; charset=utf-8".to_string() } else { content_type };
            return Response::builder().status(status).header("Content-Type", kind).body(Body::from(body)).unwrap();
        }

        let mut builder = Response::builder().status(status);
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
    fn local_targets_blocked() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        for public in ["8.8.8.8", "104.16.1.1", "2606:4700::1111"] {
            assert!(public_ip(&ip(public)), "{public}");
        }
        for local in ["127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.0.1", "169.254.1.1", "100.64.0.1", "0.0.0.0", "224.0.0.1", "255.255.255.255", "::1", "::", "fc00::1", "fe80::1", "::ffff:127.0.0.1", "::ffff:192.168.0.1"] {
            assert!(!public_ip(&ip(local)), "{local}");
        }
        let blocked = |u: &str| blocked_host(&url::Url::parse(u).unwrap());
        for url in ["http://127.0.0.1:1/x", "http://localhost/x", "http://LOCALHOST./x", "http://a.localhost/x", "http://[::1]/x", "http://[::ffff:7f00:1]/x", "http://2130706433/x", "http://0x7f.1/x", "http://192.168.55.1/"] {
            assert!(blocked(url), "{url}");
        }
        for url in ["https://cdn.example/a.ts", "http://8.8.8.8/x", "https://www.miruro.to/"] {
            assert!(!blocked(url), "{url}");
        }
    }

    #[test]
    fn lan_sources_are_not_proxied() {
        let proxy = StreamProxy::new(reqwest::Client::new());
        assert!(is_lan("http://192.168.0.10:8096/video.m3u8"));
        assert!(!is_lan("http://127.0.0.1:8096/x") && !is_lan("https://cdn.example/a.m3u8") && !is_lan("http://localhost/x"));
        assert_eq!(proxy.wrap_url("http://192.168.0.10/v.m3u8", Map::new(), 38917), "http://192.168.0.10/v.m3u8");
        assert!(proxy.wrap_url("https://cdn.example/v.m3u8", Map::new(), 38917).starts_with("http://127.0.0.1:38917/__lilac_stream?url="));
    }

    #[tokio::test]
    async fn proxy_refuses_local_targets() {
        let proxy = StreamProxy::new(client());
        for target in ["http://127.0.0.1:1/x", "http://10.0.0.1/x", "http://localhost:38917/__lilac_ipc/x"] {
            let query = format!("url={}", encode_component(target));
            let response = proxy.handle(&Method::GET, &HeaderMap::new(), &query, 38917).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{target}");
            assert!(response.headers().get("access-control-allow-origin").is_none());
        }
    }

    #[tokio::test]
    async fn resolver_drops_private_addresses() {
        use reqwest::dns::Resolve;
        let name: reqwest::dns::Name = "localhost".parse().unwrap();
        assert!(PublicResolver.resolve(name).await.is_err());
    }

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
        let hid = proxy.headers.lock().remember(stored);
        let mut player = Map::new();
        player.insert("referer".into(), "https://player.example/".into());
        player.insert("X-Other".into(), "no".into());
        proxy.headers.lock().set_player(Some(player));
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
        let hid = proxy.headers.lock().remember(referer("https://cast.example/"));
        proxy.headers.lock().set_player(Some(referer("https://first.example/")));
        proxy.headers.lock().set_cast(Some(hid.clone()));
        // The phone plays another episode, and 300 more streams are resolved.
        proxy.headers.lock().set_player(Some(referer("https://second.example/")));
        for _ in 0..300 {
            proxy.headers.lock().remember(referer("https://other.example/"));
        }
        let state = proxy.headers.lock();
        assert!(state.by_id.contains_key(&hid));
        assert!(state.by_id.len() <= 201);
        drop(state);
        let cast = proxy.request_headers("https://cdn.example/a.ts", &hid, None, true);
        assert!(cast.contains(&("referer".into(), "https://first.example/".into())));
        let phone = proxy.request_headers("https://cdn.example/a.ts", &hid, None, false);
        assert!(phone.contains(&("referer".into(), "https://second.example/".into())));
        proxy.headers.lock().set_cast(None);
        assert!(proxy.request_headers("https://cdn.example/a.ts", &hid, None, true).contains(&("referer".into(), "https://cast.example/".into())));
    }

    #[test]
    fn ech_first_is_remembered_for_a_while() {
        let mut hosts = EchFirst::default();
        let now = Instant::now();
        assert!(!hosts.wanted("a101.ohli24.com", now), "nothing remembered yet");
        hosts.remember("a101.ohli24.com", now);
        assert!(hosts.wanted("a101.ohli24.com", now + Duration::from_secs(60)));
        assert!(!hosts.wanted("cdn.example", now), "only the host that failed");
        // Past ECH_FIRST_FOR it is direct first again, and the entry is gone.
        assert!(!hosts.wanted("a101.ohli24.com", now + ECH_FIRST_FOR + Duration::from_secs(1)));
        assert!(hosts.until.is_empty());
        // Remembered again after another failure; forgotten when ECH fails for it.
        hosts.remember("a101.ohli24.com", now);
        hosts.forget("a101.ohli24.com");
        assert!(!hosts.wanted("a101.ohli24.com", now));
    }

    #[test]
    fn ech_first_drops_expired_hosts_when_remembering() {
        let mut hosts = EchFirst::default();
        let now = Instant::now();
        hosts.remember("old.example", now);
        hosts.remember("new.example", now + ECH_FIRST_FOR + Duration::from_secs(1));
        assert_eq!(hosts.until.len(), 1);
        assert!(hosts.until.contains_key("new.example"));
    }
}
