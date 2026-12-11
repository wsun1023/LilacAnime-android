//! Subtitle discovery & track channels (provider:subtitle-tracks, provider:cross-site-tracks,
//! provider:korean-site-tracks, jimaku:list/download, anissia:makers, subtitle:find), plus Korean title candidates,
//! HTTP download buffer, and pure-Rust ZIP archive extraction.

pub mod blogs;
pub mod community;
pub mod jimaku;
pub mod matching;
pub mod tracks;

use crate::ipc::meta::display::{anilist_media, anissia_korean_title, native_info, remember, tmdb_korean_titles, wikidata_korean_titles};
use crate::ipc::meta::titles::{has_hangul, is_hangul, js_trim};
use crate::ipc::meta::{read_cache, tmdb_key, write_cache};
use crate::ipc::sites::{absolute_url, enc, now_ms};
use crate::ipc::subfile::LINKKF_UA;
use crate::ipc::{js_number, js_string, truthy, Answer};
use crate::server::App;
use regex::Regex;
use scraper::{Html, Selector};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

const KOREAN_TITLE_FILE: &str = "korean-title-cache.json";

#[derive(Default)]
pub struct State {
    pub tracks: tracks::TracksState,
    pub jimaku: jimaku::JimakuState,
    pub community: community::CommunityState,
    korean_titles: Mutex<HashMap<String, Vec<String>>>,
}

fn state(app: &App) -> &State {
    &app.ipc.subfind
}

pub fn clear_korean_title_cache(app: &App) {
    state(app).korean_titles.lock().clear();
}

pub fn clear_korean_title_for(app: &App, anime: &Map<String, Value>) {
    let mut suffixes: Vec<String> = Vec::new();
    if let Some(id) = anime.get("id").filter(|v| truthy(v)) {
        suffixes.push(js_string(Some(id)));
    }
    if let Some(title) = anime.get("title").filter(|v| truthy(v)) {
        let t = js_trim(&js_string(Some(title))).to_string();
        if !t.is_empty() && !suffixes.contains(&t) {
            suffixes.push(t);
        }
    }
    if suffixes.is_empty() {
        return;
    }
    let mut keys: Vec<String> = Vec::new();
    for s in suffixes {
        keys.push(format!("v2:tmdb:{s}"));
        keys.push(format!("v2:free:{s}"));
    }
    {
        let mut mem = state(app).korean_titles.lock();
        for k in &keys {
            mem.remove(k);
        }
    }
    let mut disk = read_cache(app, KOREAN_TITLE_FILE);
    let mut changed = false;
    for k in &keys {
        if disk.remove(k).is_some() {
            changed = true;
        }
    }
    if changed {
        write_cache(app, KOREAN_TITLE_FILE, &disk);
    }
}

/// Every Korean subtitle title, in memory and on disk (titles:reset-all).
pub fn clear_korean_titles(app: &App) {
    state(app).korean_titles.lock().clear();
    write_cache(app, KOREAN_TITLE_FILE, &Map::new());
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
    Some(match channel {
        "provider:subtitle-tracks" => tracks::reanime_subtitle_tracks(app, arg(0)).await,
        "provider:cross-site-tracks" => {
            let episode = arg(0).as_object().cloned().unwrap_or_default();
            let anime = arg(1).as_object().cloned().unwrap_or_default();
            tracks::cross_site_tracks(app, &anime, &episode).await
        }
        "provider:korean-site-tracks" => {
            let episode = arg(0).as_object().cloned().unwrap_or_default();
            let anime = arg(1).as_object().cloned().unwrap_or_default();
            tracks::korean_site_tracks(app, &anime, &episode).await
        }
        "jimaku:list" => {
            let anime = arg(0).as_object().cloned().unwrap_or_default();
            let ep = js_number(args.get(1));
            let ep = if ep != 0.0 && ep.is_finite() { ep } else { 1.0 };
            let preferred = if truthy(arg(2)) { js_string(args.get(2)) } else { String::new() };
            jimaku::episode_files(app, &anime, ep, &preferred).await
        }
        "jimaku:download" => {
            let file = arg(0).as_object().cloned().unwrap_or_default();
            let anime = arg(1).as_object().cloned().unwrap_or_default();
            let ep = js_number(args.get(2));
            let ep = if ep != 0.0 && ep.is_finite() { ep } else { 1.0 };
            jimaku::download(app, &file, &anime, ep).await
        }
        "anissia:makers" => {
            let title = if truthy(arg(0)) { js_string(args.first()) } else { String::new() };
            let anime = arg(1).as_object().cloned().unwrap_or_default();
            community::anissia_makers_ipc(app, &title, &anime).await
        }
        "subtitle:find" => {
            let source = if truthy(arg(0)) { js_string(args.first()) } else { String::new() };
            let title = if truthy(arg(1)) { js_string(args.get(1)) } else { String::new() };
            let episode = js_number(args.get(2));
            let anime = arg(3).as_object().cloned().unwrap_or_default();
            let options = arg(4).as_object().cloned().unwrap_or_default();
            community::find_online_subtitle(app, &source, &title, episode, &anime, &options).await
        }
        "subtitle-blogs:list" => blogs::list_ipc(app),
        "subtitle-blogs:add" => blogs::add(app, &js_string(args.first()), &if truthy(arg(1)) { js_string(args.get(1)) } else { String::new() }),
        "subtitle-blogs:remove" => blogs::remove(app, &js_string(args.first())),
        "subtitle-blogs:update" => {
            let text = |i: usize| if truthy(arg(i)) { js_string(args.get(i)) } else { String::new() };
            blogs::update(app, &text(0), &text(1), &text(2))
        }
        "subtitle-blogs:search" => {
            let (title, episode) = (js_string(args.first()), js_number(args.get(1)));
            let anime = arg(2).as_object().cloned().unwrap_or_default();
            let options = arg(3).as_object().cloned().unwrap_or_default();
            community::blog_subtitle_list(app, &title, episode, &anime, &options).await
        }
        // For Node's subtitle:prepare (keeps all subtitle caches single-owner in Rust).
        "subfind:download-subtitle" => {
            let stream = args.get(1).filter(|v| truthy(v));
            Ok(community::find_download_subtitle(app, arg(0), stream).await.unwrap_or(Value::Null))
        }
        _ => return None,
    })
}

/// downloadSubtitleKey (main.cjs): episode identity used as subtitle-store key.
pub fn download_subtitle_key(job: &Value) -> String {
    let ep = job.get("episode").and_then(Value::as_object);
    let picked = ep
        .and_then(|e| {
            ["url", "token", "id", "number"]
                .iter()
                .find_map(|k| e.get(*k).filter(|v| truthy(v)))
        })
        .map(|v| js_string(Some(v)))
        .unwrap_or_default();
    enc(&picked)
}

// --- Korean title candidates (koreanTitleCandidates) ---------------------------------------------------------------

fn has_two_hangul(value: &str) -> bool {
    let chars: Vec<char> = value.chars().collect();
    chars.windows(2).any(|w| is_hangul(w[0]) && is_hangul(w[1]))
}

pub async fn korean_title_candidates(app: &Arc<App>, title: &str, anime: &Map<String, Value>) -> Result<Vec<String>, String> {
    static PARENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\((?:애니메이션|TV|애니)[^)]*\)").unwrap());
    static YEAR_PAREN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]*\((?:19|20)\d{2}\)[\s\u{feff}]*").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());

    let original = js_trim(title).to_string();
    if original.is_empty() || has_hangul(&original) {
        return Ok(if original.is_empty() { Vec::new() } else { vec![original] });
    }
    let has_tmdb = !tmdb_key(app).is_empty();
    let id_or_orig = anime.get("id").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_else(|| original.clone());
    let key = format!("v2:{}:{id_or_orig}", if has_tmdb { "tmdb" } else { "free" });
    if let Some(hit) = state(app).korean_titles.lock().get(&key).cloned() {
        return Ok(hit);
    }
    let mut disk = read_cache(app, KOREAN_TITLE_FILE);
    if let Some(arr) = disk.get(&key).and_then(Value::as_array).filter(|a| !a.is_empty()) {
        let list: Vec<String> = arr.iter().map(|v| js_string(Some(v))).collect();
        state(app).korean_titles.lock().insert(key, list.clone());
        return Ok(list);
    }
    let mut found: Vec<String> = Vec::new();
    let add = |found: &mut Vec<String>, value: &str| {
        let step1 = PARENS.replace_all(value, "");
        let step2 = SPACES.replace_all(&step1, " ");
        let clean = js_trim(&step2).to_string();
        if has_two_hangul(&clean) && !found.contains(&clean) {
            found.push(clean);
        }
    };
    let anissia = anissia_korean_title(app, anime, &original).await.unwrap_or_default();
    if !anissia.is_empty() {
        add(&mut found, &anissia);
        add(&mut found, &YEAR_PAREN.replace_all(&anissia, " "));
        remember(app, anime, &anissia);
    }
    if has_tmdb {
        let (native, _, _) = native_info(app, anime).await;
        let v_orig = json!(original);
        let v_nat = json!(native);
        if let Ok(list) = tmdb_korean_titles(app, &[Some(&v_orig), Some(&v_nat)], false, false).await {
            for item in list {
                add(&mut found, &item);
            }
        }
    }
    let mut media: Option<Value> = None;
    let mut unanswered = false;
    if found.is_empty() {
        match anilist_media(app, &original, anime).await {
            Ok(m) => {
                if let Some(syns) = m.as_ref().and_then(|v| v.get("synonyms")).and_then(Value::as_array) {
                    for syn in syns {
                        if truthy(syn) {
                            add(&mut found, &js_string(Some(syn)));
                        }
                    }
                }
                media = m;
            }
            Err(_) => unanswered = true,
        }
    }
    if found.is_empty() {
        let mal = {
            let a = js_number(anime.get("malId"));
            let b = js_number(media.as_ref().and_then(|m| m.get("idMal")));
            if a != 0.0 && a.is_finite() { Some(a) } else if b != 0.0 && b.is_finite() { Some(b) } else { None }
        };
        let al = {
            let a = js_number(anime.get("anilistId"));
            let b = js_number(media.as_ref().and_then(|m| m.get("id")));
            if a != 0.0 && a.is_finite() { Some(a) } else if b != 0.0 && b.is_finite() { Some(b) } else { None }
        };
        if let Ok(list) = wikidata_korean_titles(app, mal, al).await {
            for item in list {
                add(&mut found, &item);
            }
        }
    }
    let result = if !found.is_empty() { found.clone() } else { vec![original] };
    if !found.is_empty() || !unanswered {
        state(app).korean_titles.lock().insert(key.clone(), result.clone());
    }
    if !found.is_empty() {
        disk.insert(key, json!(found));
        write_cache(app, KOREAN_TITLE_FILE, &disk);
    }
    Ok(result)
}

// --- Download buffer & Google Drive & pure-Rust ZIP ----------------------------------------------------------------

pub struct Downloaded {
    pub data: Vec<u8>,
    pub file_name: String,
}

/// downloadBuffer: 15 s to connect, 60 s between chunks; reads Content-Disposition filename.
pub async fn download_buffer(app: &App, url: &str, referer: Option<&str>) -> Result<Downloaded, String> {
    static ENCODED_FN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)filename\*[\s\u{feff}]*=[\s\u{feff}]*(?:UTF-8|utf-8)''([^;]+)").unwrap());
    static PLAIN_FN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)filename[\s\u{feff}]*=[\s\u{feff}]*"?([^";]+)"?"#).unwrap());

    let raw_ref = referer.filter(|r| !r.is_empty()).unwrap_or(url);
    let sent_ref = url::Url::parse(raw_ref).map(|u| u.to_string()).unwrap_or_else(|_| raw_ref.to_string());
    let actual = crate::ipc::sites::test_target(url);
    let mut response = tokio::time::timeout(
        Duration::from_secs(15),
        app.web.get(&actual).header("User-Agent", LINKKF_UA).header("Referer", &sent_ref).send(),
    )
    .await
    .map_err(|_| "자막 다운로드 시간이 초과되었습니다.".to_string())?
    .map_err(|_| "fetch failed".to_string())?;
    if !response.status().is_success() {
        return Err(format!("자막 다운로드 HTTP {}", response.status().as_u16()));
    }
    let disposition = response.headers().get("content-disposition").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let mut data = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(60), response.chunk()).await {
            Ok(Ok(Some(chunk))) => data.extend_from_slice(&chunk),
            Ok(Ok(None)) => break,
            Ok(Err(_)) => return Err("fetch failed".into()),
            Err(_) => return Err("자막 다운로드 시간이 초과되었습니다.".into()),
        }
    }
    let file_name = if let Some(cap) = ENCODED_FN.captures(&disposition) {
        percent_encoding::percent_decode_str(&cap[1]).decode_utf8_lossy().into_owned()
    } else if let Some(cap) = PLAIN_FN.captures(&disposition) {
        let bytes: Vec<u8> = cap[1].chars().map(|c| c as u8).collect();
        String::from_utf8(bytes).unwrap_or_else(|_| cap[1].to_string())
    } else {
        String::new()
    };
    Ok(Downloaded { data, file_name })
}

/// downloadDriveBuffer: follows Google Drive's "virus scan warning" download-form when present.
pub async fn download_drive_buffer(app: &App, url: &str, referer: Option<&str>) -> Result<Downloaded, String> {
    static WARN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)virus scan warning|download-form").unwrap());
    let buf = download_buffer(app, url, referer).await?;
    if buf.data.first() != Some(&0x3c) {
        return Ok(buf);
    }
    let head = String::from_utf8_lossy(&buf.data[..buf.data.len().min(4096)]);
    if !WARN.is_match(&head) {
        return Ok(buf);
    }
    let html = String::from_utf8_lossy(&buf.data).into_owned();
    let next_url = {
        let doc = Html::parse_document(&html);
        let form_sel = Selector::parse("form#download-form").unwrap();
        let input_sel = Selector::parse("input[name]").unwrap();
        let Some(form) = doc.select(&form_sel).next() else { return Ok(buf) };
        let action = form.value().attr("action").unwrap_or("");
        let resolved = absolute_url(action, Some(url));
        let Ok(mut next) = url::Url::parse(&resolved) else { return Ok(buf) };
        let mut pairs: Vec<(String, String)> = next.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        for input in form.select(&input_sel) {
            if let Some(name) = input.value().attr("name") {
                let value = input.value().attr("value").unwrap_or("").to_string();
                pairs.retain(|(k, _)| k != name);
                pairs.push((name.to_string(), value));
            }
        }
        next.query_pairs_mut().clear().extend_pairs(pairs);
        next.to_string()
    };
    download_buffer(app, &next_url, referer).await
}

pub fn community_file_name(name: &str) -> String {
    static CLEAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}._ ()\[\]-]").unwrap());
    let normalized = name.replace('\\', "/");
    let base = normalized.rsplit('/').next().unwrap_or(&normalized);
    let nfc: String = base.nfc().collect();
    CLEAN.replace_all(&nfc, "_").into_owned()
}

pub fn community_subtitle_ext(data: &[u8]) -> Option<&'static str> {
    static SCRIPT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\[Script Info\]").unwrap());
    static SAMI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<sami[\s\u{feff}>]").unwrap());
    static SRT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+:\d{2}:\d{2}[,.]\d{3}[\s\u{feff}]*-->").unwrap());
    let slice = &data[..data.len().min(8192)];
    let head = if slice.len() >= 2 && slice[0] == 0xff && slice[1] == 0xfe {
        encoding_rs::UTF_16LE.decode_without_bom_handling(&slice[2..]).0.into_owned()
    } else if slice.len() >= 2 && slice[0] == 0xfe && slice[1] == 0xff {
        encoding_rs::UTF_16BE.decode_without_bom_handling(&slice[2..]).0.into_owned()
    } else {
        String::from_utf8_lossy(slice).into_owned()
    };
    let head = head.strip_prefix('\u{feff}').unwrap_or(&head);
    if head.starts_with("WEBVTT") {
        Some(".vtt")
    } else if SCRIPT.is_match(head) {
        Some(".ass")
    } else if SAMI.is_match(head) {
        Some(".smi")
    } else if SRT.is_match(head) {
        Some(".srt")
    } else {
        None
    }
}

fn is_community_file(name: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(ass|ssa|srt|vtt|smi|ttf|otf|ttc)$").unwrap());
    RE.is_match(name)
}

/// Pure-Rust ZIP extraction matching main.cjs' extractCommunityArchive (UTF-8 flag 0x800 vs CP949/EUC-KR filenames,
/// stored & deflate entries, 100 MB per-entry / 300 MB total safety limits). Returns None when buffer is not a ZIP.
pub(crate) const RAR4_MAGIC: &[u8] = b"Rar!\x1A\x07\x00";
pub(crate) const RAR5_MAGIC: &[u8] = b"Rar!\x1A\x07\x01\x00";

pub(crate) fn is_rar_magic(data: &[u8]) -> bool {
    data.starts_with(RAR4_MAGIC) || data.starts_with(RAR5_MAGIC)
}

/// Pure-Rust RAR4/RAR5 extraction of subtitle and font files into `dir`, with extract_community_archive's size limits.
pub(crate) fn extract_rar(buffer: &[u8], dir: &Path) -> Result<Vec<PathBuf>, String> {
    static WANTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(ass|ssa|srt|vtt|smi|sami|ttf|otf|ttc)$").unwrap());
    const ENTRY_LIMIT: u64 = 100 * 1024 * 1024;
    const TOTAL_LIMIT: u64 = 300 * 1024 * 1024;

    std::fs::create_dir_all(dir).map_err(|e| format!("RAR 임시 폴더 생성 실패: {e}"))?;
    let tmp_path = dir.join(format!(".extract_{}.rar", now_ms() as u64));
    std::fs::write(&tmp_path, buffer).map_err(|e| format!("RAR 임시 파일 쓰기 실패: {e}"))?;

    let result = (|| -> Result<Vec<PathBuf>, String> {
        let mut reader = rar_rs::ArchiveReader::open(&tmp_path).map_err(|e| format!("RAR 구조를 읽지 못했습니다: {e}"))?;
        let mut targets = Vec::new();
        let mut planned_total: u64 = 0;
        for entry in reader.entries() {
            let name = entry.name();
            let norm = name.replace('\\', "/");
            let is_mac = norm.starts_with("__MACOSX/") || norm.contains("/__MACOSX/") || norm.rsplit('/').next().is_some_and(|b| b.starts_with("._"));
            if entry.is_dir() || entry.is_encrypted() || is_mac || !WANTED.is_match(name) {
                continue;
            }
            let size = entry.size();
            planned_total = planned_total.saturating_add(size);
            if size > ENTRY_LIMIT || planned_total > TOTAL_LIMIT {
                return Err("RAR 자막 크기 제한을 초과했습니다.".into());
            }
            targets.push((entry.id(), name.to_string()));
        }

        let mut files = Vec::new();
        let mut actual_total: u64 = 0;
        for (id, name) in targets {
            let bytes = reader.read_entry(id).map_err(|e| format!("RAR 압축 해제 실패: {e}"))?;
            actual_total = actual_total.saturating_add(bytes.len() as u64);
            if bytes.len() as u64 > ENTRY_LIMIT || actual_total > TOTAL_LIMIT {
                return Err("RAR 자막 크기 제한을 초과했습니다.".into());
            }
            let clean = community_file_name(&name);
            let mut out = dir.join(&clean);
            let mut n = 1usize;
            while out.exists() {
                out = dir.join(format!("{n}_{clean}"));
                n += 1;
            }
            std::fs::write(&out, &bytes).map_err(|e| format!("RAR 자막 저장 실패: {e}"))?;
            files.push(out);
        }
        Ok(files)
    })();

    let _ = std::fs::remove_file(&tmp_path);
    result
}

pub fn extract_community_archive(buffer: &[u8], dir: &Path) -> Result<Option<Vec<PathBuf>>, String> {
    if buffer.starts_with(jimaku::SEVEN_Z_MAGIC) {
        return jimaku::extract_7z(buffer, dir).map(Some);
    }
    if is_rar_magic(buffer) {
        return extract_rar(buffer, dir).map(Some);
    }
    if buffer.len() < 22 || buffer[0] != 0x50 || buffer[1] != 0x4b {
        return Ok(None);
    }
    let u16_le = |off: usize| -> Option<u16> { Some(u16::from_le_bytes(buffer.get(off..off + 2)?.try_into().ok()?)) };
    let u32_le = |off: usize| -> Option<u32> { Some(u32::from_le_bytes(buffer.get(off..off + 4)?.try_into().ok()?)) };

    // Locate End of Central Directory record (0x06054b50) scanning backward from end (at most 65535 + 22 bytes).
    let min_pos = buffer.len().saturating_sub(65557);
    let mut eocd = None;
    for pos in (min_pos..=buffer.len() - 22).rev() {
        if u32_le(pos) == Some(0x0605_4b50) {
            let comment_len = u16_le(pos + 20).unwrap_or(0) as usize;
            if pos + 22 + comment_len == buffer.len() {
                eocd = Some(pos);
                break;
            }
        }
    }
    let Some(eocd) = eocd else { return Err("ZIP 구조를 읽지 못했습니다.".into()) };
    let total_entries = u16_le(eocd + 10).unwrap_or(0) as usize;
    let cd_offset = u32_le(eocd + 16).unwrap_or(0) as usize;

    let mut files: Vec<PathBuf> = Vec::new();
    let mut extracted: u64 = 0;
    let mut pos = cd_offset;
    for _ in 0..total_entries {
        if u32_le(pos) != Some(0x0201_4b50) {
            break;
        }
        let flags = u16_le(pos + 8).ok_or("ZIP 헤더 오류")?;
        let method = u16_le(pos + 10).ok_or("ZIP 헤더 오류")?;
        let comp_size = u32_le(pos + 20).ok_or("ZIP 헤더 오류")? as usize;
        let uncomp_size = u32_le(pos + 24).ok_or("ZIP 헤더 오류")? as u64;
        let name_len = u16_le(pos + 28).ok_or("ZIP 헤더 오류")? as usize;
        let extra_len = u16_le(pos + 30).ok_or("ZIP 헤더 오류")? as usize;
        let comment_len = u16_le(pos + 32).ok_or("ZIP 헤더 오류")? as usize;
        let local_off = u32_le(pos + 42).ok_or("ZIP 헤더 오류")? as usize;
        let raw_name = buffer.get(pos + 46..pos + 46 + name_len).ok_or("ZIP 파일명 오류")?;
        pos += 46 + name_len + extra_len + comment_len;

        let name = if (flags & 0x800) != 0 {
            String::from_utf8_lossy(raw_name).into_owned()
        } else {
            encoding_rs::EUC_KR.decode_without_bom_handling(raw_name).0.into_owned()
        };
        if name.ends_with('/') || name.ends_with('\\') {
            continue;
        }
        extracted += uncomp_size;
        if uncomp_size > 100 * 1024 * 1024 || extracted > 300 * 1024 * 1024 {
            return Err("ZIP 자막 크기 제한을 초과했습니다.".into());
        }
        if !is_community_file(&name) {
            continue;
        }
        if u32_le(local_off) != Some(0x0403_4b50) {
            continue;
        }
        let l_name_len = u16_le(local_off + 26).ok_or("ZIP 로컬 헤더 오류")? as usize;
        let l_extra_len = u16_le(local_off + 28).ok_or("ZIP 로컬 헤더 오류")? as usize;
        let data_start = local_off + 30 + l_name_len + l_extra_len;
        let compressed = buffer.get(data_start..data_start + comp_size).ok_or("ZIP 데이터 범위 오류")?;
        let data = match method {
            0 => compressed.to_vec(),
            8 => {
                let mut decoder = flate2::read::DeflateDecoder::new(compressed);
                let mut out = Vec::with_capacity((uncomp_size as usize).min(16 * 1024 * 1024));
                decoder.read_to_end(&mut out).map_err(|e| format!("ZIP 압축 해제 실패: {e}"))?;
                out
            }
            _ => continue,
        };
        let clean = community_file_name(&name);
        let mut out = dir.join(&clean);
        let mut n = 1usize;
        while out.exists() {
            out = dir.join(format!("{n}_{clean}"));
            n += 1;
        }
        std::fs::write(&out, data).map_err(|e| e.to_string())?;
        files.push(out);
    }
    Ok(Some(files))
}

/// Unique temp subdirectory under `parent` (like fs.mkdtempSync(`${parent}/${prefix}`)).
pub fn make_temp_dir(parent: &Path, prefix: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    for _ in 0..16 {
        let dir = parent.join(format!("{prefix}{}_{}", crate::ipc::js_number_format(now_ms()), crate::ipc::subfile::random_tag()));
        if std::fs::create_dir(&dir).is_ok() {
            return Ok(dir);
        }
    }
    Err("임시 자막 폴더를 만들지 못했습니다.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn build_zip(entries: &[(&[u8], &[u8], bool, bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for &(name, data, utf8, deflate) in entries {
            let local_off = out.len() as u32;
            let flags: u16 = if utf8 { 0x800 } else { 0 };
            let (method, payload): (u16, Vec<u8>) = if deflate {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                enc.write_all(data).unwrap();
                (8, enc.finish().unwrap())
            } else {
                (0, data.to_vec())
            };
            // Local header
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // time+date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name);
            out.extend_from_slice(&payload);
            // Central directory header
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&flags.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(name);
        }
        let cd_off = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);
        // EOCD
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn zip_extracts_utf8_and_cp949() {
        // CP949 for "자막01.srt" = [0xC0, 0xDA, 0xB8, 0xB7] + "01.srt"
        let cp949_name = [0xc0u8, 0xda, 0xb8, 0xb7, b'0', b'1', b'.', b's', b'r', b't'];
        let zip = build_zip(&[
            (&cp949_name, b"1\n00:00:01,000 --> 00:00:02,000\nhello\n", false, true),
            (b"ep02.ass", b"[Script Info]\nTitle: x\n", true, false),
            (b"readme.txt", b"ignored", true, false),
        ]);
        let tmp = make_temp_dir(&std::env::temp_dir(), "lilac-zip-test-").unwrap();
        let files = extract_community_archive(&zip, &tmp).unwrap().unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].file_name().unwrap().to_string_lossy(), "자막01.srt");
        assert_eq!(files[1].file_name().unwrap().to_string_lossy(), "ep02.ass");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
