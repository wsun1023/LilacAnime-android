//! Chromecast 전송 (0단계 PoC): the phone as a LAN media server for the Cast receiver.
//!
//! While casting, a second listener on 0.0.0.0 answers only `/c/<token>/…` for the player's own local paths
//! (/__lilac_stream, /__flix/, and files under the downloads folder) by relaying them to the app server on 127.0.0.1.
//! Playlists come back with the app server's address made the gateway's, so every segment and key comes through here.

use crate::ipc::{truthy, Answer};
use crate::server::App;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, Response, StatusCode};
use futures_util::TryStreamExt;
use serde_json::{json, Map, Value};
use std::path::Path;
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;

/// Playlists read whole to be rewritten; anything larger is relayed as it comes.
const PLAYLIST_LIMIT: u64 = 2 * 1024 * 1024;

#[derive(Default)]
pub struct CastState {
    running: Mutex<Option<Running>>,
    /// PoC diagnostics: how many requests the receiver made, and the last few (path and status).
    hits: std::sync::atomic::AtomicUsize,
    /// The playing episode's segments are MPEG-TS: their video/* or image/* type is given as video/mp2t, since the
    /// receiver's player asks the first segment's type with HEAD and takes video/mp4 for fMP4.
    ts_segments: std::sync::atomic::AtomicBool,
    recent: Mutex<std::collections::VecDeque<String>>,
    /// The subtitle sent with the episode (its revision, in its address, and its WebVTT), served as sub/<rev>.vtt.
    subtitle: Mutex<(u64, String)>,
}

struct Running {
    ip: String,
    origin: String,
    stop: tokio::sync::oneshot::Sender<()>,
}

struct Gate {
    app: Arc<App>,
    token: String,
    origin: String,
    client: reqwest::Client,
}

/// The LAN address the TV can reach: a private IPv4 on Wi-Fi/Ethernet first (a VPN's tun0 can own the default route).
fn pick_lan(interfaces: &[(String, std::net::Ipv4Addr)]) -> Option<std::net::Ipv4Addr> {
    let usable = |ip: &std::net::Ipv4Addr| ip.is_private() && !ip.is_loopback();
    let lan = |name: &str| ["wlan", "eth", "swlan", "ap", "wifi"].iter().any(|p| name.starts_with(p));
    let virtual_if = |name: &str| ["tun", "ppp", "rmnet", "ccmni", "clat", "ipsec", "wg", "dummy", "lo"].iter().any(|p| name.starts_with(p));
    interfaces
        .iter()
        .find(|(name, ip)| lan(name) && usable(ip))
        .or_else(|| interfaces.iter().find(|(name, ip)| !virtual_if(name) && usable(ip)))
        .map(|(_, ip)| *ip)
}

/// IPv4 addresses per interface (getifaddrs).
#[cfg(target_os = "android")]
fn interfaces() -> Vec<(String, std::net::Ipv4Addr)> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a linked list freed below with freeifaddrs; every pointer is null-checked.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let entry = &*cur;
            if !entry.ifa_addr.is_null() && i32::from((*entry.ifa_addr).sa_family) == libc::AF_INET && !entry.ifa_name.is_null() {
                let addr = &*(entry.ifa_addr as *const libc::sockaddr_in);
                let ip = std::net::Ipv4Addr::from(u32::from_be(addr.sin_addr.s_addr));
                let name = std::ffi::CStr::from_ptr(entry.ifa_name).to_string_lossy().into_owned();
                out.push((name, ip));
            }
            cur = entry.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    out
}

#[cfg(not(target_os = "android"))]
fn interfaces() -> Vec<(String, std::net::Ipv4Addr)> {
    Vec::new()
}

/// The phone's IPv4 address on the LAN; else the one its default route goes out of (no packet is sent).
fn lan_ip() -> Result<String, String> {
    if let Some(ip) = pick_lan(&interfaces()) {
        return Ok(ip.to_string());
    }
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    socket.connect("8.8.8.8:80").map_err(|_| "네트워크에 연결돼 있지 않습니다.".to_string())?;
    match socket.local_addr().map_err(|e| e.to_string())?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Ok(ip.to_string()),
        _ => Err("Wi-Fi 주소를 찾지 못했습니다.".into()),
    }
}

fn token() -> String {
    let mut bytes = [0u8; 16];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes));
    if read.is_err() {
        use std::hash::{BuildHasher, Hasher};
        for chunk in bytes.chunks_mut(8) {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
            chunk.copy_from_slice(&hasher.finish().to_le_bytes());
        }
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The gateway's base address (`http://<ip>:<port>/c/<token>`), started when it is not running on this network yet.
fn ensure(app: &Arc<App>) -> Result<String, String> {
    let ip = lan_ip()?;
    let mut running = app.ipc.cast.running.lock();
    if let Some(current) = running.as_ref() {
        if current.ip == ip {
            return Ok(current.origin.clone());
        }
    }
    if let Some(old) = running.take() {
        let _ = old.stop.send(());
    }
    let listener = std::net::TcpListener::bind(("0.0.0.0", 0)).map_err(|e| format!("전송 서버 시작 실패: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let listener = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?;
    let token = token();
    let origin = format!("http://{ip}:{port}/c/{token}");
    let gate = Arc::new(Gate { app: app.clone(), token, origin: origin.clone(), client: crate::server::local_client() });
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let router = axum::Router::new().fallback(handle).with_state(gate);
    tokio::spawn(async move {
        let serve = axum::serve(listener, router).with_graceful_shutdown(async {
            let _ = stopped.await;
        });
        if let Err(error) = serve.await {
            log::warn!("[cast] gateway stopped: {error}");
        }
    });
    log::info!("[cast] gateway on http://{ip}:{port}");
    *running = Some(Running { ip, origin: origin.clone(), stop });
    Ok(origin)
}

fn cors(builder: axum::http::response::Builder) -> axum::http::response::Builder {
    builder
        .header("Access-Control-Allow-Origin", "*")
        .header("Access-Control-Expose-Headers", "Content-Length, Content-Range, Accept-Ranges")
}

fn status_only(status: StatusCode) -> Response<Body> {
    cors(Response::builder().status(status)).body(Body::empty()).unwrap()
}

/// A local file the receiver may read: only one under the downloads folder.
fn downloads_file(app: &App, path: &str) -> bool {
    let Ok(file) = Path::new(path).canonicalize() else {
        return false;
    };
    // The app's download folder (download-settings.json, default userdata/LilacAnime) and the system Downloads.
    let roots = crate::ipc::downloads::current_root(app).map(std::path::PathBuf::from).into_iter().chain([app.config.downloads.clone()]);
    roots.filter_map(|root| root.canonicalize().ok()).any(|root| file.starts_with(root))
}

fn allowed(app: &App, rest: &str, query: &str) -> bool {
    if rest == "__lilac_stream" || rest.starts_with("__flix/") {
        return true;
    }
    if rest == "__lilac_file" {
        let path = url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == "path").map(|(_, v)| v.into_owned()).unwrap_or_default();
        return downloads_file(app, &path);
    }
    if let Some(fs) = rest.strip_prefix("__lilac_fs/") {
        return downloads_file(app, &crate::files::local_fs_path(fs));
    }
    false
}

async fn handle(State(gate): State<Arc<Gate>>, request: Request) -> Response<Body> {
    let method = request.method().clone();
    if method == Method::OPTIONS {
        return cors(Response::builder().status(StatusCode::NO_CONTENT))
            .header("Access-Control-Allow-Methods", "GET, HEAD, OPTIONS")
            .header("Access-Control-Allow-Headers", "Content-Type, Range")
            .body(Body::empty())
            .unwrap();
    }
    if method != Method::GET && method != Method::HEAD {
        return status_only(StatusCode::METHOD_NOT_ALLOWED);
    }
    let uri = request.uri().clone();
    let query = uri.query().unwrap_or("");
    let Some(rest) = uri.path().strip_prefix(&format!("/c/{}/", gate.token)) else {
        return status_only(StatusCode::FORBIDDEN);
    };
    if let Some(name) = rest.strip_prefix("sub/") {
        return subtitle_file(&gate.app, name);
    }
    if !allowed(&gate.app, rest, query) {
        return status_only(StatusCode::FORBIDDEN);
    }
    let mut target = format!("http://127.0.0.1:{}/{rest}", gate.app.port);
    if !query.is_empty() {
        target.push('?');
        target.push_str(query);
    }
    let response = relay(&gate, &method, request.headers(), &target).await;
    note(&gate.app, &method, &target, &response);
    response
}

fn note(app: &App, method: &Method, target: &str, response: &Response<Body>) {
    let state = &app.ipc.cast;
    state.hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let decoded = percent_encoding::percent_decode_str(target).decode_utf8_lossy();
    let name = decoded.split(['?', '&']).find_map(|p| p.strip_prefix("url=")).unwrap_or(&decoded);
    let name = name.split('?').next().unwrap_or(name).rsplit('/').next().unwrap_or(name);
    let kind = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("-");
    let line = format!("{method} {} {name} [{kind}]", response.status().as_u16());
    log::info!("[cast] {line}");
    let mut recent = state.recent.lock();
    recent.push_back(line);
    while recent.len() > 6 {
        recent.pop_front();
    }
}

/// cast:stats: the receiver's requests so far (PoC diagnostics).
pub fn stats(app: &App) -> Answer {
    let state = &app.ipc.cast;
    let recent: Vec<String> = state.recent.lock().iter().cloned().collect();
    Ok(json!({ "hits": state.hits.load(std::sync::atomic::Ordering::Relaxed), "recent": recent }))
}

fn subtitle_file(app: &App, name: &str) -> Response<Body> {
    let (rev, vtt) = app.ipc.cast.subtitle.lock().clone();
    if rev == 0 || name != format!("{rev}.vtt") {
        return status_only(StatusCode::NOT_FOUND);
    }
    cors(Response::builder().status(StatusCode::OK))
        .header("Content-Type", "text/vtt; charset=utf-8")
        .header("Cache-Control", "no-cache")
        .body(Body::from(vtt))
        .unwrap()
}

/// The page's subtitle kept for the receiver: its address and how it is shown, or None when there is none.
fn keep_subtitle(app: &App, origin: &str, subtitle: Option<&Value>) -> Option<Value> {
    let subtitle = subtitle?.as_object()?;
    let vtt = subtitle.get("vtt").and_then(Value::as_str).filter(|v| v.trim_start_matches('\u{feff}').starts_with("WEBVTT"))?;
    let mut kept = app.ipc.cast.subtitle.lock();
    kept.0 += 1;
    kept.1 = vtt.to_string();
    Some(json!({
        "url": format!("{origin}/sub/{}.vtt", kept.0),
        "label": subtitle.get("label").and_then(Value::as_str).unwrap_or("자막"),
        "enabled": subtitle.get("enabled").map_or(true, truthy),
        "style": subtitle.get("style").cloned().unwrap_or_else(|| json!({})),
    }))
}

/// text/vnd.trolltech.linguist is what a MIME table that knows .ts as a Qt translation file gives an MPEG-TS segment
/// (Miruro's CDN): never media's own type, it is always taken as MPEG-TS.
fn segment_type(app: &App, content_type: String) -> String {
    let lower = content_type.to_ascii_lowercase();
    if lower.starts_with("text/vnd.trolltech.linguist") {
        return "video/mp2t".into();
    }
    if app.ipc.cast.ts_segments.load(std::sync::atomic::Ordering::Relaxed) && (lower.starts_with("video/") || lower.starts_with("image/")) {
        "video/mp2t".into()
    } else {
        content_type
    }
}

/// The app server's addresses in a playlist made the gateway's.
fn rewrite_playlist(text: &str, port: u16, origin: &str) -> String {
    text.replace(&format!("http://127.0.0.1:{port}/"), &format!("{origin}/"))
}

async fn relay(gate: &Gate, method: &Method, headers: &HeaderMap, target: &str) -> Response<Body> {
    let mut request = gate
        .client
        .request(if method == Method::HEAD { reqwest::Method::HEAD } else { reqwest::Method::GET }, target)
        .header(crate::stream::CAST_HEADER, "1");
    if !gate.app.config.token.is_empty() {
        request = request.header(crate::server::TOKEN_HEADER, &gate.app.config.token);
    }
    if let Some(range) = headers.get("range").and_then(|v| v.to_str().ok()) {
        request = request.header("Range", range);
    }
    let upstream = match request.send().await {
        Ok(upstream) => upstream,
        Err(error) => {
            log::warn!("[cast] {target}: {error}");
            return status_only(StatusCode::BAD_GATEWAY);
        }
    };
    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let header = |name: &str| upstream.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let content_type = header("content-type").unwrap_or_default();
    let lower = content_type.to_ascii_lowercase();
    let length = upstream.content_length();
    let maybe_playlist = lower.contains("mpegurl")
        || ((lower.is_empty() || lower.starts_with("text/")) && length.map_or(true, |n| n <= PLAYLIST_LIMIT));
    if maybe_playlist && status.is_success() && method != Method::HEAD {
        let body = match upstream.bytes().await {
            Ok(body) => body,
            Err(_) => return status_only(StatusCode::BAD_GATEWAY),
        };
        let text = String::from_utf8_lossy(&body);
        let playlist = text.trim_start().starts_with("#EXTM3U");
        let body = if playlist {
            Body::from(rewrite_playlist(&text, gate.app.port, &gate.origin))
        } else {
            Body::from(body)
        };
        let kind = if content_type.is_empty() {
            "application/octet-stream".to_string()
        } else if playlist {
            content_type
        } else {
            segment_type(&gate.app, content_type)
        };
        return cors(Response::builder().status(status)).header("Content-Type", kind).header("Cache-Control", "no-cache").body(body).unwrap();
    }
    let mut builder = cors(Response::builder().status(status));
    for name in ["content-type", "content-length", "content-range", "accept-ranges"] {
        if let Some(value) = header(name) {
            let value = if name == "content-type" { segment_type(&gate.app, value) } else { value };
            builder = builder.header(name, value);
        }
    }
    if method == Method::HEAD {
        return builder.body(Body::empty()).unwrap();
    }
    builder.body(Body::from_stream(upstream.bytes_stream().map_err(std::io::Error::other))).unwrap()
}

/// The player's source as the receiver can read it: its local path under the gateway, a remote address through the
/// stream proxy first. None for one it cannot (blob:, file:).
fn receiver_url(app: &App, origin: &str, src: &str) -> Option<String> {
    let local = format!("http://127.0.0.1:{}/", app.port);
    if let Some(rest) = src.strip_prefix(&local) {
        return Some(format!("{origin}/{rest}"));
    }
    let lower = src.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        if crate::stream::is_lan(src) {
            // A LAN source (not proxied): the TV on the same Wi-Fi reads it directly.
            return Some(src.to_string());
        }
        let wrapped = app.streams.wrap_url(src, Map::new(), app.port);
        return wrapped.strip_prefix(&local).map(|rest| format!("{origin}/{rest}"));
    }
    None
}

/// The Cast receiver's segment formats for a playlist (HlsSegmentFormat for the audio, HlsVideoSegmentFormat): the
/// receiver takes a separate audio rendition for packed AAC unless told, and FlixCloud's is MPEG-TS.
fn segment_formats(master: &str, variant: &str) -> (&'static str, &'static str) {
    let fmp4 = variant.contains("#EXT-X-MAP");
    let separate_audio = master.lines().any(|l| l.starts_with("#EXT-X-MEDIA:") && l.contains("TYPE=AUDIO") && l.contains("URI="));
    match (fmp4, separate_audio) {
        (true, _) => ("fmp4", "fmp4"),
        (false, true) => ("ts_aac", "mpeg2_ts"),
        (false, false) => ("ts", "mpeg2_ts"),
    }
}

/// The first variant's address in a master playlist (the playlist itself when it is a media playlist).
fn first_variant(master: &str) -> Option<&str> {
    let mut lines = master.lines().map(str::trim);
    while let Some(line) = lines.next() {
        if line.starts_with("#EXT-X-STREAM-INF") {
            return lines.find(|l| !l.is_empty() && !l.starts_with('#'));
        }
    }
    None
}

async fn probe_hls(app: &App, local: &str) -> (&'static str, &'static str) {
    let client = crate::server::local_client();
    let read = |url: String| {
        // The app server's token: /__lilac_stream needs it.
        let request = app.local_auth(client.get(&url), &url).timeout(Duration::from_secs(20));
        async move { request.send().await.ok()?.text().await.ok() }
    };
    let Some(master) = read(local.to_string()).await else { return ("ts", "mpeg2_ts") };
    let variant = match first_variant(&master) {
        Some(address) => {
            let address = url::Url::parse(local).ok().and_then(|base| base.join(address).ok()).map(|u| u.to_string()).unwrap_or_default();
            read(address).await.unwrap_or_default()
        }
        None => master.clone(),
    };
    segment_formats(&master, &variant)
}

/// A progressive file's type by its extension (a downloaded episode may be .mkv or .ts as well as .mp4).
fn file_type(decoded_url: &str) -> &'static str {
    let path = match decoded_url.split_once("path=") {
        Some((_, file)) => file.split('&').next().unwrap_or(file),
        None => decoded_url.split(['?', '#']).next().unwrap_or(""),
    };
    match crate::files::mime_for(path) {
        kind if kind.starts_with("video/") => kind,
        _ => "video/mp4",
    }
}

/// cast:state, cast:choose, cast:control: the Kotlin Cast layer's answer as it is.
pub async fn native(app: &App, endpoint: &str, request: Option<&Value>) -> Answer {
    let payload = request.cloned().filter(Value::is_object).unwrap_or_else(|| json!({}));
    let answer = app.bridge.post(endpoint, payload, Duration::from_secs(15)).await?;
    match answer.get("error").and_then(Value::as_str) {
        Some(error) => Err(error.to_string()),
        None => Ok(answer),
    }
}

/// POST /__lilac_cast_event from CastManager.kt: sent to the page as `cast:event`. The session's end closes the gateway.
pub fn native_event(app: &App, raw: &[u8]) {
    let Ok(event) = serde_json::from_slice::<Value>(raw) else { return };
    if event.get("type").and_then(Value::as_str) == Some("ended") {
        let _ = stop(app);
    }
    app.send("cast:event", &event);
}

/// cast:load {src, hls, title, subtitle, position, rate, poster}: the episode playing sent to the Cast device from its
/// position (the device chooser first when none is connected).
pub async fn load(app: &Arc<App>, request: Option<&Value>) -> Answer {
    let request = request.and_then(Value::as_object).cloned().unwrap_or_default();
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let src = text("src");
    if src.is_empty() {
        return Err("재생 중인 영상이 없습니다.".into());
    }
    let origin = ensure(app)?;
    app.ipc.cast.hits.store(0, std::sync::atomic::Ordering::Relaxed);
    app.ipc.cast.recent.lock().clear();
    app.ipc.cast.ts_segments.store(false, std::sync::atomic::Ordering::Relaxed);
    let url = receiver_url(app, &origin, &src).ok_or_else(|| "이 영상은 TV로 보낼 수 없습니다.".to_string())?;
    let decoded = percent_encoding::percent_decode_str(&url).decode_utf8_lossy().to_ascii_lowercase();
    let hls = request.get("hls").is_some_and(truthy) || decoded.contains(".m3u8") || decoded.contains("/__flix/");
    let hid = url::Url::parse(&url).ok().and_then(|u| u.query_pairs().find(|(k, _)| k == "h").map(|(_, v)| v.into_owned()));
    app.streams.headers.lock().set_cast(Some(hid.unwrap_or_default()));
    let mut payload = json!({
        "url": url,
        "src": src,
        "contentType": if hls { "application/x-mpegurl" } else { file_type(&decoded) },
        "title": text("title"),
        "subtitle": text("subtitle"),
        "poster": text("poster"),
        "position": request.get("position").and_then(Value::as_f64).unwrap_or(0.0).max(0.0),
        "rate": request.get("rate").and_then(Value::as_f64).unwrap_or(1.0),
        "refresh": request.get("refresh").is_some_and(truthy),
    });
    if let Some(subtitle) = keep_subtitle(app, &origin, request.get("subtitle")) {
        payload["subtitle"] = subtitle;
    }
    if hls {
        let local = receiver_url(app, &format!("http://127.0.0.1:{}", app.port), &src).unwrap_or_default();
        let (audio, video) = probe_hls(app, &local).await;
        log::info!("[cast] HLS segments: audio={audio} video={video}");
        app.ipc.cast.ts_segments.store(video == "mpeg2_ts", std::sync::atomic::Ordering::Relaxed);
        payload["hlsSegmentFormat"] = json!(audio);
        payload["hlsVideoSegmentFormat"] = json!(video);
    }
    let native = app.bridge.post("/cast/load", payload, Duration::from_secs(20)).await?;
    if let Some(error) = native.get("error").and_then(Value::as_str) {
        return Err(error.to_string());
    }
    Ok(json!({ "url": url, "native": native }))
}

/// cast:stop: the gateway closed (the receiver keeps what it has buffered).
pub fn stop(app: &App) -> Answer {
    if let Some(running) = app.ipc.cast.running.lock().take() {
        let _ = running.stop.send(());
    }
    app.streams.headers.lock().set_cast(None);
    Ok(Value::Bool(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_address_skips_vpn() {
        let ip = |s: &str| s.parse::<std::net::Ipv4Addr>().unwrap();
        let list = vec![("rmnet_data2".to_string(), ip("10.14.165.72")), ("tun0".into(), ip("10.0.0.50")), ("wlan0".into(), ip("192.168.55.116"))];
        assert_eq!(pick_lan(&list), Some(ip("192.168.55.116")));
        assert_eq!(pick_lan(&[("tun0".into(), ip("10.0.0.50")), ("rmnet_data2".into(), ip("10.14.165.72"))]), None);
        assert_eq!(pick_lan(&[("br0".into(), ip("192.168.1.5"))]), Some(ip("192.168.1.5")));
    }

    #[test]
    fn playlist_addresses_become_the_gateway() {
        let text = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"http://127.0.0.1:38917/__lilac_stream?url=k&h=1\"\nhttp://127.0.0.1:38917/__lilac_stream?url=a.ts\nhttp://127.0.0.1:38918/x";
        let out = rewrite_playlist(text, 38917, "http://192.168.0.5:4000/c/ab");
        assert!(out.contains("URI=\"http://192.168.0.5:4000/c/ab/__lilac_stream?url=k&h=1\""));
        assert!(out.contains("\nhttp://192.168.0.5:4000/c/ab/__lilac_stream?url=a.ts\n"));
        assert!(out.ends_with("http://127.0.0.1:38918/x"));
    }

    #[test]
    fn only_player_paths_and_downloads_pass() {
        let dir = std::env::temp_dir().join(format!("lilac-cast-{}", token()));
        let downloads = dir.join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        std::fs::write(downloads.join("ep.mp4"), b"x").unwrap();
        std::fs::write(dir.join("secret.json"), b"x").unwrap();
        let app = App::test_app(38917, downloads.clone());
        assert!(allowed(&app, "__lilac_stream", "url=x"));
        assert!(allowed(&app, "__flix/abc/index.m3u8", ""));
        let file = |p: &Path| format!("path={}", crate::files::encode_component(&p.to_string_lossy()));
        assert!(allowed(&app, "__lilac_file", &file(&downloads.join("ep.mp4"))));
        assert!(!allowed(&app, "__lilac_file", &file(&dir.join("secret.json"))));
        assert!(!allowed(&app, "__lilac_file", &file(&downloads.join("../secret.json"))));
        assert!(!allowed(&app, "__lilac_ipc/cast:poc", ""));
        assert!(!allowed(&app, "__lilac_storage.js", ""));
        assert!(!allowed(&app, "index.html", ""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn subtitle_is_served_by_revision() {
        let app = App::test_app(38917, std::env::temp_dir());
        let origin = "http://192.168.0.5:4000/c/ab";
        assert!(keep_subtitle(&app, origin, Some(&json!({ "vtt": "not a subtitle" }))).is_none());
        let first = keep_subtitle(&app, origin, Some(&json!({ "vtt": "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n하나\n", "label": "Kairan" }))).unwrap();
        assert_eq!(first["url"], format!("{origin}/sub/1.vtt"));
        assert_eq!(first["enabled"], true);
        let second = keep_subtitle(&app, origin, Some(&json!({ "vtt": "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n둘\n", "enabled": false }))).unwrap();
        assert_eq!(second["url"], format!("{origin}/sub/2.vtt"));
        assert_eq!(second["enabled"], false);
        assert_eq!(handle(gate(app.clone()), request("GET", "/c/ab/sub/1.vtt")).await.status(), StatusCode::NOT_FOUND);
        let served = handle(gate(app.clone()), request("GET", "/c/ab/sub/2.vtt")).await;
        assert_eq!(served.headers().get("content-type").unwrap(), "text/vtt; charset=utf-8");
        let body = axum::body::to_bytes(served.into_body(), 1024).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("둘"));
        assert_eq!(handle(gate(app.clone()), request("GET", "/c/zz/sub/2.vtt")).await.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn file_types() {
        assert_eq!(file_type("http://x/c/t/__lilac_file?path=/sdcard/downloads/ep 1.mkv"), "video/x-matroska");
        assert_eq!(file_type("http://x/c/t/__lilac_fs/sdcard/downloads/ep.ts"), "video/mp2t");
        assert_eq!(file_type("http://x/c/t/__lilac_stream?url=https://cdn/v.mp4&h=3"), "video/mp4");
        assert_eq!(file_type("http://x/c/t/__lilac_stream?url=https://cdn/video&h=3"), "video/mp4");
    }

    fn gate(app: Arc<App>) -> State<Arc<Gate>> {
        State(Arc::new(Gate { app, token: "ab".into(), origin: "http://192.168.0.5:4000/c/ab".into(), client: crate::server::local_client() }))
    }

    fn request(method: &str, uri: &str) -> Request {
        axum::http::Request::builder().method(method).uri(uri).body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn gateway_refuses_other_paths_and_tokens() {
        let app = App::test_app(38917, std::env::temp_dir());
        for uri in ["/c/zz/__lilac_stream?url=x", "/__lilac_stream?url=x", "/c/ab/index.html", "/c/ab/__lilac_ipc/cast:load", "/c/ab/__lilac_storage.js"] {
            assert_eq!(handle(gate(app.clone()), request("GET", uri)).await.status(), StatusCode::FORBIDDEN, "{uri}");
        }
        assert_eq!(handle(gate(app.clone()), request("POST", "/c/ab/__lilac_stream?url=x")).await.status(), StatusCode::METHOD_NOT_ALLOWED);
        let preflight = handle(gate(app.clone()), request("OPTIONS", "/c/ab/__lilac_stream")).await;
        assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
        assert_eq!(preflight.headers().get("access-control-allow-origin").unwrap(), "*");
    }

    #[test]
    fn segment_types_follow_the_probe() {
        let app = App::test_app(38917, std::env::temp_dir());
        assert_eq!(segment_type(&app, "video/mp4".into()), "video/mp4");
        assert_eq!(segment_type(&app, "text/vnd.trolltech.linguist;charset=utf-8".into()), "video/mp2t");
        app.ipc.cast.ts_segments.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(segment_type(&app, "video/mp4".into()), "video/mp2t");
        assert_eq!(segment_type(&app, "image/png".into()), "video/mp2t");
        assert_eq!(segment_type(&app, "application/octet-stream".into()), "application/octet-stream");
    }

    #[test]
    fn native_events_reach_the_page() {
        let app = App::test_app(38917, std::env::temp_dir());
        let mut page = app.events.subscribe();
        native_event(&app, br#"{"type":"progress","position":12.5,"duration":1420}"#);
        native_event(&app, b"not json");
        native_event(&app, br#"{"type":"ended"}"#);
        let first = page.try_recv().unwrap();
        assert!(first.contains("cast:event") && first.contains("\"position\":12.5"));
        assert!(page.try_recv().unwrap().contains("\"ended\""));
        assert!(page.try_recv().is_err());
    }

    #[test]
    fn hls_segment_formats() {
        let separate = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",URI=\"http://x/a.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=5000000,AUDIO=\"audio\"\nhttp://x/v.m3u8\n";
        let ts = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:6,\nseg-0.webp\n";
        let fmp4 = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:6,\nseg-0.m4s\n";
        assert_eq!(first_variant(separate), Some("http://x/v.m3u8"));
        assert_eq!(first_variant(ts), None);
        assert_eq!(segment_formats(separate, ts), ("ts_aac", "mpeg2_ts"));
        assert_eq!(segment_formats(ts, ts), ("ts", "mpeg2_ts"));
        assert_eq!(segment_formats(separate, fmp4), ("fmp4", "fmp4"));
    }

    #[test]
    fn receiver_urls() {
        let app = App::test_app(38917, std::env::temp_dir());
        let origin = "http://192.168.0.5:4000/c/ab";
        assert_eq!(receiver_url(&app, origin, "http://127.0.0.1:38917/__lilac_stream?url=x&h=2").unwrap(), format!("{origin}/__lilac_stream?url=x&h=2"));
        assert!(receiver_url(&app, origin, "https://cdn.example/a.m3u8").unwrap().starts_with(&format!("{origin}/__lilac_stream?url=https%3A%2F%2Fcdn.example")));
        assert!(receiver_url(&app, origin, "blob:http://127.0.0.1:38917/1").is_none());
    }
}
