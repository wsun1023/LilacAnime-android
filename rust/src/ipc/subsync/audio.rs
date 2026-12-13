//! The episode's audio for 자막 자동 싱크 (android-subtitle-sync.cjs): a file on the phone, or an HLS stream fetched
//! into one file (its audio rendition, or its smallest variant), then the speech intervals from SpeechDetector.kt
//! (/media/speech/*).

use super::{canceled, Abort};
use base64::Engine as _;
use crate::ipc::subsync::align::{self, Cue, Move, ProbCurve};
use crate::ipc::{js_number, truthy};
use crate::server::App;
use futures_util::stream::{StreamExt, TryStreamExt};
#[allow(unused_imports)]
use futures_util::FutureExt;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

pub enum Source {
    File(String),
    Url(String),
}

/// Where the player's address leads: a file on the phone, or a stream.
pub fn source_of(video: &str) -> Source {
    if video.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) {
        return Source::File(crate::files::file_url_path(video).unwrap_or_default());
    }
    if let Ok(url) = url::Url::parse(video) {
        if matches!(url.host_str(), Some("127.0.0.1" | "localhost")) {
            if let Some(rest) = url.path().strip_prefix("/__lilac_fs/") {
                let file = rest.split('/').map(|p| percent_encoding::percent_decode_str(p).decode_utf8_lossy().into_owned()).collect::<Vec<_>>().join("/");
                return Source::File(if file.starts_with('/') { file } else { format!("/{file}") });
            }
            if url.path() == "/__lilac_file" {
                return Source::File(url.query_pairs().find(|(k, _)| k == "path").map(|(_, v)| v.into_owned()).unwrap_or_default());
            }
        }
    }
    Source::Url(video.to_string())
}

fn attributes(line: &str) -> HashMap<String, String> {
    static PAIR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"([A-Z0-9-]+)=("[^"]*"|[^,]*)"#).unwrap());
    PAIR.captures_iter(line).map(|c| (c[1].to_string(), c[2].trim_start_matches('"').trim_end_matches('"').to_string())).collect()
}

fn strip_id3(body: &[u8]) -> &[u8] {
    let mut at = 0;
    while body.len() > at + 10 && &body[at..at + 3] == b"ID3" {
        at += 10 + ((usize::from(body[at + 6] & 0x7f) << 21) | (usize::from(body[at + 7] & 0x7f) << 14) | (usize::from(body[at + 8] & 0x7f) << 7) | usize::from(body[at + 9] & 0x7f));
    }
    &body[at.min(body.len())..]
}

/// A segment cut at its media (a TS or fMP4 segment may hide behind a picture's header).
pub fn media_part(body: &[u8]) -> (&[u8], &'static str) {
    if body.first() == Some(&0x47) && (body.len() <= 188 || body[188] == 0x47) {
        return (body, "ts");
    }
    if body.len() >= 8 && [b"ftyp", b"styp", b"moof", b"sidx", b"emsg", b"moov"].iter().any(|n| &body[4..8] == *n) {
        return (body, "mp4");
    }
    if body.starts_with(b"ID3") || (body.len() >= 2 && body[0] == 0xff && (body[1] & 0xf0) == 0xf0) {
        return (strip_id3(body), "aac");
    }
    let limit = (body.len() as i64 - 376).min(1 << 16);
    for i in 1..limit.max(1) as usize {
        if body[i] == 0x47 && body[i + 188] == 0x47 && body[i + 376] == 0x47 {
            return (&body[i..], "ts");
        }
    }
    for name in [b"styp", b"moof", b"ftyp"] {
        if let Some(at) = body.get(4..).and_then(|rest| rest.windows(4).position(|w| w == name)).map(|p| p + 4) {
            if at < (1 << 16) {
                return (&body[at - 4..], "mp4");
            }
        }
    }
    (body, "unknown")
}

// --- AES-128-CBC (HLS segments), without a crate -------------------------------------------------------------------

const SBOX: [u8; 256] = {
    // Generated the usual way: the multiplicative inverse in GF(2^8), then the affine map.
    let mut sbox = [0u8; 256];
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        p = p ^ (p << 1) ^ (if p & 0x80 != 0 { 0x1b } else { 0 });
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        let x = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4);
        sbox[p as usize] = x ^ 0x63;
        if p == 1 {
            break;
        }
    }
    sbox[0] = 0x63;
    sbox
};

const INV_SBOX: [u8; 256] = {
    let mut inv = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        inv[SBOX[i] as usize] = i as u8;
        i += 1;
    }
    inv
};

fn xtime(x: u8) -> u8 {
    (x << 1) ^ if x & 0x80 != 0 { 0x1b } else { 0 }
}

fn mul(mut a: u8, mut b: u8) -> u8 {
    let mut out = 0;
    while b != 0 {
        if b & 1 != 0 {
            out ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    out
}

fn expand(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut words = [[0u8; 4]; 44];
    for i in 0..4 {
        words[i].copy_from_slice(&key[i * 4..i * 4 + 4]);
    }
    let mut rcon = 1u8;
    for i in 4..44 {
        let mut temp = words[i - 1];
        if i % 4 == 0 {
            temp = [SBOX[temp[1] as usize] ^ rcon, SBOX[temp[2] as usize], SBOX[temp[3] as usize], SBOX[temp[0] as usize]];
            rcon = xtime(rcon);
        }
        for k in 0..4 {
            words[i][k] = words[i - 4][k] ^ temp[k];
        }
    }
    let mut keys = [[0u8; 16]; 11];
    for (r, key) in keys.iter_mut().enumerate() {
        for c in 0..4 {
            key[c * 4..c * 4 + 4].copy_from_slice(&words[r * 4 + c]);
        }
    }
    keys
}

fn decrypt_block(keys: &[[u8; 16]; 11], block: &mut [u8; 16]) {
    let add = |s: &mut [u8; 16], k: &[u8; 16]| s.iter_mut().zip(k).for_each(|(a, b)| *a ^= b);
    add(block, &keys[10]);
    for round in (0..10).rev() {
        // InvShiftRows (column-major state), InvSubBytes.
        let s = *block;
        for c in 0..4 {
            for r in 0..4 {
                block[c * 4 + r] = INV_SBOX[s[((c + 4 - r) % 4) * 4 + r] as usize];
            }
        }
        add(block, &keys[round]);
        if round > 0 {
            for c in 0..4 {
                let col = [block[c * 4], block[c * 4 + 1], block[c * 4 + 2], block[c * 4 + 3]];
                for r in 0..4 {
                    block[c * 4 + r] = mul(col[r], 14) ^ mul(col[(r + 1) % 4], 11) ^ mul(col[(r + 2) % 4], 13) ^ mul(col[(r + 3) % 4], 9);
                }
            }
        }
    }
}

/// AES-128-CBC with PKCS#7 padding, as crypto.createDecipheriv's update + final.
pub fn aes128_cbc_decrypt(key: &[u8], iv: &[u8; 16], data: &[u8]) -> Result<Vec<u8>, String> {
    let key: [u8; 16] = key.try_into().map_err(|_| "Invalid key length".to_string())?;
    if data.is_empty() || !data.len().is_multiple_of(16) {
        return Err("wrong final block length".into());
    }
    let keys = expand(&key);
    let mut out = Vec::with_capacity(data.len());
    let mut previous = *iv;
    for chunk in data.chunks(16) {
        let mut block: [u8; 16] = chunk.try_into().unwrap();
        decrypt_block(&keys, &mut block);
        for i in 0..16 {
            block[i] ^= previous[i];
        }
        previous.copy_from_slice(chunk);
        out.extend_from_slice(&block);
    }
    let pad = *out.last().unwrap() as usize;
    if pad == 0 || pad > 16 || out[out.len() - pad..].iter().any(|b| *b as usize != pad) {
        return Err("bad decrypt".into());
    }
    out.truncate(out.len() - pad);
    Ok(out)
}

// --- Fetching ------------------------------------------------------------------------------------------------------

async fn fetch_with(app: &App, url: &str, headers: &Map<String, Value>, abort: &Abort, range: Option<&str>) -> Result<reqwest::Response, String> {
    let mut attempt = 0;
    loop {
        let mut request = app.local_auth(app.web.get(url), url);
        for (key, value) in headers {
            if let Some(text) = crate::stream::value_text(value) {
                request = request.header(key.as_str(), text);
            }
        }
        if let Some(range) = range {
            request = request.header("Range", range);
        }
        let result = tokio::select! {
            result = request.send() => result.map_err(|_| "fetch failed".to_string()).and_then(|r| if r.status().is_success() { Ok(r) } else { Err(format!("HTTP {}", r.status().as_u16())) }),
            _ = abort.wait() => return Err(canceled()),
        };
        match result {
            Ok(response) => return Ok(response),
            Err(error) => {
                if abort.is() {
                    return Err(canceled());
                }
                if attempt >= 2 {
                    return Err(error);
                }
                tokio::time::sleep(Duration::from_millis(800 * (attempt + 1))).await;
                attempt += 1;
            }
        }
    }
}

async fn bytes_of(app: &App, url: &str, headers: &Map<String, Value>, abort: &Abort, range: Option<&str>) -> Result<Vec<u8>, String> {
    let response = fetch_with(app, url, headers, abort, range).await?;
    tokio::select! {
        body = response.bytes() => body.map(|b| b.to_vec()).map_err(|_| "fetch failed".to_string()),
        _ = abort.wait() => Err(canceled()),
    }
}

fn join(base: &str, value: &str) -> String {
    crate::ipc::sites::absolute_url(value, Some(base))
}

#[derive(Clone)]
pub struct Segment {
    uri: String,
    key: Option<(String, Option<String>, Option<String>)>,
    sequence: i64,
    range: Option<String>,
    /// Where it starts in the episode and how long it is (#EXTINF), in seconds.
    pub start: f64,
    pub duration: f64,
}

/// An HLS audio playlist (the rendition, or the smallest variant): its segments and its EXT-X-MAP.
pub struct Playlist {
    pub segments: Vec<Segment>,
    map: Option<(String, Option<String>)>,
}

/// The audio of a playlist fetched into one file; None when the address answers no playlist.
async fn fetch_hls_audio(app: &App, url: &str, headers: &Map<String, Value>, dir: &Path, status: &(dyn Fn(&str, Option<f64>) + Sync), abort: &Abort) -> Result<Option<PathBuf>, String> {
    let Some(list) = hls_playlist(app, url, headers, abort).await? else { return Ok(None) };
    let progress = |done: usize, total: usize| status("영상 음성 받는 중", Some(0.6 * done as f64 / total as f64));
    write_segments(app, &list, 0..list.segments.len(), headers, dir, "audio", &progress, abort).await.map(Some)
}

/// The playlist the address answers, down to its audio segments; None when it answers no playlist.
pub async fn hls_playlist(app: &App, url: &str, headers: &Map<String, Value>, abort: &Abort) -> Result<Option<Playlist>, String> {
    let mut response = fetch_with(app, url, headers, abort, None).await?;
    let mut list_url = response.url().to_string();
    let mut body: Vec<u8> = Vec::new();
    while body.len() < 16 {
        match response.chunk().await.map_err(|_| "fetch failed".to_string())? {
            Some(chunk) => body.extend_from_slice(&chunk),
            None => break,
        }
    }
    let head = String::from_utf8_lossy(&body).into_owned();
    if !head.strip_prefix('\u{feff}').unwrap_or(&head).trim_start().starts_with("#EXTM3U") {
        return Ok(None);
    }
    while let Some(chunk) = response.chunk().await.map_err(|_| "fetch failed".to_string())? {
        body.extend_from_slice(&chunk);
    }
    let mut text = String::from_utf8_lossy(&body).into_owned();
    static STREAM_INF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)#EXT-X-STREAM-INF").unwrap());
    static MEDIA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^#EXT-X-MEDIA:").unwrap());
    static INF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^#EXT-X-STREAM-INF:").unwrap());
    static AUDIO_CODEC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)mp4a|ac-3|ec-3|opus|mp3").unwrap());
    if STREAM_INF.is_match(&text) {
        let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
        let audio: Vec<HashMap<String, String>> = lines.iter().filter(|l| MEDIA.is_match(l)).map(|l| attributes(l)).filter(|a| a.get("TYPE").map(String::as_str) == Some("AUDIO") && a.get("URI").is_some_and(|u| !u.is_empty())).collect();
        let pick = audio.iter().find(|a| a.get("DEFAULT").is_some_and(|d| d.to_ascii_uppercase().contains("YES"))).or(audio.first());
        let next = match pick {
            Some(pick) => join(&list_url, &pick["URI"]),
            None => {
                let mut variants: Vec<(f64, String, String)> = Vec::new();
                for (i, line) in lines.iter().enumerate() {
                    if INF.is_match(line) {
                        if let Some(uri) = lines[i + 1..].iter().find(|item| !item.trim().is_empty() && !item.starts_with('#')) {
                            let a = attributes(line);
                            let bandwidth = a.get("BANDWIDTH").map(|b| js_number(Some(&json!(b)))).filter(|b| *b != 0.0 && !b.is_nan()).unwrap_or(f64::INFINITY);
                            variants.push((bandwidth, a.get("CODECS").cloned().unwrap_or_default(), uri.trim().to_string()));
                        }
                    }
                }
                let with_audio: Vec<&(f64, String, String)> = variants.iter().filter(|v| v.1.is_empty() || AUDIO_CODEC.is_match(&v.1)).collect();
                let mut pool: Vec<&(f64, String, String)> = if with_audio.is_empty() { variants.iter().collect() } else { with_audio };
                pool.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
                let chosen = pool.first().ok_or("재생 목록에서 영상을 찾지 못했습니다.")?;
                join(&list_url, &chosen.2)
            }
        };
        let media = fetch_with(app, &next, headers, abort, None).await?;
        list_url = media.url().to_string();
        text = media.text().await.map_err(|_| "fetch failed".to_string())?;
    }
    let mut segments: Vec<Segment> = Vec::new();
    let (mut key, mut map, mut sequence, mut range, mut last_end): (Option<(String, Option<String>, Option<String>)>, Option<(String, Option<String>)>, i64, Option<String>, f64) = (None, None, 0, None, 0.0);
    let (mut length, mut clock) = (0.0f64, 0.0f64);
    let starts = |line: &str, prefix: &str| line.len() >= prefix.len() && line[..prefix.len()].eq_ignore_ascii_case(prefix);
    for raw in text.split('\n') {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let rest = || &line[line.find(':').map_or(line.len(), |i| i + 1)..];
        if starts(line, "#EXT-X-MEDIA-SEQUENCE:") {
            let n = js_number(Some(&json!(line.split(':').nth(1).unwrap_or(""))));
            sequence = if n.is_nan() { 0 } else { n as i64 };
        } else if starts(line, "#EXT-X-KEY:") {
            let a = attributes(rest());
            let method = a.get("METHOD").cloned().unwrap_or_default();
            key = if method.eq_ignore_ascii_case("NONE") { None } else { Some((method, a.get("URI").filter(|u| !u.is_empty()).map(|u| join(&list_url, u)), a.get("IV").cloned())) };
        } else if starts(line, "#EXT-X-MAP:") {
            let a = attributes(rest());
            map = Some((join(&list_url, a.get("URI").map(String::as_str).unwrap_or("")), a.get("BYTERANGE").cloned().filter(|b| !b.is_empty())));
        } else if starts(line, "#EXT-X-BYTERANGE:") {
            range = line.split(':').nth(1).map(str::to_string);
        } else if starts(line, "#EXTINF:") {
            length = rest().split(',').next().and_then(|d| d.trim().parse::<f64>().ok()).filter(|d| d.is_finite() && *d >= 0.0).unwrap_or(0.0);
        } else if !line.starts_with('#') {
            let byte_range = range.take().map(|r| {
                let mut parts = r.split('@').map(|p| js_number(Some(&json!(p))));
                let length = parts.next().unwrap_or(f64::NAN);
                let offset = parts.next().unwrap_or(f64::NAN);
                let from = if offset.is_finite() { offset } else { last_end };
                last_end = from + length;
                format!("bytes={}-{}", crate::ipc::js_number_format(from), crate::ipc::js_number_format(from + length - 1.0))
            });
            segments.push(Segment { uri: join(&list_url, line), key: key.clone(), sequence: sequence + segments.len() as i64, range: byte_range, start: clock, duration: length });
            clock += length;
            length = 0.0;
        }
    }
    if segments.is_empty() {
        return Err("재생 목록에 영상 조각이 없습니다.".into());
    }
    if segments.iter().any(|s| s.key.as_ref().is_some_and(|k| !k.0.eq_ignore_ascii_case("AES-128"))) {
        return Err("이 영상은 암호화 방식 때문에 음성을 읽을 수 없습니다.".into());
    }
    Ok(Some(Playlist { segments, map }))
}

/// Segments `pick` of the playlist (after its EXT-X-MAP) fetched into dir/<name>.{mp4|aac|ts}; progress(done, total).
pub async fn write_segments(app: &App, list: &Playlist, pick: std::ops::Range<usize>, headers: &Map<String, Value>, dir: &Path, name: &str, progress: &(dyn Fn(usize, usize) + Sync), abort: &Abort) -> Result<PathBuf, String> {
    let segments: Vec<Segment> = list.segments[pick].to_vec();
    let keys: tokio::sync::Mutex<HashMap<String, Vec<u8>>> = tokio::sync::Mutex::new(HashMap::new());
    let first = match &list.map {
        Some((uri, range)) => {
            let range = range.as_ref().map(|r| {
                let mut parts = r.split('@').map(|p| js_number(Some(&json!(p))));
                let length = parts.next().unwrap_or(f64::NAN);
                let offset = parts.next().filter(|o| *o != 0.0 && !o.is_nan()).unwrap_or(0.0);
                format!("bytes={}-{}", crate::ipc::js_number_format(offset), crate::ipc::js_number_format(offset + length - 1.0))
            });
            Some(bytes_of(app, uri, headers, abort, range.as_deref()).await?)
        }
        None => None,
    };
    let target = dir.join(format!("{name}.media"));
    let mut out = std::fs::File::create(&target).map_err(|e| e.to_string())?;
    let mut kind: Option<&'static str> = None;
    if let Some(first) = &first {
        out.write_all(first).map_err(|e| e.to_string())?;
        kind = Some("mp4");
    }
    let total = segments.len();
    let mut done = 0usize;
    let has_map = first.is_some();
    let jobs: Vec<std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<u8>, String>> + Send + '_>>> =
        segments.into_iter().map(|segment| Box::pin(segment_bytes(app, segment, headers, abort, &keys)) as std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<u8>, String>> + Send + '_>>).collect();
    let mut parts = futures_util::stream::iter(jobs).buffered(6);
    while let Some(raw) = parts.try_next().await? {
        done += 1;
        progress(done, total);
        let (body, part) = if has_map { (&raw[..], "mp4") } else { media_part(&raw) };
        kind.get_or_insert(part);
        out.write_all(body).map_err(|e| e.to_string())?;
    }
    drop(out);
    let ext = match kind {
        Some("mp4") => "mp4",
        Some("aac") => "aac",
        _ => "ts",
    };
    let file = dir.join(format!("{name}.{ext}"));
    std::fs::rename(&target, &file).map_err(|e| e.to_string())?;
    Ok(file)
}

/// A segment fetched and, under an AES-128 key, decrypted (the key fetched once).
async fn segment_bytes(app: &App, segment: Segment, headers: &Map<String, Value>, abort: &Abort, keys: &tokio::sync::Mutex<HashMap<String, Vec<u8>>>) -> Result<Vec<u8>, String> {
    let body = bytes_of(app, &segment.uri, headers, abort, segment.range.as_deref()).await?;
    let Some((_, uri, iv)) = segment.key else { return Ok(body) };
    let uri = uri.unwrap_or_default();
    let secret = {
        let mut kept = keys.lock().await;
        match kept.get(&uri) {
            Some(k) => k.clone(),
            None => {
                let k = bytes_of(app, &uri, headers, abort, None).await?;
                kept.insert(uri.clone(), k.clone());
                k
            }
        }
    };
    let mut iv_bytes = [0u8; 16];
    match iv {
        Some(iv) => {
            let hex = iv.trim_start_matches("0x").trim_start_matches("0X");
            let hex = format!("{hex:0>32}");
            for (i, byte) in iv_bytes.iter_mut().enumerate() {
                *byte = u8::from_str_radix(hex.get(i * 2..i * 2 + 2).unwrap_or("00"), 16).unwrap_or(0);
            }
        }
        None => iv_bytes[12..].copy_from_slice(&(segment.sequence as u32).to_be_bytes()),
    }
    aes128_cbc_decrypt(&secret, &iv_bytes, &body)
}

/// Decoded speech intervals + optional continuous Silero VAD probability curve.
pub struct SpeechData {
    pub intervals: Vec<Cue>,
    pub probs: Option<ProbCurve>,
    pub start_sec: f64,
    pub duration: f64,
}

/// Runs SpeechDetector.kt via the Kotlin bridge and parses intervals + optional Silero VAD probabilities.
async fn detect_speech_request(
    app: &Arc<App>,
    request: &Value,
    duration: f64,
    status: &(dyn Fn(&str, Option<f64>) + Sync),
    progress_offset: f64,
    progress_span: f64,
    abort: &Abort,
) -> Result<SpeechData, String> {
    let mut payload = request.clone();
    payload["duration"] = json!(if duration.is_nan() { 0.0 } else { duration });
    let started = app.bridge.call("/media/speech/start", payload).await;
    let id = started.as_ref().and_then(|s| s.get("id")).filter(|v| truthy(v)).cloned();
    let Some(id) = id else {
        return Err(started.and_then(|s| s.get("error").filter(|e| truthy(e)).map(crate::ipc::sites::js_text)).unwrap_or_else(|| "이 기기에서 음성을 읽지 못했습니다.".into()));
    };
    let cancel = || app.bridge.send("/media/speech/cancel", json!({ "id": id }));
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            _ = abort.wait() => {}
        }
        if abort.is() {
            cancel();
            return Err(canceled());
        }
        let state = app.bridge.call("/media/speech/status", json!({ "id": id })).await;
        let done = state.as_ref().and_then(|s| s.get("done")).is_some_and(truthy);
        let error = state.as_ref().and_then(|s| s.get("error")).filter(|e| truthy(e)).map(crate::ipc::sites::js_text);
        if state.is_none() || (error.is_some() && !done) {
            return Err(error.unwrap_or_else(|| "음성 분석 상태를 받지 못했습니다.".into()));
        }
        let state = state.unwrap();
        if done {
            if let Some(error) = error {
                return Err(if error == "canceled" { canceled() } else { format!("음성을 읽지 못했습니다: {error}") });
            }
            let speech: Vec<Cue> = state.get("speech").and_then(Value::as_array).into_iter().flatten().map(|p| (js_number(p.get(0)), js_number(p.get(1)))).collect();
            let probs = state.get("probsB64").and_then(Value::as_str).and_then(|b64| {
                let fps = js_number(state.get("probsFps"));
                if !fps.is_finite() || fps <= 0.0 || b64.is_empty() {
                    return None;
                }
                base64::engine::general_purpose::STANDARD.decode(b64).ok().filter(|v| !v.is_empty()).map(|values| ProbCurve { fps, start_sec: 0.0, values })
            });
            let start_sec = js_number(state.get("startSec"));
            let start_sec = if start_sec.is_finite() && start_sec > 0.0 { start_sec } else { 0.0 };
            let dur = js_number(state.get("duration"));
            let dur = if dur.is_finite() && dur > 0.0 { dur } else { 0.0 };
            return Ok(SpeechData { intervals: align::merged(&speech), probs, start_sec, duration: dur });
        }
        let progress = js_number(state.get("progress"));
        if progress_span > 0.0 {
            status("대사 위치 찾는 중", Some(progress_offset + progress_span * if progress.is_nan() || progress == 0.0 { 0.0 } else { progress }));
        }
    }
}

/// Fast 3-window HLS pre-sampling (15%, 50%, 82% of episode, ~90s each).
/// Returns `Some((offset, score, none_score))` when all 3 windows agree within ±0.15s with high confidence,
/// skipping full-episode HLS download; otherwise returns `None` to fall back to full-episode analysis.
pub async fn fast_hls_probe(
    app: &Arc<App>,
    video: &str,
    headers: &Map<String, Value>,
    cues: &[Cue],
    dir: &Path,
    status: &(dyn Fn(&str, Option<f64>) + Sync),
    abort: &Abort,
) -> Result<Option<(f64, f64, f64)>, String> {
    let Source::Url(url) = source_of(video) else { return Ok(None) };
    let Some(list) = hls_playlist(app, &url, headers, abort).await? else { return Ok(None) };
    let total_dur: f64 = list.segments.iter().map(|s| s.duration).sum();
    if total_dur < 600.0 || list.segments.len() < 15 {
        return Ok(None);
    }
    status("구간 샘플로 빠른 싱크 확인 중", Some(0.05));
    let mut offsets: Vec<f64> = Vec::with_capacity(3);
    let mut all_speech: Vec<Cue> = Vec::new();
    let mut windows: Vec<(f64, f64)> = Vec::with_capacity(3);

    for (w_idx, frac) in [0.15_f64, 0.50, 0.82].into_iter().enumerate() {
        if abort.is() {
            return Err(canceled());
        }
        let target_start = total_dur * frac;
        let target_end = (target_start + 90.0).min(total_dur);
        let Some(seg_from) = list.segments.iter().position(|s| s.start + s.duration > target_start) else { return Ok(None) };
        let seg_to = list.segments.iter().rposition(|s| s.start < target_end).map_or(seg_from + 1, |i| (i + 1).min(list.segments.len()));
        if seg_to <= seg_from {
            return Ok(None);
        }
        let win_start = list.segments[seg_from].start;
        let win_end = list.segments[seg_to - 1].start + list.segments[seg_to - 1].duration;
        let base_p = 0.05 + 0.25 * w_idx as f64;
        let progress = |done: usize, total: usize| status("구간 샘플로 빠른 싱크 확인 중", Some(base_p + 0.12 * done as f64 / total.max(1) as f64));
        let Ok(file) = write_segments(app, &list, seg_from..seg_to, headers, dir, &format!("sample-{w_idx}"), &progress, abort).await else {
            return Ok(None);
        };
        let req = json!({ "path": file.to_string_lossy() });
        let Ok(mut data) = detect_speech_request(app, &req, win_end - win_start, status, base_p + 0.12, 0.10, abort).await else {
            return Ok(None);
        };
        if data.intervals.len() < 4 {
            return Ok(None);
        }
        // Determine exact sampled window in episode coordinates:
        // if container PTS reset to ~0 instead of keeping episode PTS, shift intervals by +win_start.
        let (actual_start, actual_end) = if win_start > 20.0 && data.start_sec < 1.0 && data.intervals.iter().map(|s| s.1).fold(0.0_f64, f64::max) < win_start - 10.0 {
            for iv in &mut data.intervals {
                iv.0 += win_start;
                iv.1 += win_start;
            }
            if let Some(curve) = data.probs.as_mut() {
                curve.start_sec += win_start;
            }
            (win_start, win_start + data.duration.max(win_end - win_start))
        } else {
            let s0 = if data.start_sec > 0.0 { data.start_sec } else { win_start };
            let e0 = if data.duration > s0 { data.duration } else { win_end };
            (s0, e0)
        };
        let local_cues: Vec<Cue> = cues.iter().copied().filter(|&(s, e)| e >= actual_start - 60.0 && s <= actual_end + 60.0).collect();
        if local_cues.len() < 5 {
            return Ok(None);
        }
        let len = (actual_end + 60.0).max(local_cues.iter().map(|c| c.1).fold(0.0_f64, f64::max)) + 30.0;
        let corr = align::correlate_window(&local_cues, &data.intervals, data.probs.as_ref(), Some((actual_start, actual_end)), len, 1.0);
        let Some(found) = align::best_offset(&corr, 60.0) else { return Ok(None) };
        let refined = align::refine(&local_cues, &data.intervals, found, 1.0);
        offsets.push(refined);
        all_speech.extend_from_slice(&data.intervals);
        windows.push((actual_start, actual_end));
    }

    if offsets.len() != 3 {
        return Ok(None);
    }
    offsets.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let spread = offsets[2] - offsets[0];
    if spread > 0.35 {
        log::info!("[subsync] fast 3-window probe spread too wide ({spread:.2}s, offsets={offsets:?}); falling back to full audio");
        return Ok(None);
    }
    let merged_speech = align::merged(&all_speech);
    let in_windows = |shift: f64| -> Vec<Cue> {
        cues.iter()
            .copied()
            .filter(|&(s, e)| windows.iter().any(|&(ws, we)| s + shift >= ws && e + shift <= we))
            .collect()
    };
    let shifted_cues = in_windows(offsets[1]);
    if shifted_cues.len() < 12 {
        log::info!("[subsync] fast 3-window probe covered only {} cues; falling back to full audio", shifted_cues.len());
        return Ok(None);
    }
    let median = align::refine(&shifted_cues, &merged_speech, offsets[1], 1.0);
    let score = align::fit_score(&shifted_cues, &merged_speech, &Move::shift(median));
    let unshifted_cues = in_windows(0.0);
    let none_score = if unshifted_cues.len() >= 5 {
        align::fit_score(&unshifted_cues, &merged_speech, &Move::shift(0.0))
    } else {
        0.0
    };
    log::info!("[subsync] fast 3-window probe: offsets={offsets:?} spread={spread:.2}s median={median:.2}s score={score:.3} none={none_score:.3} cues={}", shifted_cues.len());
    if score >= 0.42 {
        Ok(Some((median, score, none_score)))
    } else {
        Ok(None)
    }
}

/// The speech intervals and optional VAD probability curve of the episode, by SpeechDetector.kt.
pub async fn speech_of(app: &Arc<App>, video: &str, headers: &Map<String, Value>, duration: f64, dir: &Path, status: &(dyn Fn(&str, Option<f64>) + Sync), abort: &Abort) -> Result<SpeechData, String> {
    let request = match source_of(video) {
        Source::File(file) => {
            if !Path::new(&file).exists() {
                return Err("영상 파일을 찾지 못했습니다.".into());
            }
            json!({ "path": file })
        }
        Source::Url(url) => {
            status("영상 음성 받는 중", Some(0.0));
            match fetch_hls_audio(app, &url, headers, dir, status, abort).await? {
                Some(file) => json!({ "path": file.to_string_lossy() }),
                None => json!({ "url": url, "headers": headers }),
            }
        }
    };
    static FILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.(ts|mp4|aac)$").unwrap());
    let offset = if request.get("path").and_then(Value::as_str).is_some_and(|p| FILE.is_match(p)) { 0.6 } else { 0.0 };
    let span = 1.0 - offset - 0.1;
    detect_speech_request(app, &request, duration, status, offset, span, abort).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_fips197() {
        // FIPS-197 C.1 (one block) inside CBC with a zero IV and a full padding block encrypted alongside.
        let key: [u8; 16] = core::array::from_fn(|i| i as u8);
        let keys = expand(&key);
        let mut block = [0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4, 0xc5, 0x5a];
        decrypt_block(&keys, &mut block);
        assert_eq!(block, [0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff]);
        assert_eq!(SBOX[0x53], 0xed);
    }

    #[test]
    fn media_parts() {
        let mut ts = vec![0u8; 5];
        ts.extend(std::iter::repeat_n(0x47u8, 400));
        assert_eq!(media_part(&ts).1, "ts");
        assert_eq!(media_part(&ts).0.len(), 400);
        assert_eq!(media_part(b"ID3\x04\0\0\0\0\0\x02abXYZ").0, b"XYZ");
        assert!(matches!(source_of("http://127.0.0.1:1/__lilac_file?path=%2Fa%2Fb.mp4"), Source::File(f) if f == "/a/b.mp4"));
    }
}
