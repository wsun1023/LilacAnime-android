//! RE:Anime (reanime.cz; the addresses the app keeps stay on reanime.to): its JSON API (/api/v1/…), and the series
//! page's SSR payload when a route fails. main.cjs' reanimeItems, reanimeDetail, reanimeEpisodes, and its parts of the
//! home rails, catalog, 업데이트순 (__data.json, Svelte's reference table), 상세 필터 and 방영표.

use super::catalog::{self, base_facets, format_name, genre_name, option, season_label, season_name, select_filter, slice_page, unique, Filters};
use super::{by, dom, enc, js_text, key_of, number_or, one_per_episode, or, or_last, parse_date, provider_fetch, schedule_entry_with, week_kept};
use crate::ipc::{js_number, js_number_format, js_string, json_number, text, truthy, Answer};
use crate::server::App;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

pub const WEB: &str = "https://reanime.cz";
const ID: &str = "https://reanime.to";

fn get<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    value.and_then(|v| v.get(key))
}

/// reanimeItems: a list answer's works (data, results, … or nested one level).
pub fn items(root: &Value) -> Vec<Value> {
    const PREFERRED: [&str; 7] = ["data", "results", "anime", "animes", "items", "latest_aired", "top_weekly"];
    let mut list = if root.is_array() { root.as_array() } else { PREFERRED.iter().find_map(|k| root.get(*k).and_then(Value::as_array)) };
    if list.is_none() && truthy(root) {
        for key in PREFERRED {
            let nested = root.get(key);
            list = PREFERRED.iter().find_map(|k| get(nested, k).and_then(Value::as_array));
            if list.is_some() {
                break;
            }
        }
    }
    list.map(|l| l.iter().filter_map(item).collect()).unwrap_or_default()
}

fn item(raw: &Value) -> Option<Value> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/(?:anime|watch)/([^/?#]+)").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-z0-9]+").unwrap());
    let a = if raw.get("anime").is_some_and(truthy) { &raw["anime"] } else { raw };
    let ga = |k: &str| a.get(k);
    let gr = |k: &str| raw.get(k);
    let title_obj = ga("title");
    let title = or_last(&[get(title_obj, "english"), get(title_obj, "romaji"), get(title_obj, "native"), title_obj, ga("name"), gr("title"), gr("name")]).filter(truthy).unwrap_or(json!(""));
    let link = or(&[ga("detailUrl"), ga("detail_url"), ga("url"), ga("link"), gr("url"), gr("link")]).map(js_text).unwrap_or_default();
    let raw_slug = or(&[ga("anime_id"), gr("anime_id"), ga("slug"), ga("anime_slug"), gr("slug")]).map(js_text).unwrap_or_default();
    let slug = LINK
        .captures(&link)
        .map(|c| c[1].to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| Some(raw_slug.trim_matches('/').to_string()).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| strip_one_dash(&OTHER.replace_all(&js_text(&title).to_lowercase(), "-")));
    let image = or(&[ga("cover_image"), ga("cover"), ga("poster"), ga("image"), gr("cover_image"), gr("poster"), gr("image")]).cloned().unwrap_or(json!(""));
    let image_url = match &image {
        Value::String(_) => image.clone(),
        Value::Object(_) => or(&[image.get("extra_large"), image.get("large"), image.get("medium"), image.get("url"), image.get("src")]).cloned().unwrap_or(json!("")),
        _ => json!(""),
    };
    let genres_raw = or(&[ga("genres"), gr("genres")]).cloned().unwrap_or(json!([]));
    let genre_list: Vec<Value> = match &genres_raw {
        Value::Array(list) => list.clone(),
        Value::Object(map) => map.values().cloned().collect(),
        Value::String(s) => s.chars().map(|c| json!(c.to_string())).collect(),
        _ => vec![],
    };
    let genres: Vec<Value> = genre_list
        .iter()
        .map(|x| if x.is_string() { x.clone() } else { or(&[x.get("name"), x.get("title")]).cloned().unwrap_or(json!("")) })
        .filter(truthy)
        .map(|name| json!({ "name": name }))
        .collect();
    let num0 = |v: Option<&Value>| js_number(Some(v.filter(|x| truthy(x)).unwrap_or(&json!(0))));
    let subbed = num0(ga("subbed"));
    let dubbed = num0(ga("dubbed"));
    let episodes0 = num0(ga("episodes"));
    let episode_count = {
        let n = if episodes0 != 0.0 && !episodes0.is_nan() { episodes0 } else { super::js_max([subbed, dubbed]) };
        if n == 0.0 || n.is_nan() { 0.0 } else { n }
    };
    let or0 = |n: f64| if n.is_nan() { 0.0 } else { n };
    let available = super::js_max([or0(js_number(ga("subbed"))), or0(js_number(ga("dubbed")))]);
    let score = js_number(Some(or(&[ga("average_score"), ga("score")]).unwrap_or(&json!(0)))) / 10.0;
    let anilist = js_number(Some(or(&[ga("anilist_id"), ga("anilistId"), ga("anilist")]).unwrap_or(&json!(0))));
    let out = json!({
        "season": or_last(&[ga("season")]).filter(truthy).unwrap_or(json!("")),
        "aired": or(&[ga("start_date"), ga("started_on")]).cloned().unwrap_or(json!("")),
        "totalEpisodes": super::number_or_null(ga("episodes")),
        "availableEpisodes": json_number(available),
        "updatedAt": get(ga("episode"), "aired").filter(|v| truthy(v)).cloned().unwrap_or(json!("")),
        "provider": "reanime", "id": slug, "mal_id": format!("reanime:{slug}"), "title": title, "title_english": "",
        "images": { "webp": { "large_image_url": image_url } },
        "score": if score == 0.0 || score.is_nan() { Value::Null } else { json_number(score) },
        "year": or(&[ga("season_year"), ga("year")]).cloned().unwrap_or(json!("")),
        "type": or(&[ga("format")]).cloned().unwrap_or(json!("Anime")),
        "episodes": if episode_count == 0.0 { Value::Null } else { json_number(episode_count) },
        "status": or(&[ga("status")]).cloned().unwrap_or(json!("")),
        "synopsis": or(&[ga("description"), ga("synopsis")]).cloned().unwrap_or(json!("")),
        "genres": genres, "studios": [], "url": format!("{ID}/anime/{slug}"),
        "anilistId": if anilist == 0.0 || anilist.is_nan() { Value::Null } else { json_number(anilist) },
        "malId": super::number_or_null(Some(or(&[ga("mal_id")]).unwrap_or(&json!(0)))),
        "canWatch": ga("can_watch") != Some(&json!(false)),
        "subbed": json_number(subbed), "dubbed": json_number(dubbed),
    });
    (truthy(&out["title"]) && !slug.is_empty()).then_some(out)
}

/// .replace(/^-|-$/g, '') after the dash run of [^a-z0-9]+.
fn strip_one_dash(slug: &str) -> String {
    let s = slug.strip_prefix('-').unwrap_or(slug);
    s.strip_suffix('-').unwrap_or(s).to_string()
}

async fn fetch_json(app: &App, url: &str, referer: &str) -> Result<Value, String> {
    provider_fetch(app, url, true, Some(referer)).await
}

/// Home rails: this season's works, or the airing ones, most popular first, with episodes.
pub async fn home(app: &App, season: bool) -> Answer {
    let (year, index) = catalog::season_now();
    let filter = if season { format!("season={}&year={year}", season_name(index)) } else { "status=RELEASING&sort=popularity".into() };
    let root = fetch_json(app, &format!("{WEB}/api/v1/search?limit=100&offset=0&{filter}"), &format!("{WEB}/search")).await?;
    let data: Vec<Value> = items(&root).into_iter().filter(|i| js_number(i.get("subbed")) > 0.0 || js_number(i.get("dubbed")) > 0.0).collect();
    Ok(json!({ "data": data, "label": if season { season_label(year, index) } else { String::new() } }))
}

/// provider:catalog: the site's search (36 a page).
pub async fn catalog(app: &App, query: Option<&str>, offset: &Value) -> Answer {
    let at = number_or(Some(offset), 0.0).max(0.0);
    let at_text = js_number_format(at);
    let q = {
        let mut s = url::form_urlencoded::Serializer::new(String::new());
        if let Some(query) = query {
            s.append_pair("q", query);
        }
        s.append_pair("limit", "36");
        s.append_pair("offset", &at_text);
        s.finish()
    };
    let root = fetch_json(app, &format!("{WEB}/api/v1/search?{q}"), &format!("{WEB}/search?limit=36&offset={at_text}")).await?;
    Ok(json!({ "data": items(&root), "total": super::number_or_null(root.get("total")), "offset": json_number(at), "limit": 36 }))
}

// ------------------------------------------------------------------------------------------------------ updates

/// decodeData: Svelte's JSON reference table as the values it stands for (None: undefined).
fn decode(values: &[Value], index: &Value, depth: usize) -> Option<Value> {
    let i = index.as_f64()?;
    if i < 0.0 || depth > 200 {
        return None;
    }
    let value = values.get(i as usize).filter(|_| i.fract() == 0.0)?;
    match value {
        Value::Array(list) if list.first() == Some(&json!("Date")) => list.get(1).cloned(),
        Value::Array(list) => Some(Value::Array(list.iter().map(|r| decode(values, r, depth + 1).unwrap_or(Value::Null)).collect())),
        Value::Object(map) => Some(Value::Object(
            map.iter().filter(|(k, _)| !matches!(k.as_str(), "__proto__" | "constructor" | "prototype")).filter_map(|(k, r)| decode(values, r, depth + 1).map(|v| (k.clone(), v))).collect(),
        )),
        other => Some(other.clone()),
    }
}

/// The latest-aired list of the home page's data, newest first.
pub async fn snapshot(app: &App) -> Result<Value, String> {
    let root = fetch_json(app, &format!("{WEB}/__data.json"), &format!("{WEB}/")).await?;
    let node = root.get("nodes").and_then(Value::as_array).and_then(|nodes| {
        nodes.iter().find(|n| n.get("data").and_then(Value::as_array).is_some_and(|d| d.first().and_then(|f| f.get("latestAired")).is_some_and(|v| !v.is_null())))
    });
    let list = node.and_then(|n| n["data"].as_array()).and_then(|values| decode(values, &json!(0), 0)).and_then(|d| d.get("latestAired").cloned());
    let Some(Value::Array(list)) = list else {
        return Err("RE:Anime의 회차 업데이트 목록을 불러오지 못했습니다.".into());
    };
    let mut works = items(&Value::Array(list));
    let time = |v: &Value| parse_date(&v.get("updatedAt").map(text).unwrap_or_default()).unwrap_or(f64::NAN);
    works.sort_by(|a, b| by(time(b) - time(a)));
    Ok(Value::Array(works))
}

// ------------------------------------------------------------------------------------------------------- facets

pub async fn facets(app: &App) -> Answer {
    let root = fetch_json(app, &format!("{WEB}/api/v1/search?facets=true&limit=0"), &format!("{WEB}/search")).await?;
    let data = root.get("facets");
    let (genres, formats) = (get(data, "genres"), get(data, "format"));
    if !genres.is_some_and(truthy) || !formats.is_some_and(truthy) {
        return Err("RE:Anime 분류를 불러오지 못했습니다.".into());
    }
    let keys = |v: Option<&Value>| -> Vec<String> {
        let mut keys: Vec<String> = match v {
            Some(Value::Object(m)) => m.keys().cloned().collect(),
            Some(Value::Array(l)) => (0..l.len()).map(|i| i.to_string()).collect(),
            Some(Value::String(s)) => (0..s.encode_utf16().count()).map(|i| i.to_string()).collect(),
            _ => vec![],
        };
        keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        keys
    };
    let mut out = base_facets();
    out.insert("genres".into(), json!(keys(genres).iter().map(|n| option(n, &genre_name(n))).collect::<Vec<_>>()));
    out.insert("formats".into(), json!(unique(keys(formats).iter().map(|n| option(&n.to_uppercase(), &format_name(n))).collect())));
    out.insert("year".into(), json!(true));
    out.insert("season".into(), json!(true));
    out.insert("sorts".into(), json!(["popular", "year", "updated", "score"]));
    out.insert("extraSorts".into(), json!(["popular", "year", "score"]));
    let pairs = |list: &[(&str, &str)]| list.iter().map(|(v, n)| option(v, n)).collect::<Vec<_>>();
    let filters: Vec<Value> = vec![
        select_filter("tag", "태그", keys(get(data, "tags").filter(|v| truthy(v))).iter().map(|n| option(n, n)).collect()),
        select_filter("status", "방영 상태", pairs(&[("Finished", "완결"), ("Releasing", "방영 중"), ("Not Yet Released", "방영 예정"), ("Cancelled", "취소"), ("Unknown", "미분류")])),
        select_filter("country", "제작 국가", pairs(&[("JP", "일본"), ("KR", "한국"), ("CN", "중국"), ("TW", "대만")])),
        select_filter("audio", "더빙 제공", vec![option("dub", "더빙 있음")]),
        select_filter("rating", "연령 등급", ["G", "PG", "PG-13", "R", "R+", "Rx"].iter().map(|n| option(n, n)).collect()),
        json!({ "key": "studio", "label": "제작사", "type": "text", "placeholder": "예: Kyoto Animation", "maxLength": 150 }),
        json!({ "key": "character", "label": "등장인물", "type": "text", "placeholder": "사이트의 영문 분류명", "maxLength": 150 }),
        json!({ "key": "staff", "label": "제작진", "type": "text", "placeholder": "사이트의 영문 분류명", "maxLength": 150 }),
    ]
    .into_iter()
    .filter(|f| f.get("options").and_then(Value::as_array).is_none_or(|o| !o.is_empty()))
    .collect();
    out.insert("extraFilters".into(), json!(filters));
    out.insert("note".into(), json!("장르·태그·형태·연도·분기·방영 상태·국가·더빙·등급 등을 선택할 수 있습니다. 제작사·등장인물·제작진은 사이트의 분류명을 입력하세요."));
    Ok(Value::Object(out))
}

pub async fn browse(app: &Arc<App>, f: Filters) -> Answer {
    if f.sort == "year" && f.extras.is_empty() {
        return super::index::reanime_release(app, &f);
    }
    if f.sort == "updated" {
        let all = catalog::snapshot(app, "reanime").await?;
        let list: Vec<Value> = all
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| {
                (f.genre.is_empty() || item.get("genres").and_then(Value::as_array).is_some_and(|g| g.iter().any(|v| v.get("name") == Some(&json!(f.genre)))))
                    && (f.format.is_empty() || item.get("type") == Some(&json!(f.format)))
                    && (f.year.is_empty() || js_string(item.get("year")) == f.year)
                    && (f.season.is_empty() || item.get("season") == Some(&json!(f.season)))
            })
            .cloned()
            .collect();
        let end = f.offset + catalog::SORTED_PAGE;
        return Ok(json!({ "data": slice_page(&list, f.offset), "total": list.len(), "nextOffset": json_number(end), "done": end >= list.len() as f64, "note": "최근 회차 업데이트 목록에 필터를 적용했습니다." }));
    }
    let sort = match f.sort.as_str() {
        "popular" => Some("popularity_desc"),
        "year" => Some("year_desc"),
        "score" => Some("score_desc"),
        _ => None,
    };
    let offset_text = js_number_format(f.offset);
    let q = {
        let mut s = url::form_urlencoded::Serializer::new(String::new());
        s.append_pair("limit", "36");
        s.append_pair("offset", &offset_text);
        for (key, value) in [("genre", &f.genre), ("format", &f.format), ("year", &f.year), ("season", &f.season)] {
            if !value.is_empty() {
                s.append_pair(key, value);
            }
        }
        for (key, value) in &f.extras {
            s.append_pair(key, value);
        }
        if let Some(sort) = sort {
            s.append_pair("sort", sort);
        }
        s.finish()
    };
    let root = fetch_json(app, &format!("{WEB}/api/v1/search?{q}"), &format!("{WEB}/search")).await?;
    let data = items(&root);
    let total = js_number(root.get("total"));
    let end = f.offset + data.len() as f64;
    let done = data.is_empty() || if total.is_finite() { end >= total } else { data.len() < 36 };
    Ok(json!({ "data": data, "total": if total.is_finite() { json_number(total) } else { Value::Null }, "nextOffset": json_number(end), "done": done }))
}

// ------------------------------------------------------------------------------------------------------ 방영표

pub async fn schedule_items(app: &Arc<App>, date: &str, monday: &str) -> Result<Vec<Value>, String> {
    let root = week_kept(app, format!("reanime:week:{monday}"), |app| async move {
        fetch_json(&app, &format!("{WEB}/api/v1/schedule?tz=Asia%2FSeoul&week=0"), &format!("{WEB}/schedule")).await
    })
    .await?;
    let schedule = root.get("schedule").and_then(Value::as_array).ok_or("리애니 방영표를 읽지 못했습니다.")?;
    let group = schedule.iter().find(|g| g.get("date") == Some(&json!(date)));
    let episodes = group.and_then(|g| g.get("episodes")).and_then(Value::as_array).ok_or("리애니 방영표의 날짜가 일치하지 않습니다.")?;
    let rows: Vec<Value> = episodes.iter().filter(|raw| raw.get("anime_id").is_some_and(truthy) && parse_date(&raw.get("episode_date").map(js_text).unwrap_or_default()).is_some()).cloned().collect();
    Ok(one_per_episode(rows, "anime_id", "air_type")
        .into_iter()
        .filter_map(|(id, raw, dub)| {
            let anime = items(&json!([raw.clone()])).into_iter().next()?;
            Some(schedule_entry_with(anime, vec![
                ("id", Some(json!(id))),
                ("time", Some(json!(super::korea_time(raw.get("episode_date"))))),
                ("episode", raw.get("episode_number").cloned()),
                ("track", raw.get("air_type").cloned()),
                ("dub", Some(json!(dub))),
                ("airingStatus", raw.get("airing_status").cloned()),
            ]))
        })
        .collect())
}

// ------------------------------------------------------------------------------------------------------- detail

/// decodeJsString: a JS string literal's inside as text.
fn decode_js(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    match serde_json::from_str::<String>(&format!("\"{value}\"")) {
        Ok(s) => super::super::meta::titles::js_trim(&s).to_string(),
        Err(_) => super::super::meta::titles::js_trim(&value.replace("\\\"", "\"").replace("\\\\", "\\").replace("\\/", "/")).to_string(),
    }
}

fn date_of(year: f64, month: f64, day: f64) -> String {
    let ok = |n: f64| n != 0.0 && !n.is_nan();
    if ok(year) && ok(month) && ok(day) {
        format!("{}-{:0>2}-{:0>2}", js_number_format(year), js_number_format(month), js_number_format(day))
    } else {
        String::new()
    }
}

/// reanimeDate
fn reanime_date(value: Option<&Value>) -> String {
    date_of(js_number(get(value, "year")), js_number(get(value, "month")), js_number(get(value, "day")))
}

fn image_of(anime: &Map<String, Value>) -> Value {
    or(&[anime.get("images").and_then(|i| i.get("webp")).and_then(|w| w.get("large_image_url"))]).cloned().unwrap_or(json!(""))
}

/// Strips a description's markup.
fn description(text: &str) -> String {
    static BR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<br[\s\u{feff}]*/?>").unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
    let t = BR.replace_all(text, "\n");
    super::super::meta::titles::js_trim(&TAG.replace_all(&t, "")).to_string()
}

fn related(list: Option<&Value>, own: Option<&Value>) -> Value {
    let mut seen = HashSet::new();
    Value::Array(
        list.and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let slug = super::super::meta::titles::js_trim(&or(&[item.get("anime_id")]).map(js_text).unwrap_or_default()).to_string();
                if slug.is_empty() || own == Some(&json!(slug)) {
                    return None;
                }
                let t = item.get("title");
                let (english, native, romaji) = (or(&[get(t, "english")]).cloned().unwrap_or(json!("")), or(&[get(t, "native")]).cloned().unwrap_or(json!("")), or(&[get(t, "romaji")]).cloned().unwrap_or(json!("")));
                let cover = item.get("cover_image");
                let poster = or(&[get(cover, "extra_large"), get(cover, "large")]).cloned().unwrap_or(json!(""));
                let title = or_last(&[Some(&english), Some(&romaji), Some(&native)]).unwrap_or(json!(""));
                Some(json!({
                    "provider": "reanime", "id": slug, "mal_id": format!("reanime:{slug}"), "title": title, "title_english": "", "title_japanese": native, "romaji": romaji,
                    "images": { "webp": { "large_image_url": poster } }, "type": or(&[item.get("format")]).cloned().unwrap_or(json!("")),
                    "relationType": or(&[item.get("relation_type")]).cloned().unwrap_or(json!("")), "season": or(&[item.get("season")]).cloned().unwrap_or(json!("")),
                    "year": or(&[item.get("season_year")]).cloned().unwrap_or(json!("")), "url": format!("{ID}/anime/{slug}"),
                }))
            })
            .filter(|item| seen.insert(item["id"].to_string()))
            .collect(),
    )
}

fn set(map: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(v) = value {
        map.insert(key.into(), v);
    }
}

/// reanimeMediaFromJson
fn from_json(root: &Value, original: &Map<String, Value>) -> Map<String, Value> {
    let t = root.get("title");
    let (start, end) = (reanime_date(root.get("start_date")), reanime_date(root.get("end_date")));
    let desc = description(&root.get("description").map(text).unwrap_or_default());
    let mut out = original.clone();
    set(&mut out, "title", or_last(&[original.get("title"), get(t, "english"), get(t, "romaji"), get(t, "native")]));
    out.insert("title_japanese".into(), or(&[get(t, "native"), original.get("title_japanese")]).cloned().unwrap_or(json!("")));
    out.insert("romaji".into(), or(&[get(t, "romaji")]).cloned().unwrap_or(json!("")));
    out.insert("english".into(), or(&[get(t, "english")]).cloned().unwrap_or(json!("")));
    set(&mut out, "synopsis", if desc.is_empty() { original.get("synopsis").cloned() } else { Some(json!(desc)) });
    out.insert("images".into(), json!({ "webp": { "large_image_url": or(&[get(root.get("cover_image"), "extra_large")]).cloned().unwrap_or_else(|| image_of(original)) } }));
    let genres = root.get("genres").filter(|g| truthy(g)).and_then(Value::as_array).filter(|g| !g.is_empty());
    set(&mut out, "genres", match genres {
        Some(g) => Some(json!(g.iter().map(|n| json!({ "name": js_text(n) })).collect::<Vec<_>>())),
        None => original.get("genres").cloned(),
    });
    let studios: Vec<Value> = root.get("studios").and_then(Value::as_array).into_iter().flatten().map(|x| json!({ "name": or(&[x.get("name")]).map(js_text).unwrap_or_default() })).filter(|x| x["name"] != "").collect();
    out.insert("studios".into(), json!(studios));
    let synonyms: Vec<String> = root.get("synonyms").and_then(Value::as_array).into_iter().flatten().filter(|v| truthy(v)).map(js_text).collect();
    out.insert("synonyms".into(), json!(synonyms.join(", ")));
    set(&mut out, "type", or_last(&[root.get("format"), original.get("type")]));
    let start_year: String = start.chars().take(4).collect();
    let start_year_value = json!(start_year);
    set(&mut out, "year", or_last(&[root.get("season_year"), Some(&start_year_value), original.get("year")]));
    set(&mut out, "status", or_last(&[root.get("status"), original.get("status")]));
    out.insert("season".into(), or(&[root.get("season")]).cloned().unwrap_or(json!("")));
    out.insert("source".into(), or(&[root.get("source")]).cloned().unwrap_or(json!("")));
    out.insert("aired".into(), json!(if !start.is_empty() && !end.is_empty() { format!("{start} ~ {end}") } else { start.clone() }));
    let score = js_number(root.get("average_score"));
    set(&mut out, "score", if score != 0.0 && !score.is_nan() { Some(json_number(score / 10.0)) } else { original.get("score").cloned() });
    out.insert("anilistId".into(), or_number(root.get("anilist_id"), original.get("anilistId")));
    out.insert("malId".into(), or_number(root.get("mal_id"), original.get("malId")));
    let total = js_number(root.get("episodes_total"));
    let total_ok = total != 0.0 && !total.is_nan();
    set(&mut out, "episodes", if total_ok { Some(json_number(total)) } else { original.get("episodes").cloned() });
    out.insert("totalEpisodes".into(), if total_ok { json_number(total) } else { or(&[original.get("totalEpisodes")]).cloned().unwrap_or(Value::Null) });
    let pick = |key: &str| root.get(key).filter(|v| !v.is_null()).or(original.get(key));
    let or0 = |v: Option<&Value>| { let n = js_number(v); if n.is_nan() { 0.0 } else { n } };
    out.insert("availableEpisodes".into(), json_number(super::js_max([or0(pick("subbed")), or0(pick("dubbed"))])));
    for key in ["subbed", "dubbed"] {
        set(&mut out, key, match root.get(key) {
            None | Some(Value::Null) => original.get(key).cloned(),
            v => Some(json_number(js_number(v))),
        });
    }
    out.insert("related".into(), related(root.get("relations"), original.get("id")));
    out
}

/// Number(a)||b||null
fn or_number(first: Option<&Value>, second: Option<&Value>) -> Value {
    let n = js_number(first);
    if n != 0.0 && !n.is_nan() { json_number(n) } else { or(&[second]).cloned().unwrap_or(Value::Null) }
}

/// reanimeMediaFromHtml: the series page's SSR payload (a JS object literal).
fn from_html(html: &str, original: &Map<String, Value>) -> Map<String, Value> {
    static START_DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"start_date:\{day:([0-9]+),month:([0-9]+),year:([0-9]+)").unwrap());
    static END_DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"end_date:\{day:([0-9]+),month:([0-9]+),year:([0-9]+)").unwrap());
    static DESC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"description:"((?:\\.|[^"])*)""#).unwrap());
    static GENRES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"genres:\[([^\]]*)\]").unwrap());
    static GENRE_ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""((?:\\.|[^"])*)""#).unwrap());
    static STUDIOS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"studios:\[([^\]]*)\]").unwrap());
    static STUDIO_ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"name:"((?:\\.|[^"])*)""#).unwrap());
    static TITLE_NATIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"title:\{[^}]*native:"((?:\\.|[^"])*)""#).unwrap());
    static TITLE_ROMAJI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"title:\{[^}]*romaji:"((?:\\.|[^"])*)""#).unwrap());
    static TITLE_ENGLISH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"title:\{[^}]*english:"((?:\\.|[^"])*)""#).unwrap());
    static FORMAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"format:"([^"]+)""#).unwrap());
    static STATUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"status:"([^"]+)""#).unwrap());
    static SOURCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"source:"([A-Z_]+)""#).unwrap());
    static SEASON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"season:"([^"]+)""#).unwrap());
    static SEASON_YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"season_year:([0-9]+)").unwrap());
    static ANILIST_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"anilist_id:([0-9]+)").unwrap());
    static MAL_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"mal_id:([0-9]+)").unwrap());
    let anime_start = html.find("anime:{");
    let episodes_start = anime_start.and_then(|a| html[a..].find("},episodes:{").map(|b| a + b));
    let media = match (anime_start, episodes_start) {
        (Some(a), Some(b)) if b > a => &html[a..b],
        _ => html,
    };
    let str_of = |re: &Regex| re.captures(media).map(|c| decode_js(&c[1])).unwrap_or_default();
    let list = |re: &Regex, item: &Regex| -> Vec<String> {
        match re.captures(media) {
            Some(block) => item.captures_iter(&block[1]).map(|m| decode_js(&m[1])).filter(|s| !s.is_empty()).collect(),
            None => vec![],
        }
    };
    let date = |re: &Regex| {
        re.captures(media).map(|m| date_of(js_number(Some(&json!(&m[3]))), js_number(Some(&json!(&m[2]))), js_number(Some(&json!(&m[1]))))).unwrap_or_default()
    };
    let doc = dom::load(html);
    let (start, end) = (date(&START_DATE), date(&END_DATE));
    let desc = description(&str_of(&DESC));
    let genres = list(&GENRES, &GENRE_ITEM);
    let studios = list(&STUDIOS, &STUDIO_ITEM);
    let mut relations = Vec::new();
    if let Some(rel_start) = html.find("relations:[") {
        if let Some(rel_end) = html[rel_start..].find("],requested:").map(|e| rel_start + e).filter(|e| *e > rel_start) {
            static REL: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r#"\{anime_id:"([^"]+)",cover_image:\{[^}]*extra_large:"([^"]+)"[^}]*\},format:"([^"]*)",relation_type:"([^"]*)",season:"([^"]*)",season_year:([0-9]+),title:\{english:"([^"]*)",native:"([^"]*)",romaji:"([^"]*)""#).unwrap()
            });
            for m in REL.captures_iter(&html[rel_start..rel_end]) {
                relations.push(json!({
                    "anime_id": decode_js(&m[1]), "cover_image": { "extra_large": decode_js(&m[2]) }, "format": &m[3], "relation_type": &m[4], "season": &m[5],
                    "season_year": json_number(js_number(Some(&json!(&m[6])))), "title": { "english": decode_js(&m[7]), "native": decode_js(&m[8]), "romaji": decode_js(&m[9]) },
                }));
            }
        }
    }
    let mut out = original.clone();
    let h1 = super::super::meta::titles::js_trim(&dom::text_of(dom::first(&doc, "h1"))).to_string();
    set(&mut out, "title", if h1.is_empty() { original.get("title").cloned() } else { Some(json!(h1)) });
    let native = str_of(&TITLE_NATIVE);
    out.insert("title_japanese".into(), if native.is_empty() { or(&[original.get("title_japanese")]).cloned().unwrap_or(json!("")) } else { json!(native) });
    out.insert("romaji".into(), json!(str_of(&TITLE_ROMAJI)));
    out.insert("english".into(), json!(str_of(&TITLE_ENGLISH)));
    let meta = dom::attr_of(dom::first(&doc, "meta[name=description]"), "content").filter(|s| !s.is_empty()).map(|s| json!(s));
    set(&mut out, "synopsis", if !desc.is_empty() { Some(json!(desc)) } else { meta.or_else(|| original.get("synopsis").cloned()) });
    let og = dom::attr_of(dom::first(&doc, r#"meta[property="og:image"]"#), "content").filter(|s| !s.is_empty()).map(|s| json!(s));
    out.insert("images".into(), json!({ "webp": { "large_image_url": og.unwrap_or_else(|| image_of(original)) } }));
    set(&mut out, "genres", if genres.is_empty() { original.get("genres").cloned() } else { Some(json!(genres.iter().map(|n| json!({ "name": n })).collect::<Vec<_>>())) });
    out.insert("studios".into(), json!(studios.iter().map(|n| json!({ "name": n })).collect::<Vec<_>>()));
    let or_str = |s: String, key: &str| if s.is_empty() { original.get(key).cloned() } else { Some(json!(s)) };
    set(&mut out, "type", or_str(str_of(&FORMAT), "type"));
    set(&mut out, "status", or_str(str_of(&STATUS), "status"));
    out.insert("source".into(), json!(str_of(&SOURCE)));
    out.insert("season".into(), json!(str_of(&SEASON)));
    let season_year = SEASON_YEAR.captures(media).map(|c| c[1].to_string()).unwrap_or_default();
    let start_year: String = start.chars().take(4).collect();
    set(&mut out, "year", if !season_year.is_empty() { Some(json!(season_year)) } else if !start_year.is_empty() { Some(json!(start_year)) } else { original.get("year").cloned() });
    out.insert("aired".into(), json!(if !start.is_empty() && !end.is_empty() { format!("{start} ~ {end}") } else { start.clone() }));
    let id_of = |re: &Regex| re.captures(media).map(|c| json!(c[1].to_string()));
    out.insert("anilistId".into(), or_number(id_of(&ANILIST_ID).as_ref(), original.get("anilistId")));
    out.insert("malId".into(), or_number(id_of(&MAL_ID).as_ref(), original.get("malId")));
    out.insert("related".into(), related(Some(&Value::Array(relations)), original.get("id")));
    out
}

fn episode(raw: &Value, anime: &Map<String, Value>) -> Option<Map<String, Value>> {
    let number = js_number(raw.get("episode_number"));
    if !number.is_finite() || number <= 0.0 {
        return None;
    }
    let n = js_number_format(number);
    let title = super::super::meta::titles::js_trim(&raw.get("title").map(text).unwrap_or_default()).to_string();
    json!({
        "name": n, "number": json_number(number), "url": format!("{ID}/watch/{}?ep={n}", enc(&js_string(anime.get("id")))), "dub": false, "provider": "reanime",
        "anilistId": or(&[anime.get("anilistId")]).cloned().unwrap_or(Value::Null), "malId": or(&[anime.get("malId")]).cloned().unwrap_or(Value::Null),
        "title": if title.is_empty() { format!("Episode {n}") } else { title },
        "nativeTitle": super::super::meta::titles::js_trim(&raw.get("title_japanese").map(text).unwrap_or_default()),
        "airedDate": raw.get("aired").map(text).unwrap_or_default(),
        "isFiller": raw.get("is_filler") == Some(&json!(true)), "isRecap": raw.get("is_recap") == Some(&json!(true)),
        "playable": raw.get("playable") != Some(&json!(false)), "subbed": raw.get("subbed") == Some(&json!(true)), "dubbed": raw.get("dubbed") == Some(&json!(true)),
        "thumbnail": raw.get("thumbnail").map(text).unwrap_or_default(),
    })
    .as_object()
    .cloned()
}

fn ssr_field_re(key: &str) -> Regex {
    Regex::new(&format!(r#"[{{,]{key}:("(?:\\.|[^"])*"|true|false|[0-9]+)"#)).unwrap()
}

/// reanimeSsrEpisodes: the series page's first episode page.
fn ssr_episodes(html: &str, anime: &Map<String, Value>) -> Vec<Map<String, Value>> {
    static ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\{aired:"((?:\\.|[^"])*)",[^{}]*?\}"#).unwrap());
    static EPISODE_NUMBER: LazyLock<Regex> = LazyLock::new(|| ssr_field_re("episode_number"));
    static TITLE: LazyLock<Regex> = LazyLock::new(|| ssr_field_re("title"));
    static TITLE_JAPANESE: LazyLock<Regex> = LazyLock::new(|| ssr_field_re("title_japanese"));
    static AIRED: LazyLock<Regex> = LazyLock::new(|| ssr_field_re("aired"));
    static IS_FILLER: LazyLock<Regex> = LazyLock::new(|| ssr_field_re("is_filler"));
    static IS_RECAP: LazyLock<Regex> = LazyLock::new(|| ssr_field_re("is_recap"));
    static PLAYABLE: LazyLock<Regex> = LazyLock::new(|| ssr_field_re("playable"));
    static SUBBED: LazyLock<Regex> = LazyLock::new(|| ssr_field_re("subbed"));
    static DUBBED: LazyLock<Regex> = LazyLock::new(|| ssr_field_re("dubbed"));
    static THUMBNAIL: LazyLock<Regex> = LazyLock::new(|| ssr_field_re("thumbnail"));
    let Some(start) = html.find("episodes:{data:[").or_else(|| html.find("episodes: {data:[")) else { return vec![] };
    let Some(data_start) = html[start..].find('[').map(|i| start + i) else { return vec![] };
    let Some(data_end) = html[data_start..].find("],limit:").map(|i| data_start + i).filter(|e| *e > data_start) else { return vec![] };
    let payload = &html[data_start + 1..data_end];
    ITEM.find_iter(payload)
        .filter_map(|m| {
            let body = m.as_str();
            let field = |re: &Regex| re.captures(body).map(|c| c[1].to_string());
            let text_of = |re: &Regex| field(re).filter(|v| v.starts_with('"')).map(|v| decode_js(&v[1..v.len() - 1])).unwrap_or_default();
            let flag = |re: &Regex| field(re).as_deref() == Some("true");
            let raw = json!({
                "episode_number": json_number(js_number(field(&EPISODE_NUMBER).map(Value::String).as_ref())), "title": text_of(&TITLE), "title_japanese": text_of(&TITLE_JAPANESE),
                "aired": text_of(&AIRED), "is_filler": flag(&IS_FILLER), "is_recap": flag(&IS_RECAP), "playable": field(&PLAYABLE).as_deref() != Some("false"),
                "subbed": flag(&SUBBED), "dubbed": flag(&DUBBED), "thumbnail": text_of(&THUMBNAIL),
            });
            episode(&raw, anime)
        })
        .collect()
}

/// One per number (the last of a number at the first one's place), in number order.
fn by_number(list: Vec<Map<String, Value>>) -> Vec<Value> {
    let mut map: indexmap::IndexMap<String, Map<String, Value>> = indexmap::IndexMap::new();
    for ep in list {
        map.insert(key_of(ep.get("number")), ep);
    }
    let mut out: Vec<Map<String, Value>> = map.into_values().collect();
    out.sort_by(|a, b| by(js_number(a.get("number")) - js_number(b.get("number"))));
    out.into_iter().map(Value::Object).collect()
}

/// providerDetail for RE:Anime: the series and episode routes together, the page only when one fails.
pub async fn detail(app: &Arc<App>, anime: Map<String, Value>) -> Answer {
    let id = enc(&js_string(anime.get("id")));
    let url = anime.get("url").map(text).unwrap_or_default();
    let referer = (!url.is_empty()).then(|| url.clone());
    let listed = {
        let (app, address, referer) = (app.clone(), format!("{WEB}/api/v1/anime/{id}/episodes?limit=2000"), referer.clone());
        tokio::spawn(async move { provider_fetch(&app, &address, true, referer.as_deref()).await })
    };
    let page_cell: tokio::sync::OnceCell<Result<String, String>> = tokio::sync::OnceCell::new();
    let page = || async {
        page_cell
            .get_or_init(|| async { provider_fetch(app, &anime.get("url").map(js_text).unwrap_or_default(), false, Some(&format!("{WEB}/"))).await.map(|v| js_text(&v)) })
            .await
            .clone()
    };
    let root = provider_fetch(app, &format!("{WEB}/api/v1/anime/{id}"), true, referer.as_deref()).await;
    let detail = match root {
        Ok(root) if root.is_object() && root.get("anime_id").is_some_and(truthy) => from_json(&root, &anime),
        _ => from_html(&page().await?, &anime),
    };
    // Episodes: the episode route, else the page's payload, else its links (or the first watch page's), filled up to the count.
    let listed = listed.await.unwrap_or_else(|e| Err(e.to_string()));
    let from_route: Vec<Map<String, Value>> = match &listed {
        Ok(root) => root.get("data").and_then(Value::as_array).into_iter().flatten().filter_map(|raw| episode(raw, &detail)).collect(),
        Err(_) => vec![],
    };
    let episodes = if !from_route.is_empty() {
        by_number(from_route)
    } else {
        let html = page().await.unwrap_or_default();
        let ssr = ssr_episodes(&html, &detail);
        if !ssr.is_empty() {
            by_number(ssr)
        } else {
            let mut episodes = super::animenosub::provider_episodes(&html, "reanime", &detail);
            if episodes.is_empty() {
                let watch = format!("{WEB}/watch/{id}?ep=1");
                if let Ok(page) = provider_fetch(app, &watch, false, referer.as_deref()).await {
                    episodes = super::animenosub::provider_episodes(&js_text(&page), "reanime", &detail);
                }
            }
            let highest = episodes.iter().fold(0.0f64, |m, e| { let n = number_or(e.get("number"), 0.0); if m.is_nan() || n.is_nan() { f64::NAN } else { m.max(n) } });
            let count = super::js_max([js_number(Some(or(&[detail.get("subbed")]).unwrap_or(&json!(0)))), js_number(Some(or(&[detail.get("episodes")]).unwrap_or(&json!(0)))), highest]).min(5000.0);
            if count == 0.0 || count.is_nan() {
                episodes.into_iter().map(Value::Object).collect()
            } else {
                let mut map: indexmap::IndexMap<String, Map<String, Value>> = episodes.into_iter().map(|e| (js_number_format(js_number(e.get("number"))), e)).collect();
                let mut n = 1.0;
                while n <= count {
                    let key = js_number_format(n);
                    if !map.contains_key(&key) {
                        let ep = json!({ "name": key, "number": json_number(n), "url": format!("{ID}/watch/{id}?ep={key}"), "dub": false, "provider": "reanime", "anilistId": or(&[detail.get("anilistId")]).cloned().unwrap_or(Value::Null) });
                        map.insert(key, ep.as_object().cloned().unwrap_or_default());
                    }
                    n += 1.0;
                }
                let mut out: Vec<Map<String, Value>> = map.into_values().collect();
                out.sort_by(|a, b| by(js_number(a.get("number")) - js_number(b.get("number"))));
                out.into_iter().map(Value::Object).collect()
            }
        }
    };
    Ok(json!({ "data": detail, "episodes": episodes, "unavailable": false }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn works() {
        let list = items(&json!({ "results": [
            { "anime": { "title": { "english": "Frieren", "romaji": "Sousou" }, "anime_id": "/frieren/", "cover_image": { "large": "c.jpg" }, "genres": ["Drama", { "name": "Fantasy" }, ""], "subbed": "12", "average_score": 91, "anilist_id": 154587 } },
            { "title": "No Slug Show!", "image": 5 },
            { "title": "" },
        ] }));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["id"], json!("frieren"));
        assert_eq!(list[0]["score"], json!(9.1));
        assert_eq!(list[0]["episodes"], json!(12));
        assert_eq!(list[0]["genres"], json!([{ "name": "Drama" }, { "name": "Fantasy" }]));
        assert_eq!(list[1]["id"], json!("no-slug-show"));
        assert_eq!(list[1]["images"]["webp"]["large_image_url"], json!(""));
        let values = json!([{ "latestAired": 1 }, [2], { "title": 3, "when": 4 }, "T", ["Date", "2026-01-01"]]);
        assert_eq!(decode(values.as_array().unwrap(), &json!(0), 0), Some(json!({ "latestAired": [{ "title": "T", "when": "2026-01-01" }] })));
        assert_eq!(decode_js(r#"a\"bA"#), "a\"bA");
    }

    #[test]
    fn ssr_episodes_reads_fields() {
        let html = concat!(
            r#"<html><script>episodes:{data:["#,
            r#"{aired:"2024-04-05",dubbed:false,episode_number:1,is_filler:false,is_recap:false,playable:true,subbed:true,thumbnail:"https://img/1.jpg",title:"Pilot \"One\"",title_japanese:"第1話"},"#,
            r#"{aired:"2024-04-12",dubbed:true,episode_number:2,is_filler:true,is_recap:true,playable:false,subbed:false,thumbnail:"https://img/2.jpg",title:"",title_japanese:"第2話 \"特別\""}"#,
            r#"],limit:100}</script></html>"#
        );
        let anime = json!({ "id": "test-show", "anilistId": 154587, "malId": 52991 }).as_object().unwrap().clone();
        let eps = ssr_episodes(html, &anime);
        assert_eq!(eps.len(), 2);
        assert_eq!(
            Value::Object(eps[0].clone()),
            json!({
                "name": "1",
                "number": 1,
                "url": "https://reanime.to/watch/test-show?ep=1",
                "dub": false,
                "provider": "reanime",
                "anilistId": 154587,
                "malId": 52991,
                "title": "Pilot \"One\"",
                "nativeTitle": "第1話",
                "airedDate": "2024-04-05",
                "isFiller": false,
                "isRecap": false,
                "playable": true,
                "subbed": true,
                "dubbed": false,
                "thumbnail": "https://img/1.jpg"
            })
        );
        assert_eq!(
            Value::Object(eps[1].clone()),
            json!({
                "name": "2",
                "number": 2,
                "url": "https://reanime.to/watch/test-show?ep=2",
                "dub": false,
                "provider": "reanime",
                "anilistId": 154587,
                "malId": 52991,
                "title": "Episode 2",
                "nativeTitle": "第2話 \"特別\"",
                "airedDate": "2024-04-12",
                "isFiller": true,
                "isRecap": true,
                "playable": false,
                "subbed": false,
                "dubbed": true,
                "thumbnail": "https://img/2.jpg"
            })
        );
    }

    #[test]
    fn from_html_reads_media() {
        let html = concat!(
            r#"<html><head><meta name="description" content="Meta desc"><meta property="og:image" content="https://img/og.webp"></head>"#,
            r#"<body><h1>  Frieren  </h1><script>anime:{"#,
            r#"anilist_id:154587,mal_id:52991,"#,
            r#"description:"Journey \"begins\"<br>with friends","#,
            r#"start_date:{day:29,month:9,year:2023},end_date:{day:22,month:3,year:2024},"#,
            r#"format:"TV",status:"FINISHED",source:"MANGA",season:"FALL",season_year:2023,"#,
            r#"genres:["Adventure","Drama \"Epic\""],"#,
            r#"studios:[{id:1,name:"Madhouse"},{id:2,name:"Studio \"B\""}],"#,
            r#"title:{english:"Frieren \"EN\"",native:"葬送のフリーレン",romaji:"Sousou no Frieren"}"#,
            r#"},episodes:{data:[]},relations:["#,
            r#"{anime_id:"frieren-ova",cover_image:{extra_large:"https://img/rel.jpg"},format:"OVA",relation_type:"SIDE_STORY",season:"SPRING",season_year:2024,title:{english:"Frieren OVA",native:"特別編",romaji:"Sousou OVA"}}"#,
            r#"],requested:true</script></body></html>"#
        );
        let original = json!({ "id": "frieren", "title": "Orig" }).as_object().unwrap().clone();
        let out = from_html(html, &original);
        assert_eq!(out["title"], json!("Frieren"));
        assert_eq!(out["title_japanese"], json!("葬送のフリーレン"));
        assert_eq!(out["romaji"], json!("Sousou no Frieren"));
        assert_eq!(out["english"], json!("Frieren \"EN\""));
        assert_eq!(out["synopsis"], json!("Journey \"begins\"\nwith friends"));
        assert_eq!(out["images"], json!({ "webp": { "large_image_url": "https://img/og.webp" } }));
        assert_eq!(out["genres"], json!([{ "name": "Adventure" }, { "name": "Drama \"Epic\"" }]));
        assert_eq!(out["studios"], json!([{ "name": "Madhouse" }, { "name": "Studio \"B\"" }]));
        assert_eq!(out["type"], json!("TV"));
        assert_eq!(out["status"], json!("FINISHED"));
        assert_eq!(out["source"], json!("MANGA"));
        assert_eq!(out["season"], json!("FALL"));
        assert_eq!(out["year"], json!("2023"));
        assert_eq!(out["aired"], json!("2023-09-29 ~ 2024-03-22"));
        assert_eq!(out["anilistId"], json!(154587));
        assert_eq!(out["malId"], json!(52991));
        assert_eq!(
            out["related"],
            json!([{
                "provider": "reanime",
                "id": "frieren-ova",
                "mal_id": "reanime:frieren-ova",
                "title": "Frieren OVA",
                "title_english": "",
                "title_japanese": "特別編",
                "romaji": "Sousou OVA",
                "images": { "webp": { "large_image_url": "https://img/rel.jpg" } },
                "type": "OVA",
                "relationType": "SIDE_STORY",
                "season": "SPRING",
                "year": 2024,
                "url": "https://reanime.to/anime/frieren-ova"
            }])
        );
    }
}
