//! One video file (download-transfer.cjs): kept beside the episode as <episode>.mp4.part.source, resumed with Range
//! and If-Range when the server still sends the same file.

use super::{field, ftext, Cancel, ABORTED};
use crate::ipc::js_string;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// Chrome's user agent as the desktop app sends it (Node on Android has no process.versions.chrome).
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const IDLE: Duration = Duration::from_secs(180);
const IDLE_ERROR: &str = "영상 다운로드 응답 시간이 초과됐습니다.";

/// {'User-Agent', ...stream.headers} with the stream's Referer (a later header of the same name in place of the first).
pub fn stream_headers(stream: &Value) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = vec![("User-Agent".into(), USER_AGENT.into())];
    let mut set = |name: &str, value: String| {
        match headers.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
            Some(slot) => *slot = (name.to_string(), value),
            None => headers.push((name.to_string(), value)),
        }
    };
    if let Some(map) = field(stream, "headers").and_then(Value::as_object) {
        for (name, value) in map {
            set(name, js_string(Some(value)));
        }
    }
    let referer = ftext(stream, "referer");
    let has_referer = field(stream, "headers").and_then(|h| h.get("Referer")).is_some_and(crate::ipc::truthy);
    if !referer.is_empty() && !has_referer {
        set("Referer", referer);
    }
    headers
}

pub fn fetch_error(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "The operation was aborted due to timeout".into()
    } else {
        "fetch failed".into()
    }
}

/// The stream's file, resumable: its path (the .part.source file).
pub async fn mirror_file(client: &reqwest::Client, local: &crate::server::LocalToken, stream: &Value, partial_path: &str, cancel: &Cancel, progress: &(dyn Fn(u64, u64) + Sync)) -> Result<String, String> {
    let file = format!("{partial_path}.source");
    let url = ftext(stream, "url");
    let identity = super::hls::stable_media_url(&url)?;
    download_file(client, local, &url, &file, &identity, &stream_headers(stream), cancel, progress).await?;
    Ok(file)
}

#[allow(clippy::too_many_arguments)]
async fn download_file(
    client: &reqwest::Client,
    local: &crate::server::LocalToken,
    url: &str,
    file: &str,
    identity: &str,
    headers: &[(String, String)],
    cancel: &Cancel,
    progress: &(dyn Fn(u64, u64) + Sync),
) -> Result<(), String> {
    let metadata_file = format!("{file}.json");
    let metadata: Value = std::fs::read(&metadata_file).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or(json!({}));
    let text = |name: &str| metadata.get(name).and_then(Value::as_str).unwrap_or("").to_string();
    let number = |name: &str| metadata.get(name).and_then(Value::as_f64).unwrap_or(0.0) as u64;
    let mut offset = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
    if metadata.get("identity").and_then(Value::as_str) != Some(identity) {
        offset = 0;
    }
    if offset > 0 && metadata.get("complete").and_then(Value::as_bool) == Some(true) && metadata.get("received").and_then(Value::as_f64) == Some(offset as f64) {
        progress(offset, offset);
        return Ok(());
    }
    let (old_etag, old_modified, old_total) = (text("etag"), text("modified"), number("total"));
    let validator = if !old_etag.is_empty() && !old_etag.starts_with("W/") { old_etag.clone() } else { old_modified.clone() };
    if validator.is_empty() {
        offset = 0;
    }
    for attempt in 0..2 {
        if cancel.is() {
            return Err(ABORTED.into());
        }
        let mut request = local.apply(client.get(url), url);
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str());
        }
        request = request.header("Accept-Encoding", "identity");
        if offset > 0 {
            request = request.header("Range", format!("bytes={offset}-")).header("If-Range", validator.as_str());
        }
        let response = cancel
            .guard(async { tokio::time::timeout(IDLE, request.send()).await.map_err(|_| IDLE_ERROR.to_string())?.map_err(fetch_error) })
            .await?;
        let status = response.status().as_u16();
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        let range = parse_content_range(&header("content-range"));
        let (etag, modified) = (header("etag"), header("last-modified"));
        let append = offset > 0
            && status == 206
            && range.is_some_and(|(start, _, _)| start == offset)
            && (old_etag.is_empty() || etag.is_empty() || old_etag == etag)
            && (old_modified.is_empty() || modified.is_empty() || old_modified == modified)
            && (old_total == 0 || range.is_some_and(|(_, _, total)| total == old_total));
        if status == 416 || (status == 206 && !append) {
            offset = 0;
            if attempt == 0 {
                continue;
            }
            return Err("다운로드 이어받기 응답 범위가 올바르지 않습니다.".into());
        }
        if !response.status().is_success() {
            return Err(format!("영상 다운로드 HTTP {status}"));
        }
        if !append {
            offset = 0; // A server ignoring Range or changing the file must replace the old payload.
        }
        let total = if append { range.map(|(_, _, total)| total).unwrap_or(0) } else { header("content-length").trim().parse::<u64>().unwrap_or(0) };
        let mut meta = json!({ "identity": identity, "etag": etag, "modified": modified, "total": total, "received": offset, "complete": false });
        let _ = std::fs::write(&metadata_file, meta.to_string());
        let mut out = if append {
            tokio::fs::OpenOptions::new().append(true).open(file).await
        } else {
            tokio::fs::File::create(file).await
        }
        .map_err(|e| e.to_string())?;
        let mut received = offset;
        progress(received, total);
        let mut response = response;
        loop {
            let chunk = cancel.guard(async { tokio::time::timeout(IDLE, response.chunk()).await.map_err(|_| IDLE_ERROR.to_string())?.map_err(fetch_error) }).await?;
            let Some(chunk) = chunk else { break };
            out.write_all(&chunk).await.map_err(|e| e.to_string())?;
            received += chunk.len() as u64;
            progress(received, total);
        }
        out.flush().await.map_err(|e| e.to_string())?;
        if cancel.is() {
            return Err(ABORTED.into());
        }
        if total > 0 && received != total {
            return Err("영상 다운로드 연결이 끊겼습니다. 이어서 다시 시도합니다.".into());
        }
        meta["received"] = json!(received);
        meta["complete"] = json!(true);
        let _ = std::fs::write(&metadata_file, meta.to_string());
        return Ok(());
    }
    Ok(())
}

/// "bytes 100-199/1000" → (100, 199, 1000).
fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let rest = value.strip_prefix("bytes ")?;
    let (span, total) = rest.split_once('/')?;
    let (start, end) = span.split_once('-')?;
    let digits = |s: &str| (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<u64>().ok()).flatten();
    Some((digits(start)?, digits(end)?, digits(total)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range() {
        assert_eq!(parse_content_range("bytes 100-199/1000"), Some((100, 199, 1000)));
        assert_eq!(parse_content_range("bytes 0-0/*"), None);
        assert_eq!(parse_content_range("bytes -1/10"), None);
    }

    #[test]
    fn headers() {
        let stream = json!({ "headers": { "user-agent": "UA", "Cookie": "c" }, "referer": "https://site/" });
        let headers = stream_headers(&stream);
        assert_eq!(headers, vec![("user-agent".into(), "UA".into()), ("Cookie".into(), "c".into()), ("Referer".into(), "https://site/".into())]);
        let stream = json!({ "headers": { "Referer": "https://a/" }, "referer": "https://b/" });
        assert_eq!(stream_headers(&stream)[1], ("Referer".into(), "https://a/".into()));
    }
}
