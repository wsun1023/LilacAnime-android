//! Jimaku (Japanese subtitles, jimaku.cc): main.cjs' jimakuEpisodeFiles and jimakuDownload.

use crate::ipc::meta::titles::{compare_key, has_hangul, js_trim, nfkc, simple_title, title_season};
use crate::ipc::meta::{anilist, list};
use crate::ipc::sites::{absolute_url, js_text, now_ms, provider_fetch};
use crate::ipc::subfile;
use crate::ipc::{js_number, js_number_format, js_string, json_number, truthy, Answer};
use crate::server::App;
use futures_util::future::{join_all, BoxFuture, FutureExt, Shared};
use regex::Regex;
use scraper::{Html, Selector};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

pub const JIMAKU_WEB: &str = "https://jimaku.cc";
/// Most Jimaku entries read for one work (several entries can share an AniList id).
const MAX_ENTRIES: usize = 4;

type SharedLoad = Shared<BoxFuture<'static, Result<(), String>>>;
/// Entries without an AniList id: their compare_key'd names and entry id.
type Unlinked = Vec<(Vec<String>, String)>;

#[derive(Default)]
pub struct JimakuState {
    index_time: Mutex<f64>,
    entries: Mutex<HashMap<i64, Vec<String>>>,
    unlinked: Mutex<Unlinked>,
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

fn file_ext(name: &str) -> String {
    name.rsplit('.').next().unwrap_or("").to_ascii_lowercase()
}

/// Jimaku entries of a work: those linked to its AniList id, then unlinked ones whose name is one of its titles.
async fn jimaku_entry_ids(app: &Arc<App>, anilist_id: i64, titles: &[String]) -> Result<Vec<String>, String> {
    let need_load = {
        let time = *state(app).index_time.lock();
        let age = now_ms() - time;
        let has = state(app).entries.lock().contains_key(&anilist_id);
        age > 6.0 * 3600.0 * 1000.0 || (!has && age > 10.0 * 60.0 * 1000.0)
    };
    if need_load {
        let fut = {
            let mut slot = state(app).loading.lock();
            if let Some(existing) = slot.as_ref() {
                existing.clone()
            } else {
                let app_c = app.clone();
                let fut: SharedLoad = async move {
                    let html = provider_fetch(&app_c, &format!("{JIMAKU_WEB}/"), false, Some(&format!("{JIMAKU_WEB}/"))).await?;
                    let (linked, unlinked) = parse_jimaku_index(&js_text(&html));
                    if !linked.is_empty() {
                        *state(&app_c).entries.lock() = linked;
                        *state(&app_c).unlinked.lock() = unlinked;
                        *state(&app_c).index_time.lock() = now_ms();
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
        *state(app).loading.lock() = None;
        res?;
    }
    let mut ids = state(app).entries.lock().get(&anilist_id).cloned().unwrap_or_default();
    let keys: HashSet<String> = titles.iter().map(|t| compare_key(t)).filter(|k| !k.is_empty()).collect();
    for (names, entry) in state(app).unlinked.lock().iter() {
        if !ids.contains(entry) && names.iter().any(|n| keys.contains(n)) {
            ids.push(entry.clone());
        }
    }
    ids.truncate(MAX_ENTRIES);
    Ok(ids)
}

fn parse_jimaku_index(html: &str) -> (HashMap<i64, Vec<String>>, Unlinked) {
    static ENTRY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/entry/(\d+)").unwrap());
    let doc = Html::parse_document(html);
    let sel = Selector::parse("div.entry[data-extra]").unwrap();
    let link_sel = Selector::parse(r#"a[href*="/entry/"]"#).unwrap();
    let mut linked: HashMap<i64, Vec<String>> = HashMap::new();
    let mut unlinked: Unlinked = Vec::new();
    for node in doc.select(&sel) {
        let Some(raw) = node.value().attr("data-extra") else { continue };
        let Ok(extra) = serde_json::from_str::<Value>(raw) else { continue };
        let href = node.select(&link_sel).next().and_then(|a| a.value().attr("href")).unwrap_or("");
        let Some(cap) = ENTRY_RE.captures(href) else { continue };
        let entry = cap[1].to_string();
        let id = js_number(extra.get("anilist_id"));
        if id != 0.0 && id.is_finite() {
            let ids = linked.entry(id as i64).or_default();
            if !ids.contains(&entry) {
                ids.push(entry);
            }
        } else {
            let names: Vec<String> = ["name", "english_name", "japanese_name"].iter().map(|k| compare_key(&s(extra.get(*k)))).filter(|k| !k.is_empty()).collect();
            if !names.is_empty() {
                unlinked.push((names, entry));
            }
        }
    }
    (linked, unlinked)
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
        let ext = file_ext(&name);
        let archive = ext == "zip" || ext == "7z" || ext == "rar";
        if !name.is_empty() && !href.is_empty() && (format_score(&ext).is_some() || archive) && !files.iter().any(|f| f["name"].as_str() == Some(name.as_str())) {
            let size = js_number(extra.get("size"));
            let size = if size.is_finite() { size } else { 0.0 };
            files.push(json!({
                "name": name,
                "url": absolute_url(&href, Some(page_url)),
                "size": json_number(size),
                "entry": entry,
                "archive": archive,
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

/// A file name NFKC-normalized (full-width digits and signs to ASCII) and lower-cased.
fn norm(name: &str) -> String {
    nfkc(name).to_lowercase()
}

/// 1–99 written in kanji ("三", "十二", "二十五").
fn kanji_number(text: &str) -> Option<u32> {
    let digit = |c: char| "〇一二三四五六七八九".chars().position(|d| d == c).map(|p| p as u32);
    let chars: Vec<char> = text.chars().collect();
    match chars.iter().position(|&c| c == '十') {
        None if chars.len() == 1 => digit(chars[0]),
        None => None,
        Some(p) => {
            let tens = if p == 0 { 1 } else if p == 1 { digit(chars[0])? } else { return None };
            let ones = match chars.len() - p - 1 {
                0 => 0,
                1 => digit(chars[p + 1])?,
                _ => return None,
            };
            Some(tens * 10 + ones)
        }
    }
}

/// The season a file name states with SxxEyy.
fn explicit_season(name: &str) -> Option<u32> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^a-z0-9])s0*(\d{1,2})e\d").unwrap());
    RE.captures(&norm(name)).and_then(|c| c[1].parse().ok())
}

/// OVA, specials, creditless OP/ED, PVs and other extras.
fn is_extra(name: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:^|[^a-z])(?:ova|oad|sp|sps|special|specials|ncop|nced|creditless|pv|cm|preview|trailer|menu|bonus|extras?)(?:[^a-z]|$)|映像特典|特典|予告").unwrap()
    });
    RE.is_match(&norm(name))
}

/// The release version ("03v2" → 2).
fn release_version(name: &str) -> i64 {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\dv(\d)(?:[^a-z0-9]|$)").unwrap());
    RE.captures(&norm(name)).and_then(|c| c[1].parse().ok()).unwrap_or(1)
}

/// jimaku_episode_score with extras ranked below episodes and files of another season left out (`season`: the
/// season to keep, when the files state it).
fn file_score(name: &str, episode: f64, season: Option<u32>) -> i64 {
    let score = jimaku_episode_score(name, episode);
    if score <= 0 {
        return 0;
    }
    if let (Some(want), Some(has)) = (season, explicit_season(name)) {
        if want != has {
            return 0;
        }
    }
    if is_extra(name) { (score - 40).max(1) } else { score }
}

/// The season files of a work should be of: the title's (else 1), when some file states that season.
fn season_filter(names: &[&str], title: &str) -> Option<u32> {
    let want = title_season(title).unwrap_or(1);
    names.iter().any(|n| explicit_season(n) == Some(want)).then_some(want)
}

/// A file name, lower-cased and without its extension, with numbers that are not episodes (resolution, codec, CRC,
/// year, bit depth, audio, "Season 2", "2nd Season", "第2期", "S2") taken out, and kanji episode numbers as digits.
fn episode_text(name: &str) -> String {
    static QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"「[^」]*」|『[^』]*』|【[^】]*】").unwrap());
    static KANJI_EP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"第?([〇一二三四五六七八九十]{1,3})([話话回])").unwrap());
    static EXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.[a-z0-9]{2,4}$").unwrap());
    static NOISE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[\[(][0-9a-f]{8}[\])]|\d{3,4}x\d{3,4}|\d{3,4}[pi]\b|[xh]\.?26[45]|\d{1,2}[\s._-]?bits?|(?:aac|flac|ac3|eac3|opus|dts|ddp?)[\s._-]?\d(?:\.\d)?|\d\.\d[\s._-]?ch\b|(?:19|20)\d{2}").unwrap()
    });
    static SEASON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:season|part|cour|vol\.?|series)[\s._-]*\d{1,2}|\d{1,2}(?:st|nd|rd|th)[\s._-]*(?:season|part|cour)|第?\d{1,2}期|(?:^|[^a-z0-9])s\d{1,2}(?:[^a-z0-9e]|$)").unwrap()
    });
    let lower = norm(name);
    let stem = EXT.replace(&lower, "");
    let stem = QUOTED.replace_all(&stem, " ");
    let stem = KANJI_EP.replace_all(&stem, |c: &regex::Captures| match kanji_number(&c[1]) {
        Some(n) => format!(" {n}{}", &c[2]),
        None => c[0].to_string(),
    });
    let stem = NOISE.replace_all(&stem, " ");
    SEASON.replace_all(&stem, " ").into_owned()
}

/// Standalone 1–4 digit numbers of episode_text, in order ("03v2" counts as 3); a number written onto a word
/// ("張り込み3") is not one.
fn bare_numbers(text: &str) -> Vec<f64> {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^0*(\d{1,4})(?:v\d)?$").unwrap());
    text.split(|c: char| !c.is_alphanumeric()).filter_map(|t| TOKEN.captures(t).and_then(|c| c[1].parse().ok())).collect()
}

/// An episode range in a file name ("01-12", "S01E01~S01E12"), first < last.
fn episode_range(name: &str) -> Option<(f64, f64)> {
    static RANGE_S: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:s\d{1,2}e)0*(\d{1,4})[\s\u{feff}]*[-~〜–—][\s\u{feff}]*(?:s\d{1,2}e)?0*(\d{1,4})").unwrap());
    static RANGE_B: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^a-z0-9])(?:e|ep|episode)?0*(\d{1,4})[\s\u{feff}]*[-~〜–—][\s\u{feff}]*(?:e|ep|episode)?0*(\d{1,4})(?:$|[^0-9])").unwrap());
    let lower = norm(name);
    let clean = episode_text(name);
    let c = RANGE_S.captures(&lower).or_else(|| RANGE_B.captures(&clean))?;
    let a: f64 = c[1].parse().ok()?;
    let b: f64 = c[2].parse().ok()?;
    (a < b).then_some((a, b))
}

/// The single episode a file name is for, if it names one.
fn detect_episode(name: &str) -> Option<f64> {
    static SE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^a-z0-9])s\d{1,2}e0*(\d{1,4})(?:[^0-9]|$)").unwrap());
    static EP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^a-z0-9])(?:ep|episode|e)0*(\d{1,4})(?:[^0-9]|$)").unwrap());
    static WA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"0*(\d{1,4})[\s\u{feff}]*(?:화|회|편|話)").unwrap());
    if episode_range(name).is_some() {
        return None;
    }
    let lower = norm(name);
    let clean = episode_text(name);
    SE.captures(&lower)
        .or_else(|| EP.captures(&clean))
        .or_else(|| WA.captures(&clean))
        .and_then(|c| c[1].parse().ok())
        .or_else(|| bare_numbers(&clean).last().copied())
}

fn cached_regex_is_match(pat: String, text: &str) -> bool {
    thread_local! {
        static CACHE: std::cell::RefCell<HashMap<String, Regex>> = std::cell::RefCell::new(HashMap::new());
    }
    let re = CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(re) = map.get(&pat) {
            return Some(re.clone());
        }
        let compiled = Regex::new(&pat).ok()?;
        if map.len() >= 64 {
            map.clear();
        }
        map.insert(pat, compiled.clone());
        Some(compiled)
    });
    re.is_some_and(|r| r.is_match(text))
}

pub fn jimaku_episode_score(name: &str, episode: f64) -> i64 {
    if let Some((a, b)) = episode_range(name) {
        return if episode >= a && episode <= b { 45 } else { 0 };
    }
    let lower = norm(name);
    let clean = episode_text(name);
    let n = regex::escape(&js_number_format(episode));
    if cached_regex_is_match(format!(r"(?:^|[^a-z0-9])s\d{{1,2}}e0*{n}(?:[^0-9]|$)"), &lower) {
        return 65;
    }
    if cached_regex_is_match(format!(r"(?:^|[^a-z0-9])(?:ep|episode|e)0*{n}(?:[^0-9]|$)"), &clean) {
        return 58;
    }
    if cached_regex_is_match(format!(r"(?:^|[^a-z0-9])0*{n}[\s\u{{feff}}]*(?:화|회|편|話)"), &clean) {
        return 55;
    }
    let nums = bare_numbers(&clean);
    if nums.last() == Some(&episode) {
        50
    } else if nums.contains(&episode) {
        30
    } else if episode.fract() != 0.0 && cached_regex_is_match(format!(r"(?:^|[^a-z0-9])0*{n}(?:[^a-z0-9]|$)"), &clean) {
        50
    } else {
        0
    }
}

/// When no file names the episode and the files are numbered from 10 or later (a later season numbered from the
/// series' start), the shift to add to the episode.
fn absolute_shift(names: &[&str], episode: f64) -> Option<f64> {
    let nums: Vec<f64> = names.iter().filter_map(|n| detect_episode(n)).filter(|n| n.fract() == 0.0).collect();
    let min = nums.iter().copied().fold(f64::INFINITY, f64::min);
    let max = nums.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !min.is_finite() || min < 10.0 {
        return None;
    }
    (episode + min - 1.0 <= max).then_some(min - 1.0)
}

fn media_titles(media: &Value) -> Vec<String> {
    let title = media.get("title");
    let mut out: Vec<String> = ["romaji", "english", "native"].iter().filter_map(|k| title.and_then(|t| t.get(*k)).and_then(Value::as_str).map(str::to_string)).collect();
    out.extend(list(media.get("synonyms")).iter().filter_map(Value::as_str).map(str::to_string));
    out
}

/// The AniList search result for a title: an exact title match counts most, then the same season, the same year, a TV series.
pub fn pick_anilist<'a>(media: &'a [Value], title: &str, year: Option<i64>) -> Option<&'a Value> {
    let wanted = compare_key(title);
    let season = title_season(title).unwrap_or(1);
    media
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let titles = media_titles(m);
            let mut score = -(i as i64);
            if titles.iter().any(|t| compare_key(t) == wanted) {
                score += 100;
            }
            let m_season = titles.iter().filter_map(|t| title_season(t)).max().unwrap_or(1);
            score += if m_season == season { 40 } else { -40 };
            if year.is_some() && m.get("seasonYear").and_then(Value::as_i64) == year {
                score += 25;
            }
            score += match m.get("format").and_then(Value::as_str) {
                Some("TV") => 6,
                Some("TV_SHORT" | "ONA") => 3,
                _ => 0,
            };
            (score, i, m)
        })
        .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)))
        .map(|(_, _, m)| m)
}

/// The work's AniList id and the titles it goes by.
pub(crate) async fn jimaku_anilist_id(app: &App, anime: &Map<String, Value>) -> Option<(i64, Vec<String>)> {
    let title = s(anime.get("title"));
    let id = js_number(anime.get("anilistId"));
    if id != 0.0 && id.is_finite() {
        return Some((id as i64, vec![title]));
    }
    if title.is_empty() || has_hangul(&title) {
        return None;
    }
    let query = "query($search:String){Page(perPage:10){media(search:$search,type:ANIME,sort:SEARCH_MATCH){id format seasonYear synonyms title{romaji english native}}}}";
    let root = anilist(app, query, json!({ "search": title.replace('…', "...") })).await.ok()?;
    let media = list(root.get("Page").and_then(|p| p.get("media")));
    let year = js_number(anime.get("year"));
    let year = (year.is_finite() && year > 1900.0).then_some(year as i64);
    let pick = pick_anilist(media, &title, year)?;
    let mid = js_number(pick.get("id"));
    if mid == 0.0 || !mid.is_finite() {
        return None;
    }
    let mut titles = media_titles(pick);
    titles.push(title);
    Some((mid as i64, titles))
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
    let (anilist_id, titles) = jimaku_anilist_id(app, anime).await.ok_or("AniList 작품을 찾지 못해 Jimaku를 검색할 수 없습니다.")?;
    let entries = jimaku_entry_ids(app, anilist_id, &titles).await?;
    if entries.is_empty() {
        return Err("Jimaku에 이 작품의 자막이 없습니다.".into());
    }
    let mut files: Vec<Value> = Vec::new();
    let mut first_err = None;
    for res in join_all(entries.iter().map(|e| jimaku_files(app, e))).await {
        match res {
            Ok(found) => {
                for f in found {
                    if !files.iter().any(|g| g["name"] == f["name"]) {
                        files.push(f);
                    }
                }
            }
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    if files.is_empty() {
        if let Some(e) = first_err {
            return Err(e);
        }
    }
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
        base + lang + s_bonus + release_version(name)
    };
    let is_archive = |f: &Value| f["archive"].as_bool() == Some(true);
    let all: Vec<&str> = files.iter().map(|f| f["name"].as_str().unwrap_or("")).collect();
    let season_keep = season_filter(&all, &s(anime.get("title")));
    let direct: Vec<&str> = files.iter().filter(|f| !is_archive(f)).map(|f| f["name"].as_str().unwrap_or("")).filter(|n| !is_extra(n)).collect();
    let movie = episode == 1.0 && !direct.iter().any(|n| jimaku_episode_score(n, 2.0) > 0);
    let mut target = episode;
    if !movie && !direct.iter().any(|n| file_score(n, episode, season_keep) > 0) {
        let same_season: Vec<&str> = direct.iter().copied().filter(|n| season_keep.is_none() || explicit_season(n).is_none() || explicit_season(n) == season_keep).collect();
        if let Some(shift) = absolute_shift(&same_season, episode) {
            target = episode + shift;
        }
    }
    let mut list: Vec<Value> = files
        .into_iter()
        .filter_map(|file| {
            let name = file["name"].as_str().unwrap_or("");
            let score = if movie {
                1
            } else {
                let sc = file_score(name, target, season_keep);
                if sc == 0 && is_archive(&file) && episode_range(name).is_none() && detect_episode(name).is_none() { 15 } else { sc }
            };
            if score <= 0 {
                return None;
            }
            let mut obj = file.as_object().cloned().unwrap_or_default();
            obj.insert("anilistId".into(), json!(anilist_id));
            obj.insert("score".into(), json!(score));
            if target != episode {
                obj.insert("episode".into(), json!(json_number(target)));
            }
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
    let top_score = list.iter().filter_map(|f| f["score"].as_i64()).max().unwrap_or(0);
    let best_idx = list
        .iter()
        .enumerate()
        .map(|(i, f)| (i, jimaku_likeness(f["name"].as_str().unwrap_or(""), preferred)))
        // The remembered release only goes first among the best matches: never a pack over a file naming the episode.
        .filter(|(i, l)| *l >= 0.8 && list[*i]["score"].as_i64().unwrap_or(0) >= top_score)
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

/// The subtitle file of an episode among an archive's file names: of the work's season when the files state it,
/// numbered from the series' start when no file names the episode; its only subtitle when none does.
fn pick_archive_subtitle(names: &[String], episode: f64, title: &str) -> Option<usize> {
    let subs: Vec<(usize, &str)> = names.iter().enumerate().filter(|(_, n)| !is_mac_metadata(n) && format_score(&file_ext(n)).is_some()).map(|(i, n)| (i, n.as_str())).collect();
    let sub_names: Vec<&str> = subs.iter().map(|(_, n)| *n).collect();
    let season = season_filter(&sub_names, title);
    let rank = |n: &str| {
        let lower = norm(n);
        format_score(&file_ext(n)).unwrap_or(0) + if lower.contains(".ja") || lower.contains("jpn") { 6 } else { 0 } + release_version(n)
    };
    let best = |ep: f64| {
        subs.iter()
            .map(|(i, n)| (file_score(n, ep, season), rank(n), *i))
            .filter(|(sc, _, _)| *sc > 0)
            .max_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(b.2.cmp(&a.2)))
            .map(|(_, _, i)| i)
    };
    best(episode)
        .or_else(|| {
            let regular: Vec<&str> = sub_names.iter().copied().filter(|n| !is_extra(n) && (season.is_none() || explicit_season(n).is_none() || explicit_season(n) == season)).collect();
            absolute_shift(&regular, episode).and_then(|shift| best(episode + shift))
        })
        .or_else(|| (subs.len() == 1).then(|| subs[0].0))
}

/// macOS archive leftovers: "__MACOSX/" folders and "._name" AppleDouble files (metadata, not subtitles).
fn is_mac_metadata(path: &str) -> bool {
    let path = path.replace(char::from(92), "/");
    path.split('/').any(|p| p == "__MACOSX") || path.rsplit('/').next().is_some_and(|base| base.starts_with("._"))
}

pub(super) const SEVEN_Z_MAGIC: &[u8] = b"7z\xBC\xAF\x27\x1C";

fn is_archive_data(data: &[u8]) -> bool {
    data.starts_with(b"PK") || data.starts_with(SEVEN_Z_MAGIC) || super::is_rar_magic(data)
}

/// 7z extraction of subtitle and font files into `dir`, with extract_community_archive's size limits.
pub(super) fn extract_7z(data: &[u8], dir: &Path) -> Result<Vec<PathBuf>, String> {
    static WANTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(ass|ssa|srt|vtt|smi|sami|ttf|otf|ttc)$").unwrap());
    const ENTRY_LIMIT: u64 = 100 * 1024 * 1024;
    const TOTAL_LIMIT: u64 = 300 * 1024 * 1024;
    let mut reader = sevenz_rust2::ArchiveReader::new(std::io::Cursor::new(data), sevenz_rust2::Password::empty()).map_err(|e| format!("7z 구조를 읽지 못했습니다: {e}"))?;
    let mut files: Vec<PathBuf> = Vec::new();
    let mut total: u64 = 0;
    let mut failure: Option<String> = None;
    reader
        .for_each_entries(|entry, read| {
            if entry.is_directory() || is_mac_metadata(entry.name()) || !WANTED.is_match(entry.name()) {
                return Ok(true);
            }
            total += entry.size;
            if entry.size > ENTRY_LIMIT || total > TOTAL_LIMIT {
                failure = Some("7z 자막 크기 제한을 초과했습니다.".into());
                return Ok(false);
            }
            let mut buf = Vec::with_capacity(entry.size.min(16 * 1024 * 1024) as usize);
            read.take(ENTRY_LIMIT + 1).read_to_end(&mut buf)?;
            let clean = super::community_file_name(entry.name());
            let mut out = dir.join(&clean);
            let mut n = 1usize;
            while out.exists() {
                out = dir.join(format!("{n}_{clean}"));
                n += 1;
            }
            std::fs::write(&out, buf)?;
            files.push(out);
            Ok(true)
        })
        .map_err(|e| format!("7z 압축 해제 실패: {e}"))?;
    match failure {
        Some(e) => Err(e),
        None => Ok(files),
    }
}

/// The episode's subtitle (bytes and file name) out of a Jimaku ZIP or 7z; its fonts are copied to `out_dir`.
fn archive_subtitle(app: &App, data: &[u8], episode: f64, title: &str, out_dir: &Path) -> Result<(Vec<u8>, String), String> {
    static FONT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(ttf|otf|ttc)$").unwrap());
    let tmp = super::make_temp_dir(&app.config.user_data.join("subtitles").join("jimaku").join(".tmp"), "arc_")?;
    let result = (|| -> Result<(Vec<u8>, String), String> {
        let files = if data.starts_with(SEVEN_Z_MAGIC) {
            extract_7z(data, &tmp)?
        } else if super::is_rar_magic(data) {
            super::extract_rar(data, &tmp)?
        } else {
            super::extract_community_archive(data, &tmp)?.ok_or("Jimaku 압축 파일을 읽지 못했습니다.")?
        };
        let names: Vec<String> = files.iter().map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
        let idx = pick_archive_subtitle(&names, episode, title).ok_or_else(|| format!("압축 파일에서 {}화 자막을 찾지 못했습니다.", js_number_format(episode)))?;
        for (path, name) in files.iter().zip(&names) {
            if FONT.is_match(name) {
                let _ = std::fs::copy(path, out_dir.join(name));
            }
        }
        let bytes = std::fs::read(&files[idx]).map_err(|e| e.to_string())?;
        Ok((bytes, names[idx].clone()))
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

const ARCHIVE_KEEP: Duration = Duration::from_secs(7 * 86_400);

fn url_hash(url: &str) -> u64 {
    url.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

fn is_fresh(path: &Path) -> bool {
    std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age < ARCHIVE_KEEP)
}

/// A Jimaku file's bytes. Archive packs are kept a week, so the pack's other episodes don't download it again.
async fn jimaku_bytes(app: &App, url: &str, entry: &str, archive: bool) -> Result<Vec<u8>, String> {
    let cache_dir = app.config.user_data.join("subtitles").join("jimaku").join(".archives");
    let cached = cache_dir.join(format!("{entry}_{:016x}", url_hash(url)));
    if archive && is_fresh(&cached) {
        if let Ok(data) = std::fs::read(&cached) {
            if is_archive_data(&data) {
                return Ok(data);
            }
        }
    }
    let buf = super::download_buffer(app, url, Some(&format!("{JIMAKU_WEB}/entry/{entry}"))).await?;
    if is_archive_data(&buf.data) && std::fs::create_dir_all(&cache_dir).is_ok() {
        for old in std::fs::read_dir(&cache_dir).into_iter().flatten().flatten() {
            if !is_fresh(&old.path()) {
                let _ = std::fs::remove_file(old.path());
            }
        }
        let _ = std::fs::write(&cached, &buf.data);
    }
    Ok(buf.data)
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
    let archive = file.get("archive").and_then(Value::as_bool) == Some(true);
    let bytes = jimaku_bytes(app, &url, &entry, archive).await?;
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
    let from_archive = is_archive_data(&bytes);
    let (data, name) = if from_archive {
        // jimaku:list's file episode is the one its files are numbered by (a later season numbered from the start).
        let inner_ep = js_number(file.get("episode"));
        let inner_ep = if inner_ep != 0.0 && inner_ep.is_finite() { inner_ep } else { ep_num };
        archive_subtitle(app, &bytes, inner_ep, &s(anime.get("title")), &dir)?
    } else {
        (bytes, js_string(file.get("name")))
    };
    let text = japanese_subtitle_text(&data);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
    let head: String = text.chars().take(8192).collect();
    let fallback_ext = match name.rfind('.') {
        Some(i) if i > 0 => name[i..].to_lowercase(),
        _ => String::new(),
    };
    let ext = super::community_subtitle_ext(head.as_bytes()).map(str::to_string).unwrap_or(fallback_ext);
    let clean = super::community_file_name(&name);
    let stem = EXT_STRIP.replace(&clean, "");
    let out = dir.join(format!("{stem}{ext}"));
    std::fs::write(&out, &text).map_err(|e| e.to_string())?;
    let mut res = subfile::result(app, &out);
    res.insert("source".into(), json!("jimaku"));
    res.insert("label".into(), json!("Jimaku 자막"));
    res.insert("name".into(), file.get("name").cloned().unwrap_or(Value::Null));
    if from_archive {
        res.insert("innerName".into(), json!(name));
    }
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

    #[test]
    fn season_and_noise_numbers_are_not_episodes() {
        assert_eq!(jimaku_episode_score("Show Season 2 - 05.ass", 2.0), 0);
        assert_eq!(jimaku_episode_score("Show 2nd Season - 05.ass", 2.0), 0);
        assert_eq!(jimaku_episode_score("Show S2 - 05.ass", 2.0), 0);
        assert_eq!(jimaku_episode_score("Show S2 - 05.ass", 5.0), 50);
        assert_eq!(jimaku_episode_score("[EG]Victory Gundam BD 01 (1080p 10bit)[E51A79B4].ja.srt", 1.0), 50);
        assert_eq!(jimaku_episode_score("[EG]Victory Gundam BD 01 (1080p 10bit)[E51A79B4].ja.srt", 10.0), 0);
        assert_eq!(jimaku_episode_score("Show (2019) - 03 [x264 AAC 2.0].ass", 2.0), 0);
        // A number in the title still counts, but below the episode at the end.
        assert_eq!(jimaku_episode_score("86 - 03.ass", 3.0), 50);
        assert_eq!(jimaku_episode_score("86 - 03.ass", 86.0), 30);
    }

    #[test]
    fn absolute_numbering_shift() {
        let names = ["Show - 13.ass", "Show - 14.ass", "Show - 24.ass"];
        assert_eq!(absolute_shift(&names, 2.0), Some(12.0));
        assert_eq!(absolute_shift(&names, 13.0), None);
        assert_eq!(absolute_shift(&["Show - 02.ass", "Show - 03.ass"], 1.0), None);
    }

    #[test]
    fn archive_pick() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        let names = v(&["Show - 01.ass", "Show - 02.ass", "font.ttf"]);
        assert_eq!(pick_archive_subtitle(&names, 2.0, "Show"), Some(1));
        assert_eq!(pick_archive_subtitle(&names, 3.0, "Show"), None);
        assert_eq!(pick_archive_subtitle(&v(&["Movie.ass"]), 1.0, "Movie"), Some(0));
        // Another season's file and the extras are passed over; a later season numbered from the start is shifted.
        let seasons = v(&["Show.S01E03.ass", "Show.S02E03.ass", "Show OVA 03.ass"]);
        assert_eq!(pick_archive_subtitle(&seasons, 3.0, "Show Season 2"), Some(1));
        assert_eq!(pick_archive_subtitle(&seasons, 3.0, "Show"), Some(0));
        let absolute = v(&["Show - 13.ass", "Show - 14.ass", "Show - 24.ass"]);
        assert_eq!(pick_archive_subtitle(&absolute, 2.0, "Show 2"), Some(1));
    }

    #[test]
    fn normalized_kanji_extras_and_versions() {
        assert_eq!(jimaku_episode_score("ショー 第三話.ass", 3.0), 55);
        assert_eq!(jimaku_episode_score("ショー 第十二話.srt", 12.0), 55);
        assert_eq!(jimaku_episode_score("ショー ＃０５.ass", 5.0), 50);
        assert_eq!(kanji_number("二十五"), Some(25));
        assert_eq!(file_score("Show - NCOP 01.ass", 1.0, None), 10);
        assert_eq!(file_score("Show.S01E01.ass", 1.0, Some(2)), 0);
        assert_eq!(release_version("Show - 03v2.ass"), 2);
        assert_eq!(season_filter(&["Show.S02E01.ass"], "Show Season 2"), Some(2));
        assert_eq!(season_filter(&["Show - 01.ass"], "Show Season 2"), None);
    }

    #[test]
    fn detective_conan_logs() {
        // Numbers in episode titles and 4-digit episodes.
        assert_eq!(jimaku_episode_score("Detective Conan - 1122 「張り込み3」 (NTV 1920x1080 x264 AAC).ass", 3.0), 0);
        assert_eq!(jimaku_episode_score("Detective Conan - 1122 「張り込み3」 (NTV 1920x1080 x264 AAC).ass", 1122.0), 50);
        assert_eq!(jimaku_episode_score("名探偵コナン.S01E03.第003話.「アイドル密室殺人事件」.WEBRip.Amazon.ja-jp[sdh].srt", 3.0), 65);
        // AppleDouble files are passed over for the real subtitle.
        let names: Vec<String> = ["._名探偵コナンS1 E3 - 第3話_アイドル密室殺人事件_(AMAZON PRIME).srt", "名探偵コナンS1 E3 - 第3話_アイドル密室殺人事件_(AMAZON PRIME).srt"].iter().map(|s| s.to_string()).collect();
        assert_eq!(pick_archive_subtitle(&names, 3.0, "Detective Conan"), Some(1));
        assert!(is_mac_metadata("__MACOSX/x/a.srt"));
        assert!(!is_mac_metadata("a/b.srt"));
    }

    #[test]
    fn archive_magic() {
        assert!(is_archive_data(&[b"PK".as_slice(), b"rest"].concat()));
        assert!(is_archive_data(&[SEVEN_Z_MAGIC, b"rest"].concat()));
        assert!(!is_archive_data(b"[Script Info]"));
        assert!(extract_7z(b"not a 7z", std::path::Path::new(".")).is_err());
    }

    #[test]
    fn anilist_pick_prefers_season() {
        let media = vec![
            json!({"id": 1, "format": "TV", "seasonYear": 2019, "synonyms": [], "title": {"romaji": "Show", "english": "Show"}}),
            json!({"id": 2, "format": "TV", "seasonYear": 2022, "synonyms": [], "title": {"romaji": "Show 2nd Season", "english": "Show Season 2"}}),
        ];
        assert_eq!(pick_anilist(&media, "Show Season 2", None).unwrap()["id"], 2);
        assert_eq!(pick_anilist(&media, "Show", None).unwrap()["id"], 1);
    }

    #[test]
    fn index_links_entries() {
        let html = r#"<div class="entry" data-extra='{"anilist_id":5,"name":"A"}'><a href="/entry/10">A</a></div>
            <div class="entry" data-extra='{"anilist_id":5,"name":"A2"}'><a href="/entry/11">A2</a></div>
            <div class="entry" data-extra='{"anilist_id":null,"name":"Lone Show"}'><a href="/entry/12">L</a></div>"#;
        let (linked, unlinked) = parse_jimaku_index(html);
        assert_eq!(linked[&5], vec!["10".to_string(), "11".to_string()]);
        assert_eq!(unlinked, vec![(vec![compare_key("Lone Show")], "12".to_string())]);
    }
}
