//! The local FlixCloud proxy (flix-proxy.cjs), served by this server at /__flix/<session>/<base64url address>.
//! FlixCloud's playlists come XORed with the player's key (window.__pk, base64), its segments wrapped in a fake
//! RIFF/WEBP or PNG header and XORed with a fixed key. Playlists are rewritten to come back here; segments are fetched
//! whole, hedged only when one stalls, with the next few fetched ahead (see fetch_hedged).

use crate::server::App;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Response, StatusCode};
use bytes::Bytes;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use futures_util::stream::{FuturesUnordered, StreamExt};
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

/// FlixCloud's CDN (Cloudflare) blocks an address for many minutes (error 1015) once it asks too often, so each
/// segment is one request and only a few are fetched ahead.
const AHEAD: usize = 2;
const KEEP: usize = 16;
const STALL: Duration = Duration::from_millis(3000);
/// A Retry-After longer than this is a block: asks fail at once with BLOCKED instead of waiting it out.
const LONG_LIMIT: Duration = Duration::from_secs(60);
const BLOCKED: &str = "영상 서버(FlixCloud)가 이 기기의 요청을 일시적으로 막았습니다";
/// After a 429 (too many requests) no ask goes out until the CDN's Retry-After (else LIMIT_WAIT) has passed, and an
/// ask turned away so is asked again (at most LIMIT_TRIES times) instead of counting toward the three hedged asks.
const LIMIT_WAIT: Duration = Duration::from_millis(2000);
const LIMIT_TRIES: usize = 6;
static LIMITED_UNTIL: Mutex<Option<tokio::time::Instant>> = Mutex::new(None);
/// Sessions kept by last use (a request moves its session to the end).
const MAX_SESSIONS: usize = 64;
const SEGMENT_KEY: [u8; 16] = [157, 42, 241, 71, 179, 142, 92, 112, 166, 25, 228, 59, 216, 98, 15, 197];

/// An answer from the CDN: status, content type, Content-Range and body.
#[derive(Clone)]
pub struct Fetched {
    pub status: u16,
    pub content_type: String,
    pub content_range: String,
    pub body: Bytes,
}

impl Fetched {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

type Job = Shared<BoxFuture<'static, Result<Fetched, String>>>;

struct Session {
    pk: String,
    headers: Map<String, Value>,
    video: Option<String>,
    audio: Option<String>,
    /// Each segment's place in its playlist, for fetching the ones after it ahead.
    order: Mutex<HashMap<String, (Arc<Vec<String>>, usize)>>,
    /// Segments under an AES-128 key: passed through as they are.
    encrypted: Mutex<HashSet<String>>,
    /// The player's requests for segments now.
    active: AtomicI64,
}

#[derive(Default)]
pub struct State {
    sessions: Mutex<IndexMap<String, Arc<Session>>>,
    ahead: Mutex<IndexMap<String, Job>>,
    primed: Mutex<HashMap<String, Job>>,
    /// Playlists read ahead (x-lilac-hold), by address: (session, answer).
    held: Mutex<HashMap<String, (String, Fetched)>>,
}

fn state(app: &App) -> &State {
    &app.ipc.play.flix
}

// --- Encoding ------------------------------------------------------------------------------------------------------

fn encode(value: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.as_bytes())
}

/// Buffer.from(text, 'base64') / 'base64url': both alphabets, anything else skipped, up to the first '='.
pub fn lenient_base64(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

fn kind(url: &str) -> &'static str {
    let path = url::Url::parse(url).map(|u| u.path().to_ascii_lowercase()).unwrap_or_default();
    if path.ends_with(".m3u8") {
        "m3u8"
    } else if path.ends_with(".png") || path.ends_with(".webp") {
        "segment"
    } else {
        "other"
    }
}

fn proxy_url(port: u16, id: &str, url: &str) -> String {
    format!("http://127.0.0.1:{port}/__flix/{id}/{}", encode(url))
}

fn join(base: &str, value: &str) -> String {
    match url::Url::parse(base) {
        Ok(base) => base.join(value).map(|u| u.to_string()).unwrap_or_else(|_| value.to_string()),
        Err(_) => value.to_string(),
    }
}

/// Media playlists also note each segment's place, so the segments after the one asked for can be fetched ahead.
fn rewrite(app: &App, text: &str, base: &str, id: &str, port: u16) -> String {
    static URI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)URI="([^"]+)""#).unwrap());
    static AES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|,)METHOD=AES-128(?:,|$)").unwrap());
    let data = state(app).sessions.lock().unwrap().get(id).cloned();
    let mut list = Vec::new();
    let mut aes128 = false;
    let lines: Vec<String> = text
        .split('\n')
        .map(|raw| raw.strip_suffix('\r').unwrap_or(raw))
        .map(|line| {
            let t = line.trim();
            if t.is_empty() {
                return line.to_string();
            }
            if t.starts_with('#') {
                if let Some(rest) = t.strip_prefix("#EXT-X-KEY:") {
                    aes128 = AES.is_match(rest);
                }
                return URI.replace_all(line, |c: &regex::Captures| format!("URI=\"{}\"", proxy_url(port, id, &join(base, &c[1])))).into_owned();
            }
            let url = join(base, t);
            list.push(url.clone());
            if let Some(data) = &data {
                let mut encrypted = data.encrypted.lock().unwrap();
                if aes128 {
                    encrypted.insert(url.clone());
                } else {
                    encrypted.remove(&url);
                }
            }
            proxy_url(port, id, &url)
        })
        .collect();
    if let Some(data) = data {
        let list = Arc::new(list);
        let mut order = data.order.lock().unwrap();
        for (index, url) in list.iter().enumerate() {
            order.insert(url.clone(), (list.clone(), index));
        }
    }
    lines.join("\n")
}

fn decode_manifest(app: &App, body: &[u8], pk: &str, url: &str, id: &str) -> Result<Vec<u8>, String> {
    let latin1: String = body.iter().map(|&b| b as char).collect();
    let mut text = latin1.trim().to_string();
    if !text.starts_with("#EXTM3U") {
        let encrypted = lenient_base64(&text);
        let key = lenient_base64(pk.trim());
        if key.is_empty() {
            return Err("FlixCloud 키가 비어 있습니다.".into());
        }
        let plain: Vec<u8> = encrypted.iter().enumerate().map(|(i, b)| b ^ key[i % key.len()]).collect();
        text = String::from_utf8_lossy(&plain).trim().to_string();
        if !text.starts_with("#EXTM3U") {
            return Err("FlixCloud 재생목록 복호화에 실패했습니다.".into());
        }
    }
    Ok(rewrite(app, &text, url, id, app.port).into_bytes())
}

pub fn decode_segment(body: &[u8]) -> Vec<u8> {
    let mut payload = if body.len() >= 12 && &body[0..4] == b"RIFF" && &body[8..12] == b"WEBP" {
        body[12..].to_vec()
    } else if body.len() >= 8 && body[0..8] == [137, 80, 78, 71, 13, 10, 26, 10] {
        body[8..].to_vec()
    } else {
        return body.to_vec();
    };
    if payload.is_empty() || payload[0] == 71 {
        return payload;
    }
    for (i, byte) in payload.iter_mut().enumerate() {
        *byte ^= SEGMENT_KEY[i % SEGMENT_KEY.len()];
    }
    payload
}

/// A decoded media segment must be MPEG-TS (0x47 sync every 188 bytes) or fragmented MP4.
pub fn is_media(body: &[u8]) -> bool {
    if body.first() == Some(&0x47) && (body.len() <= 188 || body[188] == 0x47) {
        return true;
    }
    body.len() >= 8 && [b"ftyp", b"styp", b"moof", b"sidx", b"emsg"].iter().any(|name| &body[4..8] == *name)
}

/// Some CDNs wrap segments in other fake image headers; where the TS stream starts.
pub fn find_ts(body: &[u8]) -> Option<&[u8]> {
    let limit = (body.len() as i64 - 376).min(4096);
    (1..limit.max(1) as usize).find(|&i| body[i] == 0x47 && body[i + 188] == 0x47 && body[i + 376] == 0x47).map(|i| &body[i..])
}

/// evenVideoDts (flix-proxy.cjs): the decode times of a segment's last video frames that share (nearly) one time
/// are spread over the usual frame interval, in place, so Chrome does not drop the next segment up to a keyframe.
pub fn even_video_dts(body: &mut [u8]) {
    let ts = |b: &[u8], o: usize| -> i64 {
        i64::from(b[o] & 0x0e) * 536_870_912 + i64::from(b[o + 1]) * 4_194_304 + i64::from(b[o + 2] & 0xfe) * 16_384 + i64::from(b[o + 3]) * 128 + i64::from(b[o + 4] >> 1)
    };
    struct Frame {
        at: usize,
        pts: Option<i64>,
        dts: i64,
    }
    let mut frames: Vec<Frame> = Vec::new();
    let mut o = 0;
    while o + 188 <= body.len() {
        let b = &*body;
        if b[o] == 0x47 && b[o + 1] & 0x40 != 0 {
            let mut p = o + 4;
            if b[o + 3] & 0x20 != 0 {
                p += 1 + b[o + 4] as usize;
            }
            if !(p + 19 > o + 188 || b[p] != 0 || b[p + 1] != 0 || b[p + 2] != 1 || (b[p + 3] & 0xf0) != 0xe0 || b[p + 7] & 0x80 == 0) {
                let own = (b[p + 7] & 0xc0) == 0xc0;
                frames.push(Frame { at: if own { p + 14 } else { p + 9 }, pts: own.then(|| ts(b, p + 9)), dts: ts(b, if own { p + 14 } else { p + 9 }) });
            }
        }
        o += 188;
    }
    let mut deltas: Vec<i64> = frames.windows(2).map(|w| w[1].dts - w[0].dts).filter(|d| *d > 90 && *d < 90_000).collect();
    if deltas.is_empty() {
        return;
    }
    deltas.sort_unstable();
    let step = deltas[deltas.len() >> 1] as f64;
    let same = |a: i64, b: i64| b - a >= 0 && ((b - a) as f64) < step / 4.0;
    let mut first = frames.len() - 1;
    while first > 0 && same(frames[first - 1].dts, frames[first].dts) {
        first -= 1;
    }
    let base = frames[first].dts as f64;
    let gap = step / (frames.len() - first) as f64;
    let shown: Vec<i64> = frames.iter().map(|f| f.pts.unwrap_or(f.dts)).collect();
    for k in first + 1..frames.len() {
        let dts = (base + gap * (k - first) as f64 + 0.5).floor() as i64;
        let before = shown.iter().copied().filter(|time| *time > frames[k].dts).min();
        match frames[k].pts {
            Some(pts) if dts > pts => continue,
            None if before.is_some_and(|before| dts >= before) => continue,
            _ => {}
        }
        let at = frames[k].at;
        body[at] = (body[at] & 0xf0) | ((((dts / 1_073_741_824) & 7) as u8) << 1) | 1;
        body[at + 1] = ((dts / 4_194_304) & 0xff) as u8;
        body[at + 2] = ((((dts / 32_768) & 0x7f) as u8) << 1) | 1;
        body[at + 3] = ((dts / 128) & 0xff) as u8;
        body[at + 4] = (((dts & 0x7f) as u8) << 1) | 1;
    }
}

// --- Fetching ------------------------------------------------------------------------------------------------------

/// One ask's wait: the first time nothing has come for STALL, the next ask goes out (once per ask).
async fn watched<F: std::future::Future>(future: F, stall: Duration, stalled: &mut bool, launch: &tokio::sync::mpsc::UnboundedSender<()>) -> F::Output {
    let mut future = std::pin::pin!(future);
    if !*stalled {
        match tokio::time::timeout(stall, &mut future).await {
            Ok(value) => return value,
            Err(_) => {
                *stalled = true;
                let _ = launch.send(());
            }
        }
    }
    future.await
}

fn limited_until() -> Option<tokio::time::Instant> {
    LIMITED_UNTIL.lock().unwrap().filter(|until| *until > tokio::time::Instant::now())
}

fn note_limited(retry_after: Option<Duration>) {
    let until = tokio::time::Instant::now() + retry_after.unwrap_or(LIMIT_WAIT).clamp(Duration::from_secs(1), Duration::from_secs(3600));
    let mut current = LIMITED_UNTIL.lock().unwrap();
    if current.map_or(true, |current| current < until) {
        *current = Some(until);
    }
}

fn is_limited(error: &str) -> bool {
    error.ends_with("(429).")
}

pub fn is_blocked(error: &str) -> bool {
    error.starts_with(BLOCKED)
}

fn blocked_error(left: Duration) -> String {
    format!("{BLOCKED}. 약 {}분 뒤 다시 시도하거나 다른 콘텐츠 소스로 재생해 주세요.", left.as_secs().div_ceil(60).max(1))
}

/// One request for bytes start..=end of target; end u64::MAX asks for the whole file (no Range header).
async fn ask(client: reqwest::Client, target: String, headers: Vec<(String, String)>, start: u64, end: u64, stall: Duration, launch: tokio::sync::mpsc::UnboundedSender<()>) -> Result<Fetched, String> {
    while let Some(until) = limited_until() {
        let left = until - tokio::time::Instant::now();
        if left > LONG_LIMIT {
            return Err(blocked_error(left));
        }
        tokio::time::sleep_until(until).await;
    }
    let mut stalled = false;
    let mut request = client.get(&target);
    for (key, value) in &headers {
        request = request.header(key.as_str(), value.as_str());
    }
    if end != u64::MAX {
        request = request.header("range", format!("bytes={start}-{end}"));
    }
    let mut response = watched(request.send(), stall, &mut stalled, &launch).await.map_err(|_| "fetch failed".to_string())?;
    let status = response.status().as_u16();
    let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if status == 429 {
        let retry_after = header("retry-after");
        let wait = retry_after.trim().parse::<u64>().ok().map(Duration::from_secs);
        note_limited(wait);
        let host = url::Url::parse(&target).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
        let body = response.bytes().await.map(|b| String::from_utf8_lossy(&b[..b.len().min(200)]).into_owned()).unwrap_or_default();
        log::warn!("[flix] 429 from CDN {host} retry-after={retry_after:?} body={body:?}");
        if let Some(wait) = wait.filter(|wait| *wait > LONG_LIMIT) {
            return Err(blocked_error(wait));
        }
        return Err(format!("영상 조각을 받지 못했습니다 ({status})."));
    }
    let (content_type, content_range) = (header("content-type"), header("content-range"));
    let mut body = Vec::new();
    while let Some(chunk) = watched(response.chunk(), stall, &mut stalled, &launch).await.map_err(|_| "fetch failed".to_string())? {
        body.extend_from_slice(&chunk);
    }
    let good = if start > 0 { status == 206 && body.len() as u64 == end - start + 1 } else { (200..300).contains(&status) };
    if !good {
        return Err(format!("영상 조각을 받지 못했습니다 ({status})."));
    }
    Ok(Fetched { status, content_type, content_range, body: Bytes::from(body) })
}

/// One range, asked for up to three times; the first good answer is used and the rest are stopped. Another ask goes
/// out when one fails or when one has had nothing for STALL.
pub async fn fetch_hedged(client: &reqwest::Client, target: &str, headers: &[(String, String)], start: u64, end: u64) -> Result<Fetched, String> {
    let (launch_tx, mut launch_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let mut asks = FuturesUnordered::new();
    let mut launched = 0;
    let mut last_error;
    let launch = |asks: &mut FuturesUnordered<_>, launched: &mut usize| {
        if *launched < 3 {
            asks.push(ask(client.clone(), target.to_string(), headers.to_vec(), start, end, STALL, launch_tx.clone()));
            *launched += 1;
        }
    };
    let mut limited_tries = 0;
    launch(&mut asks, &mut launched);
    loop {
        tokio::select! {
            Some(result) = asks.next() => match result {
                Ok(fetched) => return Ok(fetched),
                Err(error) => {
                    if is_blocked(&error) {
                        return Err(error);
                    }
                    if is_limited(&error) && limited_tries < LIMIT_TRIES {
                        limited_tries += 1;
                        launched -= 1;
                    }
                    last_error = error;
                    if asks.is_empty() {
                        if launched >= 3 {
                            return Err(last_error);
                        }
                        launch(&mut asks, &mut launched);
                    }
                }
            },
            // No hedging while the CDN turns asks away: it would only add to them.
            Some(()) = launch_rx.recv() => if limited_until().is_none() { launch(&mut asks, &mut launched) },
        }
    }
}

/// A segment in one request (the CDN counts requests, so it is not split into ranges).
async fn fetch_whole(client: reqwest::Client, target: String, headers: Vec<(String, String)>) -> Result<Fetched, String> {
    fetch_hedged(&client, &target, &headers, 0, u64::MAX).await
}

/// A fetch started now and run to its end whether or not anyone waits for it (as a promise).
fn spawn_job(client: reqwest::Client, target: String, headers: Vec<(String, String)>) -> Job {
    let handle = tokio::spawn(fetch_whole(client, target, headers));
    async move { handle.await.unwrap_or_else(|error| Err(error.to_string())) }.boxed().shared()
}

/// A segment already on the way (fetched ahead, or held for the next episode) is not fetched again.
async fn fetch_segment(app: &App, target: &str, headers: &[(String, String)]) -> Result<Fetched, String> {
    let st = state(app);
    let job = {
        let mut ahead = st.ahead.lock().unwrap();
        match ahead.get(target).cloned().or_else(|| st.primed.lock().unwrap().get(target).cloned()) {
            Some(job) => job,
            None => {
                let job = spawn_job(app.web.clone(), target.to_string(), headers.to_vec());
                ahead.insert(target.to_string(), job.clone());
                job
            }
        }
    };
    let result = job.await;
    st.ahead.lock().unwrap().shift_remove(target);
    st.primed.lock().unwrap().remove(target);
    result
}

/// While one segment plays, the next ones are already on the way.
fn fetch_ahead(app: &App, data: &Session, target: &str, headers: &[(String, String)]) {
    let Some((list, index)) = data.order.lock().unwrap().get(target).cloned() else { return };
    let mut ahead = state(app).ahead.lock().unwrap();
    for url in list.iter().skip(index + 1).take(AHEAD) {
        if ahead.contains_key(url) {
            continue;
        }
        ahead.insert(url.clone(), spawn_job(app.web.clone(), url.clone(), headers.to_vec()));
    }
    while ahead.len() > KEEP {
        ahead.shift_remove_index(0);
    }
}

fn request_headers(data: &Session) -> Vec<(String, String)> {
    data.headers
        .iter()
        .filter(|(k, _)| ["user-agent", "referer", "origin", "cookie", "accept", "accept-language"].contains(&k.to_ascii_lowercase().as_str()))
        .filter_map(|(k, v)| crate::stream::value_text(v).filter(|v| !v.is_empty()).map(|v| (k.clone(), v)))
        .collect()
}

/// Whether a held playlist's address still has its token (6 h on FlixCloud).
fn token_live(target: &str) -> bool {
    let Ok(url) = url::Url::parse(target) else { return true };
    let Some(token) = url.query_pairs().find(|(k, _)| k == "token").map(|(_, v)| v.into_owned()) else { return true };
    let Some(middle) = token.split('.').nth(1) else { return true };
    let Ok(claims) = serde_json::from_slice::<Value>(&lenient_base64(middle)) else { return true };
    match claims.get("exp").filter(|exp| crate::ipc::truthy(exp)) {
        Some(exp) => crate::ipc::js_number(Some(exp)) * 1000.0 > crate::ipc::sites::now_ms(),
        None => true,
    }
}

/// The session and address of a proxy URL (path /__flix/<id>/<base64url>).
fn parts_of(path: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 3 || parts[0] != "__flix" {
        return None;
    }
    Some((parts[1].to_string(), String::from_utf8_lossy(&lenient_base64(&parts[2..].join("/"))).into_owned()))
}

/// 다음 화 미리 준비: the first segments of the next episode, fetched now and held until it plays.
pub fn prime(app: &App, urls: &[String]) -> usize {
    let st = state(app);
    let mut primed = st.primed.lock().unwrap();
    primed.clear();
    let mut kept = HashSet::new();
    for url in urls {
        let Ok(parsed) = url::Url::parse(url) else { continue };
        let Some((id, target)) = parts_of(parsed.path()) else { continue };
        let Some(data) = st.sessions.lock().unwrap().get(&id).cloned() else { continue };
        kept.insert(id);
        if primed.contains_key(&target) || kind(&target) != "segment" {
            continue;
        }
        let job = spawn_job(app.web.clone(), target.clone(), request_headers(&data));
        primed.insert(target, job);
    }
    st.held.lock().unwrap().retain(|_, (session, _)| kept.contains(session));
    primed.len()
}

fn add_session(app: &App, data: Session) -> String {
    let id = format!("{:016x}{:016x}", crate::ipc::subfile::random_u64(), crate::ipc::subfile::random_u64());
    let mut sessions = state(app).sessions.lock().unwrap();
    sessions.insert(id.clone(), Arc::new(data));
    while sessions.len() > MAX_SESSIONS {
        sessions.shift_remove_index(0);
    }
    id
}

fn session(pk: &str, headers: Map<String, Value>, video: Option<String>, audio: Option<String>) -> Session {
    Session { pk: pk.to_string(), headers, video, audio, order: Mutex::default(), encrypted: Mutex::default(), active: AtomicI64::new(0) }
}

pub fn create_url(app: &App, url: &str, pk: &str, headers: Map<String, Value>) -> String {
    let id = add_session(app, session(pk, headers, None, None));
    proxy_url(app.port, &id, url)
}

pub fn create_av_url(app: &App, video: &str, audio: &str, pk: &str, headers: Map<String, Value>) -> String {
    let id = add_session(app, session(pk, headers, Some(video.to_string()), Some(audio.to_string())));
    format!("http://127.0.0.1:{}/__flix/{id}/master.m3u8", app.port)
}

// --- Serving -------------------------------------------------------------------------------------------------------

fn plain(status: StatusCode) -> Response<Body> {
    Response::builder().status(status).body(Body::empty()).unwrap()
}

pub async fn handle(app: &Arc<App>, method: &Method, headers: &HeaderMap, path: &str, query: &str) -> Response<Body> {
    match serve(app, method, headers, path, query).await {
        Ok(response) => response,
        Err(error) => {
            // 429 for a block: the player (hls.js) does not ask again on a 4xx and shows the block instead.
            let status = if is_blocked(&error) { StatusCode::TOO_MANY_REQUESTS } else { StatusCode::BAD_GATEWAY };
            let body = format!("FLIX_DECODE_FAILED: {error}");
            Response::builder().status(status).header("content-type", "text/plain; charset=utf-8").header("content-length", body.len()).body(Body::from(body)).unwrap()
        }
    }
}

struct Active<'a>(&'a AtomicI64);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn serve(app: &Arc<App>, method: &Method, request: &HeaderMap, path: &str, query: &str) -> Result<Response<Body>, String> {
    let st = state(app);
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 3 || parts[0] != "__flix" {
        return Ok(plain(StatusCode::NOT_FOUND));
    }
    let id = parts[1].to_string();
    let data = {
        let mut sessions = st.sessions.lock().unwrap();
        let Some(data) = sessions.shift_remove(&id) else { return Ok(plain(StatusCode::GONE)) };
        sessions.insert(id.clone(), data.clone());
        data
    };
    if parts[2] == "master.m3u8" {
        if let (Some(video), Some(audio)) = (&data.video, &data.audio) {
            let body = format!(
                "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"Default\",DEFAULT=YES,AUTOSELECT=YES,URI=\"{}\"\n#EXT-X-STREAM-INF:BANDWIDTH=5000000,AUDIO=\"audio\"\n{}\n",
                proxy_url(app.port, &id, audio),
                proxy_url(app.port, &id, video)
            );
            return Ok(Response::builder()
                .header("content-type", "application/vnd.apple.mpegurl")
                .header("content-length", body.len())
                .header("access-control-allow-origin", "*")
                .header("cache-control", "no-store")
                .body(Body::from(body))
                .unwrap());
        }
    }
    let target = String::from_utf8_lossy(&lenient_base64(&parts[2..].join("/"))).into_owned();
    let headers = request_headers(&data);
    let kind = kind(&target);
    // FFmpeg (Lavf) and the seek bar preview are not the player: they fetch ahead only while the player asks nothing.
    let preview = url::form_urlencoded::parse(query.as_bytes()).any(|(k, _)| k == "lilac-preview");
    let agent = request.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or("");
    let background = preview || agent.starts_with("Lavf/");
    let _active;
    if kind == "segment" && background {
        if !preview && data.active.load(Ordering::Relaxed) == 0 {
            fetch_ahead(app, &data, &target, &headers);
        }
    } else if kind == "segment" {
        let now = data.active.fetch_add(1, Ordering::Relaxed) + 1;
        _active = Active(&data.active);
        if now <= 2 {
            fetch_ahead(app, &data, &target, &headers);
        }
    }
    let mut upstream: Option<Fetched> = None;
    let mut body: Option<Vec<u8>> = None;
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(ts|m4s|mp4|webp|png|jpe?g|gif|ico|js|css|html?)$").unwrap());
    for attempt in 0..3 {
        let fetched = if kind == "segment" {
            if attempt > 0 { fetch_whole(app.web.clone(), target.clone(), headers.clone()).await? } else { fetch_segment(app, &target, &headers).await? }
        } else {
            let hold = request.contains_key("x-lilac-hold");
            let held = if attempt == 0 && kind == "m3u8" { st.held.lock().unwrap().get(&target).map(|(_, f)| f.clone()) } else { None };
            let fetched = match held.filter(|_| token_live(&target)) {
                Some(held) => held,
                None => {
                    let mut ask = app.web.get(&target);
                    for (key, value) in &headers {
                        ask = ask.header(key.as_str(), value.as_str());
                    }
                    let response = ask.send().await.map_err(|_| "fetch failed".to_string())?;
                    let status = response.status().as_u16();
                    let content_type = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                    let raw = response.bytes().await.map_err(|_| "fetch failed".to_string())?;
                    Fetched { status, content_type, content_range: String::new(), body: raw }
                }
            };
            if kind == "m3u8" {
                if hold && fetched.ok() {
                    st.held.lock().unwrap().insert(target.clone(), (id.clone(), fetched.clone()));
                } else {
                    st.held.lock().unwrap().remove(&target);
                }
            }
            fetched
        };
        if !fetched.ok() {
            let kind = if fetched.content_type.is_empty() { "text/plain".to_string() } else { fetched.content_type.clone() };
            return Ok(Response::builder().status(fetched.status).header("content-type", kind).body(Body::from(fetched.body)).unwrap());
        }
        let raw = fetched.body.clone();
        upstream = Some(fetched);
        if kind == "m3u8" {
            body = Some(decode_manifest(app, &raw, &data.pk, &target, &id)?);
            break;
        }
        // AES-128 ciphertext is decrypted by the player with the rewritten key URI: passed through byte for byte.
        if data.encrypted.lock().unwrap().contains(&target) {
            body = Some(raw.to_vec());
            break;
        }
        let decoded = decode_segment(&raw);
        if is_media(&decoded) {
            body = Some(decoded);
            break;
        }
        if let Some(ts) = find_ts(&decoded).map(<[u8]>::to_vec).or_else(|| find_ts(&raw).map(<[u8]>::to_vec)) {
            body = Some(ts);
            break;
        }
        let pathname = url::Url::parse(&target).map(|u| u.path().to_string()).unwrap_or_default();
        if kind != "segment" && !OTHER.is_match(&pathname) {
            body = Some(raw.to_vec());
            break;
        }
    }
    let Some(mut body) = body else { return Err("영상 조각 데이터가 올바르지 않습니다.".into()) };
    if kind == "segment" && body.first() == Some(&0x47) && !data.encrypted.lock().unwrap().contains(&target) {
        even_video_dts(&mut body);
    }
    let content_type = match kind {
        "m3u8" => "application/vnd.apple.mpegurl".to_string(),
        "segment" => "video/mp4".to_string(),
        _ => upstream.map(|u| u.content_type).filter(|t| !t.is_empty()).unwrap_or_else(|| "application/octet-stream".into()),
    };
    let length = body.len();
    let builder = Response::builder()
        .header("content-type", content_type)
        .header("content-length", length)
        .header("access-control-allow-origin", "*")
        .header("cache-control", "no-store")
        .header("accept-ranges", "none");
    Ok(builder.body(if method == Method::HEAD { Body::empty() } else { Body::from(body) }).unwrap())
}

/// flixReadable: whether a proxied stream's first segment reads as media (its first 4 KB). The playlists are read with
/// x-lilac-hold, so the player's first ask takes them from here. Ok(false) only when the bytes are there and are not
/// media.
pub async fn readable(app: &App, url: &str) -> Result<bool, String> {
    let get = |address: String| async move {
        let response = app.web.get(&address).header("x-lilac-hold", "1").send().await.map_err(|_| "fetch failed".to_string())?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status().as_u16()));
        }
        response.text().await.map_err(|_| "fetch failed".to_string())
    };
    let first_entry = |text: &str| text.split('\n').map(str::trim).find(|line| !line.is_empty() && !line.starts_with('#')).map(str::to_string);
    let mut base = url.to_string();
    let mut text = get(url.to_string()).await?;
    if !text.to_ascii_lowercase().contains("#extinf") {
        let Some(variant) = first_entry(&text) else { return Ok(true) };
        base = join(url, &variant);
        text = get(base.clone()).await?;
    }
    let Some(entry) = first_entry(&text) else { return Ok(true) };
    let path = url::Url::parse(&join(&base, &entry)).map(|u| u.path().to_string()).unwrap_or_default();
    let Some((id, target)) = parts_of(&path) else { return Ok(true) };
    let Some(data) = state(app).sessions.lock().unwrap().get(&id).cloned() else { return Ok(true) };
    if kind(&target) != "segment" || data.encrypted.lock().unwrap().contains(&target) {
        return Ok(true);
    }
    let fetched = fetch_hedged(&app.web, &target, &request_headers(&data), 0, 4095).await?;
    let decoded = decode_segment(&fetched.body);
    Ok(is_media(&decoded) || find_ts(&decoded).is_some() || find_ts(&fetched.body).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_like_node() {
        assert_eq!(lenient_base64("aGVsbG8"), b"hello");
        assert_eq!(lenient_base64("aGVs\nbG8="), b"hello");
        assert_eq!(lenient_base64(&encode("https://x/y?z=1")), b"https://x/y?z=1");
    }

    #[test]
    fn segment_decoding() {
        let mut ts = vec![0x47u8; 400];
        ts[1] = 0;
        let mut wrapped = b"RIFF\0\0\0\0WEBP".to_vec();
        wrapped.extend(ts.iter().enumerate().map(|(i, b)| b ^ SEGMENT_KEY[i % 16]));
        let decoded = decode_segment(&wrapped);
        assert_eq!(decoded, ts);
        assert!(is_media(&decoded));
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        png.extend(ts.iter().enumerate().map(|(i, b)| b ^ SEGMENT_KEY[i % 16]));
        assert_eq!(decode_segment(&png), ts);
        let mut junk = vec![1u8; 10];
        junk.extend(&ts);
        assert_eq!(find_ts(&junk).map(<[u8]>::len), Some(400));
    }

    #[test]
    fn even_dts_spreads_tail_pair() {
        // Build 3 video PES packets in 188-byte TS packets: DTS 90000, 93750, 93751 (1 tick apart at end).
        let encode_ts = |dst: &mut [u8], val: i64, prefix: u8| {
            dst[0] = (prefix & 0xf0) | ((((val / 1_073_741_824) & 7) as u8) << 1) | 1;
            dst[1] = ((val / 4_194_304) & 0xff) as u8;
            dst[2] = ((((val / 32_768) & 0x7f) as u8) << 1) | 1;
            dst[3] = ((val / 128) & 0xff) as u8;
            dst[4] = (((val & 0x7f) as u8) << 1) | 1;
        };
        let read_ts = |b: &[u8]| -> i64 {
            i64::from(b[0] & 0x0e) * 536_870_912 + i64::from(b[1]) * 4_194_304 + i64::from(b[2] & 0xfe) * 16_384 + i64::from(b[3]) * 128 + i64::from(b[4] >> 1)
        };
        let packet = |pts: i64, dts: i64| {
            let mut p = vec![0u8; 188];
            p[0] = 0x47;
            p[1] = 0x40;
            p[3] = 0x10;
            p[4..8].copy_from_slice(&[0, 0, 1, 0xe0]);
            p[11] = 0xc0; // PTS + DTS
            encode_ts(&mut p[13..18], pts, 0x30);
            encode_ts(&mut p[18..23], dts, 0x10);
            p
        };
        let mut ts = Vec::new();
        ts.extend(packet(90_000, 90_000));
        ts.extend(packet(93_750, 93_750));
        ts.extend(packet(97_500, 93_751));
        even_video_dts(&mut ts);
        let d0 = read_ts(&ts[18..23]);
        let d1 = read_ts(&ts[188 + 18..188 + 23]);
        let d2 = read_ts(&ts[376 + 18..376 + 23]);
        assert_eq!(d0, 90_000);
        assert_eq!(d1, 93_750);
        assert_eq!(d2, 95_625); // 93750 + 3750 / 2
    }

    #[tokio::test]
    async fn proxy_manifest_segment_hold_prime_readable() {
        use axum::extract::Request as AxumRequest;
        use base64::Engine;
        use std::sync::atomic::AtomicUsize;

        // Build a 300KB fake TS segment wrapped in WEBP + XOR.
        let mut clear_ts = vec![0x22u8; 188 * 1600]; // 300,800 bytes
        for i in 0..1600 {
            clear_ts[i * 188] = 0x47;
        }
        let mut webp_seg = b"RIFF\0\0\0\0WEBP".to_vec();
        webp_seg.extend(clear_ts.iter().enumerate().map(|(i, b)| b ^ SEGMENT_KEY[i % 16]));
        let webp_seg = Arc::new(webp_seg);

        let pk_raw = b"secret-flix-key";
        let pk_b64 = base64::engine::general_purpose::STANDARD.encode(pk_raw);
        let encrypt_m3u8 = move |plain: &str| {
            let xored: Vec<u8> = plain.as_bytes().iter().enumerate().map(|(i, b)| b ^ pk_raw[i % pk_raw.len()]).collect();
            base64::engine::general_purpose::STANDARD.encode(xored)
        };

        let list_hits = Arc::new(AtomicUsize::new(0));
        let seg_hits = Arc::new(AtomicUsize::new(0));
        let cdn_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cdn_port = cdn_listener.local_addr().unwrap().port();
        let (lh, sh, seg_data) = (list_hits.clone(), seg_hits.clone(), webp_seg.clone());
        let cdn_router = axum::Router::new().fallback(move |req: AxumRequest| {
            let (lh, sh, seg_data) = (lh.clone(), sh.clone(), seg_data.clone());
            async move {
                let path = req.uri().path().to_string();
                if path == "/media.m3u8" {
                    lh.fetch_add(1, Ordering::Relaxed);
                    let plain = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6.0,\nseg0.webp\n#EXTINF:6.0,\nseg1.webp\n#EXT-X-ENDLIST\n";
                    return Response::builder().header("content-type", "text/plain").body(Body::from(encrypt_m3u8(plain))).unwrap();
                }
                if path == "/bad.webp" {
                    return Response::builder().header("content-type", "image/webp").body(Body::from("not valid media bytes at all")).unwrap();
                }
                if path == "/bad.m3u8" {
                    let plain = "#EXTM3U\n#EXTINF:6.0,\nbad.webp\n#EXT-X-ENDLIST\n";
                    return Response::builder().header("content-type", "text/plain").body(Body::from(encrypt_m3u8(plain))).unwrap();
                }
                if path == "/seg0.webp" || path == "/seg1.webp" {
                    sh.fetch_add(1, Ordering::Relaxed);
                    if let Some(range) = req.headers().get("range").and_then(|v| v.to_str().ok()) {
                        if let Some(spec) = range.strip_prefix("bytes=") {
                            let mut parts = spec.split('-');
                            let s: usize = parts.next().unwrap().parse().unwrap();
                            let e: usize = parts.next().unwrap().parse::<usize>().unwrap().min(seg_data.len() - 1);
                            let slice = seg_data[s..=e].to_vec();
                            return Response::builder()
                                .status(StatusCode::PARTIAL_CONTENT)
                                .header("content-range", format!("bytes {s}-{e}/{}", seg_data.len()))
                                .header("content-type", "image/webp")
                                .body(Body::from(slice))
                                .unwrap();
                        }
                    }
                    return Response::builder().header("content-type", "image/webp").body(Body::from(seg_data.as_ref().clone())).unwrap();
                }
                Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap()
            }
        });
        let cdn_task = tokio::spawn(async move {
            let _ = axum::serve(cdn_listener, cdn_router).await;
        });

        let app_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let app_port = app_listener.local_addr().unwrap().port();
        app_listener.set_nonblocking(true).unwrap();
        let tmp = std::env::temp_dir().join(format!("lilac-flix-test-{}", crate::ipc::subfile::random_tag()));
        let app = App::test_app(app_port, tmp);
        let app_clone = app.clone();
        let app_router = axum::Router::new().fallback(move |req: AxumRequest| {
            let app = app_clone.clone();
            async move {
                let method = req.method().clone();
                let headers = req.headers().clone();
                let path = req.uri().path().to_string();
                let query = req.uri().query().unwrap_or("").to_string();
                handle(&app, &method, &headers, &path, &query).await
            }
        });
        let app_listener = tokio::net::TcpListener::from_std(app_listener).unwrap();
        let app_task = tokio::spawn(async move {
            let _ = axum::serve(app_listener, app_router).await;
        });

        let media_url = format!("http://127.0.0.1:{cdn_port}/media.m3u8");
        let proxied = create_url(&app, &media_url, &pk_b64, Map::new());
        // 1. readable() returns true and holds the playlist (x-lilac-hold)
        assert_eq!(readable(&app, &proxied).await.unwrap(), true);
        assert_eq!(list_hits.load(Ordering::Relaxed), 1);

        // 2. stream:warm (prime) reuses held playlist (still 1 upstream playlist hit!) and primes both segments
        let warmed = crate::ipc::play::call(&app, "stream:warm", &[serde_json::json!(proxied), serde_json::json!(0)]).await.unwrap().unwrap();
        assert_eq!(warmed, serde_json::json!(2));
        assert_eq!(list_hits.load(Ordering::Relaxed), 1);

        // 3. Player fetches playlist (uses held copy, then clears hold) and fetches first segment (decoded 300,800 bytes TS)
        let list_text = app.web.get(&proxied).send().await.unwrap().text().await.unwrap();
        assert!(list_text.starts_with("#EXTM3U"));
        assert_eq!(list_hits.load(Ordering::Relaxed), 1);
        let seg_url = list_text.lines().find(|l| l.starts_with("http://")).unwrap().to_string();
        let seg_bytes = app.web.get(&seg_url).send().await.unwrap().bytes().await.unwrap();
        assert_eq!(seg_bytes.as_ref(), clear_ts.as_slice());

        // 4. create_av_url produces synthetic master.m3u8
        let av = create_av_url(&app, &media_url, &media_url, &pk_b64, Map::new());
        let av_text = app.web.get(&av).send().await.unwrap().text().await.unwrap();
        assert!(av_text.contains("#EXT-X-MEDIA:TYPE=AUDIO"));

        // 5. readable() returns false on non-media bytes
        let bad_proxied = create_url(&app, &format!("http://127.0.0.1:{cdn_port}/bad.m3u8"), &pk_b64, Map::new());
        assert_eq!(readable(&app, &bad_proxied).await.unwrap(), false);

        app_task.abort();
        cdn_task.abort();
    }
}
