//! Display titles (설정 > 작품 제목 표시; main.cjs' resolveDisplayTitle and titleSearchVariants): a work's Korean name
//! from TMDB (with the user's key), Anissia (by its Japanese title), AniList's synonyms or Wikidata, and its English
//! name, kept in display-title-cache.json for a week (a miss only when the lookup was answered). The catalog index
//! (sites/index.rs) puts names in the same store. Node's subtitle search still finds Korean names its own way and
//! tells this store what Anissia gave (titles-store:remember).

use super::clients::{now_ms, ApiError};
use super::titles::{community_season, compare_key, has_hangul, js_len, js_trim, nfkc, simple_title, title_season};
use super::{anilist, list, named_season, plain_season_name, read_cache, season_by_date, season_by_number, title_subtitle, tmdb_key, tmdb_pick_with, tmdb_with, user_agent, write_cache};
use crate::ipc::sites::{kept, or, parse_date, Keep};
use crate::ipc::{js_number, js_number_format, js_string, json_number, text, truthy, Answer};
use crate::server::App;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use futures_util::StreamExt;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

const FILE: &str = "display-title-cache.json";
const TTL: f64 = 7.0 * 86_400_000.0;
const DAY: f64 = 86_400_000.0;

type Variants = Shared<BoxFuture<'static, Result<Vec<String>, String>>>;

#[derive(Default)]
pub struct Display {
    /// display-title-cache.json, read on first use.
    store: Mutex<Option<Map<String, Value>>>,
    saves: AtomicU64,
    /// titleSearchVariants: a query's lookup, shared for five minutes.
    variants: Mutex<HashMap<String, (f64, Variants)>>,
    /// nativeInfo: a work's Japanese title, start and format (500 works).
    native: Keep,
    /// anissia-catalog.json, read on first use; its download, shared while it runs.
    anissia: Mutex<Option<Value>>,
    anissia_load: Mutex<Option<Shared<BoxFuture<'static, Result<Value, String>>>>>,
}

fn display(app: &App) -> &Display {
    &app.ipc.meta.display
}

// ------------------------------------------------------------------------------------------------------- the store

/// The store, as it is now (a copy).
pub fn store(app: &App) -> Map<String, Value> {
    with_store(app, |store| store.clone())
}

pub fn with_store<T>(app: &App, f: impl FnOnce(&mut Map<String, Value>) -> T) -> T {
    let mut slot = display(app).store.lock();
    let store = slot.get_or_insert_with(|| read_cache(app, FILE));
    f(store)
}

/// saveDisplayTitles: written a second after the last change.
pub fn save_soon(app: &Arc<App>) {
    let number = display(app).saves.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if display(&app).saves.load(Ordering::SeqCst) == number {
            let data = store(&app);
            write_cache(&app, FILE, &data);
        }
    });
}

fn key_of(anime: &Map<String, Value>) -> String {
    let provider = anime.get("provider").filter(|p| truthy(p)).map_or("jikan".to_string(), |p| js_string(Some(p)));
    let id = anime.get("id").filter(|v| !v.is_null()).or(anime.get("mal_id"));
    format!("{provider}:{}", js_string(id))
}

/// rememberKoreanDisplayTitle: Anissia's name, found by the subtitle search, shown for the work too when it has none.
pub fn remember(app: &Arc<App>, anime: &Map<String, Value>, ko: &str) {
    let key = key_of(anime);
    if (!anime.get("id").is_some_and(truthy) && anime.get("mal_id").is_none_or(Value::is_null)) || with_store(app, |s| s.get(&key).and_then(|e| e.get("ko")).is_some_and(truthy)) {
        return;
    }
    with_store(app, |s| {
        let mut entry = s.get(&key).and_then(Value::as_object).cloned().unwrap_or_default();
        entry.insert("ko".into(), json!(ko));
        entry.insert("src".into(), json!("anissia"));
        entry.insert("time".into(), json_number(now_ms()));
        s.insert(key, Value::Object(entry));
    });
    save_soon(app);
}

/// The Korean name kept for a catalog entry, as shown (indexKorean).
pub fn index_korean(store: &Map<String, Value>, provider: &str, item: &Value) -> String {
    let ko = store.get(&format!("{provider}:{}", js_string(item.get("id")))).and_then(|e| e.get("ko")).filter(|v| truthy(v)).map(text).unwrap_or_default();
    with_season(&ko, item.get("title"), item.get("type"))
}

// ------------------------------------------------------------------------------------------------- names as shown

fn hangul_pair(value: &str) -> bool {
    let chars: Vec<char> = value.chars().collect();
    chars.windows(2).any(|w| super::titles::is_hangul(w[0]) && super::titles::is_hangul(w[1]))
}

fn hangul_of(value: Option<&Value>) -> bool {
    has_hangul(&value.filter(|v| truthy(v)).map(text).unwrap_or_default())
}

/// cleanKoreanTitle: a Wikidata / AniList name without its article's disambiguation; another work's name dropped.
pub fn clean_korean_title(value: &str) -> String {
    static NOT_ANIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\([^()]*(?:게임|드라마|실사|소설|만화|웹툰|영화 시리즈|음반|노래)[^()]*\)").unwrap());
    static MARKED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]*\([^()]*(?:애니메이션|애니|TV|[0-9]{4}년)[^()]*\)").unwrap());
    static ANIMATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]*애니메이션(?:[\s\u{feff}]*1[\s\u{feff}]*기)?[\s\u{feff}]*$").unwrap());
    static FIRST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+1[\s\u{feff}]*기[\s\u{feff}]*$").unwrap());
    static EPISODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+[0-9]+[\s\u{feff}]*화[\s\u{feff}]*$").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
    use unicode_normalization::UnicodeNormalization;
    let nfc: String = value.nfc().collect();
    let text = js_trim(&nfc);
    if NOT_ANIME.is_match(text) {
        return String::new();
    }
    let t = MARKED.replace_all(text, "");
    let t = ANIMATION.replacen(&t, 1, "");
    let t = FIRST.replacen(&t, 1, "");
    let t = EPISODE.replacen(&t, 1, "");
    js_trim(&SPACES.replace_all(&t, " ")).to_string()
}

/// hasSeasonMark: a season the Korean name already shows.
fn has_season_mark(ko: &str) -> bool {
    static MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ⅡⅢⅣⅤⅥ]|(?:^|[\s\u{feff}~:])(?:II|III|IV|V|VI)(?:$|[\s\u{feff}~:!])|[0-9][\s\u{feff}]*$").unwrap());
    use unicode_normalization::UnicodeNormalization;
    community_season(ko).is_some() || MARK.is_match(&ko.nfc().collect::<String>())
}

/// withSeason: the name shown for a work with an English title: cleaned, a later season's number when it has none,
/// OVA / 스페셜 for those.
pub fn with_season(ko: &str, title: Option<&Value>, kind: Option<&Value>) -> String {
    static OVA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:OVA|OAD|SPECIAL)$").unwrap());
    static MARKED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)OVA|OAD|스페셜|특별").unwrap());
    if ko.is_empty() || hangul_of(title) {
        return ko.to_string();
    }
    let mut ko = clean_korean_title(ko);
    if ko.is_empty() {
        return ko;
    }
    let title = title.filter(|v| !v.is_null()).map(|v| js_string(Some(v))).unwrap_or_default();
    if title_season(&title).is_some_and(|s| s > 1) && !has_season_mark(&ko) {
        ko = format!("{ko} {}기", title_season(&title).unwrap_or(0));
    }
    let kind = kind.filter(|v| !v.is_null()).map(|v| js_string(Some(v))).unwrap_or_default();
    if OVA.is_match(&kind) && !MARKED.is_match(&ko) {
        ko = format!("{ko} {}", if kind.to_lowercase().contains("special") { "스페셜" } else { "OVA" });
    }
    ko
}

// ------------------------------------------------------------------------------------------------------- lookups

/// siblingTitle: an alternative title naming another season of the same franchise.
fn sibling_title(main: Option<&String>, other: &str) -> bool {
    let Some(main) = main.filter(|m| !m.is_empty()) else { return false };
    if other.is_empty() {
        return false;
    }
    let words = |value: &str| {
        let mut out: Vec<String> = Vec::new();
        for w in simple_title(value).split(' ').filter(|w| js_len(w) >= 2) {
            if !out.iter().any(|x| x == w) {
                out.push(w.to_string());
            }
        }
        out
    };
    let (a, b) = (words(main), words(other));
    let found = |word: &String, list: &[String]| list.iter().any(|item| item.contains(word.as_str()) || word.contains(item.as_str()));
    let shared = a.iter().filter(|w| found(w, &b)).count();
    shared >= 2 && a.iter().any(|w| !found(w, &b)) && b.iter().any(|w| !found(w, &a))
}

fn has_japanese(text: &str) -> bool {
    text.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c))
}

fn has_subtitle_or_sequel(title: &str) -> bool {
    static HINT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:[\s\u{feff}]*[:：][\s\u{feff}]+|[\s\u{feff}]+[-–—][\s\u{feff}]+|[~〜～]|(?-u:\b)arc(?-u:\b)|-hen(?-u:\b)|[編篇])").unwrap());
    HINT.is_match(title) || title_season(title).is_some_and(|s| s > 1)
}

fn format_tmdb_season_name(series: &str, season_raw: &str) -> String {
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^시즌[\s\u{feff}]*[0-9]+[\s\u{feff}]*[:：\-–—·]?[\s\u{feff}]*").unwrap());
    static SUBTITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]*[~〜～][^~〜～]*[~〜～][\s\u{feff}]*").unwrap());
    static NUM_LEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:[0-9]|시즌|파트|제[\s\u{feff}]*[0-9])").unwrap());
    if plain_season_name(season_raw) {
        return String::new();
    }
    let name = js_trim(&PREFIX.replacen(js_trim(season_raw), 1, "")).to_string();
    if !hangul_pair(&name) {
        return String::new();
    }
    let series = js_trim(series);
    let simple = simple_title(series);
    let first = simple.split(' ').next().unwrap_or("");
    if !first.is_empty() && simple_title(&name).contains(first) {
        return name;
    }
    let cleaned = SUBTITLE.replace_all(series, " ");
    let base = js_trim(&cleaned);
    if base.is_empty() {
        return name;
    }
    if base.contains(':') || base.contains('：') || NUM_LEAD.is_match(&name) {
        format!("{base} {name}")
    } else {
        format!("{base}: {name}")
    }
}

/// tmdbSeasonTitle: finds the matching TMDB season across English names, Japanese names, air_date, or season number.
/// Returns `(korean_season_title, matched_season_number)`.
async fn tmdb_season_title(app: &App, id: &Value, titles: &[String], start_ms: Option<f64>, background: bool) -> Result<(String, Option<u32>), ApiError> {
    let key = tmdb_key(app);
    let path = format!("/tv/{}", js_string(Some(id)));
    let (en, ko) = tokio::join!(
        tmdb_with(app, &path, &[("language", "en-US")], &key, background),
        tmdb_with(app, &path, &[("language", "ko-KR")], &key, background),
    );
    let (en, ko) = (en?, ko?);
    let mut season_num: Option<u32> = titles
        .iter()
        .find_map(|t| named_season(Some(&en), t))
        .and_then(|s| s.get("season_number"))
        .map(|n| js_number(Some(n)) as u32)
        .filter(|&n| n >= 1);
    if season_num.is_none() && titles.iter().any(|t| has_japanese(t)) {
        if let Ok(ja) = tmdb_with(app, &path, &[("language", "ja-JP")], &key, background).await {
            season_num = titles
                .iter()
                .filter(|t| has_japanese(t))
                .find_map(|t| named_season(Some(&ja), t))
                .and_then(|s| s.get("season_number"))
                .map(|n| js_number(Some(n)) as u32)
                .filter(|&n| n >= 1);
        }
    }
    if season_num.is_none() {
        if let Some(start) = start_ms.filter(|s| s.is_finite()) {
            season_num = season_by_date(Some(&ko), start)
                .or_else(|| season_by_date(Some(&en), start))
                .and_then(|s| s.get("season_number"))
                .map(|n| js_number(Some(n)) as u32)
                .filter(|&n| n >= 1);
        }
    }
    if season_num.is_none() {
        if let Some(s) = titles.iter().find_map(|t| title_season(t)).filter(|&s| s > 1) {
            if season_by_number(Some(&ko), s).is_some() {
                season_num = Some(s);
            }
        }
    }
    let Some(num) = season_num else { return Ok((String::new(), None)) };
    let ko_season = season_by_number(Some(&ko), num);
    let raw_name = ko_season.and_then(|item| item.get("name")).filter(|v| truthy(v)).map(text).unwrap_or_default();
    let series = ko.get("name").filter(|v| truthy(v)).map(text).unwrap_or_default();
    Ok((format_tmdb_season_name(&series, &raw_name), Some(num)))
}

struct TmdbLookup {
    titles: Vec<String>,
    matched_season_name: bool,
    season_number: Option<u32>,
}

async fn tmdb_korean_lookup(app: &App, titles: &[Option<&Value>], start_ms: Option<f64>, light: bool, background: bool) -> Result<TmdbLookup, ApiError> {
    let mut found: Vec<String> = Vec::new();
    let mut matched_season_name = false;
    let mut season_number = None;
    let all_titles: Vec<String> = titles.iter().copied().flatten().filter(|v| !v.is_null()).map(|v| js_trim(&js_string(Some(v))).to_string()).filter(|t| !t.is_empty()).collect();
    let key = tmdb_key(app);
    for query in super::titles::tmdb_queries(titles) {
        for kind in ["tv", "movie"] {
            let pick = tmdb_pick_with(app, &query, kind, background).await?;
            let add = |found: &mut Vec<String>, name: &str| {
                let name = js_trim(name).to_string();
                if hangul_pair(&name) && !found.contains(&name) && !sibling_title(found.first(), &name) {
                    found.push(name);
                    true
                } else {
                    false
                }
            };
            if let Some(pick) = &pick {
                if kind == "tv" {
                    if let Ok((season, num)) = tmdb_season_title(app, pick.get("id").unwrap_or(&Value::Null), &all_titles, start_ms, background).await {
                        if num.is_some() {
                            season_number = num;
                        }
                        if !season.is_empty() && add(&mut found, &season) {
                            matched_season_name = true;
                        }
                    }
                }
                let name = or(&[pick.get("name"), pick.get("title")]).map(text).unwrap_or_default();
                if has_hangul(&name) {
                    add(&mut found, &name);
                }
                if !light {
                    let path = format!("/{kind}/{}/alternative_titles", js_string(pick.get("id")));
                    if let Ok(alt) = tmdb_with(app, &path, &[], &key, background).await {
                        for item in list(alt.get("results")).iter().chain(list(alt.get("titles"))) {
                            if item.get("iso_3166_1").and_then(Value::as_str) == Some("KR") {
                                add(&mut found, &item.get("title").filter(|v| !v.is_null()).map(|v| js_string(Some(v))).unwrap_or_default());
                            }
                        }
                    }
                }
            }
            if !found.is_empty() {
                return Ok(TmdbLookup { titles: found, matched_season_name, season_number });
            }
        }
    }
    Ok(TmdbLookup { titles: found, matched_season_name, season_number })
}

/// tmdbKoreanTitles: a work's Korean names on TMDB (its season's first), its Korean alternative titles unless light.
pub async fn tmdb_korean_titles(app: &App, titles: &[Option<&Value>], light: bool, background: bool) -> Result<Vec<String>, ApiError> {
    Ok(tmdb_korean_lookup(app, titles, None, light, background).await?.titles)
}

/// anilistMedia: the AniList entry of a title (or of the work's AniList id): an exact title match, else a TV series.
pub async fn anilist_media(app: &App, title: &str, anime: &Map<String, Value>) -> Result<Option<Value>, ApiError> {
    let id = js_number(anime.get("anilistId"));
    let query = "query($id:Int,$search:String){Page(perPage:5){media(id:$id,search:$search,type:ANIME,sort:SEARCH_MATCH){id idMal format synonyms title{romaji english}}}}";
    let variables = if id != 0.0 && !id.is_nan() { json!({ "id": json_number(id) }) } else { json!({ "search": title.replace('…', "...") }) };
    let root = anilist(app, query, variables).await?;
    let media = list(root.get("Page").and_then(|p| p.get("media"))).to_vec();
    let wanted = compare_key(title);
    let same = |v: Option<&Value>| compare_key(&v.filter(|v| truthy(v)).map(text).unwrap_or_default()) == wanted;
    Ok(media
        .iter()
        .find(|m| same(m.get("title").and_then(|t| t.get("english"))) || same(m.get("title").and_then(|t| t.get("romaji"))))
        .or_else(|| media.iter().find(|m| m.get("format").and_then(Value::as_str) == Some("TV")))
        .or(media.first())
        .cloned())
}

fn wikidata_base() -> String {
    std::env::var("LILAC_WIKIDATA_API").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "https://query.wikidata.org".into())
}

/// The User-Agent Wikidata asks of scripts.
pub fn wikidata_agent(app: &App) -> String {
    format!("{} (https://github.com/whispelyn-byte/LilacAnime-desktop)", user_agent(app))
}

/// A Wikidata SPARQL answer's rows.
pub async fn wikidata(app: &App, address: String, timeout: u64) -> Result<Option<Vec<Value>>, String> {
    let response = app
        .web
        .get(address)
        .header("Accept", "application/sparql-results+json")
        .header("User-Agent", wikidata_agent(app))
        .timeout(Duration::from_secs(timeout))
        .send()
        .await
        .map_err(|e| if e.is_timeout() { "The operation was aborted due to timeout".to_string() } else { "fetch failed".to_string() })?;
    if !response.status().is_success() {
        return Err(format!("Wikidata HTTP {}", response.status().as_u16()));
    }
    let root: Value = response.json().await.map_err(|e| e.to_string())?;
    Ok(Some(list(root.get("results").and_then(|r| r.get("bindings"))).to_vec()))
}

/// wikidataKoreanTitles: the Korean labels of a work and its series, by its MAL or AniList id.
pub(crate) async fn wikidata_korean_titles(app: &App, mal: Option<f64>, anilist_id: Option<f64>) -> Result<Vec<String>, String> {
    let parts: Vec<String> = [mal.map(|m| format!(r#"{{?item wdt:P4086 "{}"}}"#, js_number_format(m))), anilist_id.map(|a| format!(r#"{{?item wdt:P8729 "{}"}}"#, js_number_format(a)))].into_iter().flatten().collect();
    if parts.is_empty() {
        return Ok(Vec::new());
    }
    let sparql = format!(r#"SELECT ?ko ?seriesKo WHERE {{ {} OPTIONAL{{?item rdfs:label ?ko FILTER(lang(?ko)="ko")}} OPTIONAL{{?item wdt:P179 ?series. ?series rdfs:label ?seriesKo FILTER(lang(?seriesKo)="ko")}} }} LIMIT 5"#, parts.join(" UNION "));
    let address = format!("{}/sparql?format=json&query={}", wikidata_base(), crate::ipc::sites::enc(&sparql));
    match wikidata(app, address, 25).await {
        Ok(rows) => Ok(rows
            .unwrap_or_default()
            .iter()
            .flat_map(|row| [row.get("ko"), row.get("seriesKo")].map(|v| v.and_then(|v| v.get("value")).filter(|v| !v.is_null()).map(|v| js_string(Some(v))).unwrap_or_default()))
            .collect()),
        Err(e) if e.starts_with("Wikidata HTTP") => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The Korean names of every work Wikidata knows by AniList id (the catalog index's bulk lookup).
pub async fn wikidata_korean_by_anilist(app: &App) -> Result<HashMap<i64, String>, String> {
    let query = r#"SELECT ?al ?ko WHERE { ?item wdt:P8729 ?al . ?item rdfs:label ?ko FILTER(LANG(?ko)="ko") }"#;
    let rows = wikidata(app, format!("{}/sparql?query={}", wikidata_base(), crate::ipc::sites::enc(query)), 90).await?.unwrap_or_default();
    let mut map = HashMap::new();
    for row in rows {
        let id = js_number(row.get("al").and_then(|v| v.get("value")));
        let ko = js_trim(&row.get("ko").and_then(|v| v.get("value")).filter(|v| truthy(v)).map(text).unwrap_or_default()).to_string();
        if id != 0.0 && id.is_finite() && id.fract() == 0.0 && has_hangul(&ko) {
            map.entry(id as i64).or_insert(ko);
        }
    }
    Ok(map)
}

// --------------------------------------------------------------------------------------------------------- Anissia

const JAPANESE_SEASON: &str = r"第[\s\u{feff}]*([0-9一二三四五六七八九]+)[\s\u{feff}]*(?:期|シーズン|クール)|([0-9]+)[\s\u{feff}]*期|([0-9]+)(?:st|nd|rd|th)[\s\u{feff}]*season|season[\s\u{feff}]*([0-9]+)";

fn japanese_season(text: &str) -> Option<u32> {
    static SEASON: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("(?i){JAPANESE_SEASON}")).unwrap());
    static ROMAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[\s\u{feff}])(II|III|IV|V)[\s\u{feff}]*$").unwrap());
    let value = nfkc(text);
    if let Some(c) = SEASON.captures(&value) {
        let n = (1..=4).find_map(|i| c.get(i)).map_or("", |m| m.as_str());
        let number = n.parse::<f64>().unwrap_or(f64::NAN);
        if number != 0.0 && !number.is_nan() {
            return Some(number as u32);
        }
        let at = "一二三四五六七八九".chars().collect::<Vec<_>>();
        let found = if n.chars().count() == 1 { at.iter().position(|c| n.starts_with(*c)).map(|i| i as u32 + 1) } else { None };
        return found;
    }
    ROMAN.captures(&value).map(|c| match &c[1] {
        "II" => 2,
        "III" => 3,
        "IV" => 4,
        _ => 5,
    })
}

fn japanese_key(text: &str) -> String {
    static SEASON: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("(?i){JAPANESE_SEASON}")).unwrap());
    static ROMAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[\s\u{feff}])(?:ii|iii|iv|v)[\s\u{feff}]*$").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}\p{P}\p{S}]").unwrap());
    let value = nfkc(text).to_lowercase();
    let value = SEASON.replace_all(&value, "");
    let value = ROMAN.replacen(&value, 1, "");
    OTHER.replace_all(&value, "").to_string()
}

#[derive(Clone)]
struct Entry {
    subject: String,
    original: String,
    start: String,
}

fn entry_of(item: &Value) -> Entry {
    let s = |k: &str| item.get(k).filter(|v| truthy(v)).map(text).unwrap_or_default();
    Entry { subject: s("subject"), original: s("originalSubject"), start: s("startDate") }
}

/// anissiaCatalog: every show Anissia lists (its Korean name, Japanese title and start), kept on disk for a day.
async fn anissia_catalog(app: &Arc<App>) -> Result<Value, String> {
    const CATALOG: &str = "anissia-catalog.json";
    let known = {
        let mut slot = display(app).anissia.lock();
        if slot.is_none() {
            *slot = Some(Value::Object(read_cache(app, CATALOG))).filter(|v| v.as_object().is_some_and(|o| !o.is_empty()));
        }
        slot.clone()
    };
    let items_of = |v: &Option<Value>| v.as_ref().and_then(|v| v.get("items")).filter(|i| i.as_array().is_some_and(|a| !a.is_empty())).cloned();
    if let Some(items) = items_of(&known) {
        if now_ms() - js_number(known.as_ref().and_then(|v| v.get("time"))) < DAY {
            return Ok(items);
        }
    }
    let load = {
        let mut slot = display(app).anissia_load.lock();
        match slot.as_ref() {
            Some(load) => load.clone(),
            None => {
                let owner = app.clone();
                let load: Shared<BoxFuture<'static, Result<Value, String>>> = async move {
                    let result = async {
                        let first = crate::ipc::misc::anissia_fetch(&owner, "/anime/list/0").await?;
                        let pages = js_number(first.get("totalPages"));
                        let pages = if pages != 0.0 && !pages.is_nan() { pages as usize } else { 1 };
                        let rest: Vec<Result<Value, String>> = futures_util::stream::iter(1..pages)
                            .map(|page| {
                                let owner = owner.clone();
                                async move { crate::ipc::misc::anissia_fetch(&owner, &format!("/anime/list/{page}")).await }
                            })
                            .buffered(6)
                            .collect()
                            .await;
                        let mut all: Vec<Value> = list(first.get("content")).to_vec();
                        for page in rest {
                            all.extend(list(page?.get("content")).iter().cloned());
                        }
                        let mut items: indexmap::IndexMap<String, Value> = indexmap::IndexMap::new();
                        for item in &all {
                            let e = entry_of(item);
                            items.insert(crate::ipc::sites::key_of(item.get("animeNo")), json!({ "no": item.get("animeNo").cloned(), "subject": e.subject, "original": e.original, "start": e.start }));
                        }
                        if items.is_empty() {
                            return Err("Anissia 작품 목록이 비어 있습니다.".to_string());
                        }
                        let items: Vec<Value> = items.into_values().collect();
                        let data = json!({ "time": json_number(now_ms()), "items": items });
                        *display(&owner).anissia.lock() = Some(data.clone());
                        write_cache(&owner, CATALOG, data.as_object().unwrap_or(&Map::new()));
                        Ok(Value::Array(items))
                    }
                    .await;
                    *display(&owner).anissia_load.lock() = None;
                    result
                }
                .boxed()
                .shared();
                *slot = Some(load.clone());
                load
            }
        }
    };
    match load.await {
        Ok(items) => Ok(items),
        Err(e) => items_of(&display(app).anissia.lock().clone()).ok_or(e),
    }
}

/// anissiaByNative: Anissia's search by the Japanese title less its season.
async fn anissia_by_native(app: &App, native: &str) -> Result<Vec<Entry>, String> {
    static SEASON: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("(?i){JAPANESE_SEASON}")).unwrap());
    static ROMAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[\s\u{feff}])(?:II|III|IV|V)[\s\u{feff}]*$").unwrap());
    static BRACKETS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[「」『』【】〈〉《》]").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
    let q = nfkc(native);
    let q = SEASON.replace_all(&q, " ");
    let q = ROMAN.replacen(&q, 1, " ");
    let q = BRACKETS.replace_all(&q, " ");
    let q = js_trim(&SPACES.replace_all(&q, " ")).to_string();
    if js_len(&q) < 2 {
        return Ok(Vec::new());
    }
    let page = crate::ipc::misc::anissia_fetch(app, &format!("/anime/list/0?q={}", crate::ipc::sites::enc(&q))).await?;
    Ok(list(page.get("content")).iter().map(entry_of).collect())
}

/// nativeInfo: a work's Japanese title, start (ms) and format: its card's, else its source's (RE:Anime, Miruro), else
/// AniList's by id.
pub(crate) async fn native_info(app: &Arc<App>, anime: &Map<String, Value>) -> (String, f64, String) {
    let named = [anime.get("id"), anime.get("anilistId"), anime.get("title")].into_iter().flatten().find(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
    let key = format!("{}:{named}", anime.get("provider").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default());
    let anime = anime.clone();
    let found = kept(app, |a| &a.ipc.meta.display.native, key, f64::INFINITY, 500, move |app| async move { native_lookup(&app, &anime).await }).await;
    match found {
        Ok(v) => (v[0].as_str().unwrap_or("").to_string(), v[1].as_f64().unwrap_or(f64::NAN), v[2].as_str().unwrap_or("").to_string()),
        Err(_) => (String::new(), f64::NAN, String::new()),
    }
}

async fn native_lookup(app: &Arc<App>, anime: &Map<String, Value>) -> Result<Value, String> {
    let s = |v: Option<&Value>| v.filter(|v| truthy(v)).map(text).unwrap_or_default();
    let day = |date: Option<&Value>| {
        let year = js_number(date.and_then(|d| d.get("year")));
        if !date.and_then(|d| d.get("year")).is_some_and(truthy) {
            return f64::NAN;
        }
        let month = crate::ipc::sites::number_or(date.and_then(|d| d.get("month")), 1.0);
        let d = crate::ipc::sites::number_or(date.and_then(|d| d.get("day")), 1.0);
        parse_date(&format!("{:04}-{:02}-{:02}", year as i64, month as i64, d as i64)).unwrap_or(f64::NAN)
    };
    let nan = |v: f64| if v == 0.0 { f64::NAN } else { v };
    let out = |native: String, start: f64, format: String| json!([native, if start.is_nan() { Value::Null } else { json!(start) }, format]);
    if anime.get("title_japanese").is_some_and(truthy) {
        let aired = s(anime.get("aired"));
        let start = parse_date(aired.split(' ').next().unwrap_or("")).map_or(f64::NAN, nan);
        return Ok(out(s(anime.get("title_japanese")), start, s(anime.get("type"))));
    }
    let provider = anime.get("provider").and_then(Value::as_str).unwrap_or("");
    if provider == "reanime" && anime.get("id").is_some_and(truthy) {
        let web = crate::ipc::sites::reanime::WEB;
        let root = crate::ipc::sites::provider_fetch(app, &format!("{web}/api/v1/anime/{}", crate::ipc::sites::enc(&js_string(anime.get("id")))), true, Some(&format!("{web}/"))).await?;
        let media = or(&[root.get("data")]).cloned().unwrap_or(root);
        let start = day(media.get("start_date").filter(|v| truthy(v)).or(media.get("startDate")));
        return Ok(out(s(media.get("title").and_then(|t| t.get("native"))), start, s(media.get("format"))));
    }
    if provider == "miruro" && anime.get("id").is_some_and(truthy) {
        let media = crate::ipc::sites::miruro::api(app, &format!("anime/{}", js_string(anime.get("id"))), &[]).await?;
        let start = parse_date(&s(media.get("started_on"))).map_or(f64::NAN, nan);
        return Ok(out(s(media.get("title").and_then(|t| t.get("native"))), start, s(media.get("format"))));
    }
    let id = js_number(anime.get("anilistId"));
    if id != 0.0 && !id.is_nan() {
        let root = anilist(app, "query($id:Int){Media(id:$id,type:ANIME){format startDate{year month day} title{native}}}", json!({ "id": json_number(id) })).await.map_err(|e| e.message)?;
        let media = root.get("Media");
        return Ok(out(s(media.and_then(|m| m.get("title")).and_then(|t| t.get("native"))), day(media.and_then(|m| m.get("startDate"))), s(media.and_then(|m| m.get("format")))));
    }
    Ok(out(String::new(), f64::NAN, String::new()))
}

/// anissiaKoreanTitle: Anissia's Korean name of a work, matched by its Japanese title (season and start choosing).
pub async fn anissia_korean_title(app: &Arc<App>, anime: &Map<String, Value>, title: &str) -> Result<String, String> {
    static LAST_DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[가-힣][\s\u{feff}]+([2-9])$").unwrap());
    static MOVIE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)MOVIE").unwrap());
    let (native, start, format) = native_info(app, anime).await;
    let key = japanese_key(&native);
    if js_len(&key) < 2 {
        return Ok(String::new());
    }
    let matching = |items: Vec<Entry>| -> Vec<Entry> {
        items
            .into_iter()
            .filter(|item| {
                let other = japanese_key(&item.original);
                !other.is_empty() && (other == key || (js_len(&other).min(js_len(&key)) >= 5 && (other.starts_with(&key) || key.starts_with(&other))))
            })
            .collect()
    };
    let mut hits = matching(anissia_by_native(app, &native).await.unwrap_or_default());
    if hits.is_empty() {
        let all = anissia_catalog(app).await?;
        hits = matching(list(Some(&all)).iter().map(|i| Entry { subject: js_string(i.get("subject")), original: js_string(i.get("original")), start: js_string(i.get("start")) }).collect());
    }
    if hits.is_empty() {
        return Ok(String::new());
    }
    let movie = MOVIE.is_match(&format) || native.contains("劇場版");
    let season = japanese_season(&native).or_else(|| title_season(title)).unwrap_or(1);
    let season_of = |item: &Entry| community_season(&item.subject).or_else(|| japanese_season(&item.original)).unwrap_or_else(|| LAST_DIGIT.captures(&item.subject).and_then(|c| c[1].parse().ok()).unwrap_or(1));
    let pool: Vec<Entry> = hits.into_iter().filter(|item| { let both = format!("{} {}", item.subject, item.original); (both.contains("극장판") || both.contains("劇場版")) == movie }).collect();
    let away = |item: &Entry| match (parse_date(&item.start), start.is_finite()) {
        (Some(s), true) => (s - start).abs(),
        _ => f64::INFINITY,
    };
    let nearest = |mut list: Vec<Entry>| -> String {
        list.sort_by(|a, b| {
            let d = away(a) - away(b);
            if d != 0.0 && !d.is_nan() { crate::ipc::sites::by(d) } else { b.start.encode_utf16().cmp(a.start.encode_utf16()) }
        });
        list.first().map(|e| e.subject.clone()).unwrap_or_default()
    };
    let exact: Vec<Entry> = pool.iter().filter(|i| japanese_key(&i.original) == key).cloned().collect();
    let pool = if exact.is_empty() { pool } else { exact };
    let same: Vec<Entry> = pool.iter().filter(|i| season_of(i) == season).cloned().collect();
    if !same.is_empty() {
        return Ok(nearest(same));
    }
    let close: Vec<Entry> = pool.iter().filter(|i| away(i) < 35.0 * DAY).cloned().collect();
    if !close.is_empty() {
        return Ok(nearest(close));
    }
    Ok(if season == 1 { nearest(pool) } else { String::new() })
}

// ------------------------------------------------------------------------------------------------- display titles

/// Whether `candidate` is a more specific Korean title (e.g. "도쿄 리벤저스: 삼천전쟁편") than a bare TMDB series name ("도쿄 리벤저스").
fn more_specific_korean(candidate: &str, tmdb_series: &str) -> bool {
    let cand = clean_korean_title(candidate);
    if !hangul_pair(&cand) {
        return false;
    }
    if tmdb_series.is_empty() {
        return true;
    }
    let cand_key = compare_key(&cand);
    let base_key = compare_key(tmdb_series);
    if cand_key == base_key || js_len(&cand_key) <= js_len(&base_key) {
        return false;
    }
    let base_simple = simple_title(tmdb_series);
    let cand_simple = simple_title(&cand);
    let first = base_simple.split(' ').next().unwrap_or("");
    cand_key.starts_with(&base_key) || (!first.is_empty() && cand_simple.contains(first))
}

fn start_ms_of(anime: &Map<String, Value>) -> Option<f64> {
    let aired = anime.get("aired").filter(|v| truthy(v)).map(text).unwrap_or_default();
    if let Some(ms) = parse_date(aired.split(' ').next().unwrap_or("")).filter(|m| *m != 0.0) {
        return Some(ms);
    }
    let started = anime.get("started_on").filter(|v| truthy(v)).map(text).unwrap_or_default();
    parse_date(&started).filter(|m| *m != 0.0)
}

/// displayKoreanTitle: TMDB (with a key), Anissia, AniList's synonyms, then Wikidata. When TMDB only finds the bare
/// series name for a subtitled or sequel work, Anissia / AniList / TMDB date-matched season are checked so arc
/// subtitles like "도쿄 리벤저스: 삼천전쟁편" are not lost.
async fn display_korean_title(app: &Arc<App>, title: &str, anime: &Map<String, Value>, unanswered: &mut bool) -> String {
    let title_value = json!(title);
    let title_refs: Vec<Option<&Value>> = [Some(&title_value), anime.get("title_english"), anime.get("romaji"), anime.get("title_japanese")].into_iter().collect();
    let initial_start = start_ms_of(anime);
    let subtitled = has_subtitle_or_sequel(title)
        || anime.get("title_english").map(text).is_some_and(|t| has_subtitle_or_sequel(&t))
        || anime.get("romaji").map(text).is_some_and(|t| has_subtitle_or_sequel(&t))
        || anime.get("title_japanese").map(text).is_some_and(|t| has_subtitle_or_sequel(&t));
    let mut tmdb_fallback = String::new();
    let mut tmdb_season_num: Option<u32> = None;
    let has_tmdb = !tmdb_key(app).is_empty();
    if has_tmdb {
        if let Ok(res) = tmdb_korean_lookup(app, &title_refs, initial_start, true, false).await {
            if let Some(found) = res.titles.into_iter().find(|n| has_hangul(n)) {
                if res.matched_season_name || (!subtitled && res.season_number.is_none_or(|n| n <= 1)) {
                    return found;
                }
                tmdb_fallback = found;
                tmdb_season_num = res.season_number;
            }
        }
    }
    let mut extra_native = String::new();
    let mut extra_start = initial_start;
    if anime.get("title_japanese").is_some_and(truthy)
        || anime.get("anilistId").is_some_and(truthy)
        || matches!(anime.get("provider").and_then(Value::as_str), Some("reanime" | "miruro"))
    {
        let (native, start, _) = native_info(app, anime).await;
        if !native.is_empty() {
            extra_native = native;
        }
        if extra_start.is_none() && start.is_finite() {
            extra_start = Some(start);
        }
        // If we just learned the Japanese title or air_date, retry TMDB season matching (cached /tv/{id}).
        if has_tmdb && !tmdb_fallback.is_empty() && (!extra_native.is_empty() || extra_start.is_some()) {
            let nat_val = (!extra_native.is_empty()).then(|| json!(extra_native));
            let refs = [Some(&title_value), anime.get("title_english"), anime.get("romaji"), anime.get("title_japanese"), nat_val.as_ref()];
            if let Ok(res) = tmdb_korean_lookup(app, &refs, extra_start, true, false).await {
                if res.matched_season_name {
                    if let Some(found) = res.titles.into_iter().find(|n| has_hangul(n)) {
                        return found;
                    }
                }
                if res.season_number.is_some() {
                    tmdb_season_num = res.season_number;
                }
            }
        }
        let found = anissia_korean_title(app, anime, title).await.unwrap_or_default();
        if !found.is_empty() && (tmdb_fallback.is_empty() || more_specific_korean(&found, &tmdb_fallback)) {
            return found;
        }
    }
    let media = match anilist_media(app, title, anime).await {
        Ok(m) => m,
        Err(_) => {
            *unanswered = true;
            None
        }
    };
    let synonyms = list(media.as_ref().and_then(|m| m.get("synonyms")))
        .iter()
        .map(|v| clean_korean_title(&text(v)))
        .find(|v| hangul_pair(v) && (tmdb_fallback.is_empty() || more_specific_korean(v, &tmdb_fallback)));
    if let Some(found) = synonyms {
        return found;
    }
    if !tmdb_fallback.is_empty() {
        if let Some(n) = tmdb_season_num.filter(|&n| n > 1) {
            if !has_season_mark(&tmdb_fallback) {
                return format!("{tmdb_fallback} {n}기");
            }
        }
        return tmdb_fallback;
    }
    let id = |own: Option<&Value>, found: Option<&Value>| {
        let n = js_number(own);
        if n != 0.0 && !n.is_nan() { Some(n) } else { found.filter(|v| truthy(v)).map(|v| js_number(Some(v))) }
    };
    let mal = id(anime.get("malId"), media.as_ref().and_then(|m| m.get("idMal")));
    let anilist_id = id(anime.get("anilistId"), media.as_ref().and_then(|m| m.get("id")));
    wikidata_korean_titles(app, mal, anilist_id).await.unwrap_or_default().iter().map(|v| clean_korean_title(v)).find(|v| hangul_pair(v)).unwrap_or_default()
}

/// englishTitleFor: the work's own English title, AniList's (by id), TMDB's, else its Japanese one.
async fn english_title_for(app: &App, anime: &Map<String, Value>) -> Value {
    if anime.get("title_english").is_some_and(truthy) && !hangul_of(anime.get("title_english")) {
        return anime["title_english"].clone();
    }
    if anime.get("title").is_some_and(truthy) && !hangul_of(anime.get("title")) {
        return anime["title"].clone();
    }
    let id = js_number(anime.get("anilistId"));
    if id != 0.0 && !id.is_nan() {
        let mut by_id = Map::new();
        by_id.insert("anilistId".into(), anime["anilistId"].clone());
        let title = anime.get("title").filter(|v| truthy(v)).map(text).unwrap_or_default();
        if let Ok(Some(media)) = anilist_media(app, &title, &by_id).await {
            if let Some(name) = or(&[media.get("title").and_then(|t| t.get("english")), media.get("title").and_then(|t| t.get("romaji"))]) {
                return name.clone();
            }
        }
    }
    if !tmdb_key(app).is_empty() && anime.get("title").is_some_and(truthy) {
        let query = js_string(anime.get("title"));
        let key = tmdb_key(app);
        for kind in ["tv", "movie"] {
            let Ok(root) = tmdb_with(app, &format!("/search/{kind}"), &[("query", &query), ("language", "en-US"), ("include_adult", "false")], &key, false).await else { continue };
            let item = list(root.get("results")).iter().find(|r| list(r.get("genre_ids")).iter().any(|g| g.as_f64() == Some(16.0))).cloned();
            if let Some(item) = item {
                if let Some(name) = or(&[item.get("name"), item.get("title")]) {
                    if !has_hangul(&text(name)) {
                        return name.clone();
                    }
                }
            }
        }
    }
    or(&[anime.get("title_japanese")]).cloned().unwrap_or(json!(""))
}

/// resolveDisplayTitle: {key, ko, en} of a work, kept for a week.
pub async fn resolve(app: &Arc<App>, anime: &Map<String, Value>) -> Value {
    let key = key_of(anime);
    let cached = with_store(app, |s| s.get(&key).cloned()).filter(truthy);
    let title = js_trim(&anime.get("title").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default()).to_string();
    let title_value = json!(title);
    let field = |c: &Option<Value>, k: &str| c.as_ref().and_then(|c| c.get(k)).filter(|v| truthy(v)).cloned();
    if let Some(c) = &cached {
        let src = c.get("src").filter(|v| truthy(v)).map(text);
        let ko_cached = field(&cached, "ko").map(|v| text(&v)).unwrap_or_default();
        let old_subtitled = js_number(c.get("v")) < 2.0
            && has_subtitle_or_sequel(&title)
            && !ko_cached.is_empty()
            && title_subtitle(&ko_cached).is_empty()
            && !ko_cached.ends_with('편')
            && !has_season_mark(&ko_cached);
        let stale = !has_hangul(&title)
            && (old_subtitled
                || (!tmdb_key(app).is_empty() && src.as_deref().is_none_or(|s| s == "wikidata"))
                || (!c.get("ko").is_some_and(truthy) && !c.get("anissia").is_some_and(truthy)));
        if !stale && now_ms() - js_number(c.get("time")) < TTL {
            return json!({ "key": key, "ko": with_season(&ko_cached, Some(&title_value), anime.get("type")), "en": field(&cached, "en").unwrap_or(json!("")) });
        }
    }
    let mut unanswered = false;
    let ko = if has_hangul(&title) { title.clone() } else { display_korean_title(app, &title, anime, &mut unanswered).await };
    let en = english_title_for(app, anime).await;
    let ko = if !ko.is_empty() { json!(ko) } else { field(&cached, "ko").unwrap_or(json!("")) };
    let en = if truthy(&en) { en } else { field(&cached, "en").unwrap_or(json!("")) };
    if truthy(&ko) || !unanswered {
        with_store(app, |s| {
            s.insert(key.clone(), json!({ "ko": ko, "en": en, "src": "lookup", "anissia": true, "v": 2, "time": json_number(now_ms()) }));
        });
        save_soon(app);
    }
    json!({ "key": key, "ko": with_season(&text(&ko), Some(&title_value), anime.get("type")), "en": en })
}

/// titles:reset: clears a single anime's cached display & Korean subtitle titles, then resolves freshly.
pub async fn reset(app: &Arc<App>, anime: &Map<String, Value>) -> Value {
    let key = key_of(anime);
    with_store(app, |s| {
        s.remove(&key);
    });
    save_soon(app);
    crate::ipc::subfind::clear_korean_title_for(app, anime);
    resolve(app, anime).await
}

/// titles:reset-all (설정 > 한국어 제목 검색 > 전체 초기화): every cached display & Korean subtitle title goes; the page
/// looks the titles on screen up again. The number of works that had one.
pub fn reset_all(app: &Arc<App>) -> usize {
    let count = with_store(app, |s| {
        let count = s.len();
        s.clear();
        count
    });
    save_soon(app);
    crate::ipc::subfind::clear_korean_titles(app);
    count
}

/// titles:resolve: six at a time, up to 60, in the order they finish.
pub async fn resolve_list(app: &Arc<App>, list: Option<&Value>) -> Value {
    let items: Vec<Map<String, Value>> = list.and_then(Value::as_array).map(|l| l.iter().take(60).map(|v| v.as_object().cloned().unwrap_or_default()).collect()).unwrap_or_default();
    let results: Vec<Value> = futures_util::stream::iter(items)
        .map(|item| {
            let app = app.clone();
            async move { resolve(&app, &item).await }
        })
        .buffer_unordered(6)
        .collect()
        .await;
    Value::Array(results)
}

// ------------------------------------------------------------------------------------------------- search variants

/// titleSearchVariants: other-language spellings of a search (shared for five minutes).
pub async fn variants(app: &Arc<App>, query: &str) -> Result<Vec<String>, String> {
    let text = js_trim(query).to_string();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let work = {
        let mut cache = display(app).variants.lock();
        match cache.get(&text).filter(|(at, _)| now_ms() - at < 300_000.0) {
            Some((_, work)) => work.clone(),
            None => {
                if cache.len() > 100 {
                    cache.clear();
                }
                let (owner, wanted) = (app.clone(), text.clone());
                let work: Variants = async move {
                    let result = lookup_variants(&owner, &wanted).await;
                    if result.is_err() {
                        display(&owner).variants.lock().remove(&wanted);
                    }
                    result
                }
                .boxed()
                .shared();
                cache.insert(text.clone(), (now_ms(), work.clone()));
                work
            }
        }
    };
    work.await
}

async fn lookup_variants(app: &Arc<App>, text: &str) -> Result<Vec<String>, String> {
    let korean = has_hangul(text);
    let key = compare_key(text);
    let mut variants: Vec<String> = Vec::new();
    let add = |v: String, variants: &mut Vec<String>| {
        if !variants.contains(&v) {
            variants.push(v);
        }
    };
    for entry in store(app).values() {
        let en = entry.get("en").filter(|v| truthy(v)).cloned().unwrap_or(json!(""));
        let ko = with_season(&entry.get("ko").filter(|v| truthy(v)).map(super::super::text).unwrap_or_default(), Some(&en), None);
        let en = super::super::text(&en);
        let (from, to) = if korean { (ko.clone(), en.clone()) } else { (en.clone(), ko.clone()) };
        if !from.is_empty() && !to.is_empty() && compare_key(&from).contains(&key) {
            add(to, &mut variants);
        }
    }
    let has_key = !tmdb_key(app).is_empty();
    let key_text = tmdb_key(app);
    let search = |kind: &'static str| {
        let key_text = key_text.clone();
        async move {
            if !has_key {
                return None;
            }
            tmdb_with(app, &format!("/search/{kind}"), &[("query", text), ("language", if korean { "en-US" } else { "ko-KR" }), ("include_adult", "false")], &key_text, false).await.ok()
        }
    };
    let media = async {
        if korean { anilist_media(app, text, &Map::new()).await.ok().flatten() } else { None }
    };
    let (tv, movie, media) = tokio::join!(search("tv"), search("movie"), media);
    for root in [tv, movie].into_iter().flatten() {
        for item in list(root.get("results")).iter().filter(|r| list(r.get("genre_ids")).iter().any(|g| g.as_f64() == Some(16.0))).take(2) {
            if let Some(name) = or(&[item.get("name"), item.get("title")]) {
                let name = super::super::text(name);
                if has_hangul(&name) != korean {
                    add(name, &mut variants);
                }
            }
        }
    }
    if let Some(english) = media.as_ref().and_then(|m| m.get("title")).and_then(|t| t.get("english")).filter(|v| truthy(v)) {
        add(super::super::text(english), &mut variants);
    }
    Ok(variants.into_iter().filter(|v| compare_key(v) != key).take(30).collect())
}

/// tmdb:set: the key checked (TMDB's /configuration), saved, and the names that lack one side looked up again.
pub async fn set_tmdb_key(app: &Arc<App>, value: Option<&Value>) -> Answer {
    let key = js_trim(&value.filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default()).to_string();
    if !key.is_empty() {
        tmdb_with(app, "/configuration", &[], &key, false).await.map_err(|e| e.message)?;
    }
    let stored_key = app.seal_secret(&key);
    crate::files::write_atomic(&app.config.user_data.join("tmdb.json"), json!({ "key": stored_key }).to_string()).map_err(|e| e.to_string())?;
    // The subtitle search's Korean-name cache starts over too.
    crate::ipc::subfind::clear_korean_title_cache(app);
    with_store(app, |s| s.retain(|_, entry| entry.get("ko").is_some_and(truthy) && entry.get("en").is_some_and(truthy)));
    save_soon(app);
    if !key.is_empty() {
        crate::ipc::sites::index::build_soon(app);
    }
    Ok(json!({ "key": key }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(clean_korean_title("헌터 × 헌터 (2011년 애니메이션)"), "헌터 × 헌터");
        assert_eq!(clean_korean_title("진격의 거인(비디오 게임 시리즈)"), "");
        assert_eq!(clean_korean_title("나 혼자만 레벨업 1화"), "나 혼자만 레벨업");
        assert_eq!(with_season("장송의 프리렌", Some(&json!("Frieren Season 2")), None), "장송의 프리렌 2기");
        assert_eq!(with_season("무직전생 Ⅱ", Some(&json!("Mushoku Tensei II")), None), "무직전생 Ⅱ");
        assert_eq!(with_season("오늘부터 신령님", Some(&json!("Kamisama Kiss")), Some(&json!("OVA"))), "오늘부터 신령님 OVA");
        assert_eq!(japanese_season("薬屋のひとりごと 第3期"), Some(3));
        assert_eq!(japanese_season("進撃の巨人 第二期"), Some(2));
        assert_eq!(japanese_key("薬屋のひとりごと 第3期"), "薬屋のひとりごと");
        assert!(sibling_title(Some(&"청춘 돼지는 바니걸 선배의 꿈을 꾸지 않는다".to_string()), "청춘 돼지는 산타클로스의 꿈을 꾸지 않는다"));
        assert!(!sibling_title(Some(&"외톨이 THE ROCK!".to_string()), "봇치 더 록!"));
    }

    #[test]
    fn tmdb_season_matching_and_formatting() {
        let series_en = json!({
            "seasons": [
                { "season_number": 0, "name": "Specials", "air_date": "2021-04-01" },
                { "season_number": 1, "name": "Season 1", "air_date": "2021-04-11" },
                { "season_number": 2, "name": "Season 2: Christmas Showdown Arc", "air_date": "2023-01-08" },
                { "season_number": 3, "name": "Tenjiku Arc", "air_date": "2023-10-04" },
                { "season_number": 4, "name": "Three Titans Arc", "air_date": "2026-04-07" }
            ]
        });
        let series_ja = json!({
            "seasons": [
                { "season_number": 1, "name": "シーズン1", "air_date": "2021-04-11" },
                { "season_number": 3, "name": "天竺編", "air_date": "2023-10-04" },
                { "season_number": 4, "name": "三天戦争編", "air_date": "2026-04-07" }
            ]
        });
        let num = |v: Option<&Value>| v.and_then(|s| s.get("season_number")).and_then(Value::as_u64);
        assert_eq!(num(named_season(Some(&series_en), "Tokyo Revengers: Christmas Showdown")), Some(2));
        assert_eq!(num(named_season(Some(&series_en), "Tokyo Revengers: Tenjiku Arc")), Some(3));
        assert_eq!(num(named_season(Some(&series_en), "Tokyo Revengers: War of the Three Titans Arc")), Some(4));
        // Short CJK arc names (3~5 chars) match cleanly.
        assert_eq!(num(named_season(Some(&series_ja), "東京リベンジャーズ 天竺編")), Some(3));
        assert_eq!(num(named_season(Some(&series_ja), "東京リベンジャーズ 三天戦争編")), Some(4));
        // Air date fallback matches Season 4 even when season names differ completely.
        let s4_start = parse_date("2026-04-10").unwrap();
        assert_eq!(num(season_by_date(Some(&series_en), s4_start)), Some(4));

        assert_eq!(format_tmdb_season_name("도쿄 리벤저스", "시즌 4: 삼천전쟁편"), "도쿄 리벤저스: 삼천전쟁편");
        assert_eq!(format_tmdb_season_name("도쿄 리벤저스", "삼천전쟁편"), "도쿄 리벤저스: 삼천전쟁편");
        assert_eq!(format_tmdb_season_name("도쿄 리벤저스", "도쿄 리벤저스: 삼천전쟁편"), "도쿄 리벤저스: 삼천전쟁편");
        assert_eq!(format_tmdb_season_name("도쿄 리벤저스", "시즌 4"), "");

        assert!(more_specific_korean("도쿄 리벤저스: 삼천전쟁편", "도쿄 리벤저스"));
        assert!(!more_specific_korean("도쿄 리벤저스", "도쿄 리벤저스"));
        assert!(!more_specific_korean("완전 다른 애니: 부제", "도쿄 리벤저스"));
    }
}
