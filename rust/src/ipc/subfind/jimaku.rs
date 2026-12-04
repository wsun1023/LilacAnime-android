//! Jimaku (Japanese subtitles, jimaku.cc): main.cjs' jimakuEpisodeFiles and jimakuDownload.

use crate::ipc::meta::display::anilist_media;
use crate::ipc::meta::titles::{has_hangul, js_trim, simple_title, title_season};
use crate::ipc::sites::{absolute_url, js_text, now_ms, provider_fetch};
use crate::ipc::subfile;
use crate::ipc::{js_number, js_number_format, js_string, json_number, truthy, Answer};
use crate::server::App;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use regex::Regex;
use scraper::{Html, Selector};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

pub const JIMAKU_WEB: &str = "https://jimaku.cc";

type SharedLoad = Shared<BoxFuture<'static, Result<(), String>>>;

#[derive(Default)]
pub struct JimakuState {
    index_time: Mutex<f64>,
    entries: Mutex<HashMap<i64, String>>,
    loading: Mutex<Option<SharedLoad>>,
}

fn state(app: &App) -> &JimakuState {
    &app.ipc.subfind.jimaku
}

fn s(value: Option<&Value>) -> String {
    match value {
        Some(v) if truthy(v) => js_string(Some(v)),
        _ => String::new(),
    }
}

fn format_score(ext: &str) -> Option<i64> {
    match ext {
        "ass" => Some(100),
        "ssa" => Some(96),
        "srt" => Some(90),
        "vtt" => Some(86),
        "smi" | "sami" => Some(84),
        _ => None,
    }
}

async fn jimaku_entry_id(app: &Arc<App>, anilist_id: i64) -> Result<Option<String>, String> {
    let need_load = {
        let time = *state(app).index_time.lock().unwrap();
        let age = now_ms() - time;
        let has = state(app).entries.lock().unwrap().contains_key(&anilist_id);
        age > 6.0 * 3600.0 * 1000.0 || (!has && age > 10.0 * 60.0 * 1000.0)
    };
    if need_load {
        let fut = {
            let mut slot = state(app).loading.lock().unwrap();
            if let Some(existing) = slot.as_ref() {
                existing.clone()
            } else {
                let app_c = app.clone();
                let fut: SharedLoad = async move {
                    let html = provider_fetch(&app_c, &format!("{JIMAKU_WEB}/"), false, Some(&format!("{JIMAKU_WEB}/"))).await?;
                    let parsed = parse_jimaku_index(&js_text(&html));
                    if !parsed.is_empty() {
                        *state(&app_c).entries.lock().unwrap() = parsed;
                        *state(&app_c).index_time.lock().unwrap() = now_ms();
                    }
                    Ok(())
                }
                .boxed()
                .shared();
                *slot = Some(fut.clone());
                fut
            }
        };
        let res = fut.await;
        *state(app).loading.lock().unwrap() = None;
        res?;
    }
    Ok(state(app).entries.lock().unwrap().get(&anilist_id).cloned())
}

fn parse_jimaku_index(html: &str) -> HashMap<i64, String> {
    static ENTRY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/entry/(\d+)").unwrap());
    let doc = Html::parse_document(html);
    let sel = Selector::parse("div.entry[data-extra]").unwrap();
    let link_sel = Selector::parse(r#"a[href*="/entry/"]"#).unwrap();
    let mut entries = HashMap::new();
    for node in doc.select(&sel) {
        let Some(raw) = node.value().attr("data-extra") else { continue };
        let Ok(extra) = serde_json::from_str::<Value>(raw) else { continue };
        let id = js_number(extra.get("anilist_id"));
        if id == 0.0 || !id.is_finite() {
            continue;
        }
        let href = node.select(&link_sel).next().and_then(|a| a.value().attr("href")).unwrap_or("");
        if let Some(cap) = ENTRY_RE.captures(href) {
            entries.entry(id as i64).or_insert_with(|| cap[1].to_string());
        }
    }
    entries
}

async fn jimaku_files(app: &App, entry: &str) -> Result<Vec<Value>, String> {
    let url = format!("{JIMAKU_WEB}/entry/{entry}");
    let html = provider_fetch(app, &url, false, Some(&format!("{JIMAKU_WEB}/"))).await?;
    Ok(parse_jimaku_files(&js_text(&html), &url, entry))
}

fn parse_jimaku_files(html: &str, page_url: &str, entry: &str) -> Vec<Value> {
    let doc = Html::parse_document(html);
    let sel = Selector::parse("div.entry[data-extra]").unwrap();
    let link_sel = Selector::parse("a.file-name").unwrap();
    let mut files: Vec<Value> = Vec::new();
    for node in doc.select(&sel) {
        let extra = node.value().attr("data-extra").and_then(|r| serde_json::from_str::<Value>(r).ok()).unwrap_or_else(|| json!({}));
        let link = node.select(&link_sel).next();
        let name = js_trim(&s(extra.get("name")).if_empty_else(|| link.map(|a| a.text().collect::<String>()).unwrap_or_default())).to_string();
        let href = js_trim(&s(extra.get("url")).if_empty_else(|| link.and_then(|a| a.value().attr("href")).unwrap_or("").to_string())).to_string();
        let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        if !name.is_empty() && !href.is_empty() && format_score(&ext).is_some() && !files.iter().any(|f| f["name"].as_str() == Some(name.as_str())) {
            let size = js_number(extra.get("size"));
            let size = if size.is_finite() { size } else { 0.0 };
            files.push(json!({
                "name": name,
                "url": absolute_url(&href, Some(page_url)),
                "size": json_number(size),
                "entry": entry,
            }));
        }
    }
    files
}

trait StrExt {
    fn if_empty_else(self, f: impl FnOnce() -> String) -> String;
}
impl StrExt for String {
    fn if_empty_else(self, f: impl FnOnce() -> String) -> String {
        if self.is_empty() { f() } else { self }
    }
}

pub fn jimaku_episode_score(name: &str, episode: f64) -> i64 {
    static RANGE_S: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:s\d{1,2}e)0*(\d{1,3})[\s\u{feff}]*[-~〜–—][\s\u{feff}]*(?:s\d{1,2}e)?0*(\d{1,3})").unwrap());
    static RANGE_B: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^a-z0-9])(?:e|ep|episode)?0*(\d{1,3})[\s\u{feff}]*[-~〜–—][\s\u{feff}]*(?:e|ep|episode)?0*(\d{1,3})(?:$|[^0-9])").unwrap());
    let lower = name.to_lowercase();
    if let Some(c) = RANGE_S.captures(&lower).or_else(|| RANGE_B.captures(&lower)) {
        let a: f64 = c[1].parse().unwrap_or(f64::NAN);
        let b: f64 = c[2].parse().unwrap_or(f64::NAN);
        if a < b {
            return if episode >= a && episode <= b { 45 } else { 0 };
        }
    }
    let n = regex::escape(&js_number_format(episode));
    let matches = |pat: String| Regex::new(&pat).is_ok_and(|re| re.is_match(&lower));
    if matches(format!(r"(?:^|[^a-z0-9])s\d{{1,2}}e0*{n}(?:[^0-9]|$)")) {
        return 65;
    }
    if matches(format!(r"(?:^|[^a-z0-9])(?:ep|episode|e)0*{n}(?:[^0-9]|$)")) {
        return 58;
    }
    if matches(format!(r"(?:^|[^a-z0-9])0*{n}[\s\u{{feff}}]*(?:화|회|편|話)")) {
        return 55;
    }
    if matches(format!(r"(?:^|[^a-z0-9])0*{n}(?:[^a-z0-9]|$)")) {
        50
    } else {
        0
    }
}

pub(crate) async fn jimaku_anilist_id(app: &App, anime: &Map<String, Value>) -> Option<i64> {
    let id = js_number(anime.get("anilistId"));
    if id != 0.0 && id.is_finite() {
        return Some(id as i64);
    }
    let title = s(anime.get("title"));
    if !title.is_empty() && !has_hangul(&title) {
        if let Ok(Some(media)) = anilist_media(app, &title, anime).await {
            let mid = js_number(media.get("id"));
            if mid != 0.0 && mid.is_finite() {
                return Some(mid as i64);
            }
        }
    }
    None
}

fn jimaku_release(name: &str) -> (String, String, HashSet<String>) {
    static GROUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s\u{feff}]*[\[【(]([^\]】)]+)[\]】)]").unwrap());
    static EXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.[^.]+$").unwrap());
    static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+").unwrap());
    static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}#]+").unwrap());
    let lower = name.to_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("").to_string();
    let group = GROUP.captures(&lower).map(|c| c[1].to_string()).unwrap_or_default();
    let stem = EXT.replace(&lower, "");
    let norm = DIGITS.replace_all(&stem, "#");
    let words: HashSet<String> = SPLIT.split(&norm).filter(|w| !w.is_empty()).map(str::to_string).collect();
    (ext, group, words)
}

pub fn jimaku_likeness(a: &str, b: &str) -> f64 {
    let (ext_a, grp_a, words_a) = jimaku_release(a);
    let (ext_b, grp_b, words_b) = jimaku_release(b);
    let shared = words_a.iter().filter(|w| words_b.contains(*w)).count() as f64;
    let all = words_a.union(&words_b).count().max(1) as f64;
    shared / all + if !grp_a.is_empty() && grp_a == grp_b { 0.5 } else { 0.0 } + if ext_a == ext_b { 0.2 } else { 0.0 }
}

/// jimaku:list (jimakuEpisodeFiles).
pub async fn episode_files(app: &Arc<App>, anime: &Map<String, Value>, episode: f64, preferred: &str) -> Answer {
    let anilist_id = jimaku_anilist_id(app, anime).await.ok_or("AniList 작품을 찾지 못해 Jimaku를 검색할 수 없습니다.")?;
    let entry = jimaku_entry_id(app, anilist_id).await?.ok_or("Jimaku에 이 작품의 자막이 없습니다.")?;
    let files = jimaku_files(app, &entry).await?;
    let season = title_season(&s(anime.get("title")));
    let season_re = season.filter(|&s| s > 1).and_then(|s| Regex::new(&format!(r"(?:^|[^a-z0-9])s0*{s}(?:e|[-_ ])")).ok());
    let quality = |name: &str| -> i64 {
        let lower = name.to_lowercase();
        let ext = lower.rsplit('.').next().unwrap_or("");
        let is_ass = ext == "ass" || ext == "ssa";
        let base = format_score(ext).unwrap_or(0);
        let lang = if is_ass {
            if lower.contains("furigana") { 8 } else if lower.contains(".ja") { 6 } else { 3 }
        } else if lower.contains(".ja") {
            2
        } else {
            0
        };
        let s_bonus = if season_re.as_ref().is_some_and(|re| re.is_match(&lower)) { 12 } else { 0 };
        base + lang + s_bonus
    };
    let movie = episode == 1.0 && !files.iter().any(|f| jimaku_episode_score(f["name"].as_str().unwrap_or(""), 2.0) > 0);
    let mut list: Vec<Value> = files
        .into_iter()
        .filter_map(|file| {
            let name = file["name"].as_str().unwrap_or("");
            let score = if movie { 1 } else { jimaku_episode_score(name, episode) };
            if score <= 0 {
                return None;
            }
            let mut obj = file.as_object().cloned().unwrap_or_default();
            obj.insert("anilistId".into(), json!(anilist_id));
            obj.insert("score".into(), json!(score));
            Some(Value::Object(obj))
        })
        .collect();
    list.sort_by(|a, b| {
        let (na, nb) = (a["name"].as_str().unwrap_or(""), b["name"].as_str().unwrap_or(""));
        let (sa, sb) = (a["score"].as_i64().unwrap_or(0) + quality(na), b["score"].as_i64().unwrap_or(0) + quality(nb));
        sb.cmp(&sa)
            .then_with(|| {
                let d = js_number(b.get("size")) - js_number(a.get("size"));
                crate::ipc::sites::by(d)
            })
            .then_with(|| na.encode_utf16().cmp(nb.encode_utf16()))
    });
    if preferred.is_empty() {
        return Ok(Value::Array(list));
    }
    let best_idx = list
        .iter()
        .enumerate()
        .map(|(i, f)| (i, jimaku_likeness(f["name"].as_str().unwrap_or(""), preferred)))
        .filter(|(_, l)| *l >= 0.8)
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(i, _)| i);
    if let Some(idx) = best_idx {
        let item = list.remove(idx);
        list.insert(0, item);
    }
    Ok(Value::Array(list))
}

/// japaneseSubtitleText: UTF-16 by BOM, UTF-8 when clean, else Shift_JIS.
pub fn japanese_subtitle_text(data: &[u8]) -> String {
    if data.len() >= 2 && data[0] == 0xff && data[1] == 0xfe {
        return encoding_rs::UTF_16LE.decode_without_bom_handling(&data[2..]).0.into_owned();
    }
    if data.len() >= 2 && data[0] == 0xfe && data[1] == 0xff {
        return encoding_rs::UTF_16BE.decode_without_bom_handling(&data[2..]).0.into_owned();
    }
    match std::str::from_utf8(data) {
        Ok(text) => text.strip_prefix('\u{feff}').unwrap_or(text).to_string(),
        Err(_) => encoding_rs::SHIFT_JIS.decode_without_bom_handling(data).0.into_owned(),
    }
}

/// jimaku:download (jimakuDownload).
pub async fn download(app: &App, file: &Map<String, Value>, anime: &Map<String, Value>, episode: f64) -> Answer {
    static URL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^https://jimaku\.cc/entry/\d+/download/").unwrap());
    static EXT_STRIP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.[^.]+$").unwrap());
    let url = s(file.get("url"));
    if !URL_RE.is_match(&url) {
        return Err("Jimaku 파일 주소가 아닙니다.".into());
    }
    let entry = js_string(file.get("entry"));
    let buf = super::download_buffer(app, &url, Some(&format!("{JIMAKU_WEB}/entry/{entry}"))).await?;
    let text = japanese_subtitle_text(&buf.data);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
    let head: String = text.chars().take(8192).collect();
    let name = js_string(file.get("name"));
    let fallback_ext = match name.rfind('.') {
        Some(i) if i > 0 => name[i..].to_lowercase(),
        _ => String::new(),
    };
    let ext = super::community_subtitle_ext(head.as_bytes()).map(str::to_string).unwrap_or(fallback_ext);
    let aid = js_number(file.get("anilistId"));
    let folder = if aid != 0.0 && aid.is_finite() {
        js_number_format(aid)
    } else {
        let simp = simple_title(&s(anime.get("title")));
        let joined: String = simp.split_whitespace().collect::<Vec<_>>().join("_");
        if joined.is_empty() { "anime".into() } else { joined }
    };
    let ep_num = if episode != 0.0 && episode.is_finite() { episode } else { 1.0 };
    let dir = app.config.user_data.join("subtitles").join("jimaku").join(folder).join(js_number_format(ep_num));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let clean = super::community_file_name(&name);
    let stem = EXT_STRIP.replace(&clean, "");
    let out = dir.join(format!("{stem}{ext}"));
    std::fs::write(&out, &text).map_err(|e| e.to_string())?;
    let mut res = subfile::result(app, &out);
    res.insert("source".into(), json!("jimaku"));
    res.insert("label".into(), json!("Jimaku 자막"));
    res.insert("name".into(), file.get("name").cloned().unwrap_or(Value::Null));
    Ok(Value::Object(res))
}

/// findDownloadJimaku (for downloads/attach.rs).
pub async fn find_download_jimaku(app: &Arc<App>, job: &Value) -> Option<Value> {
    let anime = job.get("anime").and_then(Value::as_object).cloned().unwrap_or_default();
    let ep_raw = js_number(job.get("episodeNumber"));
    let ep = if ep_raw != 0.0 && ep_raw.is_finite() { ep_raw } else { 1.0 };
    let files = episode_files(app, &anime, ep, "").await.ok()?;
    let first = files.as_array()?.first()?.as_object()?;
    let result = download(app, first, &anime, ep).await.ok()?;
    let key = super::download_subtitle_key(job);
    if !key.is_empty() {
        let _ = crate::ipc::subtitles::save(
            app,
            &key,
            Some(&json!({
                "source": "jimaku",
                "label": "Jimaku 자막",
                "path": result.get("path").cloned().unwrap_or(Value::Null),
                "assPath": result.get("assPath").cloned().unwrap_or(Value::Null),
                "fonts": result.get("fonts").cloned().unwrap_or(json!([])),
            })),
        );
    }
    Some(json!({
        "path": result.get("path").cloned().unwrap_or(Value::Null),
        "assPath": result.get("assPath").cloned().unwrap_or(Value::Null),
        "fonts": result.get("fonts").cloned().unwrap_or(json!([])),
        "label": "Jimaku 자막",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jimaku_scoring_and_likeness() {
        assert_eq!(jimaku_episode_score("Show.S01E03.1080p.ass", 3.0), 65);
        assert_eq!(jimaku_episode_score("Show - 03.srt", 3.0), 50);
        assert_eq!(jimaku_episode_score("Show E01-12.ass", 5.0), 45);
        assert_eq!(jimaku_episode_score("Show E01-12.ass", 13.0), 0);
        assert!(jimaku_likeness("[Group] Show.S01E01.WEBRip.Netflix.ja.ass", "[Group] Show.S01E02.WEBRip.Netflix.ja.ass") >= 0.8);
    }
}
