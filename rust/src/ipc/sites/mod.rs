//! The anime sites (main.cjs' scrapers): Linkkf (linkkf.rs), 애니24 (ohli24.rs), RE:Anime (reanime.rs), Animenosub
//! (animenosub.rs), 링크애니 (linkani.rs), Miruro (miruro.rs), and the catalog pages over them (catalog.rs: home rails,
//! lists, sorts, 상세 필터, 업데이트순). Shared here: how a site's pages are fetched on Android (net.fetch: the app's
//! OkHttp with DoH and ECH, which gets past Korean ISPs that cut connections by the plain host name), dates in Korea,
//! the kept answers (a few minutes, shared while asked, a failure not kept), 방영표 (provider-schedule.cjs), and what
//! episodes are numbered by. Still Node's: playing (provider:resolve / prepare), subtitles, and what reads the catalog
//! index (RE:Anime's and Linkkf's sorted lists).

pub mod animenosub;
pub mod catalog;
pub mod index;
pub mod dom;
pub mod linkani;
pub mod linkkf;
pub mod miruro;
pub mod moeni;
pub mod ohli24;
pub mod reanime;

use super::{js_number, js_string, json_number, text, truthy, Answer};
use crate::server::App;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

/// What the ported sites keep between calls.
#[derive(Default)]
pub struct Sites {
    pub ohli24: ohli24::State,
    pub miruro: miruro::State,
    /// 방영표 by source and day, and the sources' week lists (five minutes).
    schedule: Keep,
    /// Series pages of every source (five minutes, 200 at most).
    pub detail: Keep,
    /// The catalog index of the source in use.
    pub index: index::State,
    /// Home rails (ten minutes).
    pub home: Keep,
    /// 상세 필터 (ten minutes).
    pub facets: Keep,
    /// 업데이트순: snapshots and pages (five minutes).
    pub updates: Keep,
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    match channel {
        "provider:moeni-episodes" => return Some(moeni::episodes(app, args.first()).await),
        "linkkf:search" => return Some(index::linkkf_search(app, args.first()).await),
        "catalog:search-korean" => {
            let text = |i: usize| args.get(i).filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
            return Some(Ok(Value::Array(index::search(app, &text(0), &text(1)).await)));
        }
        "catalog:activate" => return Some(Ok(index::activate(app, args.first()))),
        "catalog-index:state" => return Some(Ok(index::index_state(app))),
        "library:refresh" => return Some(Ok(catalog::library_refresh(app, args.first()).await)),
        _ => {}
    }
    if channel.starts_with("linkkf:") {
        return linkkf::call(app, channel, args).await;
    }
    if channel.starts_with("linkani:") {
        return linkani::call(app, channel, args).await;
    }
    if let Some(answer) = ohli24::call(app, channel, args).await {
        return Some(answer);
    }
    if channel == "provider:schedule" {
        let provider = args.first().and_then(Value::as_str).unwrap_or("");
        if LABELS.iter().any(|(p, _)| *p == provider) {
            return Some(schedule(app, provider, args.get(1)).await);
        }
        return None;
    }
    catalog::call(app, channel, args).await
}

// ------------------------------------------------------------------------------------------------------ net.fetch

pub struct Page {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Page {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Stand-in sites for tests (LILAC_<SITE>_WEB, LILAC_MEDIA_TEST, LILAC_SUBFIND_TEST): the site's address becomes the stand-in's.
pub(crate) fn test_target(url: &str) -> String {
    for (web, name) in [
        ("https://a101.ohli24.com", "LILAC_OHLI24_WEB"),
        ("https://reanime.cz", "LILAC_REANIME_WEB"),
        ("https://animenosub.to", "LILAC_ANIMENOSUB_WEB"),
        ("https://linkani.tv", "LILAC_LINKANI_WEB"),
        ("https://media.lilac.test", "LILAC_MEDIA_TEST"),
        ("https://jimaku.cc", "LILAC_JIMAKU_WEB"),
        ("https://kairan03.blogspot.com", "LILAC_KAIRAN_WEB"),
        ("https://csora556.blogspot.com", "LILAC_CSORA_WEB"),
        ("https://drive.google.com", "LILAC_DRIVE_WEB"),
        ("https://drive.usercontent.google.com", "LILAC_DRIVE_DL_WEB"),
        ("https://blog.naver.com", "LILAC_NAVER_WEB"),
        ("https://m.blog.naver.com", "LILAC_NAVER_MOBILE_WEB"),
    ] {
        if let Some(rest) = url.strip_prefix(web) {
            if let Some(base) = std::env::var(name).ok().filter(|v| !v.is_empty()) {
                return format!("{base}{rest}");
            }
        }
    }
    if let Some(base) = std::env::var("LILAC_SUBFIND_TEST").ok().filter(|v| !v.is_empty()) {
        if let Ok(parsed) = url::Url::parse(url) {
            if let Some(host) = parsed.host_str() {
                let lower = host.to_ascii_lowercase();
                if lower.ends_with(".tistory.com") || lower.ends_with(".blogspot.com") || lower == "flixcloud.cc" {
                    let origin = parsed.origin().ascii_serialization();
                    return format!("{base}{}", &url[origin.len()..]);
                }
            }
        }
    }
    url.to_string()
}

/// The shim's net.fetch (GET): an https address through the app's OkHttp (DoH + ECH) when the bridge is there,
/// else (or when it fails) directly. `timeout` covers the whole answer, as AbortSignal.timeout does.
pub async fn net_fetch(app: &App, url: &str, headers: &[(&str, String)], timeout: Duration) -> Result<Page, String> {
    net_request(app, "GET", url, headers, None, timeout).await
}

/// net.fetch with a method and a body (애니24's player asks getVideo with a POST).
/// Uses Rust DoH + TLS 1.3 ECH first for blocked HTTPS sites (works on all Android versions), falling back to
/// direct reqwest when the host has no ECH record.
pub async fn net_request(app: &App, method: &str, url: &str, headers: &[(&str, String)], body: Option<&str>, timeout: Duration) -> Result<Page, String> {
    let url = &test_target(url);
    let work = async {
        if url.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")) {
            if let Some(resp) = crate::ech::fetch(&app.web, method, url, headers, body).await {
                return Ok(Page { status: resp.status, body: resp.body });
            }
        }
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
        let mut request = app.web.request(method, url.as_str());
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        if let Some(body) = body {
            request = request.body(body.to_string());
        }
        let response = request.send().await.map_err(|_| "fetch failed".to_string())?;
        let status = response.status().as_u16();
        let body = response.bytes().await.map_err(|_| "fetch failed".to_string())?.to_vec();
        Ok(Page { status, body })
    };
    tokio::time::timeout(timeout, work).await.unwrap_or_else(|_| Err("The operation was aborted due to timeout".into()))
}

pub const UA: &str = crate::ipc::downloads::transfer::USER_AGENT;

/// reanimeLive: a RE:Anime address at the site's host of now.
pub fn reanime_live(url: &str) -> String {
    static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^https?://(?:www\.)?reanime\.(?:to|cz)").unwrap());
    if let Some(m) = HOST.find(url) {
        let rest = &url[m.end()..];
        if rest.is_empty() || rest.starts_with(['/', '?', '#']) {
            return format!("{}{rest}", reanime::WEB);
        }
    }
    url.to_string()
}

/// providerFetch: RE:Anime's and Animenosub's pages (45 s), as JSON or text (a JSON string).
pub async fn provider_fetch(app: &App, url: &str, json: bool, referer: Option<&str>) -> Result<Value, String> {
    let url = reanime_live(url);
    let referer = match referer.filter(|r| !r.is_empty()) {
        Some(r) => reanime_live(r),
        None => format!("{}/", url::Url::parse(&url).map_err(|_| "Invalid URL".to_string())?.origin().ascii_serialization()),
    };
    let headers = [
        ("User-Agent", UA.to_string()),
        ("Accept", if json { "application/json" } else { "text/html,application/xhtml+xml" }.to_string()),
        ("Accept-Language", "en-US,en;q=0.9,ko;q=0.7".to_string()),
        ("Referer", referer),
    ];
    let page = net_fetch(app, &url, &headers, Duration::from_secs(45)).await.map_err(|e| if e.contains("timeout") { "서버 응답 시간이 초과되었습니다.".to_string() } else { e })?;
    if !page.ok() {
        return Err(format!("HTTP {}", page.status));
    }
    if json {
        serde_json::from_slice(&page.body).map_err(|e| linkkf::json_error(&page.body, &e))
    } else {
        Ok(Value::String(page.text()))
    }
}

/// A Korean site's page (30 s): `label` names it in its errors ("링크애니 HTTP 503").
pub async fn korean_fetch(app: &App, url: &str, referer: &str, label: &str) -> Result<String, String> {
    let mut headers = vec![
        ("User-Agent", UA.to_string()),
        ("Accept", "text/html,application/xhtml+xml".to_string()),
        ("Accept-Language", "ko-KR,ko;q=0.9".to_string()),
        ("Referer", referer.to_string()),
    ];
    if url.starts_with("https://linkani.tv/") {
        if let Some(cookie) = linkani::cookie_header(app) {
            headers.push(("Cookie", cookie));
        } else if test_target(url) == url {
            if let Some(reply) = app.bridge.call("/cookies", json!({"url": url})).await {
                if let Some(cookie) = reply.get("cookie").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    headers.push(("Cookie", cookie.to_owned()));
                }
            }
        }
    }
    let page = net_fetch(app, url, &headers, Duration::from_secs(30)).await?;
    if !page.ok() {
        return Err(format!("{label} HTTP {}", page.status));
    }
    Ok(page.text())
}

/// absoluteUrl: new URL(value, base).href, or '' when it is not one.
pub fn absolute_url(value: &str, base: Option<&str>) -> String {
    let joined = match base.map(url::Url::parse) {
        Some(Ok(base)) => base.join(value),
        _ => url::Url::parse(value),
    };
    joined.map(|u| u.to_string()).unwrap_or_default()
}

/// encodeURIComponent
pub fn enc(value: &str) -> String {
    crate::files::encode_component(value)
}

/// The first truthy value of a `a || b || c` chain.
pub fn or<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    values.iter().flatten().copied().find(|v| truthy(v))
}

/// `a || b || …` as a value: the last one when none is truthy (undefined: None).
pub fn or_last(values: &[Option<&Value>]) -> Option<Value> {
    or(values).cloned().or_else(|| values.last().copied().flatten().cloned())
}

/// Number(value)||fallback
pub fn number_or(value: Option<&Value>, fallback: f64) -> f64 {
    let n = js_number(value);
    if n == 0.0 || n.is_nan() { fallback } else { n }
}

/// Number(value)||null
pub fn number_or_null(value: Option<&Value>) -> Value {
    let n = js_number(value);
    if n == 0.0 || n.is_nan() { Value::Null } else { json_number(n) }
}

/// A Map keyed as JavaScript keys one (SameValueZero for JSON values; undefined apart).
pub fn key_of(value: Option<&Value>) -> String {
    value.map_or("undefined".into(), Value::to_string)
}

/// JavaScript's `.` in a regex (any character but a line end).
pub const DOT: &str = r"[^\n\r\u{2028}\u{2029}]";

/// Math.max(...values) as JavaScript takes it (NaN when one is).
pub fn js_max(values: impl IntoIterator<Item = f64>) -> f64 {
    let mut out = f64::NEG_INFINITY;
    for v in values {
        if v.is_nan() {
            return f64::NAN;
        }
        out = out.max(v);
    }
    out
}

/// Elements of a sort by a numeric difference (JavaScript's comparator; NaN as equal).
pub fn by(difference: f64) -> std::cmp::Ordering {
    difference.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal)
}

// ---------------------------------------------------------------------------------------------------------- dates

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The app's local time is Korea's (the phone's), as Node's Date reads a date-time without an offset.
pub const LOCAL_OFFSET_MS: f64 = 9.0 * 3600.0 * 1000.0;

/// Date.parse for the ISO forms the sites write ("2025-10-29", "2025-10-29T10:14:25+09:00",
/// "2025-10-25T08:49:54.000000Z", "2025-10-29 10:14"); a date alone is UTC, a time without an offset local.
pub fn parse_date(text: &str) -> Option<f64> {
    static ISO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([+-]\d{6}|\d{4})(?:-(\d{2})(?:-(\d{2}))?)?(?:[T ](\d{2}):(\d{2})(?::(\d{2})(?:[.,](\d+))?)?)?\s*(Z|[+-]\d{2}:?\d{2})?$").unwrap()
    });
    let c = ISO.captures(text.trim())?;
    let number = |i: usize, default: i64| c.get(i).map_or(Some(default), |m| m.as_str().parse::<i64>().ok());
    let (year, month, day) = (number(1, 0)?, number(2, 1)?, number(3, 1)?);
    let (hour, minute, second) = (number(4, 0)?, number(5, 0)?, number(6, 0)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 24 || minute > 59 || second > 59 {
        return None;
    }
    let fraction = c.get(7).map_or(0.0, |m| format!("0.{}", m.as_str()).parse::<f64>().unwrap_or(0.0));
    let ms = (days_from_civil(year, month, day) * 86_400_000 + (hour * 3600 + minute * 60 + second) * 1000) as f64 + (fraction * 1000.0).trunc();
    let offset = match c.get(8).map(|m| m.as_str()) {
        Some("Z") => 0.0,
        Some(zone) => {
            let digits: String = zone[1..].chars().filter(char::is_ascii_digit).collect();
            let minutes = digits[..2].parse::<f64>().ok()? * 60.0 + digits[2..].parse::<f64>().ok()?;
            if zone.starts_with('-') { -minutes * 60000.0 } else { minutes * 60000.0 }
        }
        None if c.get(4).is_some() => LOCAL_OFFSET_MS,
        None => 0.0,
    };
    Some(ms - offset)
}

/// new Date(ms).toISOString()
pub fn iso_string(ms: f64) -> String {
    let days = (ms / 86_400_000.0).floor() as i64;
    let (y, m, d) = civil_from_days(days);
    let rest = (ms - days as f64 * 86_400_000.0) as i64;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000)
}

/// new Date(ms).toISOString().slice(0, 10)
pub fn iso_day(ms: f64) -> String {
    let (y, m, d) = civil_from_days((ms / 86_400_000.0).floor() as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn now_ms() -> f64 {
    super::meta::clients::now_ms()
}

/// The local (Korean) year, month (0-11) and weekday (0 Sunday) of now.
pub fn local_now() -> (i64, i64, i64) {
    let local = now_ms() + LOCAL_OFFSET_MS;
    let days = (local / 86_400_000.0).floor() as i64;
    let (y, m, _) = civil_from_days(days);
    (y, m - 1, (days + 4).rem_euclid(7))
}

// ------------------------------------------------------------------------------------------------ kept answers

type Work = Shared<BoxFuture<'static, Result<Value, String>>>;

/// Answers kept for a while by key, shared while asked; a failure is not kept.
#[derive(Default)]
pub struct Keep {
    map: Mutex<IndexMap<String, (f64, u64, Work)>>,
    next: AtomicU64,
}

impl Keep {
    pub fn clear_matching(&self, needle: &str) {
        self.map.lock().retain(|k, _| !k.contains(needle));
    }
}

/// The answer kept under `key` (for `ttl` ms), else `load`'s; past `max` entries the oldest goes.
pub async fn kept<F, Fut>(app: &Arc<App>, which: fn(&App) -> &Keep, key: String, ttl: f64, max: usize, load: F) -> Result<Value, String>
where
    F: FnOnce(Arc<App>) -> Fut,
    Fut: Future<Output = Result<Value, String>> + Send + 'static,
{
    let work = {
        let keep = which(app);
        let mut map = keep.map.lock();
        match map.get(&key).filter(|(at, _, _)| now_ms() - at < ttl) {
            Some((_, _, work)) => work.clone(),
            None => {
                let id = keep.next.fetch_add(1, Ordering::SeqCst);
                let (owner, key_owned) = (app.clone(), key.clone());
                let future = load(app.clone());
                let task = tokio::spawn(async move {
                    let result = future.await;
                    if result.is_err() {
                        let mut map = which(&owner).map.lock();
                        if map.get(&key_owned).is_some_and(|(_, n, _)| *n == id) {
                            map.shift_remove(&key_owned);
                        }
                    }
                    result
                });
                let work: Work = async move { task.await.unwrap_or_else(|e| Err(e.to_string())) }.boxed().shared();
                map.insert(key, (now_ms(), id, work.clone()));
                if map.len() > max {
                    map.shift_remove_index(0);
                }
                work
            }
        }
    };
    work.await
}

// ---------------------------------------------------------------------------------------------------- 방영표

const LABELS: [(&str, &str); 7] = [("moeni", "모에니"), ("reanime", "RE:Anime"), ("miruro", "Miruro"), ("animenosub", "Animenosub"), ("ohli24", "애니24"), ("linkani", "링크애니"), ("linkkf", "Linkkf")];

/// A schedule row of a work.
pub fn schedule_entry(anime: Value) -> Value {
    let genres: Vec<Value> = anime.get("genres").and_then(Value::as_array).map(|g| g.iter().map(|item| item.get("name").cloned().unwrap_or(Value::Null)).collect()).unwrap_or_default();
    json!({
        "id": anime.get("mal_id").cloned().unwrap_or(Value::Null),
        "title": anime.get("title").cloned().unwrap_or(Value::Null),
        "originalTitle": anime.get("title_japanese").filter(|v| truthy(v)).cloned().unwrap_or(json!("")),
        "time": "", "cancelled": false, "genres": genres, "startDate": "", "endDate": "",
        "anime": anime,
    })
}

/// weekDate: the date (in Korea) of `day` (0 Sunday) in this Monday-to-Sunday week.
pub fn week_date(day: i64, now: f64) -> String {
    let today = parse_date(&format!("{}T12:00:00Z", iso_day(now + LOCAL_OFFSET_MS))).unwrap_or(now);
    let days = (today / 86_400_000.0).floor() as i64;
    let weekday = (days + 4).rem_euclid(7);
    iso_day(((days - (weekday + 6) % 7 + (day + 6) % 7) as f64) * 86_400_000.0 + 43_200_000.0)
}

/// entry() with what a timed source adds (`id`, `time`, …); an undefined value leaves its key out.
pub fn schedule_entry_with(anime: Value, extra: Vec<(&str, Option<Value>)>) -> Value {
    let mut entry = schedule_entry(anime);
    if let Some(map) = entry.as_object_mut() {
        for (key, value) in extra {
            match value {
                Some(value) => {
                    map.insert(key.into(), value);
                }
                None => {
                    map.shift_remove(key);
                }
            }
        }
    }
    entry
}

/// onePerEpisode: one row per episode of a work, the sub airing kept (else raw); a dub of it only marks the row.
pub fn one_per_episode(rows: Vec<Value>, work: &str, track: &str) -> Vec<(String, Value, bool)> {
    let rank = |raw: &Value| match raw.get(track).and_then(Value::as_str) {
        Some("sub") => 0,
        Some("dub") => 2,
        _ => 1,
    };
    let is_dub = |raw: &Value| raw.get(track).and_then(Value::as_str) == Some("dub");
    let mut kept: IndexMap<String, (Value, bool)> = IndexMap::new();
    for raw in rows {
        let id = format!("{}:{}", super::js_string(raw.get(work)), super::js_string(raw.get("episode_number")));
        match kept.get_mut(&id) {
            None => {
                let dubbed = is_dub(&raw);
                kept.insert(id, (raw, dubbed));
            }
            Some((current, dubbed)) => {
                *dubbed = *dubbed || is_dub(&raw);
                if rank(&raw) < rank(current) {
                    *current = raw;
                }
            }
        }
    }
    kept.into_iter().map(|(id, (raw, dubbed))| { let dub = dubbed && !is_dub(&raw); (id, raw, dub) }).collect()
}

/// The time (HH:MM) in Korea of a time a site writes.
pub fn korea_time(value: Option<&Value>) -> String {
    parse_date(&value.map(js_text).unwrap_or_default()).map(|t| {
        let ms = (t + LOCAL_OFFSET_MS).rem_euclid(86_400_000.0);
        let minutes = (ms / 60_000.0).floor() as i64;
        format!("{:02}:{:02}", minutes / 60, minutes % 60)
    }).unwrap_or_default()
}

/// The day in Korea of a time a site writes.
pub fn korea_date(value: Option<&Value>) -> String {
    parse_date(&value.map(js_text).unwrap_or_default()).map(|t| iso_day(t + LOCAL_OFFSET_MS)).unwrap_or_default()
}

/// A source's list kept for the week's schedule (five minutes, beside the days').
pub async fn week_kept<F, Fut>(app: &Arc<App>, key: String, load: F) -> Result<Value, String>
where
    F: FnOnce(Arc<App>) -> Fut,
    Fut: Future<Output = Result<Value, String>> + Send + 'static,
{
    kept(app, |a| &a.ipc.sites.schedule, key, 300_000.0, usize::MAX, load).await
}

/// provider:schedule (provider-schedule.cjs): the source's own list of the day, Anissia's when the source fails.
async fn schedule(app: &Arc<App>, provider: &str, day: Option<&Value>) -> Answer {
    let day = day.and_then(Value::as_f64).filter(|d| d.fract() == 0.0 && (0.0..=6.0).contains(d)).ok_or("올바른 소스와 방영 요일을 선택해 주세요.")? as i64;
    let now = now_ms();
    let (date, monday) = (week_date(day, now), week_date(1, now));
    let provider_owned = provider.to_string();
    let result = kept(app, |a| &a.ipc.sites.schedule, format!("{provider}:{date}"), 300_000.0, usize::MAX, move |app| async move {
        let provider = provider_owned.as_str();
        let mut items = match provider {
            "moeni" => moeni::schedule_items(&app, day).await?,
            "ohli24" => ohli24::schedule_items(&app, day).await?,
            "linkkf" => linkkf::schedule_items(&app, day).await?,
            "reanime" => reanime::schedule_items(&app, &date, &monday).await?,
            "miruro" => miruro::schedule_items(&app, &date, &monday).await?,
            "animenosub" => animenosub::schedule_items(&app, day, &monday).await?,
            _ => linkani::schedule_items(&app, day).await?,
        };
        let timed = matches!(provider, "reanime" | "miruro");
        // localeCompare without Intl (Node on Android): UTF-16 code units.
        let units = |v: &Value, key: &str, empty: &str| {
            let t = v.get(key).map(text).unwrap_or_default();
            (if t.is_empty() { empty.to_string() } else { t }).encode_utf16().collect::<Vec<u16>>()
        };
        items.sort_by(|a, b| units(a, "time", "99:99").cmp(&units(b, "time", "99:99")).then_with(|| units(a, "title", "").cmp(&units(b, "title", ""))));
        let label = LABELS.iter().find(|(p, _)| *p == provider).map(|(_, l)| *l).unwrap_or("");
        let kind = if timed { "한국 시간" } else if provider == "animenosub" { "예상 업데이트" } else if provider == "linkani" { "요일별 분류" } else { "방영 목록" };
        Ok(json!({ "items": items, "provider": provider, "native": true, "timed": timed, "note": format!("{label} · {kind}") }))
    })
    .await;
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            log::warn!("[schedule:{provider}] {error}");
            let items = super::misc::weekly_schedule(app, Some(&json!(day))).await?;
            Ok(json!({ "items": items, "provider": provider, "native": false, "timed": true, "note": "Anissia · 한국 시간" }))
        }
    }
}

// --------------------------------------------------------------------------------------------------- episodes

/// The number an episode's label gives: one marked as an episode's ("12화", "5회", "제3화", "EP 3", "#3") or the
/// label itself ("12", "12-13", "12 END", "12 (完)"); a number inside an episode's own title ("80000대장경") is not.
pub fn episode_label_number(label: Option<&Value>) -> Option<f64> {
    static MARKED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([0-9]+(?:\.[0-9]+)?)[\s\u{feff}]*[화회話]").unwrap());
    static PREFIXED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:제|ep(?:isode)?\.?|#)[\s\u{feff}]*([0-9]+(?:\.[0-9]+)?)").unwrap());
    static LEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^([0-9]+(?:\.[0-9]+)?)(.*)$").unwrap());
    static BRACKETS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[(\[{【][^)\]}】]*[)\]}】]").unwrap());
    static ENDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)(?:end|final|fin)(?-u:\b)|完|끝|最終").unwrap());
    static LETTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{L}").unwrap());
    let raw = label.map(text).unwrap_or_default();
    let text = super::meta::titles::js_trim(&raw);
    let number = |digits: &str| digits.parse::<f64>().ok().filter(|n| *n != 0.0);
    if let Some(m) = MARKED.captures(text).or_else(|| PREFIXED.captures(text)) {
        return number(&m[1]);
    }
    let lead = LEAD.captures(text)?;
    let rest = BRACKETS.replace_all(&lead[2], "");
    let rest = ENDS.replace_all(&rest, "");
    if LETTER.is_match(&rest) {
        None
    } else {
        number(&lead[1])
    }
}

/// SPECIAL_EPISODE: OVA, SP, 특별편… at the start, not followed by a Latin letter.
fn special_label(text: &str) -> bool {
    let rest = text.trim_start_matches(super::meta::titles::js_space);
    ["OVA", "OAD", "ONA", "SP", "SPECIAL", "스페셜", "특별편", "특별", "번외편", "번외", "극장판"].iter().any(|word| {
        let n = word.chars().count();
        let head: String = rest.chars().take(n).collect();
        head.chars().count() == n && head.to_lowercase() == word.to_lowercase() && !rest.chars().nth(n).is_some_and(|c| c.is_ascii_alphabetic())
    })
}

/// episodeLabelInfo: a label as an episode's name and number; a special keeps its label and no number.
pub fn episode_label_info(label: Option<&Value>) -> Map<String, Value> {
    static TRAILING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]*화[\s\u{feff}]*$").unwrap());
    let raw = label.map(text).unwrap_or_default();
    let text = super::meta::titles::js_trim(&raw).to_string();
    let mut info = Map::new();
    if special_label(&text) {
        info.insert("name".into(), json!(TRAILING.replacen(&text, 1, "")));
        info.insert("number".into(), Value::Null);
        info.insert("special".into(), json!(true));
        return info;
    }
    let number = episode_label_number(Some(&json!(text)));
    let name = match number {
        Some(n) => super::js_number_format(n),
        None if text.is_empty() => "1".into(),
        None => text,
    };
    info.insert("name".into(), json!(name));
    info.insert("number".into(), number.map_or(Value::Null, json_number));
    info
}

/// An episode listed by its title alone is numbered by its place: the one after the numbered episode before it.
/// Specials keep no number. `order`: the indexes in the order to number them.
pub fn number_titled_in(episodes: &mut [Map<String, Value>], order: &[usize]) {
    let mut last = 0.0f64;
    for &at in order {
        let episode = &mut episodes[at];
        if episode.get("special").is_some_and(truthy) {
            continue;
        }
        let number = if episode.get("number").is_some_and(truthy) {
            js_number(episode.get("number"))
        } else {
            let next = last.floor() + 1.0;
            episode.insert("number".into(), json_number(next));
            next
        };
        last = number;
    }
}

pub fn number_titled_episodes(episodes: &mut [Map<String, Value>]) {
    let order: Vec<usize> = (0..episodes.len()).collect();
    number_titled_in(episodes, &order);
}

/// spaceKey: NFKC, lower case, without spaces.
pub fn space_key(value: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    value.nfkc().collect::<String>().to_lowercase().chars().filter(|c| !super::meta::titles::js_space(*c)).collect()
}

/// searchIgnoringSpaces: a Korean search that found nothing as spaced, tried again by pieces of it (three at most),
/// keeping what has the whole query in a title.
pub async fn search_ignoring_spaces<F, Fut>(query: &str, search: F, titles: fn(&Value) -> Vec<String>) -> Vec<Value>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<Vec<Value>, String>>,
{
    let wanted = space_key(query);
    let letters: Vec<char> = wanted.chars().collect();
    if !super::meta::titles::has_hangul(query) || letters.len() < 3 {
        return Vec::new();
    }
    let size = if letters.len() >= 5 { 3 } else { 2 };
    let piece = |at: usize| letters[at..(at + size).min(letters.len())].iter().collect::<String>();
    let mut pieces: Vec<String> = Vec::new();
    for at in [0, (letters.len() - size) / 2, letters.len() - size] {
        let text = piece(at);
        if !pieces.contains(&text) {
            pieces.push(text);
        }
    }
    let trimmed = super::meta::titles::js_trim(query).to_string();
    pieces.retain(|text| *text != trimmed);
    let lists = futures_util::future::join_all(pieces.into_iter().map(search)).await;
    let mut found: Vec<Value> = Vec::new();
    for list in lists.into_iter().map(|r| r.unwrap_or_default()) {
        for item in list {
            let known = found.iter().any(|f| f.get("mal_id") == item.get("mal_id"));
            if !known && titles(&item).iter().any(|t| !t.is_empty() && space_key(t).contains(&wanted)) {
                found.push(item);
            }
        }
    }
    found
}

/// String(value) (undefined: "undefined").
pub fn js_text(value: &Value) -> String {
    super::js_string(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn labels() {
        let n = |s: &str| episode_label_number(Some(&json!(s)));
        assert_eq!(n("12화"), Some(12.0));
        assert_eq!(n("9.5화"), Some(9.5));
        assert_eq!(n("제3화"), Some(3.0));
        assert_eq!(n("EP. 4"), Some(4.0));
        assert_eq!(n("#7"), Some(7.0));
        assert_eq!(n("12-13"), Some(12.0));
        assert_eq!(n("12 END"), Some(12.0));
        assert_eq!(n("12 (完)"), Some(12.0));
        assert_eq!(n("80000대장경"), None);
        assert_eq!(n("0"), None);
        assert_eq!(n("특별편"), None);
        assert_eq!(episode_label_number(None), None);
        let mut list: Vec<_> = [json!({ "number": 1 }), json!({ "number": null }), json!({ "number": 2.5 }), json!({ "number": null })].into_iter().map(|v| v.as_object().unwrap().clone()).collect();
        number_titled_episodes(&mut list);
        assert_eq!(list.iter().map(|e| e["number"].as_f64().unwrap()).collect::<Vec<_>>(), [1.0, 2.0, 2.5, 3.0]);
        let info = |s: &str| Value::Object(episode_label_info(Some(&json!(s))));
        assert_eq!(info("OVA 1화"), json!({ "name": "OVA 1", "number": null, "special": true }));
        assert_eq!(info("특별X"), json!({ "name": "특별X", "number": null }));
        assert_eq!(info("특별편 2화"), json!({ "name": "특별편 2", "number": null, "special": true }));
        assert_eq!(info("SPX 1"), json!({ "name": "SPX 1", "number": null }));
        assert_eq!(info("12화"), json!({ "name": "12", "number": 12 }));
        assert_eq!(info(""), json!({ "name": "1", "number": null }));
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date("2025-10-29T10:14:25+09:00"), Some(1761700465000.0));
        assert_eq!(parse_date("2025-10-25T08:49:54.000000Z"), Some(1761382194000.0));
        assert_eq!(parse_date("2025-10-29"), Some(1761696000000.0));
        assert_eq!(parse_date("2025-10-29 09:00"), Some(1761696000000.0));
        assert_eq!(parse_date("x"), None);
        assert_eq!(iso_day(1761700465000.0), "2025-10-29");
        // Wednesday 2026-12-02 noon in Korea: the week runs Monday 11-30 to Sunday 12-06.
        let now = parse_date("2026-12-02T12:00:00+09:00").unwrap();
        assert_eq!(week_date(1, now), "2026-11-30");
        assert_eq!(week_date(0, now), "2026-12-06");
        assert_eq!(week_date(3, now), "2026-12-02");
    }

    #[test]
    fn spaces() {
        assert_eq!(space_key(" 원 피스 "), "원피스");
    }
}
