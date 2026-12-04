//! Miruro (miruro.to): the site's own catalog API (AniList data under Miruro ids). Answers are gzip XORed with
//! "miruro/catalog"; lists take 15 entries a page and are paged with a cursor. The API answers requests from its own
//! pages only, so on Android they are asked from a hidden WebView of the site (the app's HiddenWebViewManager, as
//! miruro-browser.cjs does with a hidden Electron window). Playing (provider:resolve) stays Node's.

use super::catalog::{self, base_facets, format_name, genre_name, option, select_filter, Filters};
use super::{iso_day, js_text, key_of, korea_date, korea_time, now_ms, one_per_episode, or, parse_date, schedule_entry_with, week_kept};
use crate::ipc::meta::titles::js_trim;
use crate::ipc::{js_number, js_number_format, js_string, json_number, truthy, Answer};
use crate::server::App;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use futures_util::StreamExt;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

pub const WEB: &str = "https://www.miruro.to";
const MIRRORS: [&str; 4] = [WEB, "https://www.miruro.tv", "https://www.miruro.cx", "https://www.miruro.bz"];
const KEY: &[u8] = b"miruro/catalog";
/// Window ids of Rust's hidden pages: apart from Node's (counted from 1).
const FIRST_WINDOW: i64 = 1_000_000;

type Ready = Shared<BoxFuture<'static, Result<i64, String>>>;

#[derive(Default)]
pub struct State {
    /// The hidden page of each mirror, while it lives.
    pages: Mutex<HashMap<String, Ready>>,
    /// Where a page's load events go, while it is loading.
    waiters: Mutex<HashMap<i64, tokio::sync::mpsc::UnboundedSender<Value>>>,
    next: AtomicI64,
    /// Whether a show has an episode to play now, by id (half an hour).
    playable: Mutex<HashMap<String, (f64, bool)>>,
}

/// A hidden WebView event from the app (POST /__lilac_wv_event): taken when it is one of Rust's pages.
pub fn webview_event(app: &App, raw: &[u8]) -> bool {
    let Ok(event) = serde_json::from_slice::<Value>(raw) else { return false };
    let id = js_number(event.get("id"));
    if !(id >= FIRST_WINDOW as f64) {
        return false;
    }
    if let Some(waiter) = app.ipc.sites.miruro.waiters.lock().unwrap().get(&(id as i64)) {
        let _ = waiter.send(event);
    }
    true
}

/// The hidden page of a mirror: loaded once (25 s at most), kept while it works.
async fn page(app: &Arc<App>, origin: &str) -> Result<i64, String> {
    let ready = {
        let mut pages = app.ipc.sites.miruro.pages.lock().unwrap();
        if let Some(ready) = pages.get(origin) {
            ready.clone()
        } else {
            let id = FIRST_WINDOW + app.ipc.sites.miruro.next.fetch_add(1, Ordering::Relaxed);
            let (app2, origin2) = (app.clone(), origin.to_string());
            let ready: Ready = async move {
                let result = open(&app2, id, &origin2).await;
                app2.ipc.sites.miruro.waiters.lock().unwrap().remove(&id);
                if result.is_err() {
                    app2.ipc.sites.miruro.pages.lock().unwrap().remove(&origin2);
                    app2.bridge.send("/webview/destroy", json!({ "id": id }));
                }
                result
            }
            .boxed()
            .shared();
            pages.insert(origin.to_string(), ready.clone());
            ready
        }
    };
    ready.await
}

async fn open(app: &App, id: i64, origin: &str) -> Result<i64, String> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    app.ipc.sites.miruro.waiters.lock().unwrap().insert(id, tx);
    let wait = async {
        app.bridge.call("/webview/create", json!({ "id": id, "partition": "persist:lilac-miruro", "width": 1280, "height": 720 })).await;
        app.bridge.call("/webview/load", json!({ "id": id, "url": format!("{origin}/"), "referer": "", "userAgent": "", "baseURLForDataURL": "" })).await;
        while let Some(event) = rx.recv().await {
            match event.get("type").and_then(Value::as_str) {
                Some("dom-ready" | "page-finished") => return Ok(id),
                Some("fail-load") => {
                    let code = or(&[event.get("code")]).map_or(-1.0, |c| js_number(Some(c)));
                    if code != -3.0 {
                        let description = or(&[event.get("description")]).map_or("Load failed".to_string(), js_text);
                        return Err(format!("Miruro 페이지 연결 실패: {description}"));
                    }
                }
                _ => {}
            }
        }
        Err("Miruro 요청 창이 닫혔습니다.".to_string())
    };
    tokio::time::timeout(Duration::from_secs(25), wait).await.unwrap_or_else(|_| Err("Miruro 페이지 연결 시간이 초과되었습니다.".into()))
}

/// miruroRequest: (status, body) of an API address, fetched by the mirror's own page.
async fn request(app: &Arc<App>, url: &url::Url) -> Result<(u16, Vec<u8>), String> {
    use base64::Engine;
    let origin = url.origin().ascii_serialization();
    if !MIRRORS.contains(&origin.as_str()) || !url.path().starts_with("/api/v1/") {
        return Err("허용되지 않은 Miruro API 주소입니다.".into());
    }
    if !app.bridge.present() {
        // A PC (tests): straight to the site, or its stand-in (LILAC_MIRURO_WEB).
        let address = match std::env::var("LILAC_MIRURO_WEB").ok().filter(|v| !v.is_empty()) {
            Some(base) => format!("{base}{}", &url.as_str()[origin.len()..]),
            None => url.to_string(),
        };
        let work = async {
            let response = app.web.get(&address).send().await.map_err(|_| "fetch failed".to_string())?;
            let status = response.status().as_u16();
            Ok((status, response.bytes().await.map_err(|_| "fetch failed".to_string())?.to_vec()))
        };
        return tokio::time::timeout(Duration::from_secs(20), work).await.unwrap_or_else(|_| Err("Miruro API 응답 시간이 초과되었습니다.".into()));
    }
    let id = page(app, &origin).await?;
    let script = format!(
        "(async()=>{{\n      if(location.origin!=={origin})throw new Error('Miruro 페이지 주소가 변경되었습니다.');\n      const r=await fetch({href},{{credentials:'include',signal:AbortSignal.timeout(15000)}});\n      const bytes=new Uint8Array(await r.arrayBuffer());let text='';\n      for(let i=0;i<bytes.length;i+=32768)text+=String.fromCharCode(...bytes.subarray(i,i+32768));\n      return {{status:r.status,headers:Array.from(r.headers.entries()),body:btoa(text)}};\n    }})()",
        origin = json!(origin),
        href = json!(url.as_str()),
    );
    let eval = app.bridge.call("/webview/eval", json!({ "id": id, "frameId": "", "code": script }));
    let answer = tokio::time::timeout(Duration::from_secs(20), eval).await.map_err(|_| "Miruro API 응답 시간이 초과되었습니다.".to_string())?;
    let answer = answer.ok_or("WebView eval bridge failed")?;
    if let Some(error) = answer.get("error").filter(|e| truthy(e)) {
        return Err(js_text(error));
    }
    let result = answer.get("result").cloned().unwrap_or(Value::Null);
    let status = js_number(result.get("status"));
    let body = base64::engine::general_purpose::STANDARD.decode(result.get("body").and_then(Value::as_str).unwrap_or("")).unwrap_or_default();
    Ok((if status.is_finite() { status as u16 } else { 0 }, body))
}

/// miruroApi: an API route's answer (the mirrors in order; a bad request is not asked again elsewhere).
pub async fn api(app: &Arc<App>, pathname: &str, params: &[(&str, Option<String>)]) -> Result<Value, String> {
    let mut last = String::from("fetch failed");
    for origin in MIRRORS {
        let Ok(mut url) = url::Url::parse(origin).and_then(|o| o.join(&format!("/api/v1/{pathname}"))) else { continue };
        let pairs: Vec<(&str, &str)> = params.iter().filter_map(|(k, v)| v.as_deref().filter(|v| !v.is_empty()).map(|v| (*k, v))).collect();
        if !pairs.is_empty() {
            url.query_pairs_mut().extend_pairs(pairs);
        }
        let attempt = async {
            let (status, mut data) = request(app, &url).await.map_err(|e| (e, false))?;
            if !(200..300).contains(&status) {
                let permanent = (400..500).contains(&status) && ![403, 408, 429].contains(&status);
                return Err((format!("Miruro HTTP {status}"), permanent));
            }
            for (i, byte) in data.iter_mut().enumerate() {
                *byte ^= KEY[i % KEY.len()];
            }
            let mut text = Vec::new();
            flate2::read::GzDecoder::new(&data[..]).read_to_end(&mut text).map_err(|_| ("incorrect header check".to_string(), false))?;
            serde_json::from_slice::<Value>(&text).map_err(|e| (super::linkkf::json_error(&text, &e), false))
        };
        match attempt.await {
            Ok(value) => return Ok(value),
            Err((error, true)) => return Err(error),
            Err((error, false)) => last = error,
        }
    }
    Err(last)
}

fn param<'a>(key: &'a str, value: Option<&Value>) -> (&'a str, Option<String>) {
    (key, value.filter(|v| !v.is_null()).map(|v| js_string(Some(v))))
}

fn some(key: &str, value: impl ToString) -> (&str, Option<String>) {
    (key, Some(value.to_string()))
}

/// miruroText: a description's markup as text.
fn text_of(html: Option<&Value>) -> String {
    static BR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<br[\s\u{feff}]*/?>").unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
    static APOS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&#0?39;|&apos;").unwrap());
    let raw = or(&[html]).map(js_text).unwrap_or_default();
    let t = BR.replace_all(&raw, "\n");
    let t = TAG.replace_all(&t, "");
    let t = t.replace("&mdash;", "—").replace("&ndash;", "–").replace("&quot;", "\"");
    let t = APOS.replace_all(&t, "'");
    let t = t.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    js_trim(&t).to_string()
}

fn counts(raw: &Value) -> Vec<Value> {
    raw.get("episode_counts").filter(|c| truthy(c)).and_then(Value::as_object).map(|c| c.values().cloned().collect()).unwrap_or_default()
}

/// Whether one of a show's counts (sub, dub, raw…) has an episode.
fn has_count(raw: &Value) -> bool {
    counts(raw).iter().any(|c| js_number(Some(c)) > 0.0)
}

/// miruroItem: a show as the app's card.
pub fn item(raw: &Value) -> Value {
    let title = raw.get("title").filter(|t| truthy(t)).cloned().unwrap_or(json!({}));
    let native = or(&[title.get("native")]).cloned().unwrap_or(json!(""));
    let external = |key: &str| super::number_or_null(raw.get("external_ids").and_then(|e| e.get(key)).and_then(|l| l.get(0)));
    let score = js_number(raw.get("average_score"));
    let values = counts(raw);
    let available = if values.iter().any(|v| !v.is_null()) { json_number(super::js_max(values.iter().map(|v| super::number_or(Some(v), 0.0)))) } else { Value::Null };
    let status = js_string(Some(&or(&[raw.get("status")]).cloned().unwrap_or(json!("")))).to_lowercase().replace('_', " ");
    let mut letters = status.chars();
    let status = match letters.next() {
        Some(first) if !matches!(first, '\n' | '\r' | '\u{2028}' | '\u{2029}') => first.to_uppercase().chain(letters).collect(),
        _ => status.clone(),
    };
    let id = raw.get("id").cloned();
    let mut out = Map::new();
    out.insert("provider".into(), json!("miruro"));
    if let Some(id) = &id {
        out.insert("id".into(), id.clone());
    }
    let named = js_string(id.as_ref());
    out.insert("mal_id".into(), json!(format!("miruro:{named}")));
    out.insert("title".into(), or(&[title.get("english"), title.get("romaji")]).cloned().unwrap_or(native.clone()));
    out.insert("title_english".into(), json!(""));
    out.insert("title_japanese".into(), native);
    out.insert("romaji".into(), or(&[title.get("romaji")]).cloned().unwrap_or(json!("")));
    out.insert("images".into(), json!({ "webp": { "large_image_url": or(&[raw.get("cover_url")]).cloned().unwrap_or(json!("")) } }));
    out.insert("score".into(), if score != 0.0 && !score.is_nan() { json_number(score / 10.0) } else { Value::Null });
    out.insert("year".into(), or(&[raw.get("season_year")]).cloned().unwrap_or(json!("")));
    out.insert("type".into(), or(&[raw.get("format")]).cloned().unwrap_or(json!("Anime")));
    out.insert("season".into(), or(&[raw.get("season")]).cloned().unwrap_or(json!("")));
    out.insert("aired".into(), or(&[raw.get("started_on")]).cloned().unwrap_or(json!("")));
    out.insert("totalEpisodes".into(), super::number_or_null(raw.get("episode_count")));
    out.insert("availableEpisodes".into(), available);
    out.insert("episodes".into(), super::number_or_null(raw.get("episode_count")));
    out.insert("status".into(), json!(status));
    out.insert("synopsis".into(), json!(text_of(raw.get("description"))));
    let genres: Vec<Value> = raw.get("genres").filter(|g| truthy(g)).and_then(Value::as_array).map(|g| g.iter().map(|n| json!({ "name": js_string(Some(n)) })).collect()).unwrap_or_default();
    out.insert("genres".into(), json!(genres));
    out.insert("studios".into(), json!([]));
    out.insert("url".into(), json!(format!("{WEB}/watch/{named}")));
    out.insert("anilistId".into(), external("anilist"));
    out.insert("malId".into(), external("mal"));
    Value::Object(out)
}

fn data_of(root: &Value) -> Vec<Value> {
    root.get("data").filter(|d| truthy(d)).and_then(Value::as_array).cloned().unwrap_or_default()
}

/// miruroEpisode
fn episode(raw: &Value, anime: &Map<String, Value>) -> Option<Value> {
    let number = js_number(raw.get("episode_number"));
    if !number.is_finite() || number <= 0.0 {
        return None;
    }
    let id = js_string(anime.get("id"));
    let n = js_number_format(number);
    let title = js_trim(&or(&[raw.get("title")]).map(js_text).unwrap_or_default()).to_string();
    let canon = raw.get("canon_type").and_then(Value::as_str);
    Some(json!({
        "name": n, "number": json_number(number), "url": format!("{WEB}/watch/{id}?ep={n}"), "animeId": anime.get("id").cloned(), "dub": false, "provider": "miruro",
        "anilistId": or(&[anime.get("anilistId")]).cloned().unwrap_or(Value::Null), "malId": or(&[anime.get("malId")]).cloned().unwrap_or(Value::Null),
        "title": if title.is_empty() { format!("Episode {n}") } else { title },
        "airedDate": or(&[raw.get("aired_on")]).map(js_text).unwrap_or_default(),
        "isFiller": canon == Some("filler"), "isRecap": canon == Some("recap"),
        "thumbnail": or(&[raw.get("thumbnail_url")]).map(js_text).unwrap_or_default(),
    }))
}

/// miruroPlayableEpisodes: episodes past the available count or not aired yet are listed but cannot be played.
fn playable(list: Vec<Value>, root: &Value, now: f64) -> Vec<Value> {
    let counts = root.get("episode_counts").filter(|c| truthy(c)).cloned().unwrap_or(json!({}));
    let given = |v: Option<&Value>| v.filter(|v| !v.is_null()).map(|v| js_number(Some(v)));
    let raw_count = given(counts.get("raw"));
    let limit = [given(root.get("episode_count")), raw_count].into_iter().flatten().fold(None, |min: Option<f64>, v| Some(match min {
        None => v,
        Some(m) => if v.is_nan() || m.is_nan() { f64::NAN } else { m.min(v) },
    }));
    let most = super::js_max([given(counts.get("sub")).unwrap_or(0.0), given(counts.get("dub")).unwrap_or(0.0)]);
    list.into_iter()
        .filter(|raw| {
            let number = js_number(raw.get("episode_number"));
            if limit.is_some_and(|l| number > l) {
                return false;
            }
            if raw_count.is_some() || number <= most {
                return true;
            }
            let aired = if raw.get("aired_on").is_some_and(truthy) { parse_date(&js_text(&raw["aired_on"])) } else { None };
            match aired {
                Some(t) => t <= now,
                None => root.get("status").and_then(Value::as_str) != Some("NOT_YET_RELEASED"),
            }
        })
        .collect()
}

/// miruroEpisodeList: a movie's films, a series' regular episodes (all when it has none of that kind).
async fn episode_list(app: &Arc<App>, root: &Value) -> Result<Vec<Value>, String> {
    let list = data_of(&api(app, &format!("anime/{}/episodes", js_string(root.get("id"))), &[some("limit", 10000)]).await?);
    let kind = if root.get("format").and_then(Value::as_str) == Some("MOVIE") { "film" } else { "regular" };
    let own: Vec<Value> = list.iter().filter(|raw| raw.get("kind").and_then(Value::as_str) == Some(kind)).cloned().collect();
    Ok(if own.is_empty() { list } else { own })
}

/// miruroHasEpisodes: whether a show has an episode to play now (half an hour).
async fn has_episodes(app: &Arc<App>, root: &Value) -> bool {
    let id = key_of(root.get("id"));
    let now = now_ms();
    if let Some((time, value)) = app.ipc.sites.miruro.playable.lock().unwrap().get(&id) {
        if now - time < 30.0 * 60_000.0 {
            return *value;
        }
    }
    let value = match episode_list(app, root).await {
        Ok(list) => !playable(list, root, now_ms()).is_empty(),
        Err(_) => false,
    };
    app.ipc.sites.miruro.playable.lock().unwrap().insert(id, (now_ms(), value));
    value
}

pub async fn detail(app: &Arc<App>, anime: Map<String, Value>) -> Answer {
    let id = js_string(anime.get("id"));
    let root = api(app, &format!("anime/{id}"), &[]).await?;
    let relations = format!("anime/{id}/relations");
    let (episodes, relations) = futures_util::future::join(episode_list(app, &root), async { api(app, &relations, &[]).await.ok() }).await;
    let episodes = episodes?;
    let start = or(&[root.get("started_on")]).cloned().unwrap_or(json!(""));
    let end = or(&[root.get("ended_on")]).cloned().unwrap_or(json!(""));
    let studios: Vec<Value> = root.get("studios").filter(|s| truthy(s)).and_then(Value::as_array).cloned().unwrap_or_default();
    let animation: Vec<&Value> = studios.iter().filter(|s| s.get("is_animation_studio").is_some_and(truthy)).collect();
    let chosen: Vec<&Value> = if animation.is_empty() { studios.iter().take(2).collect() } else { animation };
    let mut data = anime.clone();
    for (k, v) in item(&root).as_object().cloned().unwrap_or_default() {
        data.insert(k, v);
    }
    data.insert("studios".into(), json!(chosen.iter().map(|s| json!({ "name": s.get("name").cloned() })).collect::<Vec<_>>()));
    data.insert("aired".into(), if truthy(&start) && truthy(&end) { json!(format!("{} ~ {}", js_text(&start), js_text(&end))) } else { start });
    let related: Vec<Value> = relations
        .as_ref()
        .map(data_of)
        .unwrap_or_default()
        .iter()
        .filter(|r| r.get("anime").and_then(|a| a.get("id")).is_some_and(truthy))
        .map(|r| {
            let mut entry = item(&r["anime"]);
            entry["relationType"] = or(&[r.get("kind")]).cloned().unwrap_or(json!(""));
            entry
        })
        .collect();
    data.insert("related".into(), json!(related));
    let episodes: Vec<Value> = playable(episodes, &root, now_ms()).iter().filter_map(|raw| episode(raw, &data)).collect();
    Ok(json!({ "data": data, "episodes": episodes, "unavailable": false }))
}

/// Home rails: this season's shows or the airing ones, most popular first; this season's are checked against their
/// episode lists (a new show's counts can promise episodes it has none of yet).
pub async fn home(app: &Arc<App>, season: bool) -> Answer {
    let (year, index) = catalog::season_now();
    let mut cursor: Option<String> = None;
    let mut candidates: Vec<Value> = Vec::new();
    for _ in 0..6 {
        if candidates.len() >= 40 {
            break;
        }
        let params = if season {
            vec![some("season", catalog::season_name(index)), some("season_year", year), some("sort", "-popularity"), some("limit", 15), ("cursor", cursor.clone())]
        } else {
            vec![some("status", "RELEASING"), some("sort", "-popularity"), some("limit", 15), ("cursor", cursor.clone())]
        };
        let root = api(app, "anime", &params).await?;
        candidates.extend(data_of(&root).into_iter().filter(|raw| raw.get("status").and_then(Value::as_str) != Some("NOT_YET_RELEASED") && has_count(raw)));
        cursor = or(&[root.get("next_cursor")]).map(js_text);
        if !root.get("has_more").is_some_and(truthy) || cursor.is_none() {
            break;
        }
    }
    let data: Vec<Value> = if season {
        let checks: Vec<bool> = futures_util::stream::iter(candidates.clone())
            .map(|raw| {
                let app = app.clone();
                async move { has_episodes(&app, &raw).await }
            })
            .buffered(6)
            .collect()
            .await;
        candidates.iter().zip(checks).filter(|(_, ok)| *ok).map(|(raw, _)| item(raw)).collect()
    } else {
        candidates.iter().map(item).collect()
    };
    Ok(json!({ "data": data, "label": if season { catalog::season_label(year, index) } else { String::new() } }))
}

fn cursor_of(offset: &Value) -> Option<String> {
    if truthy(offset) { Some(js_string(Some(offset))) } else { None }
}

/// provider:catalog: a search or the most popular, `offset` the next page's cursor.
pub async fn catalog(app: &Arc<App>, query: Option<&str>, offset: &Value) -> Answer {
    let cursor = ("cursor", cursor_of(offset));
    let params = match query {
        Some(q) => vec![some("q", q), some("limit", 15), some("sort", "-popularity"), cursor],
        None => vec![some("sort", "-popularity"), some("limit", 15), cursor],
    };
    let root = api(app, "anime", &params).await?;
    let next = or(&[root.get("next_cursor")]).cloned();
    Ok(json!({ "data": data_of(&root).iter().map(item).collect::<Vec<_>>(), "offset": offset, "nextOffset": next.clone().unwrap_or(Value::Null), "done": !root.get("has_more").is_some_and(truthy) || next.is_none() }))
}

/// sortedCatalog: a year's order starts with announced shows, passed over until enough are found.
pub async fn sorted(app: &Arc<App>, sort: &str, offset: &Value) -> Answer {
    let wanted = match sort {
        "popular" => Some("-popularity".to_string()),
        "score" => Some("-score".to_string()),
        "year" => Some("-started_on".to_string()),
        _ => None,
    };
    let this_year = super::local_now().0 as f64;
    let mut data: Vec<Value> = Vec::new();
    let mut cursor = cursor_of(offset);
    let mut more = true;
    let mut tries = 0;
    while tries < 20 && more && data.len() < 15 {
        let root = api(app, "anime", &[("sort", wanted.clone()), some("limit", 15), ("cursor", cursor.clone())]).await?;
        data.extend(
            data_of(&root)
                .iter()
                .filter(|raw| {
                    let year = js_number(raw.get("season_year"));
                    sort != "year" || (raw.get("status").and_then(Value::as_str) != Some("NOT_YET_RELEASED") && year != 0.0 && !year.is_nan() && year <= this_year)
                })
                .map(item),
        );
        cursor = or(&[root.get("next_cursor")]).map(js_text);
        more = root.get("has_more").is_some_and(truthy) && cursor.is_some();
        tries += 1;
    }
    Ok(json!({ "data": data, "offset": offset, "nextOffset": cursor.map_or(Value::Null, Value::from), "done": !more }))
}

/// 업데이트순: the shows of the episodes aired in the last two weeks, the latest first.
pub async fn snapshot(app: &Arc<App>) -> Result<Value, String> {
    let now = now_ms();
    let (from, to) = (iso_day(now - 14.0 * 86_400_000.0), iso_day(now));
    let mut cursor: Option<String> = None;
    let mut rows: Vec<Value> = Vec::new();
    loop {
        let root = api(app, "schedule", &[some("from", &from), some("to", &to), some("track", "raw,sub"), some("limit", 10000), ("cursor", cursor.clone())]).await?;
        rows.extend(data_of(&root));
        let next = if root.get("has_more").is_some_and(truthy) { root.get("next_cursor").filter(|c| !c.is_null()).map(|c| js_string(Some(c))) } else { None };
        match next {
            Some(n) if Some(&n) != cursor.as_ref() && !n.is_empty() => cursor = Some(n),
            _ => break,
        }
        if rows.len() >= 30000 {
            break;
        }
    }
    let mut latest: indexmap::IndexMap<String, (Value, Value)> = indexmap::IndexMap::new();
    for row in rows {
        let Some(aired) = parse_date(&row.get("air_at").map(js_text).unwrap_or_default()) else { continue };
        if aired > now - 75.0 * 60_000.0 {
            continue;
        }
        let key = key_of(row.get("anime_id"));
        let newer = latest.get(&key).is_none_or(|(_, known)| parse_date(&known.get("air_at").map(js_text).unwrap_or_default()).is_some_and(|t| aired > t));
        if newer {
            let id = row.get("anime_id").cloned().unwrap_or(Value::Null);
            latest.insert(key, (id, row));
        }
    }
    let ids: Vec<String> = latest.values().map(|(id, _)| js_string(Some(id))).collect();
    let mut data: Vec<Value> = Vec::new();
    for chunk in ids.chunks(200) {
        let root = api(app, "anime", &[some("id_in", chunk.join(",")), some("limit", 200)]).await?;
        for raw in data_of(&root) {
            if !has_count(&raw) {
                continue;
            }
            let mut entry = item(&raw);
            entry["updatedAt"] = latest.get(&key_of(raw.get("id"))).and_then(|(_, row)| or(&[row.get("air_at")]).cloned()).unwrap_or(json!(""));
            data.push(entry);
        }
    }
    let time = |v: &Value| parse_date(&v.get("updatedAt").map(js_text).unwrap_or_default()).unwrap_or(f64::NAN);
    data.sort_by(|a, b| super::by(time(b) - time(a)));
    Ok(json!(data))
}

const GENRES: [&str; 19] = ["Action", "Adventure", "Comedy", "Drama", "Ecchi", "Fantasy", "Hentai", "Horror", "Mahou Shoujo", "Mecha", "Music", "Mystery", "Psychological", "Romance", "Sci-Fi", "Slice of Life", "Sports", "Supernatural", "Thriller"];

pub fn facets() -> Value {
    let options = |pairs: &[(&str, &str)]| pairs.iter().map(|(v, n)| option(v, n)).collect::<Vec<_>>();
    let mut out = base_facets();
    out.insert("genres".into(), json!(GENRES.iter().map(|n| option(n, &genre_name(n))).collect::<Vec<_>>()));
    out.insert("formats".into(), json!(["TV", "TV_SHORT", "MOVIE", "SPECIAL", "OVA", "ONA", "MUSIC"].iter().map(|n| option(n, &format_name(n))).collect::<Vec<_>>()));
    out.insert("year".into(), json!(true));
    out.insert("season".into(), json!(true));
    out.insert("sorts".into(), json!(["popular", "year", "updated", "score"]));
    out.insert("sortLabels".into(), json!({ "updated": "작품 정보 업데이트순" }));
    out.insert(
        "extraFilters".into(),
        json!([
            select_filter("status", "방영 상태", options(&[("FINISHED", "완결"), ("RELEASING", "방영 중"), ("NOT_YET_RELEASED", "방영 예정"), ("CANCELLED", "취소"), ("HIATUS", "휴방")])),
            select_filter("country", "제작 국가", options(&[("JP", "일본"), ("KR", "한국"), ("CN", "중국"), ("TW", "대만")])),
            select_filter("source", "원작", options(&[("ORIGINAL", "오리지널"), ("MANGA", "만화"), ("LIGHT_NOVEL", "라이트노벨"), ("VISUAL_NOVEL", "비주얼노벨"), ("GAME", "게임"), ("OTHER", "기타"), ("NOVEL", "소설"), ("DOUJINSHI", "동인지"), ("ANIME", "애니메이션"), ("WEB_NOVEL", "웹소설"), ("LIVE_ACTION", "실사"), ("COMIC", "코믹"), ("MULTIMEDIA_PROJECT", "미디어 믹스"), ("PICTURE_BOOK", "그림책")])),
            select_filter("adult", "성인 분류", vec![option("false", "일반 작품"), option("true", "성인 작품")]),
            { "key": "tag", "label": "태그", "type": "text", "placeholder": "예: Isekai, Magic", "maxLength": 500 },
            { "key": "scoreMin", "label": "최소 평점 (0~100)", "type": "number", "min": 0, "max": 100 },
            { "key": "scoreMax", "label": "최대 평점 (0~100)", "type": "number", "min": 0, "max": 100 }
        ]),
    );
    out.insert("note".into(), json!("장르·형태·방영 상태·제작 국가·원작·평점 등을 함께 선택할 수 있습니다. 태그는 영문 이름을 쉼표로 구분해 입력하세요."));
    Value::Object(out)
}

pub async fn browse(app: &Arc<App>, f: Filters) -> Answer {
    let given = |v: &str| if v.is_empty() { None } else { Some(v.to_string()) };
    let extra = |key: &str| f.extra(key).map(str::to_string);
    let tags = extra("tag").map(|tag| {
        let mut seen: Vec<String> = Vec::new();
        for t in tag.split(',').map(|t| js_trim(t).to_string()).filter(|t| !t.is_empty()) {
            if !seen.contains(&t) {
                seen.push(t);
            }
        }
        seen.join(",")
    });
    if extra("status").as_deref() == Some("NOT_YET_RELEASED") && (extra("scoreMin").is_some() || extra("scoreMax").is_some()) {
        return Err("방영 예정 작품에는 평점 조건을 적용할 수 없습니다.".into());
    }
    let sort = match f.sort.as_str() {
        "popular" => Some("-popularity".to_string()),
        "year" => Some("-started_on".to_string()),
        "score" => Some("-score".to_string()),
        "updated" => Some("-updated_at".to_string()),
        _ => None,
    };
    let params = vec![
        ("genre_all", given(&f.genre)),
        ("format", given(&f.format)),
        ("season", given(&f.season)),
        ("season_year", given(&f.year)),
        ("status", extra("status")),
        ("country_of_origin", extra("country")),
        ("source", extra("source")),
        ("is_adult", extra("adult")),
        ("tag_all", tags),
        ("score_gte", extra("scoreMin")),
        ("score_lte", extra("scoreMax")),
        ("sort", sort),
        some("limit", 15),
        param("cursor", f.request.get("offset").filter(|o| truthy(o))),
    ];
    let root = api(app, "anime", &params).await?;
    let next = or(&[root.get("next_cursor")]).cloned();
    let mut out = json!({ "data": data_of(&root).iter().map(item).collect::<Vec<_>>(), "nextOffset": next.clone().unwrap_or(Value::Null), "done": !root.get("has_more").is_some_and(truthy) || next.is_none() });
    if f.sort == "updated" {
        out["note"] = json!("Miruro의 작품 정보 업데이트순입니다.");
    }
    Ok(out)
}

/// The pages of a schedule route (30 at most), by their cursors.
async fn pages(app: &Arc<App>, route: &str, params: Vec<(&str, Option<String>)>) -> Result<Vec<Value>, String> {
    let mut data: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut cursor: Option<String> = None;
    for _ in 0..30 {
        let mut asked = params.clone();
        asked.push(("cursor", cursor.clone()));
        let root = api(app, route, &asked).await?;
        let list = root.get("data").and_then(Value::as_array).ok_or("방영표 응답을 읽지 못했습니다.")?;
        data.extend(list.iter().cloned());
        if !root.get("has_more").is_some_and(truthy) {
            return Ok(data);
        }
        let next = or(&[root.get("next_cursor")]).map(js_text).filter(|n| !seen.contains(n)).ok_or("방영표 다음 페이지를 읽지 못했습니다.")?;
        seen.insert(next.clone());
        cursor = Some(next);
    }
    Err("방영표 페이지가 너무 많습니다.".into())
}

/// 방영표: the week's airings (Miruro takes a week's range, not a day), the day's in Korea.
pub async fn schedule_items(app: &Arc<App>, date: &str, monday: &str) -> Result<Vec<Value>, String> {
    let start = parse_date(&format!("{monday}T00:00:00+09:00")).ok_or("Invalid time value")?;
    let from = iso_day(start);
    let to = iso_day(parse_date(&format!("{monday}T12:00:00Z")).unwrap_or(start) + 6.0 * 86_400_000.0);
    let week = week_kept(app, format!("miruro:week:{monday}"), move |app| async move {
        pages(&app, "schedule", vec![some("from", &from), some("to", &to), some("track", "raw,sub,dub"), some("limit", 10000)]).await.map(Value::from)
    })
    .await?;
    let rows: Vec<Value> = week
        .as_array()
        .into_iter()
        .flatten()
        .filter(|raw| raw.get("anime_id").is_some_and(truthy) && parse_date(&raw.get("air_at").map(js_text).unwrap_or_default()).is_some() && korea_date(raw.get("air_at")) == date)
        .cloned()
        .collect();
    let mut ids: Vec<String> = Vec::new();
    for raw in &rows {
        let id = js_string(raw.get("anime_id"));
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let mut anime: HashMap<String, Value> = HashMap::new();
    for chunk in ids.chunks(200) {
        for raw in pages(app, "anime", vec![some("id_in", chunk.join(",")), some("limit", 200)]).await? {
            anime.insert(key_of(raw.get("id")), item(&raw));
        }
    }
    let rows: Vec<Value> = rows.into_iter().filter(|raw| anime.contains_key(&key_of(raw.get("anime_id")))).collect();
    Ok(one_per_episode(rows, "anime_id", "track")
        .into_iter()
        .map(|(id, raw, dub)| {
            schedule_entry_with(anime[&key_of(raw.get("anime_id"))].clone(), vec![
                ("id", Some(json!(id))),
                ("time", Some(json!(korea_time(raw.get("air_at"))))),
                ("episode", raw.get("episode_number").cloned()),
                ("track", raw.get("track").cloned()),
                ("dub", Some(json!(dub))),
            ])
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items() {
        let raw = json!({ "id": 7, "title": { "romaji": "Kimetsu", "native": "鬼滅" }, "average_score": 85, "episode_counts": { "sub": 3, "dub": null }, "status": "NOT_YET_RELEASED", "description": "a<br>b &amp; c", "external_ids": { "anilist": ["101"] } });
        let it = item(&raw);
        assert_eq!(it["title"], json!("Kimetsu"));
        assert_eq!(it["score"], json!(8.5));
        assert_eq!(it["availableEpisodes"], json!(3));
        assert_eq!(it["status"], json!("Not yet released"));
        assert_eq!(it["synopsis"], json!("a\nb & c"));
        assert_eq!(it["anilistId"], json!(101));
        assert_eq!(it["malId"], Value::Null);
        let root = json!({ "episode_count": 12, "episode_counts": { "sub": 2 }, "status": "RELEASING" });
        let list = vec![json!({ "episode_number": 1 }), json!({ "episode_number": 3, "aired_on": "2999-01-01" }), json!({ "episode_number": 13 })];
        assert_eq!(playable(list, &root, 0.0).len(), 1);
    }
}
