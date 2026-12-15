//! An HLS episode (download-manager.cjs' mirrorHls): the chosen variant and its separate audio, six segments at a
//! time, into <episode>.mp4.part.hls. Segment files are written whole (renamed from .tmp), so pause, the app's exit
//! and a new stream address keep them; the playlists are rewritten to the local names.

use super::transfer::{fetch_error, stream_headers};
use super::{dirname, field, ftext, join, remove_owned_folder, Cancel, ABORTED};
use base64::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const PARALLEL: usize = 6;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ByteRange {
    pub start: u64,
    pub length: u64,
}

struct Task {
    url: String,
    range: Option<ByteRange>,
    encrypted: bool,
    file: String,
}

struct List {
    name: &'static str,
    url: String,
    text: String,
}

#[derive(Debug, PartialEq)]
pub struct Variant {
    pub attrs: String,
    pub uri: String,
    pub height: u64,
    pub bandwidth: u64,
}

/// new URL(uri, base).href
fn resolve_url(uri: &str, base: &str) -> Result<String, String> {
    let base = url::Url::parse(base).map_err(|_| "Invalid URL".to_string())?;
    base.join(uri).map(|u| u.to_string()).map_err(|_| "Invalid URL".to_string())
}

/// A media address without its per-request tokens (and a /__flix/ one as the address it stands for), so a resumed
/// download is known to be the same stream.
pub fn stable_media_url(value: &str) -> Result<String, String> {
    let mut url = url::Url::parse(value).map_err(|_| "Invalid URL".to_string())?;
    if url.host_str() == Some("127.0.0.1") {
        let path = url.path().to_string();
        if let Some(rest) = path.strip_prefix("/__flix/") {
            if let Some((first, encoded)) = rest.split_once('/') {
                if !first.is_empty() && !encoded.is_empty() && encoded != "master.m3u8" {
                    url = url::Url::parse(&decode_base64url(encoded)).map_err(|_| "Invalid URL".to_string())?;
                }
            }
        }
    }
    const TOKENS: [&str; 11] = ["token", "expire", "expires", "exp", "signature", "sig", "auth", "policy", "key-pair-id", "hdnts", "hmac"];
    let pairs: Vec<(String, String)> = url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
    if pairs.iter().any(|(k, _)| TOKENS.iter().any(|t| t.eq_ignore_ascii_case(k))) {
        let kept: Vec<(String, String)> = pairs.into_iter().filter(|(k, _)| !TOKENS.iter().any(|t| t.eq_ignore_ascii_case(k))).collect();
        if kept.is_empty() {
            url.set_query(None);
        } else {
            url.query_pairs_mut().clear().extend_pairs(kept);
        }
    }
    Ok(url.to_string())
}

/// Buffer.from(text, 'base64url'): characters outside the alphabet are left out.
fn decode_base64url(text: &str) -> String {
    let clean: String = text.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    let engine = base64::engine::GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        base64::engine::GeneralPurposeConfig::new().with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true),
    );
    // A last single character carries no whole byte (Node drops it).
    let usable = if clean.len() % 4 == 1 { &clean[..clean.len() - 1] } else { &clean[..] };
    String::from_utf8_lossy(&engine.decode(usable).unwrap_or_default()).into_owned()
}

/// The first number after `prefix` (BANDWIDTH=(\d+)).
fn number_after(text: &str, prefix: &str) -> Option<u64> {
    text.match_indices(prefix).find_map(|(i, _)| {
        let digits: String = text[i + prefix.len()..].chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    })
}

/// RESOLUTION=\d+x(\d+)
fn height(attrs: &str) -> u64 {
    attrs
        .match_indices("RESOLUTION=")
        .find_map(|(i, _)| {
            let rest = &attrs[i + "RESOLUTION=".len()..];
            let width = rest.chars().take_while(char::is_ascii_digit).count();
            let rest = rest[width..].strip_prefix('x').filter(|_| width > 0)?;
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
        .unwrap_or(0)
}

/// NAME="value" (a non-empty value).
fn quoted<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    text.match_indices(&needle).find_map(|(i, _)| {
        let rest = &text[i + needle.len()..];
        let end = rest.find('"')?;
        (end > 0).then(|| &rest[..end])
    })
}

/// Every #EXT-X-STREAM-INF with the address on the line after it (blank lines between are skipped).
pub fn variants(master: &str) -> Vec<Variant> {
    const TAG: &str = "#EXT-X-STREAM-INF:";
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(found) = master[from..].find(TAG) {
        let start = from + found + TAG.len();
        let attrs_end = master[start..].find(['\r', '\n']).map(|i| start + i).unwrap_or(master.len());
        let attrs = &master[start..attrs_end];
        let mut rest = &master[attrs_end..];
        rest = rest.strip_prefix('\r').unwrap_or(rest);
        let matched = rest.strip_prefix('\n').and_then(|after| {
            let trimmed = after.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
            let first = trimmed.chars().next()?;
            if first == '#' {
                return None;
            }
            let end = trimmed.find(['\r', '\n']).unwrap_or(trimmed.len());
            Some((trimmed[..end].to_string(), master.len() - trimmed.len() + end))
        });
        match matched {
            Some((uri, end)) => {
                out.push(Variant { attrs: attrs.to_string(), uri: uri.trim().to_string(), height: height(attrs), bandwidth: number_after(attrs, "BANDWIDTH=").unwrap_or(0) });
                from = end;
            }
            None => from = attrs_end,
        }
    }
    out
}

/// The variant downloaded: the stream's own choice (program), else the tallest, then the richest.
fn pick(variants: &[Variant], program: Option<&Value>) -> usize {
    if let Some(index) = program.and_then(Value::as_f64).filter(|n| *n >= 0.0 && n.fract() == 0.0).map(|n| n as usize) {
        if index < variants.len() {
            return index;
        }
    }
    let mut best = 0;
    for (index, item) in variants.iter().enumerate() {
        let (a, b) = (item, &variants[best]);
        let diff = if a.height != b.height { a.height as i128 - b.height as i128 } else { a.bandwidth as i128 - b.bandwidth as i128 };
        if diff > 0 {
            best = index;
        }
    }
    best
}

/// URI="..." replaced by `f(uri)`, every one in the line.
fn replace_uris(line: &str, mut f: impl FnMut(&str) -> Result<String, String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = line;
    while let Some(i) = rest.find("URI=\"") {
        let after = &rest[i + 5..];
        match after.find('"').filter(|end| *end > 0) {
            Some(end) => {
                out.push_str(&rest[..i]);
                out.push_str(&format!("URI=\"{}\"", f(&after[..end])?));
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[..i + 5]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// line.replace(/,?BYTERANGE="[^"]+"/g, '')
fn drop_byteranges(line: &str) -> String {
    let mut out = line.to_string();
    loop {
        let Some(i) = out.find("BYTERANGE=\"") else { return out };
        let after = &out[i + 11..];
        let Some(end) = after.find('"').filter(|end| *end > 0) else { return out };
        let start = if i > 0 && out.as_bytes()[i - 1] == b',' { i - 1 } else { i };
        let stop = i + 11 + end + 1;
        out.replace_range(start..stop, "");
    }
}

/// BYTERANGE="<length>[@<start>]" of an #EXT-X-MAP.
fn map_range(line: &str) -> Option<ByteRange> {
    let value = quoted(line, "BYTERANGE")?;
    let (length, start) = match value.split_once('@') {
        Some((l, s)) => (l, Some(s)),
        None => (value, None),
    };
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(length) || start.is_some_and(|s| !all_digits(s)) {
        return None;
    }
    Some(ByteRange { length: length.parse().ok()?, start: start.map(|s| s.parse().unwrap_or(0)).unwrap_or(0) })
}

/// Some hosts disguise TS segments as images (a 1x1 PNG and padding in front): cut at the first TS packet.
pub fn transport_stream(data: &[u8]) -> &[u8] {
    let mut i = 0;
    while i + 376 < data.len() && i < 65536 {
        if data[i] == 0x47 && data[i + 188] == 0x47 && data[i + 376] == 0x47 {
            return &data[i..];
        }
        i += 1;
    }
    data
}

fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line))
}

struct Fetcher<'a> {
    client: &'a reqwest::Client,
    /// The app server's token, for /__flix/ addresses (never sent to another host).
    local: &'a crate::server::LocalToken,
    headers: Vec<(String, String)>,
    cancel: Cancel,
}

impl Fetcher<'_> {
    /// Tried four times (1.5 s, 3 s, 4.5 s apart), each within a minute.
    async fn get(&self, url: &str, range: Option<ByteRange>) -> Result<Vec<u8>, String> {
        let mut attempt = 0;
        loop {
            match self.cancel.guard(self.once(url, range)).await {
                Ok(data) => return Ok(data),
                Err(error) => {
                    if self.cancel.is() || attempt >= 3 {
                        return Err(error);
                    }
                    self.cancel.sleep(Duration::from_millis(1500 * (attempt + 1))).await?;
                    attempt += 1;
                }
            }
        }
    }

    async fn once(&self, url: &str, range: Option<ByteRange>) -> Result<Vec<u8>, String> {
        let request = async {
            let mut request = self.local.apply(self.client.get(url), url);
            for (name, value) in &self.headers {
                request = request.header(name.as_str(), value.as_str());
            }
            if let Some(range) = range {
                request = request.header("Range", format!("bytes={}-{}", range.start, (range.start + range.length).saturating_sub(1)));
            }
            let response = request.send().await.map_err(fetch_error)?;
            if !response.status().is_success() {
                return Err(format!("HTTP {}", response.status().as_u16()));
            }
            let status = response.status().as_u16();
            let content_range = response.headers().get("content-range").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let data = response.bytes().await.map_err(fetch_error)?.to_vec();
            if let Some(range) = range {
                if status != 206 || !content_range.starts_with(&format!("bytes {}-", range.start)) || data.len() as u64 != range.length {
                    return Err("영상 조각의 바이트 범위가 일치하지 않습니다.".into());
                }
            }
            Ok(data)
        };
        tokio::time::timeout(Duration::from_secs(60), request).await.map_err(|_| "The operation was aborted due to timeout".to_string())?
    }

    async fn text(&self, url: &str) -> Result<String, String> {
        Ok(String::from_utf8_lossy(&self.get(url, None).await?).into_owned())
    }
}

/// Build a local master.m3u8 that ties together video.m3u8 and audio.m3u8 for hls.js / players.
pub fn master_playlist(video_attrs: Option<&str>, audio_attrs: Option<&str>) -> String {
    let mut media = vec![
        "TYPE=AUDIO".to_string(),
        "GROUP-ID=\"audio\"".to_string(),
        format!("NAME=\"{}\"", audio_attrs.and_then(|a| quoted(a, "NAME")).unwrap_or("Audio")),
    ];
    if let Some(lang) = audio_attrs.and_then(|a| quoted(a, "LANGUAGE")) {
        media.push(format!("LANGUAGE=\"{lang}\""));
    }
    media.push("DEFAULT=YES".to_string());
    media.push("AUTOSELECT=YES".to_string());
    media.push("URI=\"audio.m3u8\"".to_string());

    let bw = video_attrs.and_then(|v| number_after(v, "BANDWIDTH=")).filter(|&n| n > 0).unwrap_or(2_000_000);
    let mut stream = vec![format!("BANDWIDTH={bw}")];
    if let Some(v) = video_attrs {
        if let Some(i) = v.find("RESOLUTION=") {
            let rest = &v[i + "RESOLUTION=".len()..];
            let end = rest.find(',').unwrap_or(rest.len());
            let res = rest[..end].trim();
            if !res.is_empty() {
                stream.push(format!("RESOLUTION={res}"));
            }
        }
        if let Some(codecs) = quoted(v, "CODECS") {
            stream.push(format!("CODECS=\"{codecs}\""));
        }
    }
    stream.push("AUDIO=\"audio\"".to_string());

    format!("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-MEDIA:{}\n#EXT-X-STREAM-INF:{}\nvideo.m3u8\n", media.join(","), stream.join(","))
}

/// The local playlists (master.m3u8 when audio is separate, else video.m3u8), with every segment downloaded.
pub async fn mirror(client: &reqwest::Client, local: &crate::server::LocalToken, stream: &Value, partial_path: &str, file_path: &str, job_cancel: &Cancel, report: &(dyn Fn(u64) + Sync)) -> Result<String, String> {
    let dir = format!("{partial_path}.hls");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let cancel = job_cancel.child();
    let fetcher = Fetcher { client, local, headers: stream_headers(stream), cancel: cancel.clone() };
    let stream_url = ftext(stream, "url");
    let master = fetcher.text(&stream_url).await?;
    if !master.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}').starts_with("#EXTM3U") {
        return Err("HLS 재생목록이 올바르지 않습니다.".into());
    }
    let mut lists = Vec::new();
    let mut chosen_video_attrs: Option<String> = None;
    let mut chosen_audio_attrs: Option<String> = None;
    let found = variants(&master);
    if found.is_empty() {
        lists.push(List { name: "video", url: stream_url.clone(), text: master.clone() });
    } else {
        let chosen = &found[pick(&found, field(stream, "program"))];
        chosen_video_attrs = Some(chosen.attrs.clone());
        let video_url = resolve_url(&chosen.uri, &stream_url)?;
        let text = fetcher.text(&video_url).await?;
        lists.push(List { name: "video", url: video_url, text });
        // A separate audio rendition (AUDIO="group"): the default one of the group, else its first.
        if let Some(group) = quoted(&chosen.attrs, "AUDIO") {
            let renditions: Vec<String> = master
                .match_indices("#EXT-X-MEDIA:")
                .map(|(i, _)| {
                    let rest = &master[i + 13..];
                    rest[..rest.find(['\r', '\n']).unwrap_or(rest.len())].to_string()
                })
                .filter(|attrs| attrs.contains("TYPE=AUDIO") && attrs.contains(&format!("GROUP-ID=\"{group}\"")) && attrs.contains("URI=\""))
                .collect();
            if let Some(audio) = renditions.iter().find(|a| a.contains("DEFAULT=YES")).or(renditions.first()) {
                chosen_audio_attrs = Some(audio.clone());
                let uri = quoted(audio, "URI").ok_or("Cannot read properties of null (reading '1')")?;
                let audio_url = resolve_url(uri, &stream_url)?;
                let text = fetcher.text(&audio_url).await?;
                lists.push(List { name: "audio", url: audio_url, text });
            }
        }
    }
    // A resumed download can land on another server, whose segments must not be mixed with the kept ones (addresses
    // are compared without their per-request tokens).
    let mut described = Vec::new();
    for list in &lists {
        let mut lines = Vec::new();
        for line in split_lines(&list.text) {
            lines.push(if line.starts_with('#') {
                replace_uris(line, |uri| stable_media_url(&resolve_url(uri, &list.url)?))?
            } else if !line.trim().is_empty() {
                stable_media_url(&resolve_url(line.trim(), &list.url)?)?
            } else {
                String::new()
            });
        }
        described.push(json!({ "name": list.name, "text": lines }));
    }
    let source = Value::Array(described).to_string();
    let source_file = join(&dir, "source.json");
    let kept = std::fs::read_to_string(&source_file).unwrap_or_default();
    if kept != source {
        // The segments of another stream (possibly hundreds) are deleted off the runtime's worker threads.
        let (old, parent) = (dir.clone(), dirname(file_path));
        tokio::task::spawn_blocking(move || remove_owned_folder(&old, &parent)).await.map_err(|e| e.to_string())??;
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::write(&source_file, &source).map_err(|e| e.to_string())?;
    }
    let mut files: HashMap<String, String> = HashMap::new();
    let mut tasks: Vec<Task> = Vec::new();
    for list in &lists {
        let fmp4 = list.text.contains("#EXT-X-MAP");
        let encrypted = list.text.match_indices("#EXT-X-KEY:").any(|(i, _)| {
            let rest = &list.text[i..];
            !rest[..rest.find('\n').unwrap_or(rest.len())].contains("METHOD=NONE")
        });
        let mut local = |uri: &str, ext: &str, range: Option<ByteRange>| -> Result<String, String> {
            let url = resolve_url(uri, &list.url)?;
            let key = format!("{url}:{}", range.map(|r| format!("{}:{}", r.start, r.length)).unwrap_or_default());
            if let Some(name) = files.get(&key) {
                return Ok(name.clone());
            }
            let name = format!("{}_{:05}{ext}", list.name, files.len());
            files.insert(key, name.clone());
            tasks.push(Task { url, range, encrypted, file: join(&dir, &name) });
            Ok(name)
        };
        let (mut pending_range, mut last_end, mut last_uri): (Option<String>, u64, String) = (None, 0, String::new());
        let mut out = Vec::new();
        for raw in split_lines(&list.text) {
            let line = raw.trim();
            if line.is_empty() {
                out.push(String::new());
                continue;
            }
            if let Some(value) = line.strip_prefix("#EXT-X-BYTERANGE:") {
                pending_range = Some(value.split(':').next().unwrap_or("").to_string());
                out.push(String::new());
                continue;
            }
            if line.starts_with('#') {
                let is_map = line.starts_with("#EXT-X-MAP");
                let range = if is_map { map_range(line) } else { None };
                out.push(replace_uris(&drop_byteranges(line), |uri| local(uri, if is_map { ".mp4" } else { ".key" }, range))?);
                continue;
            }
            let mut range = None;
            if let Some(spec) = pending_range.take() {
                let (length, start) = match spec.split_once('@') {
                    Some((l, s)) => (l.to_string(), Some(s.to_string())),
                    None => (spec.clone(), None),
                };
                if start.is_none() && last_uri != line {
                    return Err("HLS 바이트 범위의 시작 위치가 없습니다.".into());
                }
                let length: u64 = length.trim().parse().unwrap_or(0);
                let start = start.map(|s| s.trim().parse().unwrap_or(0)).unwrap_or(last_end);
                range = Some(ByteRange { start, length });
                last_end = start + length;
            }
            last_uri = line.to_string();
            out.push(local(line, if fmp4 { ".m4s" } else { ".ts" }, range)?);
        }
        std::fs::write(join(&dir, &format!("{}.m3u8", list.name)), out.join("\n")).map_err(|e| e.to_string())?;
    }
    let present = |file: &str| std::fs::metadata(file).map(|m| m.len() > 0).unwrap_or(false);
    let done = AtomicUsize::new(tasks.iter().filter(|task| present(&task.file)).count());
    if tasks.is_empty() {
        return Err("영상 재생목록이 비어 있습니다.".into());
    }
    let total = tasks.len();
    let progress = || report(((done.load(Ordering::SeqCst) as f64 / total as f64) * 95.0).floor().min(95.0) as u64);
    progress();
    let next = AtomicUsize::new(0);
    let worker = || async {
        let result: Result<(), String> = async {
            while !cancel.is() {
                let index = next.fetch_add(1, Ordering::SeqCst);
                let Some(task) = tasks.get(index) else { break };
                if present(&task.file) {
                    continue;
                }
                let data = fetcher.get(&task.url, task.range).await?;
                if cancel.is() {
                    return Err(ABORTED.to_string());
                }
                let data = if task.file.ends_with(".ts") && !task.encrypted { transport_stream(&data) } else { &data[..] };
                let tmp = format!("{}.tmp", task.file);
                tokio::fs::write(&tmp, data).await.map_err(|e| e.to_string())?;
                tokio::fs::rename(&tmp, &task.file).await.map_err(|e| e.to_string())?;
                done.fetch_add(1, Ordering::SeqCst);
                progress();
            }
            Ok(())
        }
        .await;
        if result.is_err() {
            cancel.cancel();
        }
        result
    };
    let results = futures_util::future::join_all((0..PARALLEL).map(|_| worker())).await;
    if let Some(Err(error)) = results.into_iter().find(Result::is_err) {
        return Err(error);
    }
    if cancel.is() {
        return Err(ABORTED.into());
    }
    if lists.len() > 1 {
        let master_path = join(&dir, "master.m3u8");
        let text = master_playlist(chosen_video_attrs.as_deref(), chosen_audio_attrs.as_deref());
        std::fs::write(&master_path, text).map_err(|e| e.to_string())?;
        return Ok(master_path);
    }
    Ok(join(&dir, "video.m3u8"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_variants() {
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360\r\nlow.m3u8\n#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=1,BANDWIDTH=2000000,RESOLUTION=1280x720,AUDIO=\"aac\"\n\n  hd.m3u8 \n#EXT-X-STREAM-INF:BANDWIDTH=9\n#EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1280x720\nhd2.m3u8";
        let found = variants(master);
        assert_eq!(found.iter().map(|v| v.uri.as_str()).collect::<Vec<_>>(), ["low.m3u8", "hd.m3u8", "hd2.m3u8"]);
        assert_eq!((found[1].height, found[1].bandwidth), (720, 1));
        assert_eq!(pick(&found, None), 2);
        assert_eq!(pick(&found, Some(&json!(0))), 0);
        assert_eq!(pick(&found, Some(&json!(7))), 2);
        assert_eq!(quoted(&found[1].attrs, "AUDIO"), Some("aac"));
    }

    #[test]
    fn stable_urls() {
        assert_eq!(stable_media_url("https://cdn.x/a/seg.ts?token=1&q=a+b&Expires=2").unwrap(), "https://cdn.x/a/seg.ts?q=a+b");
        assert_eq!(stable_media_url("https://cdn.x/a/seg.ts?sig=1").unwrap(), "https://cdn.x/a/seg.ts");
        assert_eq!(stable_media_url("https://cdn.x/a/seg.ts?x=%2F").unwrap(), "https://cdn.x/a/seg.ts?x=%2F");
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("https://real.host/v.m3u8?exp=5");
        assert_eq!(stable_media_url(&format!("http://127.0.0.1:9/__flix/abc/{encoded}")).unwrap(), "https://real.host/v.m3u8");
        assert_eq!(stable_media_url("http://127.0.0.1:9/__flix/abc/master.m3u8").unwrap(), "http://127.0.0.1:9/__flix/abc/master.m3u8");
    }

    #[test]
    fn playlist_lines() {
        assert_eq!(drop_byteranges("#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720@0\""), "#EXT-X-MAP:URI=\"init.mp4\"");
        assert_eq!(map_range("#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720@10\""), Some(ByteRange { length: 720, start: 10 }));
        assert_eq!(map_range("#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720\""), Some(ByteRange { length: 720, start: 0 }));
        let out = replace_uris("#EXT-X-KEY:METHOD=AES-128,URI=\"k.key\",IV=0x1", |uri| Ok(format!("[{uri}]"))).unwrap();
        assert_eq!(out, "#EXT-X-KEY:METHOD=AES-128,URI=\"[k.key]\",IV=0x1");
        let mut data = vec![0x89u8; 100];
        let mut ts = vec![0u8; 600];
        for i in [0, 188, 376] {
            ts[i] = 0x47;
        }
        data.extend_from_slice(&ts);
        assert_eq!(transport_stream(&data).len(), 600);
        let m = master_playlist(
            Some("BANDWIDTH=2500000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"aac\""),
            Some("TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"Japanese\",LANGUAGE=\"ja\",DEFAULT=YES,URI=\"a.m3u8\""),
        );
        assert!(m.contains("#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"Japanese\",LANGUAGE=\"ja\",DEFAULT=YES,AUTOSELECT=YES,URI=\"audio.m3u8\""));
        assert!(m.contains("#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\",AUDIO=\"audio\"\nvideo.m3u8"));
    }
}
