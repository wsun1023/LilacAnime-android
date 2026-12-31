//! Site, cross-site (RE:Anime, Miruro) and Korean-site (애니24, 링크애니, Linkkf) subtitle tracks
//! (cross-site-tracks.cjs, korean-site-subtitles.cjs, and main.cjs' reanimeSubtitleTracks / miruroSubtitleTracks /
//! ohliEpisodeSubtitle / linkaniEpisodeSubtitle).

use crate::ipc::meta::titles::{has_hangul, js_len, js_trim, nfkc, work_key};
use crate::ipc::meta::{anilist, read_cache, write_cache};
use crate::ipc::play::{self, page::StreamOptions};
use crate::ipc::sites::{enc, index as site_index, js_text, linkani, linkkf, miruro, moeni, now_ms, ohli24, provider_fetch, reanime};
use crate::ipc::subfile::{self, LINKKF_UA};
use crate::ipc::{js_number, js_number_format, js_string, json_number, truthy, Answer};
use crate::server::App;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

const DAY: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
const TRUSTED_IDS: [&str; 3] = ["reanime", "miruro", "linkkf"];
const KOREAN_SITES: [&str; 4] = ["ohli24", "linkani", "linkkf", "moeni"];
const CROSS_SITE_FILE: &str = "cross-site-anilist.json";
const KOREAN_SITE_FILE: &str = "korean-site-subtitles.json";

type SharedOpt = Shared<BoxFuture<'static, Result<Option<Value>, String>>>;
type SharedVal = Shared<BoxFuture<'static, Result<Value, String>>>;

#[derive(Default)]
pub struct TracksState {
    cross_disk: Mutex<Option<Map<String, Value>>>,
    cross_pending: Mutex<HashMap<String, SharedOpt>>,
    track_cache: Mutex<HashMap<String, (f64, SharedVal)>>,
    korean_disk: Mutex<Option<Map<String, Value>>>,
    korean_pending: Mutex<HashMap<String, SharedOpt>>,
    korean_details: Mutex<HashMap<String, (f64, SharedVal)>>,
    korean_files: Mutex<HashMap<String, (f64, SharedVal)>>,
}

fn state(app: &App) -> &TracksState {
    &app.ipc.subfind.tracks
}

fn s(value: Option<&Value>) -> String {
    match value {
        Some(v) if truthy(v) => js_string(Some(v)),
        _ => String::new(),
    }
}

fn has_kana_kanji(text: &str) -> bool {
    text.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c))
}

fn is_http(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

// --- Pure helpers (cross-site-tracks.cjs & korean-site-subtitles.cjs) ----------------------------------------------

pub fn native_of(anime: &Map<String, Value>) -> String {
    let value = js_trim(&s(anime.get("title_japanese"))).to_string();
    if !value.is_empty() && has_kana_kanji(&value) && !has_hangul(&value) { value } else { String::new() }
}

pub fn original_title(value: &str) -> String {
    let text = js_trim(value).to_string();
    if !text.is_empty() && !has_hangul(&text) { text } else { String::new() }
}

pub fn year_of(anime: &Map<String, Value>) -> Option<i64> {
    static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:19|20)\d{2}").unwrap());
    let from = |k: &str| YEAR.find(&s(anime.get(k))).and_then(|m| m.as_str().parse::<i64>().ok());
    from("year").or_else(|| from("aired")).filter(|&y| y != 0)
}

fn media_year(media: &Value) -> Option<i64> {
    let sy = js_number(media.get("seasonYear"));
    if sy != 0.0 && sy.is_finite() {
        return Some(sy as i64);
    }
    let sd = js_number(media.get("startDate").and_then(|d| d.get("year")));
    if sd != 0.0 && sd.is_finite() { Some(sd as i64) } else { None }
}

fn by_year(same: Vec<Value>, year: Option<i64>) -> Option<Value> {
    let Some(year) = year else { return same.into_iter().next() };
    if let Some(m) = same.iter().find(|m| media_year(m) == Some(year)) {
        return Some(m.clone());
    }
    if let Some(m) = same.iter().find(|m| (media_year(m).unwrap_or(0) - year).abs() <= 1) {
        return Some(m.clone());
    }
    if same.len() == 1 { same.into_iter().next() } else { None }
}

pub fn pick_by_native(list: &[Value], native: &str, year: Option<i64>) -> Option<Value> {
    let key = work_key(native);
    if key.is_empty() {
        return None;
    }
    let same: Vec<Value> = list.iter().filter(|m| work_key(&s(m.get("title").and_then(|t| t.get("native")))) == key).cloned().collect();
    by_year(same, year)
}

pub fn pick_by_title(list: &[Value], title: &str, year: Option<i64>) -> Option<Value> {
    let key = work_key(title);
    if key.is_empty() {
        return None;
    }
    let same: Vec<Value> = list
        .iter()
        .filter(|m| {
            let mut names = Vec::new();
            if let Some(t) = m.get("title") {
                for f in ["english", "romaji"] {
                    let v = s(t.get(f));
                    if !v.is_empty() {
                        names.push(work_key(&v));
                    }
                }
            }
            if let Some(syns) = m.get("synonyms").and_then(Value::as_array) {
                for syn in syns {
                    if truthy(syn) {
                        names.push(work_key(&js_string(Some(syn))));
                    }
                }
            }
            names.iter().any(|n| n == &key)
        })
        .cloned()
        .collect();
    by_year(same, year)
}

pub fn language_key(track: &Value) -> String {
    static KO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^a-z])(?:ko|kor)(?:[^a-z]|$)|korean|한국").unwrap());
    static EN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^a-z])(?:en|eng)(?:[^a-z]|$)|english").unwrap());
    static JA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^a-z])(?:ja|jpn)(?:[^a-z]|$)|japanese|日本").unwrap());
    static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}(_-]").unwrap());
    let text = format!("{} {}", s(track.get("language")), s(track.get("label"))).to_lowercase();
    if KO.is_match(&text) {
        return "ko".into();
    }
    if EN.is_match(&text) {
        return "en".into();
    }
    if JA.is_match(&text) {
        return "ja".into();
    }
    let fallback = s(track.get("language").filter(|v| truthy(v)).or(track.get("label"))).to_lowercase();
    let first = SPLIT.split(&fallback).next().unwrap_or("");
    if first.is_empty() { "und".into() } else { first.to_string() }
}

pub fn merge_tracks(reanime: Vec<Value>, miruro: Vec<Value>) -> Vec<Value> {
    let have: HashSet<String> = reanime.iter().map(language_key).collect();
    let mut out = reanime;
    out.extend(miruro.into_iter().filter(|t| !have.contains(&language_key(t))));
    out
}

pub fn korean_season(title: &str) -> u32 {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(\d+)[\s\u{feff}]*기|시즌[\s\u{feff}]*(\d+)|(\d+)(?:st|nd|rd|th)[\s\u{feff}]*season|season[\s\u{feff}]*(\d+)").unwrap());
    let value = nfkc(title);
    for c in RE.captures_iter(&value) {
        if let Some(m) = c.get(1) {
            let after = &value[c.get(0).unwrap().end()..];
            if after.chars().next().is_some_and(crate::ipc::meta::titles::is_hangul) {
                continue;
            }
            if let Ok(n) = m.as_str().parse::<u32>() {
                if n > 0 {
                    return n;
                }
            }
        } else if let Some(m) = c.get(2).or(c.get(3)).or(c.get(4)) {
            if let Ok(n) = m.as_str().parse::<u32>() {
                if n > 0 {
                    return n;
                }
            }
        }
    }
    1
}

pub fn korean_base(title: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\d+[\s\u{feff}]*기|시즌[\s\u{feff}]*\d+|\d+(?:st|nd|rd|th)[\s\u{feff}]*season|season[\s\u{feff}]*\d+").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{P}\p{S}]").unwrap());
    let value = nfkc(title).to_lowercase();
    let mut replaced = String::with_capacity(value.len());
    let mut last = 0;
    for m in RE.find_iter(&value) {
        let matched = m.as_str();
        if matched.ends_with('기') && value[m.end()..].chars().next().is_some_and(crate::ipc::meta::titles::is_hangul) {
            continue;
        }
        replaced.push_str(&value[last..m.start()]);
        replaced.push(' ');
        last = m.end();
    }
    replaced.push_str(&value[last..]);
    OTHER.replace_all(&replaced, "").chars().filter(|c| !crate::ipc::meta::titles::js_space(*c)).collect()
}

pub fn native_season(native: &str) -> Option<u32> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"s(\d+)").unwrap());
    RE.captures(&work_key(native)).and_then(|c| c[1].parse::<u32>().ok())
}

pub fn korean_candidates(hits: Vec<(String, String)>, titles: &[String], native: &str) -> Vec<(String, String)> {
    let extra = native_season(native);
    let wanted: Vec<(String, Vec<u32>)> = titles
        .iter()
        .map(|title| {
            let mut seasons = vec![korean_season(title)];
            if let Some(ex) = extra {
                seasons.push(ex);
            }
            (korean_base(title), seasons)
        })
        .filter(|(base, _)| js_len(base) >= 2)
        .collect();
    hits.into_iter()
        .filter(|(_, title)| {
            let base = korean_base(title);
            let season = korean_season(title);
            wanted.iter().any(|(wb, ws)| *wb == base && ws.contains(&season))
        })
        .collect()
}

pub fn same_work(detail_native: &str, detail_anilist: Option<i64>, work_native: &str, work_anilist: Option<i64>) -> bool {
    let (mine, theirs) = (work_key(work_native), work_key(detail_native));
    if !mine.is_empty() && !theirs.is_empty() {
        return mine == theirs;
    }
    matches!((detail_anilist, work_anilist), (Some(a), Some(b)) if a != 0 && a == b)
}

fn episode_of(episodes: &[Value], number: f64) -> Option<Value> {
    episodes
        .iter()
        .find(|item| js_number(item.get("number")) == number && !item.get("special").is_some_and(truthy) && !item.get("dub").is_some_and(truthy))
        .cloned()
}

// --- Site subtitle track fetchers ----------------------------------------------------------------------------------

/// reanimeSubtitleTracks (provider:subtitle-tracks): subtitle track list from FlixCloud HTML without opening WebView.
pub async fn reanime_subtitle_tracks(app: &Arc<App>, episode: &Value) -> Answer {
    let servers = play::reanime_servers(app, episode).await?;
    for server in servers {
        if let Ok(html) = provider_fetch(app, &server.url, false, Some(&format!("{}/", reanime::WEB))).await {
            let tracks = subfile::flix_tracks(&js_text(&html));
            if !tracks.is_empty() {
                return Ok(json!({ "tracks": tracks, "referer": server.url }));
            }
        }
    }
    Ok(json!({ "tracks": [], "referer": "" }))
}

/// miruroIdByAnilist: finds Miruro's show id by searching its titles and matching external_ids.anilist[0].
async fn miruro_id_by_anilist(app: &Arc<App>, anilist_id: f64, titles: &[String]) -> Result<Option<String>, String> {
    let mut seen = HashSet::new();
    for title in titles.iter().filter(|t| !t.is_empty() && seen.insert((*t).clone())) {
        let root = miruro::api(app, "anime", &[("q", Some(title.clone())), ("limit", Some("15".into()))]).await?;
        let hit = root
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|raw| js_number(raw.get("external_ids").and_then(|e| e.get("anilist")).and_then(|a| a.get(0))) == anilist_id);
        if let Some(hit) = hit {
            let id = s(hit.get("id"));
            if !id.is_empty() {
                return Ok(Some(id));
            }
        }
    }
    Ok(None)
}

/// miruroSubtitleTracks: subtitle files of Miruro's SOFT servers, remembering their Referer/Origin headers.
async fn miruro_subtitle_tracks(app: &Arc<App>, anime_id: &str, number: f64) -> Result<Value, String> {
    static EXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(?:vtt|srt|ass)$").unwrap());
    let root = miruro::api(app, &format!("anime/{anime_id}/episodes/{}/play", js_number_format(number)), &[]).await?;
    let mut tracks: Vec<Value> = Vec::new();
    for track in root.get("tracks").and_then(Value::as_array).into_iter().flatten() {
        if play::miruro_kind(&js_string(track.get("track"))) != Some("soft") {
            continue;
        }
        let mut providers: Vec<&Value> = track.get("providers").and_then(Value::as_array).into_iter().flatten().collect();
        providers.sort_by_key(|p| play::known(&js_string(p.get("provider"))));
        for provider in providers {
            let headers = play::with_origin(provider.get("servers").and_then(Value::as_array).and_then(|l| l.first()).and_then(|s| s.get("headers")));
            for item in provider.get("subtitles").and_then(Value::as_array).into_iter().flatten() {
                let file = s(item.get("file"));
                if !file.to_ascii_lowercase().starts_with("https://") {
                    continue;
                }
                let language = item.get("language").filter(|v| truthy(v)).map_or("und".to_string(), |v| js_string(Some(v)));
                let raw_label = s(item.get("label").filter(|v| truthy(v)).or(item.get("language")));
                let label = EXT.replace(&raw_label, "").trim().to_string();
                let format = item.get("format").filter(|v| truthy(v)).map_or("vtt".to_string(), |v| js_string(Some(v))).to_lowercase();
                let entry = json!({
                    "url": file,
                    "language": language,
                    "label": if label.is_empty() { "자막".to_string() } else { label },
                    "format": format,
                });
                let key = format!("{}|{}", entry["language"].as_str().unwrap_or(""), entry["label"].as_str().unwrap_or(""));
                if tracks.iter().any(|other| other["url"] == entry["url"] || format!("{}|{}", other["language"].as_str().unwrap_or(""), other["label"].as_str().unwrap_or("")) == key) {
                    continue;
                }
                play::store_tracks(app, std::slice::from_ref(&entry), &headers);
                tracks.push(entry);
            }
        }
    }
    Ok(json!({ "tracks": tracks, "referer": "" }))
}

/// ohliEpisodeSubtitle: 애니24 episode's own Korean subtitle file (without hidden WebView), or None.
async fn ohli_episode_subtitle(app: &App, episode: &Value) -> Option<Map<String, Value>> {
    let root = ohli24::page(app, &s(episode.get("url"))).await.ok()?;
    let player = s(root.get("playing").and_then(|p| p.get("body")).and_then(|b| b.get("url")));
    if !is_http(&player) {
        return None;
    }
    let page = crate::ipc::sites::net_fetch(app, &player, &[("User-Agent", LINKKF_UA.into()), ("Referer", format!("{}/", ohli24::WEB))], Duration::from_secs(20)).await.ok()?;
    if !page.ok() {
        return None;
    }
    let files = play::listed_subtitles(&page.text());
    let (data, ext) = play::ohli_subtitle_file(app, &files, &player, false).await?;
    Some(subfile::save_provider(app, "ohli24", &data, ext))
}

/// linkaniEpisodeSubtitle: 링크애니 episode's own Korean subtitle file, or None.
async fn linkani_episode_subtitle(app: &App, episode: &Value) -> Option<Map<String, Value>> {
    static PLAYER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"var\s+player_aaaa\s*=\s*(\{[\s\S]*?\})\s*;?\s*</script>").unwrap());
    let html = linkani::fetch(app, &s(episode.get("url"))).await.ok()?;
    let player: Value = PLAYER.captures(&html).and_then(|c| serde_json::from_str(&c[1]).ok())?;
    let subtitle = play::linkani_own_subtitle(&player);
    if subtitle.is_empty() {
        return None;
    }
    play::linkani_save_subtitle(app, &subtitle).await.ok()
}

// --- crossSiteTracks (cross-site-anilist.json) ---------------------------------------------------------------------

async fn search_anilist(app: &App, search: &str) -> Result<Vec<Value>, String> {
    const QUERY: &str = "query($search:String){Page(perPage:10){media(search:$search,type:ANIME){id idMal format episodes seasonYear startDate{year} synonyms title{native english romaji}}}}";
    let root = anilist(app, QUERY, json!({ "search": search.replace('…', "...") })).await.map_err(|e| e.message)?;
    Ok(root.get("Page").and_then(|p| p.get("media")).and_then(Value::as_array).cloned().unwrap_or_default())
}

fn anime_titles(anime: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    let nat = native_of(anime);
    if !nat.is_empty() {
        out.push(nat);
    }
    for key in ["title_english", "title"] {
        let t = s(anime.get(key));
        if !t.is_empty() && !has_hangul(&t) {
            out.push(t);
        }
    }
    out
}

fn cross_store_get(app: &App, key: &str) -> Option<Value> {
    let mut slot = state(app).cross_disk.lock();
    let disk = slot.get_or_insert_with(|| read_cache(app, CROSS_SITE_FILE));
    disk.get(key).cloned()
}

fn cross_store_save(app: &App, key: String, entry: Value) {
    let mut slot = state(app).cross_disk.lock();
    let disk = slot.get_or_insert_with(|| read_cache(app, CROSS_SITE_FILE));
    disk.insert(key, entry);
    write_cache(app, CROSS_SITE_FILE, disk);
}

async fn cross_cached<F, Fut>(app: &Arc<App>, key: String, load: F) -> Result<Option<Value>, String>
where
    F: FnOnce(Arc<App>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<Map<String, Value>, String>> + Send + 'static,
{
    if let Some(known) = cross_store_get(app, &key) {
        let ttl = if known.get("id").is_some_and(truthy) { 30.0 * DAY } else { DAY };
        if now_ms() - js_number(known.get("at")) < ttl {
            return Ok(known.get("id").is_some_and(truthy).then_some(known));
        }
    }
    let future = {
        let mut pending = state(app).cross_pending.lock();
        if let Some(existing) = pending.get(&key) {
            existing.clone()
        } else {
            let (app_c, key_c) = (app.clone(), key.clone());
            let fut: SharedOpt = async move {
                let mut entry = load(app_c.clone()).await?;
                entry.insert("at".into(), json_number(now_ms()));
                let found = entry.get("id").is_some_and(truthy);
                let val = Value::Object(entry);
                cross_store_save(&app_c, key_c, val.clone());
                Ok(found.then_some(val))
            }
            .boxed()
            .shared();
            pending.insert(key.clone(), fut.clone());
            fut
        }
    };
    let result = future.await;
    state(app).cross_pending.lock().remove(&key);
    result
}

async fn lookup_anilist(app: &App, anime: &Map<String, Value>) -> Result<Option<Value>, String> {
    let native = native_of(anime);
    let year = year_of(anime);
    if !native.is_empty() {
        let list = search_anilist(app, &native).await?;
        if let Some(media) = pick_by_native(&list, &native, year) {
            return Ok(Some(media));
        }
    }
    let given_id = js_number(anime.get("anilistId"));
    if given_id != 0.0 && given_id.is_finite() {
        return Ok(Some(json!({ "id": json_number(given_id), "episodes": Value::Null })));
    }
    let mut seen = HashSet::new();
    for title in anime_titles(anime).into_iter().filter(|t| t != &native && seen.insert(t.clone())) {
        let list = search_anilist(app, &title).await?;
        if let Some(media) = pick_by_title(&list, &title, year) {
            return Ok(Some(media));
        }
    }
    Ok(None)
}

/// crossSiteTracks.anilistEntry: the AniList entry ({id, episodes, titles, native}) of a work, or None.
pub async fn anilist_entry(app: &Arc<App>, anime: &Map<String, Value>) -> Result<Option<Value>, String> {
    let provider = s(anime.get("provider"));
    let given = js_number(anime.get("anilistId"));
    if TRUSTED_IDS.contains(&provider.as_str()) && given != 0.0 && given.is_finite() {
        return Ok(Some(json!({
            "id": json_number(given),
            "episodes": Value::Null,
            "titles": anime_titles(anime),
            "native": original_title(&s(anime.get("title_japanese"))),
        })));
    }
    let id_or_title = s(anime.get("id").filter(|v| truthy(v)).or(anime.get("title")));
    let key = format!("{provider}:{id_or_title}");
    let anime_c = anime.clone();
    cross_cached(app, key, move |app| async move {
        let media = lookup_anilist(&app, &anime_c).await?;
        let mut titles: Vec<String> = Vec::new();
        let mut push_unique = |t: String| {
            if !t.is_empty() && !titles.contains(&t) {
                titles.push(t);
            }
        };
        if let Some(t) = media.as_ref().and_then(|m| m.get("title")) {
            for k in ["native", "english", "romaji"] {
                push_unique(s(t.get(k)));
            }
        }
        for t in anime_titles(&anime_c) {
            push_unique(t);
        }
        let media_id = js_number(media.as_ref().and_then(|m| m.get("id")));
        let media_eps = js_number(media.as_ref().and_then(|m| m.get("episodes")));
        let media_native = s(media.as_ref().and_then(|m| m.get("title")).and_then(|t| t.get("native")));
        let native_src = if !media_native.is_empty() { media_native } else { s(anime_c.get("title_japanese")) };
        let mut out = Map::new();
        out.insert("id".into(), if media_id != 0.0 && media_id.is_finite() { json_number(media_id) } else { Value::Null });
        out.insert("episodes".into(), if media_eps != 0.0 && media_eps.is_finite() { json_number(media_eps) } else { Value::Null });
        out.insert("titles".into(), json!(titles));
        out.insert("native".into(), json!(original_title(&native_src)));
        Ok(out)
    })
    .await
}

async fn miruro_id_cached(app: &Arc<App>, entry: &Value) -> Result<Option<String>, String> {
    let id = js_number(entry.get("id"));
    let titles: Vec<String> = entry.get("titles").and_then(Value::as_array).map(|l| l.iter().map(js_text).collect()).unwrap_or_default();
    let key = format!("miruro:{}", js_number_format(id));
    let found = cross_cached(app, key, move |app| async move {
        let found = miruro_id_by_anilist(&app, id, &titles).await?;
        let mut out = Map::new();
        out.insert("id".into(), found.map(Value::String).unwrap_or(Value::Null));
        Ok(out)
    })
    .await?;
    Ok(found.and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_string)).filter(|v| !v.is_empty()))
}

async fn episode_entry(app: &Arc<App>, anime: &Map<String, Value>, episode: &Map<String, Value>) -> Result<Option<Value>, String> {
    let number = js_number(episode.get("number"));
    if episode.get("special").is_some_and(truthy) || episode.get("dub").is_some_and(truthy) || !number.is_finite() || number.fract() != 0.0 || number <= 0.0 {
        return Ok(None);
    }
    let mut merged = anime.clone();
    let aid = anime.get("anilistId").filter(|v| truthy(v)).or_else(|| episode.get("anilistId").filter(|v| truthy(v))).cloned().unwrap_or(Value::Null);
    merged.insert("anilistId".into(), aid);
    let Some(entry) = anilist_entry(app, &merged).await? else { return Ok(None) };
    let eps = js_number(entry.get("episodes"));
    if eps != 0.0 && eps.is_finite() && number > eps {
        return Ok(None);
    }
    Ok(Some(entry))
}

/// provider:cross-site-tracks: RE:Anime + Miruro tracks for an episode played on another site.
pub async fn cross_site_tracks(app: &Arc<App>, anime_in: &Map<String, Value>, episode: &Map<String, Value>) -> Answer {
    let mut anime = anime_in.clone();
    let provider = s(anime.get("provider").filter(|v| truthy(v)).or(episode.get("provider")));
    anime.insert("provider".into(), json!(provider));
    let Some(entry) = episode_entry(app, &anime, episode).await? else {
        return Ok(json!({ "tracks": [], "referer": "" }));
    };
    let number = js_number(episode.get("number"));
    let entry_id = js_number(entry.get("id"));
    let key = format!("{provider}>{}:{}", js_number_format(entry_id), js_number_format(number));
    let future = {
        let mut cache = state(app).track_cache.lock();
        if let Some((at, fut)) = cache.get(&key) {
            if now_ms() - *at < 30.0 * 60.0 * 1000.0 {
                fut.clone()
            } else {
                cache.remove(&key);
                let fut = spawn_cross_tracks(app.clone(), provider.clone(), entry.clone(), number);
                cache.insert(key.clone(), (now_ms(), fut.clone()));
                fut
            }
        } else {
            let fut = spawn_cross_tracks(app.clone(), provider.clone(), entry.clone(), number);
            cache.insert(key.clone(), (now_ms(), fut.clone()));
            fut
        }
    };
    let result = future.await?;
    if result.get("tracks").and_then(Value::as_array).is_some_and(Vec::is_empty) {
        let mut cache = state(app).track_cache.lock();
        cache.remove(&key);
    }
    Ok(result)
}

fn spawn_cross_tracks(app: Arc<App>, provider: String, entry: Value, number: f64) -> SharedVal {
    async move {
        let entry_id = entry.get("id").cloned().unwrap_or(Value::Null);
        let reanime_fut = async {
            if provider == "reanime" {
                return Vec::new();
            }
            let ep = json!({ "anilistId": entry_id, "number": json_number(number), "dub": false });
            let Ok(res) = reanime_subtitle_tracks(&app, &ep).await else { return Vec::new() };
            let referer = s(res.get("referer"));
            res.get("tracks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|t| {
                    let mut m = t.as_object().cloned().unwrap_or_default();
                    m.insert("crossSite".into(), json!(true));
                    m.insert("origin".into(), json!("reanime"));
                    m.insert("referer".into(), json!(referer));
                    Value::Object(m)
                })
                .collect::<Vec<_>>()
        };
        let miruro_fut = async {
            if provider == "miruro" {
                return Vec::new();
            }
            let Ok(Some(mid)) = miruro_id_cached(&app, &entry).await else { return Vec::new() };
            let Ok(res) = miruro_subtitle_tracks(&app, &mid, number).await else { return Vec::new() };
            res.get("tracks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|t| {
                    let mut m = t.as_object().cloned().unwrap_or_default();
                    m.insert("crossSite".into(), json!(true));
                    m.insert("origin".into(), json!("miruro"));
                    m.insert("referer".into(), json!(""));
                    Value::Object(m)
                })
                .collect::<Vec<_>>()
        };
        let (reanime, miruro) = tokio::join!(reanime_fut, miruro_fut);
        let referer = reanime.first().and_then(|t| t.get("referer")).and_then(Value::as_str).unwrap_or("").to_string();
        let list = merge_tracks(reanime, miruro);
        let mut origins: Vec<String> = Vec::new();
        for t in &list {
            let o = s(t.get("origin"));
            if !o.is_empty() && !origins.contains(&o) {
                origins.push(o);
            }
        }
        Ok(json!({ "tracks": list, "referer": referer, "origin": origins.join(","), "anilistId": entry_id }))
    }
    .boxed()
    .shared()
}

// --- koreanSiteSubtitles (korean-site-subtitles.json) --------------------------------------------------------------

fn korean_store_get(app: &App, key: &str) -> Option<Value> {
    let mut slot = state(app).korean_disk.lock();
    let disk = slot.get_or_insert_with(|| read_cache(app, KOREAN_SITE_FILE));
    disk.get(key).cloned()
}

fn korean_store_save(app: &App, key: String, entry: Value) {
    let mut slot = state(app).korean_disk.lock();
    let disk = slot.get_or_insert_with(|| read_cache(app, KOREAN_SITE_FILE));
    disk.insert(key, entry);
    write_cache(app, KOREAN_SITE_FILE, disk);
}

async fn korean_site_detail(app: &Arc<App>, site: &str, ref_id: &str) -> Result<Value, String> {
    let key = format!("{site}:{ref_id}");
    let future = {
        let mut details = state(app).korean_details.lock();
        if let Some((at, fut)) = details.get(&key) {
            if now_ms() - *at < 10.0 * 60.0 * 1000.0 {
                fut.clone()
            } else {
                details.remove(&key);
                let fut = spawn_korean_detail(app.clone(), site.to_string(), ref_id.to_string());
                details.insert(key.clone(), (now_ms(), fut.clone()));
                fut
            }
        } else {
            let fut = spawn_korean_detail(app.clone(), site.to_string(), ref_id.to_string());
            details.insert(key.clone(), (now_ms(), fut.clone()));
            fut
        }
    };
    let res = future.await;
    if res.is_err() {
        state(app).korean_details.lock().remove(&key);
    }
    res
}

fn spawn_korean_detail(app: Arc<App>, site: String, ref_id: String) -> SharedVal {
    async move {
        match site.as_str() {
            "ohli24" => {
                let mut req = Map::new();
                req.insert("provider".into(), json!("ohli24"));
                req.insert("url".into(), json!(ref_id));
                req.insert("title".into(), json!(""));
                let res = ohli24::detail(&app, req).await?;
                let data = res.get("data").cloned().unwrap_or(Value::Null);
                let episodes = res.get("episodes").cloned().unwrap_or(json!([]));
                Ok(json!({ "anilistId": data.get("anilistId").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null), "native": s(data.get("title_japanese")), "episodes": episodes }))
            }
            "linkani" => {
                let mut req = Map::new();
                req.insert("provider".into(), json!("linkani"));
                req.insert("url".into(), json!(ref_id));
                req.insert("title".into(), json!(""));
                let res = linkani::detail(&app, req).await?;
                let data = res.get("data").cloned().unwrap_or(Value::Null);
                let episodes = res.get("episodes").cloned().unwrap_or(json!([]));
                Ok(json!({ "anilistId": data.get("anilistId").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null), "native": s(data.get("title_japanese")), "episodes": episodes }))
            }
            "linkkf" => {
                let refs = site_index::refs(&app, "linkkf");
                let item = refs.as_array().and_then(|l| l.iter().find(|e| js_string(e.get("id")) == ref_id)).cloned().unwrap_or(Value::Null);
                let servers = linkkf::servers(&app, Some(&json!(ref_id))).await?;
                let episodes = servers.as_array().and_then(|l| l.first()).and_then(|s| s.get("episodes")).cloned().unwrap_or(json!([]));
                Ok(json!({ "anilistId": item.get("anilistId").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null), "native": s(item.get("title_japanese")), "episodes": episodes }))
            }
            _ => Err(format!("unknown korean site {site}")),
        }
    }
    .boxed()
    .shared()
}

async fn korean_site_show(app: &Arc<App>, site: &str, work_anilist: i64, work_native: &str, anime: &Map<String, Value>) -> Option<String> {
    let key = if work_anilist != 0 {
        format!("korean:{site}:{work_anilist}")
    } else {
        format!("korean:{site}:{}:{}", s(anime.get("provider")), s(anime.get("id")))
    };
    if let Some(known) = korean_store_get(app, &key) {
        let ttl = if known.get("ref").is_some_and(truthy) { 30.0 * DAY } else { DAY };
        if now_ms() - js_number(known.get("at")) < ttl {
            return known.get("ref").and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string);
        }
    }
    let future = {
        let mut pending = state(app).korean_pending.lock();
        if let Some(existing) = pending.get(&key) {
            existing.clone()
        } else {
            let (app_c, site_s, native_s, anime_c, key_c) = (app.clone(), site.to_string(), work_native.to_string(), anime.clone(), key.clone());
            let fut: SharedOpt = async move {
                let mut found_ref: Option<String> = None;
                if site_s == "linkkf" {
                    let key_w = work_key(&native_s);
                    let refs = site_index::refs(&app_c, "linkkf");
                    if let Some(item) = refs.as_array().into_iter().flatten().find(|item| {
                        js_number(item.get("anilistId")) == work_anilist as f64 || (!key_w.is_empty() && work_key(&s(item.get("title_japanese"))) == key_w)
                    }) {
                        let id = s(item.get("id"));
                        if !id.is_empty() {
                            found_ref = Some(id);
                        }
                    }
                } else {
                    let title = s(anime_c.get("title"));
                    let titles = if has_hangul(&title) {
                        vec![title]
                    } else {
                        super::korean_title_candidates(&app_c, &title, &anime_c).await.unwrap_or_default()
                    };
                    let mut uniq: Vec<String> = Vec::new();
                    for t in &titles {
                        if !uniq.contains(t) {
                            uniq.push(t.clone());
                        }
                    }
                    uniq.truncate(3);
                    let mut raw_hits: Vec<(String, String)> = Vec::new();
                    if site_s == "moeni" {
                        // Moeni has no external anime ID. Never accept a fuzzy title or another season.
                        let season = korean_season(&s(anime_c.get("title")));
                        if season > 1 {
                            uniq.retain(|candidate| korean_season(candidate) == season);
                        }
                        return Ok(moeni::matching_id(&app_c, &uniq).await.map(|id| json!(id.to_string())));
                    }
                    if site_s == "ohli24" {
                        let lists = futures_util::future::join_all(uniq.iter().map(|t| ohli24::search(&app_c, t))).await;
                        for item in lists.into_iter().flatten() {
                            raw_hits.push((s(item.get("url")), s(item.get("title"))));
                        }
                    } else if site_s == "linkani" {
                        let lists = futures_util::future::join_all(uniq.iter().map(|t| {
                            let app_c = app_c.clone();
                            let url = format!("{}/view/?wd={}", linkani::WEB, enc(t));
                            async move { linkani::fetch(&app_c, &url).await.map(|h| linkani::items(&h)).unwrap_or_default() }
                        }))
                        .await;
                        for item in lists.into_iter().flatten() {
                            raw_hits.push((s(item.get("url")), s(item.get("title"))));
                        }
                    }
                    let cands: Vec<(String, String)> = korean_candidates(raw_hits, &titles, &native_s).into_iter().take(3).collect();
                    for (r, _) in cands {
                        if let Ok(det) = korean_site_detail(&app_c, &site_s, &r).await {
                            let d_nat = s(det.get("native"));
                            let d_al = js_number(det.get("anilistId"));
                            let d_al = (d_al != 0.0 && d_al.is_finite()).then_some(d_al as i64);
                            if same_work(&d_nat, d_al, &native_s, (work_anilist != 0).then_some(work_anilist)) {
                                found_ref = Some(r);
                                break;
                            }
                        }
                    }
                }
                let entry = json!({ "ref": found_ref.clone().map(Value::String).unwrap_or(Value::Null), "at": json_number(now_ms()) });
                korean_store_save(&app_c, key_c, entry);
                Ok(found_ref.map(Value::String))
            }
            .boxed()
            .shared();
            pending.insert(key.clone(), fut.clone());
            fut
        }
    };
    let res = future.await.ok().flatten();
    state(app).korean_pending.lock().remove(&key);
    res.and_then(|v| v.as_str().map(str::to_string))
}

async fn korean_site_track(app: &Arc<App>, site: &str, work_anilist: i64, work_native: &str, anime: &Map<String, Value>, number: f64) -> Option<Value> {
    let ref_id = korean_site_show(app, site, work_anilist, work_native, anime).await?;
    let ep = if site == "moeni" {
        json!({"id": ref_id.parse::<u64>().ok()?, "number": number as u64})
    } else {
        let det = korean_site_detail(app, site, &ref_id).await.ok()?;
        episode_of(det.get("episodes").and_then(Value::as_array)?, number)?
    };
    let key = format!("{site}:{ref_id}:{}", js_number_format(number));
    let future = {
        let mut files = state(app).korean_files.lock();
        if let Some((at, fut)) = files.get(&key) {
            if now_ms() - *at < 30.0 * 60.0 * 1000.0 {
                fut.clone()
            } else {
                files.remove(&key);
                let fut = spawn_korean_subtitle(app.clone(), site.to_string(), ep.clone());
                files.insert(key.clone(), (now_ms(), fut.clone()));
                fut
            }
        } else {
            let fut = spawn_korean_subtitle(app.clone(), site.to_string(), ep.clone());
            files.insert(key.clone(), (now_ms(), fut.clone()));
            fut
        }
    };
    let result = future.await.ok().filter(|v| !v.is_null());
    if result.is_none() {
        state(app).korean_files.lock().remove(&key);
    }
    result
}

fn spawn_korean_subtitle(app: Arc<App>, site: String, ep: Value) -> SharedVal {
    async move {
        let saved: Option<Map<String, Value>> = match site.as_str() {
            "moeni" => moeni::subtitle(&app, ep["id"].as_u64().ok_or("모에니 작품 번호 오류")?, ep["number"].as_u64().ok_or("모에니 회차 번호 오류")?).await,
            "ohli24" => ohli_episode_subtitle(&app, &ep).await,
            "linkani" => linkani_episode_subtitle(&app, &ep).await,
            "linkkf" => {
                let opts = StreamOptions { partition: "lilac-korean-site".into(), wait_subtitle: true };
                play::resolve_linkkf(&app, &ep, opts).await.ok().and_then(|stream| {
                    let path = s(stream.get("subtitlePath"));
                    if path.is_empty() {
                        return None;
                    }
                    let mut m = Map::new();
                    m.insert("path".into(), json!(path));
                    m.insert("url".into(), stream.get("subtitleUrl").cloned().unwrap_or(Value::Null));
                    m.insert("assPath".into(), stream.get("subtitleAss").and_then(|a| a.get("path")).cloned().unwrap_or(Value::Null));
                    m.insert("assUrl".into(), stream.get("subtitleAss").and_then(|a| a.get("url")).cloned().unwrap_or(Value::Null));
                    Some(m)
                })
            }
            _ => None,
        };
        let Some(file) = saved else { return Ok(Value::Null) };
        let path = s(file.get("path"));
        if path.is_empty() {
            return Ok(Value::Null);
        }
        let ass_path = file.get("assPath").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null);
        let is_ass = ass_path.as_str().is_some_and(|p| {
            let l = p.to_ascii_lowercase();
            l.ends_with(".ass") || l.ends_with(".ssa")
        });
        Ok(json!({
            "url": file.get("url").cloned().unwrap_or(Value::Null),
            "localUrl": file.get("url").cloned().unwrap_or(Value::Null),
            "path": path,
            "assPath": ass_path,
            "assUrl": file.get("assUrl").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null),
            "language": "ko",
            "label": "한국어",
            "format": if is_ass { "ass" } else { "vtt" },
            "crossSite": true,
            "origin": site,
        }))
    }
    .boxed()
    .shared()
}

/// provider:korean-site-tracks: 애니24, 링크애니, 모에니, Linkkf Korean subtitle files for an episode played elsewhere.
pub async fn korean_site_tracks(app: &Arc<App>, anime_in: &Map<String, Value>, episode: &Map<String, Value>) -> Answer {
    let mut anime = anime_in.clone();
    let provider = s(anime.get("provider").filter(|v| truthy(v)).or(episode.get("provider")));
    anime.insert("provider".into(), json!(provider));
    let number = js_number(episode.get("number"));
    let Some(entry) = episode_entry(app, &anime, episode).await? else {
        // Some Korean catalogs have no AniList mapping. Allow only the exact
        // Moeni title + episode lookup, never a fuzzy cross-catalog guess.
        if provider != "moeni" && number.is_finite() && number > 0.0 && number.fract() == 0.0
            && !episode.get("special").is_some_and(truthy) && !episode.get("dub").is_some_and(truthy)
            && has_hangul(&s(anime.get("title"))) && anime.get("id").is_some_and(truthy)
        {
            let track = tokio::time::timeout(Duration::from_secs(16), korean_site_track(app, "moeni", 0, "", &anime, number)).await.ok().flatten();
            return Ok(Value::Array(track.into_iter().collect()));
        }
        return Ok(json!([]));
    };
    let entry_id = js_number(entry.get("id"));
    if entry_id == 0.0 || !entry_id.is_finite() || episode.get("special").is_some_and(truthy) || episode.get("dub").is_some_and(truthy) || !number.is_finite() || number.fract() != 0.0 || number <= 0.0 {
        return Ok(json!([]));
    }
    let native_from_entry = s(entry.get("native"));
    let work_native = if !native_from_entry.is_empty() {
        native_from_entry
    } else {
        entry
            .get("titles")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(js_text)
            .find(|t| has_kana_kanji(t))
            .unwrap_or_default()
    };
    let sites: Vec<&str> = KOREAN_SITES.iter().copied().filter(|&site| site != provider.as_str()).collect();
    let results = futures_util::future::join_all(sites.into_iter().map(|site| {
        let (app, anime, work_native) = (app.clone(), anime.clone(), work_native.clone());
        async move {
            tokio::time::timeout(Duration::from_secs(10), korean_site_track(&app, site, entry_id as i64, &work_native, &anime, number))
                .await
                .ok()
                .flatten()
        }
    }))
    .await;
    Ok(Value::Array(results.into_iter().flatten().collect()))
}

pub async fn other_site_tracks_for(app: &Arc<App>, anime: &Map<String, Value>, episode: &Map<String, Value>) -> Vec<Value> {
    cross_site_tracks(app, anime, episode)
        .await
        .ok()
        .and_then(|v| v.get("tracks").and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

pub async fn all_other_site_tracks_for(app: &Arc<App>, anime: &Map<String, Value>, episode: &Map<String, Value>) -> Vec<Value> {
    let (fast, korean) = tokio::join!(other_site_tracks_for(app, anime, episode), async {
        korean_site_tracks(app, anime, episode).await.ok().and_then(|v| v.as_array().cloned()).unwrap_or_default()
    });
    fast.into_iter().chain(korean).collect()
}

pub async fn other_site_korean_track(app: &Arc<App>, anime: &Map<String, Value>, episode: &Map<String, Value>) -> Option<Value> {
    if let Some(t) = other_site_tracks_for(app, anime, episode).await.into_iter().find(subfile::is_korean) {
        return Some(t);
    }
    korean_site_tracks(app, anime, episode)
        .await
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .find(subfile::is_korean)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn korean_matching_helpers() {
        assert_eq!(korean_season("약사의 혼잣말 2기"), 2);
        assert_eq!(korean_season("약사의 혼잣말"), 1);
        assert_eq!(korean_base("약사의 혼잣말 2기"), "약사의혼잣말");
        assert_eq!(native_season("薬屋のひとりごと 第2期"), Some(2));
        assert_eq!(language_key(&json!({ "language": "ko-KR", "label": "Korean" })), "ko");
        assert_eq!(language_key(&json!({ "language": "en", "label": "English" })), "en");
        assert_eq!(language_key(&json!({ "language": "jpn", "label": "Japanese" })), "ja");
    }
}
