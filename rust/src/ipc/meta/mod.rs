//! A work's detail page from TMDB, AniList, Kitsu and MAL (main.cjs' tmdbOverview, animeArtwork, animeExtras and
//! episodeThumbnails): 소개 in Korean, the header picture, AniList's extras (characters, related works, tags, links,
//! songs) and 회차 썸네일. Also the AniList and TMDB doors Node's own lookups go through (anilist:request,
//! tmdb:request; see clients.rs).

pub mod clients;
pub mod for_you;
pub mod reviews;
pub mod display;
pub mod titles;

use super::{js_number, js_string, json_number, text, truthy, Answer};
use crate::server::App;
use clients::{now_ms, AniList, ApiError, Tmdb};
use futures_util::future::{BoxFuture, FutureExt, Shared};
use indexmap::IndexMap;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;
use titles::{compare_key, compare_key_of, has_hangul, js_len, js_trim};

const DAY: f64 = 86_400_000.0;
const TMDB_IMAGE: &str = "https://image.tmdb.org/t/p";

type Work = Shared<BoxFuture<'static, Result<Value, String>>>;

#[derive(Default)]
pub struct Meta {
    pub anilist: AniList,
    pub tmdb: Tmdb,
    pub display: display::Display,
    /// tmdb-overview-cache.json and artwork-cache.json, read on first use.
    overview: Mutex<Option<Map<String, Value>>>,
    artwork: Mutex<Option<Map<String, Value>>>,
    /// Writes of a cache file: each numbered, an older one never written over a newer one.
    write_number: AtomicU64,
    written: Arc<Mutex<HashMap<PathBuf, u64>>>,
    /// AniList's extras by work, for half an hour (a failed lookup is not kept).
    extras: Mutex<IndexMap<String, (f64, u64, Work)>>,
    /// 회차 썸네일 by work, for the session (a failed lookup is not kept).
    thumbs: Mutex<HashMap<String, (u64, Work)>>,
    /// 홈 "내 취향 맞춤 추천": AniList's recommendations by seed work (for-you-cache.json), read on first use.
    for_you: Mutex<Option<Map<String, Value>>>,
    /// 작품 상세 > 리뷰 · 평점.
    reviews: reviews::State,
    next_id: AtomicU64,
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let anime = anime_of(args.first());
    Some(match channel {
        "anime:overview" => Ok(overview(app, &anime).await.unwrap_or_else(|_| json!(""))),
        "anime:artwork" => Ok(artwork(app, &anime).await.unwrap_or_else(|_| json!({ "banner": "", "logos": [] }))),
        "anime:extras" => Ok(extras(app, anime).await.unwrap_or(Value::Null)),
        "anime:for-you" => Ok(for_you::call(app, args.first()).await),
        "anime:reviews" | "anime:summarize-reviews" | "anime:translate-review" => reviews::call(app, channel, args).await,
        "episode:thumbnails" => Ok(thumbnails(app, anime).await.unwrap_or_else(|_| json!({}))),
        _ => return None,
    })
}


fn meta(app: &App) -> &Meta {
    &app.ipc.meta
}

pub(crate) fn user_agent(app: &App) -> String {
    format!("LilacAnime-Desktop/{}", app.config.version)
}

/// `anime||{}`: the page's work, or none.
fn anime_of(value: Option<&Value>) -> Map<String, Value> {
    value.and_then(Value::as_object).cloned().unwrap_or_default()
}

/// String(anime.<name>||'')
fn field(anime: &Map<String, Value>, name: &str) -> String {
    anime.get(name).map(text).unwrap_or_default()
}

/// `${anime.provider||'jikan'}:${anime.id??anime.mal_id}`
fn work_key(anime: &Map<String, Value>) -> String {
    let provider = field(anime, "provider");
    format!("{}:{}", if provider.is_empty() { "jikan" } else { &provider }, js_string(work_id(anime)))
}

/// anime.id ?? anime.mal_id
fn work_id(anime: &Map<String, Value>) -> Option<&Value> {
    anime.get("id").filter(|v| !v.is_null()).or_else(|| anime.get("mal_id"))
}

/// Number(value)||null
fn id_number(value: Option<&Value>) -> Option<f64> {
    let n = js_number(value);
    (n != 0.0 && !n.is_nan()).then_some(n)
}

/// The work's AniList and MAL ids (Number(anime.anilistId)||null, and anime.malId or a numeric mal_id).
fn ids(anime: &Map<String, Value>) -> (Option<f64>, Option<f64>) {
    let anilist = id_number(anime.get("anilistId"));
    let mal = match anime.get("malId").filter(|v| truthy(v)) {
        Some(v) => id_number(Some(v)),
        None => {
            let raw = anime.get("mal_id").filter(|v| !v.is_null());
            let digits = raw.map(|v| js_string(Some(v))).unwrap_or_default();
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) { id_number(raw) } else { None }
        }
    };
    (anilist, mal)
}

/// The English or Japanese title AniList is searched by (it does not know Korean ones).
fn search_title(anime: &Map<String, Value>) -> String {
    ["title_english", "romaji", "title_japanese", "title"]
        .iter()
        .map(|name| js_trim(&field(anime, name)).to_string())
        .find(|v| !v.is_empty() && !has_hangul(v))
        .unwrap_or_default()
}

fn by_ids(anilist: Option<f64>, mal: Option<f64>, search: &str) -> Value {
    match (anilist, mal) {
        (Some(id), _) => json!({ "id": json_number(id) }),
        (None, Some(mal)) => json!({ "mal": json_number(mal) }),
        _ => json!({ "search": search }),
    }
}

fn is_film(anime: &Map<String, Value>) -> bool {
    let kind = field(anime, "type").to_lowercase();
    kind.contains("movie") || kind.contains("film") || kind.contains("극장")
}

pub(crate) fn tmdb_key(app: &App) -> String {
    super::jikan::tmdb_key_text(app)
}

async fn tmdb(app: &App, pathname: &str, params: &[(&str, &str)]) -> Result<Value, ApiError> {
    tmdb_with(app, pathname, params, &tmdb_key(app), false).await
}

/// tmdbFetch with its options: another key (one being checked), or a background request (the catalog index's, which
/// gives way to the screen's).
pub(crate) async fn tmdb_with(app: &App, pathname: &str, params: &[(&str, &str)], key: &str, background: bool) -> Result<Value, ApiError> {
    let params: Vec<(String, String)> = params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    meta(app).tmdb.request(&app.web, pathname, &params, key, background).await
}

pub(crate) async fn anilist(app: &App, query: &str, variables: Value) -> Result<Value, ApiError> {
    meta(app).anilist.request(&app.web, &user_agent(app), query, variables, true, 20000.0).await
}

/// `a === b` for two JSON fields (undefined being None).
pub(crate) fn same_value(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64() == y.as_f64(),
        (Some(x), Some(y)) => x == y && !matches!(x, Value::Array(_) | Value::Object(_)),
        _ => false,
    }
}

pub(crate) fn list(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// `value||0` in arithmetic.
fn number_or_zero(value: Option<&Value>) -> f64 {
    if value.is_some_and(truthy) {
        let n = js_number(value);
        if n.is_nan() { 0.0 } else { n }
    } else {
        0.0
    }
}

/// tmdbPick: the work a TMDB search means, with its ko-KR entry. An animation named exactly like the query, else
/// TMDB's own ranking with Japanese works first.
async fn tmdb_pick(app: &App, query: &str, kind: &str) -> Result<Option<Value>, ApiError> {
    tmdb_pick_with(app, query, kind, false).await
}

pub(crate) async fn tmdb_pick_with(app: &App, query: &str, kind: &str, background: bool) -> Result<Option<Value>, ApiError> {
    let key = tmdb_key(app);
    let path = format!("/search/{kind}");
    let en_params = [("query", query), ("language", "en-US"), ("include_adult", "false")];
    let ko_params = [("query", query), ("language", "ko-KR"), ("include_adult", "false")];
    let (en, ko) = tokio::join!(tmdb_with(app, &path, &en_params, &key, background), tmdb_with(app, &path, &ko_params, &key, background));
    let (en, ko) = (en?, ko?);
    let japanese = |item: &Value| {
        let jp = match item.get("origin_country") {
            Some(Value::Array(list)) => list.iter().any(|c| c == "JP"),
            Some(Value::String(s)) => s.contains("JP"),
            _ => false,
        };
        u8::from(jp || item.get("original_language").and_then(Value::as_str) == Some("ja"))
    };
    let animation: Vec<&Value> = list(en.get("results")).iter().filter(|item| list(item.get("genre_ids")).iter().any(|g| g.as_f64() == Some(16.0))).collect();
    let wanted = compare_key(query);
    let name_key = |item: &Value| compare_key(&item.get("name").filter(|v| truthy(v)).or_else(|| item.get("title").filter(|v| truthy(v))).map(text).unwrap_or_default());
    let pick = animation.iter().find(|item| name_key(item) == wanted).copied().or_else(|| {
        let mut ranked = animation.clone();
        ranked.sort_by_key(|item| std::cmp::Reverse(japanese(item)));
        ranked.first().copied()
    });
    let Some(pick) = pick else { return Ok(None) };
    let found = list(ko.get("results")).iter().find(|item| same_value(item.get("id"), pick.get("id")));
    Ok(Some(found.unwrap_or(pick).clone()))
}

/// /^(?:season\s*\d+|specials|시즌\s*\d+|シーズン\s*\d+|第\s*\d+\s*期)$/i
pub(crate) fn plain_season_name(name: &str) -> bool {
    let trimmed = js_trim(name);
    let lower = trimmed.to_lowercase();
    if lower == "specials" || trimmed == "스페셜" || trimmed == "특별편" {
        return true;
    }
    for prefix in ["season", "시즌", "シーズン"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let digits = rest.trim_start_matches(titles::js_space);
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| titles::is_hangul(c) || ('\u{3040}'..='\u{30ff}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c))
}

/// Strips leading "Season N:" / "시즌 N:" / "シーズン N:" / "Part N:" and optional trailing "Arc"/"편"/"編".
fn season_core(name: &str) -> String {
    static LEAD: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)^(?:(?:season|part|cour|시즌|シーズン)[\s\u{feff}]*[0-9]+|第[\s\u{feff}]*[0-9]+[\s\u{feff}]*期|[0-9]+[\s\u{feff}]*기)[\s\u{feff}]*[:：\-–—·]?[\s\u{feff}]*").unwrap()
    });
    static TRAIL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)(?:[\s\u{feff}]+(?:arc|chapter|saga)|(?:-[\s\u{feff}]*)?hen|[편編篇])$").unwrap()
    });
    let stripped = LEAD.replacen(js_trim(name), 1, "");
    js_trim(&TRAIL.replacen(js_trim(&stripped), 1, "")).to_string()
}

/// Subtitle portion of a title after ":", " - ", or "~" (empty when none).
pub(crate) fn title_subtitle(title: &str) -> String {
    static SEP: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"[\s\u{feff}]*[:：][\s\u{feff}]+|[\s\u{feff}]+[-–—][\s\u{feff}]+|[\s\u{feff}]*[~〜～][\s\u{feff}]*").unwrap()
    });
    match SEP.find(title) {
        Some(m) => js_trim(&title[m.end()..]).to_string(),
        None => String::new(),
    }
}

fn season_words(text: &str) -> Vec<String> {
    const STOP: [&str; 16] = ["the", "of", "and", "for", "with", "from", "into", "arc", "part", "season", "cour", "hen", "episode", "chapter", "saga", "movie"];
    let mut out = Vec::new();
    for word in titles::simple_title(text).split(' ') {
        if js_len(word) >= 3 && !STOP.contains(&word) && !out.iter().any(|w| w == word) {
            out.push(word.to_string());
        }
    }
    out
}

/// The season of a TMDB series a title names (by name containment, stripped arc core, or subtitle word overlap).
pub(crate) fn named_season<'a>(series: Option<&'a Value>, title: &str) -> Option<&'a Value> {
    let key = compare_key(title);
    if key.is_empty() {
        return None;
    }
    let sub = title_subtitle(title);
    let sub_core = if sub.is_empty() { String::new() } else { compare_key(&season_core(&sub)) };
    let sub_words = season_words(if sub.is_empty() { title } else { &sub });
    let mut best: Option<(usize, &'a Value)> = None;
    for item in list(series.and_then(|s| s.get("seasons"))) {
        if js_number(item.get("season_number")) <= 0.0 {
            continue;
        }
        let raw_name = item.get("name").map(text).unwrap_or_default();
        if raw_name.is_empty() || plain_season_name(&raw_name) {
            continue;
        }
        let name_key = compare_key(&raw_name);
        let core_text = season_core(&raw_name);
        let core_key = compare_key(&core_text);
        let min_len = if has_cjk(&core_key) { 2 } else { 5 };
        let mut score = 0usize;
        if js_len(&name_key) >= min_len && key.contains(&name_key) {
            score = score.max(1000 + js_len(&name_key));
        }
        if js_len(&core_key) >= min_len && key.contains(&core_key) {
            score = score.max(800 + js_len(&core_key));
        }
        if !sub_core.is_empty() && js_len(&sub_core) >= min_len && (core_key.contains(&sub_core) || sub_core.contains(&core_key)) {
            score = score.max(700 + js_len(&core_key).min(js_len(&sub_core)));
        }
        if score == 0 && !sub_words.is_empty() {
            let s_words = season_words(&core_text);
            let shared = s_words.iter().filter(|w| sub_words.iter().any(|t| t == *w)).count();
            let smaller = s_words.len().min(sub_words.len());
            if shared >= 2 && smaller > 0 && shared * 10 >= smaller * 6 {
                score = 400 + shared * 20;
            }
        }
        if score > 0 && best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, item));
        }
    }
    best.map(|(_, item)| item)
}

/// The season (season_number >= 1) whose air_date is closest to `start_ms` within ±45 days.
pub(crate) fn season_by_date<'a>(series: Option<&'a Value>, start_ms: f64) -> Option<&'a Value> {
    if !start_ms.is_finite() {
        return None;
    }
    let mut best: Option<(f64, &'a Value)> = None;
    for item in list(series.and_then(|s| s.get("seasons"))) {
        if js_number(item.get("season_number")) < 1.0 {
            continue;
        }
        let air = item.get("air_date").map(text).unwrap_or_default();
        let Some(air_ms) = crate::ipc::sites::parse_date(&air) else { continue };
        let diff = (air_ms - start_ms).abs();
        if diff <= 45.0 * DAY && best.is_none_or(|(d, _)| diff < d) {
            best = Some((diff, item));
        }
    }
    best.map(|(_, item)| item)
}

/// The season with the given `season_number` (>= 1).
pub(crate) fn season_by_number<'a>(series: Option<&'a Value>, number: u32) -> Option<&'a Value> {
    if number < 1 {
        return None;
    }
    list(series.and_then(|s| s.get("seasons"))).iter().find(|item| js_number(item.get("season_number")) == f64::from(number))
}

// ------------------------------------------------------------------------------------------------------ disk caches

pub(crate) fn read_cache(app: &App, name: &str) -> Map<String, Value> {
    std::fs::read(app.config.user_data.join(name)).ok().and_then(|raw| serde_json::from_slice::<Value>(&raw).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// main.cjs' writeCacheFile: written beside the file and renamed over it, off the async threads.
pub(crate) fn write_cache(app: &App, name: &str, data: &Map<String, Value>) {
    let file = app.config.user_data.join(name);
    let text = serde_json::to_string(data).unwrap_or_else(|_| "{}".into());
    let number = meta(app).write_number.fetch_add(1, Ordering::SeqCst) + 1;
    let written = meta(app).written.clone();
    tokio::task::spawn_blocking(move || {
        let mut written = written.lock();
        if written.get(&file).is_some_and(|&n| n > number) {
            return;
        }
        let _ = crate::files::write_atomic(&file, text);
        written.insert(file, number);
    });
}

/// A cache entry of the disk caches: (entry, fresh).
fn cached_entry(data: &Map<String, Value>, key: &str, fresh_days: impl Fn(&Value) -> f64) -> Option<Value> {
    let entry = data.get(key).filter(|e| truthy(e))?;
    let age = now_ms() - js_number(entry.get("time"));
    (age < fresh_days(entry) * DAY).then(|| entry.clone())
}

// ---------------------------------------------------------------------------------------------------------- 소개

/// tmdbOverview: a work's story in Korean from TMDB ('' without a key or a Korean one). A later season gets that
/// season's overview when TMDB has one in Korean. Kept on disk for a month (a miss for a week).
async fn overview(app: &App, anime: &Map<String, Value>) -> Result<Value, ApiError> {
    if tmdb_key(app).is_empty() {
        return Ok(json!(""));
    }
    let key = work_key(anime);
    {
        let mut disk = meta(app).overview.lock();
        let data = disk.get_or_insert_with(|| read_cache(app, "tmdb-overview-cache.json"));
        if let Some(entry) = cached_entry(data, &key, |e| if e.get("text").is_some_and(truthy) { 30.0 } else { 7.0 }) {
            return Ok(entry.get("text").cloned().unwrap_or(Value::Null));
        }
    }
    let title = js_trim(&{
        let english = field(anime, "title_english");
        if english.is_empty() { field(anime, "title") } else { english }
    })
    .to_string();
    let kinds = if is_film(anime) { ["movie", "tv"] } else { ["tv", "movie"] };
    let mut story = String::new();
    let names = ["title_english", "title", "romaji", "title_japanese"].map(|n| anime.get(n));
    'find: for query in titles::tmdb_queries(&names) {
        for kind in kinds {
            let Ok(Some(pick)) = tmdb_pick(app, &query, kind).await else { continue };
            let id = js_string(pick.get("id"));
            let ko_path = format!("/{kind}/{id}");
            let en_path = format!("/tv/{id}");
            let (ko, en) = tokio::join!(tmdb(app, &ko_path, &[("language", "ko-KR")]), async {
                if kind == "tv" { tmdb(app, &en_path, &[("language", "en-US")]).await.ok() } else { None }
            });
            let ko = ko?;
            story = js_trim(&ko.get("overview").map(text).unwrap_or_default()).to_string();
            if kind == "tv" {
                let named = named_season(en.as_ref(), &title);
                let number = match named.and_then(|s| s.get("season_number")).filter(|n| truthy(n)) {
                    Some(n) => n.clone(),
                    None => {
                        let own = field(anime, "title");
                        titles::title_season(if own.is_empty() { &title } else { &own }).map_or(Value::Null, |n| json!(n))
                    }
                };
                if js_number(Some(&number)) > 1.0 {
                    let path = format!("/tv/{id}/season/{}", js_string(Some(&number)));
                    if let Ok(season) = tmdb(app, &path, &[("language", "ko-KR")]).await {
                        let text_of = season.get("overview").map(text).unwrap_or_default();
                        if has_hangul(&text_of) {
                            story = js_trim(&text_of).to_string();
                        }
                    }
                }
            }
            if has_hangul(&story) {
                break 'find;
            }
        }
    }
    if !has_hangul(&story) {
        story.clear();
    }
    let mut disk = meta(app).overview.lock();
    let data = disk.get_or_insert_with(Map::new);
    data.insert(key, json!({ "text": story, "time": json_number(now_ms()) }));
    write_cache(app, "tmdb-overview-cache.json", data);
    Ok(json!(story))
}

// ------------------------------------------------------------------------------------------------- 배너 · 로고

/// animeArtwork: the detail page's header picture (TMDB's backdrop without text, else AniList's banner) and the
/// work's Korean title logos. Logos come with how light their lettering is, which Android's Node could not measure
/// (no nativeImage): none are given, as before. Kept on disk for a month (a miss for a week).
async fn artwork(app: &App, anime: &Map<String, Value>) -> Result<Value, ApiError> {
    let has_key = !tmdb_key(app).is_empty();
    let key = format!(
        "{}:{}{}{}",
        work_key(anime),
        if has_key { "tmdb" } else { "free" },
        if anime.get("title_japanese").is_some_and(truthy) { ":ja" } else { "" },
        if anime.get("anilistId").is_some_and(truthy) { ":al" } else { "" }
    );
    {
        let mut disk = meta(app).artwork.lock();
        let data = disk.get_or_insert_with(|| read_cache(app, "artwork-cache.json"));
        let entry = data.get(&key).filter(|e| truthy(e) && e.get("logos").is_some_and(Value::is_array));
        if let Some(entry) = entry {
            let found = entry.get("banner").is_some_and(truthy) || !list(entry.get("logos")).is_empty();
            if now_ms() - js_number(entry.get("time")) < if found { 30.0 } else { 7.0 } * DAY {
                let banner = entry.get("banner").filter(|b| truthy(b)).cloned().unwrap_or(json!(""));
                return Ok(json!({ "banner": banner, "logos": entry["logos"] }));
            }
        }
    }
    let mut banner = String::new();
    let logos: Vec<Value> = Vec::new();
    if has_key {
        let names = ["title_english", "title", "romaji", "title_japanese"].map(|n| anime.get(n));
        let mut queries = titles::tmdb_queries(&names);
        for query in titles::korean_tmdb_queries(anime.get("title")) {
            if !queries.contains(&query) {
                queries.push(query);
            }
        }
        let kinds = if is_film(anime) { ["movie", "tv"] } else { ["tv", "movie"] };
        'find: for query in queries {
            for kind in kinds {
                let Ok(Some(pick)) = tmdb_pick(app, &query, kind).await else { continue };
                let path = format!("/{kind}/{}/images", js_string(pick.get("id")));
                let Ok(images) = tmdb(app, &path, &[("include_image_language", "ko,null")]).await else { continue };
                if !truthy(&images) {
                    continue;
                }
                let backdrops = ranked(list(images.get("backdrops")).iter().filter(|item| !item.get("iso_639_1").is_some_and(truthy)).collect());
                banner = backdrops.first().map(|b| format!("{TMDB_IMAGE}/w1280{}", js_string(b.get("file_path")))).unwrap_or_default();
                // A logo's file must be named (its lightness was asked for by it); none is measured on Android.
                let korean = ranked(list(images.get("logos")).iter().filter(|item| item.get("iso_639_1").and_then(Value::as_str) == Some("ko")).collect());
                if korean.iter().take(3).any(|item| !item.get("file_path").is_some_and(Value::is_string)) {
                    return Err(clients_error("logo file"));
                }
                break 'find;
            }
        }
    }
    // A miss is kept only when AniList answered: one it did not answer is asked again next time.
    let mut answered = true;
    if banner.is_empty() {
        banner = match anilist_banner(app, anime).await {
            Ok(found) => found,
            Err(_) => {
                answered = false;
                String::new()
            }
        };
    }
    if !banner.is_empty() || !logos.is_empty() || answered {
        let mut disk = meta(app).artwork.lock();
        let data = disk.get_or_insert_with(Map::new);
        data.insert(key, json!({ "banner": banner, "logos": logos, "time": json_number(now_ms()) }));
        write_cache(app, "artwork-cache.json", data);
    }
    Ok(json!({ "banner": banner, "logos": logos }))
}

/// Best rated first, then the widest.
fn ranked(mut items: Vec<&Value>) -> Vec<&Value> {
    items.sort_by(|a, b| {
        let vote = number_or_zero(b.get("vote_average")) - number_or_zero(a.get("vote_average"));
        let order = if vote != 0.0 { vote } else { number_or_zero(b.get("width")) - number_or_zero(a.get("width")) };
        order.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal)
    });
    items
}

fn clients_error(message: &str) -> ApiError {
    ApiError { code: "response", status: 0, retry_after_ms: 0.0, message: message.into() }
}

/// AniList's banner, by the AniList or MAL id when known, else by the English or Japanese title.
async fn anilist_banner(app: &App, anime: &Map<String, Value>) -> Result<String, ApiError> {
    let (anilist_id, mal_id) = ids(anime);
    let search = search_title(anime);
    if anilist_id.is_none() && mal_id.is_none() && search.is_empty() {
        return Ok(String::new());
    }
    let query = "query($id:Int,$mal:Int,$search:String){Media(id:$id,idMal:$mal,search:$search,type:ANIME){bannerImage}}";
    let data = anilist(app, query, by_ids(anilist_id, mal_id, &search)).await?;
    Ok(data.get("Media").and_then(|m| m.get("bannerImage")).map(text).unwrap_or_default())
}

// ------------------------------------------------------------------------------------------------------ 회차 썸네일

/// An object as JavaScript keeps it: whole-number keys first, in order, then the others as set.
#[derive(Default)]
struct JsObject(Vec<(String, Value)>);

impl JsObject {
    fn set(&mut self, key: String, value: Value) {
        match self.0.iter_mut().find(|(k, _)| *k == key) {
            Some(entry) => entry.1 = value,
            None => self.0.push((key, value)),
        }
    }
    fn into_value(self) -> Value {
        let index = |k: &str| (!k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()) && (k == "0" || !k.starts_with('0'))).then(|| k.parse::<u64>().ok()).flatten().filter(|&n| n < u32::MAX as u64);
        let (mut numbered, named): (Vec<_>, Vec<_>) = self.0.into_iter().partition(|(k, _)| index(k).is_some());
        numbered.sort_by_key(|(k, _)| index(k));
        Value::Object(numbered.into_iter().chain(named).collect())
    }
}

fn kitsu_base() -> String {
    std::env::var("LILAC_KITSU_API").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "https://kitsu.io/api/edge".into())
}

async fn kitsu_json(app: &App, url: &str) -> Result<Value, String> {
    let response = app
        .web
        .get(url)
        .timeout(Duration::from_secs(15))
        .header("Accept", "application/vnd.api+json")
        .header("User-Agent", "LilacAnime-Desktop")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("Kitsu HTTP {}", response.status().as_u16()));
    }
    response.json::<Value>().await.map_err(|e| e.to_string())
}

/// Kitsu's episode pictures, found through its mapping of the work's MAL or AniList id (up to 600 episodes).
async fn kitsu_thumbnails(app: &App, mal_id: Option<&Value>, anilist_id: Option<&Value>) -> Result<JsObject, String> {
    let mut kitsu_id: Option<Value> = None;
    for (site, id) in [("myanimelist/anime", mal_id), ("anilist/anime", anilist_id)] {
        let Some(id) = id.filter(|v| truthy(v)) else { continue };
        if kitsu_id.is_some() {
            continue;
        }
        let url = format!("{}/mappings?filter[externalSite]={site}&filter[externalId]={}&include=item", kitsu_base(), js_string(Some(id)));
        if let Ok(root) = kitsu_json(app, &url).await {
            kitsu_id = list(root.get("included")).iter().find(|item| item.get("type").and_then(Value::as_str) == Some("anime")).and_then(|item| item.get("id")).filter(|v| truthy(v)).cloned();
        }
    }
    let Some(kitsu_id) = kitsu_id else { return Ok(JsObject::default()) };
    let kitsu_id = js_string(Some(&kitsu_id));
    let page = |offset: i64| {
        let url = format!("{}/anime/{kitsu_id}/episodes?page[limit]=20&page[offset]={offset}&sort=number&fields[episodes]=number,thumbnail", kitsu_base());
        async move { kitsu_json(app, &url).await }
    };
    let first = page(0).await?;
    let count = {
        let n = js_number(first.get("meta").and_then(|m| m.get("count")));
        if n.is_nan() { 0.0 } else { n.min(600.0) }
    };
    let mut pages = vec![first];
    let mut offset = 20i64;
    while (offset as f64) < count {
        let n = 5.min(((count - offset as f64) / 20.0).ceil() as i64);
        let batch = futures_util::future::join_all((0..n).map(|i| page(offset + i * 20))).await;
        pages.extend(batch.into_iter().map(|r| r.unwrap_or_else(|_| json!({ "data": [] }))));
        offset += 100;
    }
    let mut thumbs = JsObject::default();
    for item in pages.iter().flat_map(|root| list(root.get("data"))) {
        let attributes = item.get("attributes");
        let number = js_number(attributes.and_then(|a| a.get("number")));
        let thumbnail = attributes.and_then(|a| a.get("thumbnail"));
        let url = thumbnail.and_then(|t| t.get("original")).filter(|v| truthy(v)).or_else(|| thumbnail.and_then(|t| t.get("large")));
        if number > 0.0 && url.map(text).unwrap_or_default().starts_with("https:") {
            thumbs.set(super::js_number_format(number), url.cloned().unwrap_or(Value::Null));
        }
    }
    Ok(thumbs)
}

/// episodeThumbnails: episode number -> picture, from Kitsu and AniList's streaming episodes (AniList's win).
async fn episode_thumbnails(app: &App, anime: &Map<String, Value>) -> Result<Value, String> {
    let (anilist_id, mal_id) = ids(anime);
    let search = search_title(anime);
    let mut media: Option<Value> = None;
    let mut unanswered = false;
    if anilist_id.is_some() || mal_id.is_some() || !search.is_empty() {
        let query = "query($id:Int,$mal:Int,$search:String){Media(id:$id,idMal:$mal,search:$search,type:ANIME){id idMal streamingEpisodes{title thumbnail}}}";
        match anilist(app, query, by_ids(anilist_id, mal_id, &search)).await {
            Ok(data) => media = data.get("Media").filter(|m| truthy(m)).cloned(),
            Err(_) => unanswered = true,
        }
    }
    let mal = mal_id.map(json_number).or_else(|| media.as_ref().and_then(|m| m.get("idMal")).cloned());
    let al = anilist_id.map(json_number).or_else(|| media.as_ref().and_then(|m| m.get("id")).cloned());
    let mut thumbs = kitsu_thumbnails(app, mal.as_ref(), al.as_ref()).await.unwrap_or_default();
    for item in list(media.as_ref().and_then(|m| m.get("streamingEpisodes"))) {
        let title = item.get("title").map(text).unwrap_or_default();
        let number = episode_number(&title);
        let thumbnail = item.get("thumbnail").map(text).unwrap_or_default();
        if let Some(number) = number.filter(|&n| n > 0.0) {
            if thumbnail.starts_with("https:") {
                thumbs.set(super::js_number_format(number), item["thumbnail"].clone());
            }
        }
    }
    // Nothing found because AniList did not answer: not kept for the session, asked again later.
    if unanswered && thumbs.0.is_empty() {
        return Err("AniList 회차 썸네일을 받지 못했습니다.".into());
    }
    Ok(thumbs.into_value())
}

/// /^Episode\s+(\d+)/i
fn episode_number(title: &str) -> Option<f64> {
    let head = title.get(..7).filter(|h| h.eq_ignore_ascii_case("episode"))?;
    let rest = &title[head.len()..];
    let digits = rest.trim_start_matches(titles::js_space);
    if digits.len() == rest.len() {
        return None;
    }
    let number: String = digits.chars().take_while(char::is_ascii_digit).collect();
    if number.is_empty() { None } else { number.parse().ok() }
}

/// episode:thumbnails: kept for the session per work; a lookup that fails is tried again next time.
async fn thumbnails(app: &Arc<App>, anime: Map<String, Value>) -> Result<Value, String> {
    let key = format!("{}|{}", js_string(anime.get("provider")), js_string(work_id(&anime)));
    let work = {
        let mut thumbs = meta(app).thumbs.lock();
        match thumbs.get(&key) {
            Some((_, work)) => work.clone(),
            None => {
                let id = meta(app).next_id.fetch_add(1, Ordering::SeqCst);
                let (owner, key_owned) = (app.clone(), key.clone());
                let task = tokio::spawn(async move {
                    let result = episode_thumbnails(&owner, &anime).await;
                    if result.is_err() {
                        let mut thumbs = meta(&owner).thumbs.lock();
                        if thumbs.get(&key_owned).is_some_and(|(n, _)| *n == id) {
                            thumbs.remove(&key_owned);
                        }
                    }
                    result
                });
                let work = shared_work(task);
                thumbs.insert(key, (id, work.clone()));
                work
            }
        }
    };
    work.await
}

fn shared_work(task: tokio::task::JoinHandle<Result<Value, String>>) -> Work {
    async move { task.await.unwrap_or_else(|e| Err(e.to_string())) }.boxed().shared()
}

// ---------------------------------------------------------------------------------------------------- 부가 정보

const EXTRAS_QUERY: &str = "query($id:Int,$mal:Int){Media(id:$id,idMal:$mal,type:ANIME){id idMal type format seasonYear averageScore isAdult coverImage{large} siteUrl status episodes title{romaji english native} nextAiringEpisode{episode airingAt} trailer{id site} tags{name rank isMediaSpoiler isGeneralSpoiler} characters(perPage:12,sort:[ROLE,RELEVANCE,ID]){edges{role node{name{full native} image{medium}} voiceActors(language:JAPANESE,sort:[RELEVANCE,ID]){name{full native}}}} relations{edges{relationType node{id idMal type format seasonYear episodes averageScore isAdult title{romaji english native} coverImage{large}}}} recommendations(perPage:12,sort:[RATING_DESC]){nodes{rating mediaRecommendation{id idMal type format seasonYear episodes averageScore isAdult title{romaji english native} coverImage{large}}}} externalLinks{site url type language}}}";

fn https(value: &str) -> bool {
    value.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

/// A related or recommended work as the page lists it, or None (not an anime). An adult one (AniList's isAdult) is
/// marked adult: the page shows it only when 설정 > AniList 추천에 성인물 표시 is on. A recommendation carries its
/// AniList votes (rating).
fn extras_entry(node: Option<&Value>, relation: Option<String>, rating: Option<f64>) -> Option<Value> {
    let node = node.filter(|n| truthy(n))?;
    if node.get("type").and_then(Value::as_str) != Some("ANIME") || id_number(node.get("id")).is_none() {
        return None;
    }
    let title = node.get("title").filter(|t| truthy(t));
    let part = |name: &str| title.and_then(|t| t.get(name)).map(text).unwrap_or_default();
    let name = ["english", "romaji", "native"].iter().map(|n| part(n)).find(|v| !v.is_empty()).unwrap_or_default();
    let name = js_trim(&name).to_string();
    if name.is_empty() {
        return None;
    }
    let image = node.get("coverImage").and_then(|c| c.get("large")).map(text).unwrap_or_default();
    let score = id_number(node.get("averageScore"));
    let mut entry = json!({
        "anilistId": json_number(js_number(node.get("id"))),
        "malId": id_number(node.get("idMal")).map_or(Value::Null, json_number),
        "title": name,
        "romaji": part("romaji"),
        "title_japanese": part("native"),
        "image": if https(&image) { image } else { String::new() },
        "year": id_number(node.get("seasonYear")).map_or(json!(""), json_number),
        "type": node.get("format").map(text).unwrap_or_default(),
        "score": score.map_or(Value::Null, |s| json_number(s / 10.0)),
        "episodes": id_number(node.get("episodes")).map_or(Value::Null, json_number),
    });
    if let Some(relation) = relation {
        entry["relationType"] = json!(relation);
    }
    if let Some(rating) = rating {
        entry["rating"] = json_number(rating);
    }
    if node.get("isAdult").is_some_and(truthy) {
        entry["adult"] = json!(true);
    }
    Some(entry)
}

/// The first of each AniList id.
fn unique(items: Vec<Option<Value>>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for item in items.into_iter().flatten() {
        if !out.iter().any(|o| same_value(o.get("anilistId"), item.get("anilistId"))) {
            out.push(item);
        }
    }
    out
}

/// MAL's opening and ending songs, as written without the leading number.
async fn mal_themes(app: &App, mal_id: Option<f64>) -> Value {
    let Some(mal_id) = mal_id else { return Value::Null };
    let Ok(root) = super::jikan::api(app, &format!("/anime/{}/themes", super::js_number_format(mal_id))).await else { return Value::Null };
    let Some(data) = root.get("data").filter(|d| truthy(d)) else { return Value::Null };
    let songs = |name: &str| -> Vec<Value> {
        list(data.get(name))
            .iter()
            .map(|item| {
                let song = text(item);
                let trimmed = song.trim_start_matches(titles::js_space);
                let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
                let after = trimmed[digits..].trim_start_matches(titles::js_space);
                let song = if digits > 0 && after.starts_with(':') { after[1..].trim_start_matches(titles::js_space) } else { &song };
                js_trim(song).to_string()
            })
            .filter(|s| !s.is_empty())
            .take(12)
            .map(Value::String)
            .collect()
    };
    json!({ "openings": songs("openings"), "endings": songs("endings") })
}

/// AniList's recommendations of a work (its own entry and the works of its series, `related`, left out): those AniList
/// users voted for (rating > 0), most votes first, each work once.
fn recommended(recommendations: Option<&Value>, own_id: f64, related: &[Value]) -> Vec<Value> {
    let entries = list(recommendations.and_then(|r| r.get("nodes")))
        .iter()
        .map(|node| extras_entry(node.get("mediaRecommendation"), None, Some(number_or_zero(node.get("rating")))))
        .collect();
    unique(entries)
        .into_iter()
        .filter(|item| {
            js_number(item.get("anilistId")) != own_id
                && js_number(item.get("rating")) > 0.0
                && !related.iter().any(|r| same_value(r.get("anilistId"), item.get("anilistId")))
        })
        .collect()
}

/// The variables a work is looked up on AniList by: its ids, else the looser lookup shared with the subtitle sites.
/// None when AniList has no entry for it.
pub(crate) async fn anilist_variables(app: &Arc<App>, anime: &Map<String, Value>) -> Result<Option<Value>, String> {
    let (anilist_id, mal_id) = ids(anime);
    let mut anilist_id = anilist_id.map(json_number);
    let trusted = ["reanime", "miruro", "linkkf"].contains(&anime.get("provider").and_then(Value::as_str).unwrap_or(""));
    if (anilist_id.is_none() && mal_id.is_none()) || (!trusted && mal_id.is_none()) {
        let entry = crate::ipc::subfind::tracks::anilist_entry(app, anime).await?;
        anilist_id = entry.as_ref().and_then(|e| e.get("id")).filter(|v| truthy(v)).cloned();
    }
    Ok(match (anilist_id, mal_id) {
        (Some(id), _) => Some(json!({ "id": id })),
        (None, Some(mal)) => Some(json!({ "mal": json_number(mal) })),
        (None, None) => None,
    })
}

/// loadAnimeExtras: the work's AniList entry (by its ids, else the looser lookup shared with the subtitle sites),
/// with MAL's songs (waited for 5 s at most). None when there is no entry. When the work's MAL id is known the songs
/// are asked alongside AniList rather than after it, so the page waits for the slower of the two, not both.
async fn load_extras(app: &Arc<App>, anime: &Map<String, Value>) -> Result<Value, String> {
    let mal_id = ids(anime).1;
    let songs = |id: Option<f64>| async move { tokio::time::timeout(Duration::from_secs(5), mal_themes(app, id)).await.unwrap_or(Value::Null) };
    let entry = async {
        let Some(variables) = anilist_variables(app, anime).await? else { return Ok(None) };
        anilist(app, EXTRAS_QUERY, variables).await.map(Some).map_err(|e| e.message)
    };
    let (data, early) = tokio::join!(entry, async { if mal_id.is_some() { Some(songs(mal_id).await) } else { None } });
    let Some(data) = data? else { return Ok(Value::Null) };
    let Some(media) = data.get("Media").filter(|m| truthy(m)) else { return Ok(Value::Null) };
    // The songs asked ahead are of the same work unless AniList gives it another MAL id.
    let own_mal = id_number(media.get("idMal"));
    let themes = match early {
        Some(themes) if own_mal.is_none() || own_mal == mal_id => themes,
        _ => songs(own_mal.or(mal_id)).await,
    };
    let trailer_id = js_trim(&media.get("trailer").and_then(|t| t.get("id")).map(text).unwrap_or_default()).to_string();
    let trailer_site = media.get("trailer").and_then(|t| t.get("site")).map(text).unwrap_or_default();
    let trailer_ok = trailer_site.eq_ignore_ascii_case("youtube")
        && (6..=20).contains(&trailer_id.chars().count())
        && trailer_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let airing = media.get("nextAiringEpisode");
    let (airing_at, airing_episode) = (js_number(airing.and_then(|a| a.get("airingAt"))), js_number(airing.and_then(|a| a.get("episode"))));
    let characters: Vec<Value> = list(media.get("characters").and_then(|c| c.get("edges")))
        .iter()
        .map(|edge| {
            let node = edge.get("node");
            let voice = list(edge.get("voiceActors")).first();
            let image = node.and_then(|n| n.get("image")).and_then(|i| i.get("medium")).map(text).unwrap_or_default();
            let name = |v: Option<&Value>, part: &str| js_trim(&v.and_then(|n| n.get("name")).and_then(|n| n.get(part)).map(text).unwrap_or_default()).to_string();
            json!({
                "name": name(node, "full"),
                "native": name(node, "native"),
                "image": if https(&image) { image } else { String::new() },
                "role": edge.get("role").map(text).unwrap_or_default(),
                "voice": name(voice, "full"),
                "voiceNative": name(voice, "native"),
            })
        })
        .filter(|c| c["name"] != "" || c["native"] != "")
        .collect();
    let relations: Vec<Value> = unique(
        list(media.get("relations").and_then(|r| r.get("edges")))
            .iter()
            .map(|edge| extras_entry(edge.get("node"), Some(edge.get("relationType").map(text).unwrap_or_default()), None))
            .collect(),
    )
    .into_iter()
    .take(24)
    .collect();
    let own_id = js_number(media.get("id"));
    let recommendations = recommended(media.get("recommendations"), own_id, &relations);
    let tags: Vec<Value> = list(media.get("tags"))
        .iter()
        .filter(|tag| !tag.get("isMediaSpoiler").is_some_and(truthy) && !tag.get("isGeneralSpoiler").is_some_and(truthy) && js_number(tag.get("rank")) >= 60.0)
        .map(|tag| tag.get("name").map(text).unwrap_or_default())
        .filter(|name| !name.is_empty())
        .take(12)
        .map(Value::String)
        .collect();
    let links: Vec<Value> = list(media.get("externalLinks"))
        .iter()
        .filter(|link| https(&link.get("url").map(text).unwrap_or_default()) && matches!(link.get("type").and_then(Value::as_str), Some("INFO" | "STREAMING")))
        .map(|link| {
            json!({
                "site": link.get("site").map(text).unwrap_or_default(),
                "url": js_string(link.get("url")),
                "language": link.get("language").map(text).unwrap_or_default(),
            })
        })
        .filter(|link| link["site"] != "")
        .take(10)
        .collect();
    let site_url = media.get("siteUrl").map(text).unwrap_or_default();
    Ok(json!({
        "anilistId": json_number(own_id),
        "malId": id_number(media.get("idMal")).map_or(Value::Null, json_number),
        // The work itself, as its card in 시리즈 순서.
        "self": extras_entry(Some(media), None, None),
        "url": if site_url.starts_with("https://anilist.co/") { media["siteUrl"].clone() } else { json!("") },
        "nextAiring": if airing_at > 0.0 && airing_episode > 0.0 { json!({ "episode": json_number(airing_episode), "at": json_number(airing_at * 1000.0) }) } else { Value::Null },
        "trailer": if trailer_ok { format!("https://www.youtube.com/watch?v={trailer_id}") } else { String::new() },
        "characters": characters,
        "relations": relations,
        "recommendations": recommendations,
        "tags": tags,
        "links": links,
        "themes": themes,
    }))
}

/// The work's place in the extras cache.
fn extras_key(anime: &Map<String, Value>) -> String {
    format!(
        "{}:{}:{}",
        work_key(anime),
        anime.get("anilistId").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default(),
        if anime.get("title_japanese").is_some_and(truthy) { "ja" } else { "" }
    )
}

/// The extras already loaded for a work (within their half hour), without asking AniList.
fn loaded_extras(app: &App, anime: &Map<String, Value>) -> Option<Value> {
    let cache = meta(app).extras.lock();
    let (at, _, work) = cache.get(&extras_key(anime))?;
    if now_ms() - at >= 30.0 * 60000.0 {
        return None;
    }
    work.peek().and_then(|result| result.as_ref().ok()).filter(|v| truthy(v)).cloned()
}

/// anime:extras: kept for half an hour per work; a lookup that failed is not kept.
async fn extras(app: &Arc<App>, anime: Map<String, Value>) -> Result<Value, String> {
    let key = extras_key(&anime);
    let work = {
        let mut cache = meta(app).extras.lock();
        match cache.get(&key).filter(|(at, _, _)| now_ms() - at < 30.0 * 60000.0) {
            Some((_, _, work)) => work.clone(),
            None => {
                let id = meta(app).next_id.fetch_add(1, Ordering::SeqCst);
                let (owner, key_owned) = (app.clone(), key.clone());
                let task = tokio::spawn(async move {
                    let result = load_extras(&owner, &anime).await;
                    if result.is_err() {
                        let mut cache = meta(&owner).extras.lock();
                        if cache.get(&key_owned).is_some_and(|(_, n, _)| *n == id) {
                            cache.shift_remove(&key_owned);
                        }
                    }
                    result
                });
                let work = shared_work(task);
                cache.insert(key, (now_ms(), id, work.clone()));
                if cache.len() > 200 {
                    cache.shift_remove_index(0);
                }
                work
            }
        }
    };
    work.await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let anime = json!({ "provider": "", "mal_id": "52991" }).as_object().unwrap().clone();
        assert_eq!(work_key(&anime), "jikan:52991");
        assert_eq!(ids(&anime), (None, Some(52991.0)));
        let anime = json!({ "provider": "anilife", "id": null, "malId": 0, "mal_id": "x1", "anilistId": "154587" }).as_object().unwrap().clone();
        assert_eq!(work_key(&anime), "anilife:x1");
        assert_eq!(ids(&anime), (Some(154587.0), None));
        assert_eq!(work_key(&Map::new()), "jikan:undefined");
    }

    #[test]
    fn extras_entries() {
        let node = json!({ "id": 21, "idMal": 21, "type": "ANIME", "format": "TV", "seasonYear": 1999, "episodes": 1100, "averageScore": 88,
            "title": { "romaji": "One Piece", "english": null, "native": "ワンピース" }, "coverImage": { "large": "https://img/x.jpg" } });
        let entry = extras_entry(Some(&node), Some("PREQUEL".into()), None).unwrap();
        assert_eq!(entry["title"], "One Piece");
        assert_eq!(entry["episodes"], 1100);
        assert_eq!(entry["relationType"], "PREQUEL");
        assert_eq!(entry["score"], json!(8.8));
        assert!(entry.get("rating").is_none());
        let manga = json!({ "id": 30013, "type": "MANGA", "title": { "romaji": "One Piece" } });
        assert!(extras_entry(Some(&manga), None, None).is_none());
        let recommendations = json!({ "nodes": [
            { "rating": 142, "mediaRecommendation": node },
            { "rating": 0, "mediaRecommendation": { "id": 30, "type": "ANIME", "title": { "romaji": "Noise" } } },
            { "rating": 9, "mediaRecommendation": { "id": 7, "type": "ANIME", "title": { "romaji": "Self" } } },
            { "rating": 3, "mediaRecommendation": { "id": 21, "type": "ANIME", "title": { "romaji": "Again" } } },
        ] });
        let items = recommended(Some(&recommendations), 7.0, &[]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["rating"], 142);
        assert_eq!(items[0]["episodes"], 1100);
        // A work of the series is listed there, not among the recommendations.
        assert!(recommended(Some(&recommendations), 7.0, &[json!({ "anilistId": 21 })]).is_empty());
        let adult = json!({ "id": 99, "type": "ANIME", "isAdult": true, "title": { "romaji": "Adult" } });
        assert_eq!(extras_entry(Some(&adult), None, None).unwrap()["adult"], true);
        assert!(extras_entry(Some(&node), None, None).unwrap().get("adult").is_none());
    }

    #[test]
    fn numbered_keys() {
        let mut o = JsObject::default();
        o.set("12".into(), json!(1));
        o.set("1.5".into(), json!(2));
        o.set("2".into(), json!(3));
        o.set("12".into(), json!(4));
        assert_eq!(serde_json::to_string(&o.into_value()).unwrap(), r#"{"2":3,"12":4,"1.5":2}"#);
        assert_eq!(episode_number("Episode 3 - The Hero"), Some(3.0));
        assert_eq!(episode_number("episode   12"), Some(12.0));
        assert_eq!(episode_number("Episode3"), None);
        assert!(plain_season_name("Season 2") && plain_season_name("SPECIALS") && !plain_season_name("Season"));
    }
}
