//! 애니24 (main.cjs' ohli* functions, and its parts of catalog-browser.cjs, catalog-updates.cjs and the home rails): a
//! Korean site whose videos mostly have the Korean subtitle burned in. A Laravel + Inertia app: each page carries what
//! it shows as JSON (<script data-page="app">), read here rather than its markup. Boards: /방영중 (every airing show),
//! /완결 and /극장판 (24 a page, ?page=N, ?keyword=). A series is /c/<title>, an episode /e/<title N화>.
//! Pages are fetched as Node fetched them (net.fetch: the app's OkHttp, past Korean SNI blocking). The addresses the app
//! keeps (내 목록, 시청 기록, downloads) stay on ani.ohli24.com; live() turns one into the site's address of now.
//! Playing an episode (provider:resolve / prepare) and its subtitles are still Node's.

use super::{episode_label_info, kept, local_now, net_fetch, number_titled_in, parse_date, iso_day, schedule_entry, search_ignoring_spaces, space_key, Keep, LOCAL_OFFSET_MS};
use crate::files::encode_component;
use crate::ipc::meta::titles::{compare_key, has_hangul, js_trim, work_key};
use crate::ipc::{js_number, js_number_format, js_string, json_number, text, truthy, Answer};
use crate::server::App;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

pub const WEB: &str = "https://a101.ohli24.com";
const ID: &str = "https://ani.ohli24.com";
const SORTED_PAGE: f64 = 36.0;
const ANILIST_QUERY: &str = "query($search:String){Page(perPage:10){media(search:$search,type:ANIME){id idMal seasonYear startDate{year} title{native}}}}";
const ORDERS: [(&str, &str); 6] = [("update-desc", "업데이트 최신순"), ("update-asc", "업데이트 오래된순"), ("release-desc", "공개일 최신순"), ("release-asc", "공개일 오래된순"), ("rating-desc", "별점 높은순"), ("title-asc", "제목 가나다순")];
const FACETS_NOTE: &str = "장르·연도·연대·방영 상태·요일·정렬을 선택할 수 있습니다. 요일은 방영 중 작품에 적용합니다. 분기 정보는 제공하지 않습니다.";

/// What 애니24 keeps between calls.
#[derive(Default)]
pub struct State {
    /// 별점 순위 (an hour).
    popular: Keep,
    /// AniList ids by original title and year (the session; a failed lookup is not kept).
    anilist: Keep,
    /// Home rails (ten minutes).
    home: Keep,
    /// 업데이트순 pages (five minutes).
    updates: Keep,
    /// 상세 필터 (ten minutes).
    facets: Keep,
    /// The works of a weekday, for 상세 필터 (five minutes).
    weekday: Keep,
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let arg = |i: usize| args.get(i);
    let ohli = arg(0).and_then(Value::as_str) == Some("ohli24");
    let named = arg(0).map(text).as_deref() == Some("ohli24");
    Some(match channel {
        "provider:season" | "provider:airing" if ohli => home(app, channel == "provider:season").await,
        "provider:catalog" if ohli => catalog(app, arg(1), arg(2), arg(3)).await,
        "provider:detail" if arg(0).and_then(|a| a.get("provider")).and_then(Value::as_str) == Some("ohli24") => {
            detail(app, arg(0).and_then(Value::as_object).cloned().unwrap_or_default()).await
        }
        "catalog:updates" if named => updates(app, arg(1)).await,
        "catalog:facets" if named => facets(app).await,
        "catalog:browse" if named => browse(app, arg(1).filter(|r| truthy(r)).and_then(Value::as_object).cloned().unwrap_or_default()).await,
        _ => return None,
    })
}

// ----------------------------------------------------------------------------------------------------- pages

/// ohliLive: an address of the site (any of its hosts) at the host of now.
pub(crate) fn live(url: &str) -> String {
    static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^https?://(?:(?:ani|www|a[0-9]+)\.)?ohli24\.com").unwrap());
    if let Some(m) = HOST.find(url) {
        let rest = &url[m.end()..];
        if rest.is_empty() || rest.starts_with(['/', '?', '#']) {
            return format!("{WEB}{rest}");
        }
    }
    url.to_string()
}

/// ohliFetch: 30 s, as a browser asks (LILAC_OHLI24_WEB: a stand-in site for tests).
pub(crate) async fn fetch(app: &App, url: &str) -> Result<String, String> {
    let target = live(url);
    let headers = [
        ("User-Agent", crate::ipc::downloads::transfer::USER_AGENT.to_string()),
        ("Accept", "text/html,application/xhtml+xml".to_string()),
        ("Accept-Language", "ko-KR,ko;q=0.9".to_string()),
        ("Referer", format!("{WEB}/")),
    ];
    let page = net_fetch(app, &target, &headers, Duration::from_secs(30)).await?;
    if !page.ok() {
        return Err(format!("애니24 HTTP {}", page.status));
    }
    Ok(page.text())
}

/// ohliPage: the page's own data (Inertia's props).
pub(crate) async fn page(app: &App, url: &str) -> Result<Value, String> {
    static DATA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?s)<script data-page="app" type="application/json">(.*?)</script>"#).unwrap());
    let html = fetch(app, url).await?;
    let json = DATA.captures(&html).map(|c| c[1].to_string()).filter(|j| !j.is_empty()).ok_or("애니24 페이지를 읽지 못했습니다.")?;
    let root: Value = serde_json::from_str(&json).map_err(|e| super::linkkf::json_error(json.as_bytes(), &e))?;
    if root.is_null() {
        return Err("Cannot read properties of null (reading 'props')".into());
    }
    Ok(root.get("props").filter(|p| truthy(p)).cloned().unwrap_or_else(|| json!({})))
}

/// ohliPath: an address the app keeps.
fn path(parts: &[&str]) -> String {
    format!("{ID}/{}", parts.iter().map(|part| encode_component(part)).collect::<Vec<_>>().join("/"))
}

/// A query string as URLSearchParams writes it.
fn query(pairs: &[(&str, &str)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in pairs {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

/// String(a||b||…||'')
fn first(values: &[Option<&Value>]) -> String {
    values.iter().flatten().find(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default()
}

/// Number(value)||fallback
fn number_or(value: Option<&Value>, fallback: f64) -> f64 {
    let n = js_number(value);
    if n == 0.0 || n.is_nan() { fallback } else { n }
}

fn number_or_null(n: f64) -> Value {
    if n == 0.0 || n.is_nan() { Value::Null } else { json_number(n) }
}

/// ohliText: a description's markup as lines of text.
fn plain(html: &str) -> String {
    static BR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<br[\s\u{feff}]*/?>").unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
    let text = BR.replace_all(html, "\n");
    let text = TAG.replace_all(&text, "");
    let text = text.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&");
    text.split('\n').map(js_trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n")
}

/// ohliInfo: a series' info rows (원제, 장르, 방영일, …).
fn info(item: Option<&Value>) -> Map<String, Value> {
    let mut map = Map::new();
    if let Some(rows) = item.and_then(|i| i.get("metadata")).and_then(|m| m.get("info_rows")).and_then(Value::as_array) {
        for row in rows {
            map.insert(js_string(row.get(0)), row.get(1).cloned().unwrap_or(Value::Null));
        }
    }
    map
}

/// ohliDay: the day in Korea of a time the site writes.
fn day(value: Option<&Value>) -> String {
    parse_date(&value.map(text).unwrap_or_default()).map(|time| iso_day(time + LOCAL_OFFSET_MS)).unwrap_or_default()
}

/// ohliAnime: a series as the app lists it, from a series page's comic, a board's card or the airing list's.
pub fn anime(item: &Value) -> Value {
    static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+").unwrap());
    static EPISODES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]+)[\s\u{feff}]*화$").unwrap());
    static MINUTES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]+[\s\u{feff}]*분$").unwrap());
    static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]{4}").unwrap());
    let get = |key: &str| item.get(key);
    let slug = first(&[get("slug"), get("title")]);
    let info = info(Some(item));
    let right = get("main_right").map(text).unwrap_or_default();
    let parse = |digits: Option<&str>| digits.and_then(|d| d.parse::<f64>().ok()).unwrap_or(f64::NAN);
    let count = [
        js_number(get("episodes_count")),
        parse(DIGITS.find(&get("eps").map(text).unwrap_or_default()).map(|m| m.as_str())),
        parse(EPISODES.captures(&right).and_then(|c| c.get(1)).map(|m| m.as_str())),
    ]
    .into_iter()
    .find(|n| *n != 0.0 && !n.is_nan());
    let movie = get("category").and_then(Value::as_str) == Some("극장판") || MINUTES.is_match(&right);
    let names: Vec<String> = match get("genres") {
        Some(Value::Array(list)) => list.iter().map(|g| js_trim(&js_string(Some(g.get("name").filter(|n| !n.is_null()).unwrap_or(g)))).to_string()).collect(),
        _ => get("tags_string").map(text).unwrap_or_default().split(',').map(|name| js_trim(name).to_string()).collect(),
    };
    let genres: Vec<Value> = names.into_iter().filter(|n| !n.is_empty()).map(|name| json!({ "name": name })).collect();
    let total = js_number(get("episode_total"));
    let count_value = count.map_or(Value::Null, json_number);
    let year = YEAR.find(&first(&[info.get("방영일"), info.get("상영일"), get("published_at"), get("main_left")])).map(|m| m.as_str().to_string()).unwrap_or_default();
    let status = if get("category").is_some_and(truthy) { js_string(get("category")) } else if get("eps").is_some_and(truthy) { "방영중".into() } else { String::new() };
    let thumbnail = if get("thumbnail").is_some_and(truthy) { format!("{WEB}/storage/{}", js_string(get("thumbnail"))) } else { String::new() };
    json!({
        "provider": "ohli24", "id": slug, "mal_id": format!("ohli24:{slug}"), "title": get("title").filter(|t| truthy(t)).map_or(slug.clone(), |t| js_string(Some(t))),
        "title_english": "", "title_japanese": first(&[get("original_title"), info.get("원제")]),
        "images": { "webp": { "large_image_url": thumbnail } }, "score": number_or_null(js_number(get("rating"))), "year": year,
        "type": if movie { "Movie" } else { "TV" },
        "episodes": if total != 0.0 && !total.is_nan() { json_number(total) } else { count_value.clone() },
        "availableEpisodes": count_value, "totalEpisodes": number_or_null(total), "status": status,
        "synopsis": plain(&get("description").map(text).unwrap_or_default()), "genres": genres, "studios": [], "url": path(&["c", &slug]),
    })
}

/// ohliBoard: a board's page (완결, 극장판), searched by `keyword`; its cards carry no category, the board names it.
async fn board(app: &App, name: &str, number: f64, keyword: &str) -> Result<(Vec<Value>, bool), String> {
    let address = {
        let number_text = js_number_format(number);
        let mut pairs: Vec<(&str, &str)> = Vec::new();
        if number > 1.0 {
            pairs.push(("page", &number_text));
        }
        if !keyword.is_empty() {
            pairs.push(("keyword", keyword));
        }
        let q = query(&pairs);
        if q.is_empty() { path(&[name]) } else { format!("{}?{q}", path(&[name])) }
    };
    let root = page(app, &address).await?;
    let comics = root.get("comics").filter(|c| truthy(c));
    let data = comics.and_then(|c| c.get("data")).and_then(Value::as_array).map(|list| {
        list.iter()
            .map(|item| {
                let mut merged = Map::new();
                merged.insert("category".into(), json!(name));
                if let Some(fields) = item.as_object() {
                    merged.extend(fields.clone());
                }
                anime(&Value::Object(merged))
            })
            .collect()
    });
    Ok((data.unwrap_or_default(), !comics.and_then(|c| c.get("next_page_url")).is_some_and(truthy)))
}

/// ohliAiring: every airing show (/방영중).
async fn airing(app: &App) -> Result<Vec<Value>, String> {
    let root = page(app, &path(&["방영중"])).await?;
    Ok(root.get("items").and_then(Value::as_array).map(|items| items.iter().map(anime).collect()).unwrap_or_default())
}

/// ohliBrowse: the airing shows first, then the finished ones a page at a time.
async fn listing(app: &App, number: f64) -> Result<(Vec<Value>, bool), String> {
    if number <= 1.0 {
        Ok((airing(app).await?, false))
    } else {
        board(app, "완결", number - 1.0, "").await
    }
}

/// The 별점 높은순 front pages, ranked by how many people rated each show (an hour).
async fn popular(app: &Arc<App>) -> Result<Value, String> {
    kept(app, |a| &a.ipc.sites.ohli24.popular, String::new(), 3_600_000.0, usize::MAX, |app| async move {
        let pages = futures_util::future::join_all((1..=5).map(|n| {
            let app = app.clone();
            async move {
                match page(&app, &format!("{WEB}/?sort=rating-desc&page={n}")).await {
                    Ok(root) => root.get("comics").and_then(|c| c.get("data")).and_then(Value::as_array).cloned().unwrap_or_default(),
                    Err(_) => Vec::new(),
                }
            }
        }))
        .await;
        let mut seen = HashSet::new();
        let mut items: Vec<Value> = pages.into_iter().flatten().filter(|item| seen.insert(item.get("slug").map_or("undefined".into(), |s| s.to_string()))).collect();
        if items.is_empty() {
            return Err("애니24 별점 순위를 불러오지 못했습니다.".into());
        }
        let n = |item: &Value, key: &str| number_or(item.get(key), 0.0);
        items.sort_by(|a, b| (n(b, "rating_count") - n(a, "rating_count")).total_cmp(&0.0).then((n(b, "rating") - n(a, "rating")).total_cmp(&0.0)));
        Ok(Value::Array(items.iter().map(anime).collect()))
    })
    .await
}

/// The finished and movie boards' first page for a keyword (a board that fails is empty).
async fn boards(app: &App, keyword: String) -> Result<Vec<Value>, String> {
    let (finished, movies) = tokio::join!(board(app, "완결", 1.0, &keyword), board(app, "극장판", 1.0, &keyword));
    Ok([finished, movies].into_iter().flat_map(|r| r.map(|(data, _)| data).unwrap_or_default()).collect())
}

/// ohliSearch: the boards search themselves (by pieces when nothing is found as spaced); the airing shows are matched here.
pub(crate) async fn search(app: &App, query: &str) -> Vec<Value> {
    let wanted = space_key(query);
    let (airing, listed) = tokio::join!(airing(app), boards(app, query.to_string()));
    let listed = listed.unwrap_or_default();
    let searched = if listed.is_empty() {
        search_ignoring_spaces(query, |text| boards(app, text), |item| vec![item.get("title").map(text).unwrap_or_default()]).await
    } else {
        listed
    };
    let airing = airing.unwrap_or_default().into_iter().filter(|item| space_key(&item.get("title").map(text).unwrap_or_default()).contains(&wanted));
    let mut seen = HashSet::new();
    airing.chain(searched).filter(|item| seen.insert(item.get("mal_id").map_or("undefined".into(), |v| v.to_string()))).collect()
}

/// ohliAnilist: the AniList entry of a series by its original title, the one of its air year first.
pub(crate) async fn anilist_ids(app: Arc<App>, native: String, year: Option<String>) -> Option<Value> {
    let key = format!("{native}|{}", year.as_deref().unwrap_or("undefined"));
    kept(&app, |a| &a.ipc.sites.ohli24.anilist, key, f64::INFINITY, usize::MAX, move |app| async move {
        let root = crate::ipc::meta::anilist(&app, ANILIST_QUERY, json!({ "search": native })).await.map_err(|e| e.message)?;
        let list = root.get("Page").and_then(|p| p.get("media")).and_then(Value::as_array).cloned().unwrap_or_default();
        let (wanted, wanted_work) = (compare_key(&native), work_key(&native));
        let year = year.as_deref().map_or(f64::NAN, |y| js_number(Some(&json!(y))));
        let title = |item: &Value| item.get("title").and_then(|t| t.get("native")).map(text).unwrap_or_default();
        let same = |item: &&Value| compare_key(&title(item)) == wanted || (!wanted_work.is_empty() && work_key(&title(item)) == wanted_work);
        let in_year = |item: &&Value| {
            let aired = item.get("seasonYear").filter(|v| truthy(v)).or_else(|| item.get("startDate").and_then(|d| d.get("year")));
            year != 0.0 && !year.is_nan() && aired.and_then(Value::as_f64) == Some(year)
        };
        let found = list.iter().find(|item| same(item) && in_year(item)).or_else(|| list.iter().find(same));
        Ok(found.map_or(Value::Null, |item| {
            json!({ "anilistId": item.get("id").cloned().unwrap_or(Value::Null), "malId": item.get("idMal").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null) })
        }))
    })
    .await
    .ok()
    .filter(|ids| !ids.is_null())
}

// ----------------------------------------------------------------------------------------------------- channels

/// provider:season / provider:airing: this season's rail is the airing list; there is no separate airing rail.
async fn home(app: &Arc<App>, season: bool) -> Answer {
    let key = format!("ohli24|{}", if season { "season" } else { "airing" });
    kept(app, |a| &a.ipc.sites.ohli24.home, key, 600_000.0, usize::MAX, move |app| async move {
        let (year, month, _) = local_now();
        if !season {
            return Ok(json!({ "data": [], "label": "" }));
        }
        let data = airing(&app).await?;
        Ok(json!({ "data": data, "label": format!("{year} {}", ["겨울", "봄", "여름", "가을"][(month / 3) as usize]) }))
    })
    .await
}

/// provider:catalog: a search (one page), a sorted list, or the airing shows then the finished ones page by page.
async fn catalog(app: &Arc<App>, query: Option<&Value>, offset: Option<&Value>, sort: Option<&Value>) -> Answer {
    let query = query.cloned().unwrap_or(json!(""));
    let sort = sort.cloned().unwrap_or(json!(""));
    let offset = offset.cloned().unwrap_or(json!(0));
    if truthy(&sort) && !truthy(&query) {
        return match js_string(Some(&sort)).as_str() {
            "updated" => updates(app, Some(&offset)).await,
            "popular" => {
                let list = popular(app).await?;
                let list = list.as_array().cloned().unwrap_or_default();
                let at = number_or(Some(&offset), 0.0).max(0.0);
                let start = (at.trunc() as usize).min(list.len());
                let end = ((at + SORTED_PAGE).trunc() as usize).min(list.len());
                Ok(json!({ "data": list[start..end], "offset": json_number(at), "nextOffset": json_number(at + SORTED_PAGE), "total": list.len(), "done": at + SORTED_PAGE >= list.len() as f64 }))
            }
            _ => Err("이 소스는 정렬을 지원하지 않습니다.".into()),
        };
    }
    if truthy(&query) {
        return Ok(json!({ "data": search(app, &js_string(Some(&query))).await, "offset": 1, "nextOffset": null, "done": true }));
    }
    let number = number_or(Some(&offset), 1.0).max(1.0);
    let (data, done) = listing(app, number).await?;
    Ok(json!({ "data": data, "offset": json_number(number), "nextOffset": json_number(number + 1.0), "done": done }))
}

/// catalog:updates: the airing list (one page: the site lists them all).
async fn updates(app: &Arc<App>, offset: Option<&Value>) -> Answer {
    let number = number_or(offset, 0.0).max(0.0).max(1.0);
    kept(app, |a| &a.ipc.sites.ohli24.updates, format!("ohli24:{}", js_number_format(number)), 300_000.0, usize::MAX, move |app| async move {
        let data = airing(&app).await?;
        Ok(json!({ "data": data, "nextOffset": json_number(number + 1.0), "done": true, "note": "소스의 최근 회차 업데이트 목록입니다." }))
    })
    .await
}

/// option(value, name = value)
fn option(value: Option<&Value>, name: Option<&Value>) -> Value {
    let value = js_string(value);
    json!({ "value": value, "name": name.map_or(value.clone(), |n| js_string(Some(n))) })
}

fn named(value: &str, name: &str) -> Value {
    json!({ "value": value, "name": name })
}

/// catalog:facets: the site's genres and years, with its states, weekdays and orders.
async fn facets(app: &Arc<App>) -> Answer {
    kept(app, |a| &a.ipc.sites.ohli24.facets, "ohli24".into(), 600_000.0, usize::MAX, |app| async move {
        static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{4}$").unwrap());
        let root = page(&app, &format!("{WEB}/?sort=update-desc")).await?;
        let filters = root.get("filterOptions");
        let (genres, years) = (filters.and_then(|f| f.get("genres")), filters.and_then(|f| f.get("years")));
        if !genres.is_some_and(truthy) || !years.is_some_and(truthy) {
            return Err("애니24 분류를 불러오지 못했습니다.".into());
        }
        let mut unique: indexmap::IndexMap<String, Value> = indexmap::IndexMap::new();
        for group in genres.and_then(Value::as_array).into_iter().flatten() {
            for item in group.get("items").and_then(Value::as_array).into_iter().flatten() {
                let entry = option(item.get("value"), item.get("label"));
                unique.insert(js_string(entry.get("value")), entry);
            }
        }
        let year_options: Vec<Value> = years
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|item| {
                if YEAR.is_match(&js_string(item.get("value"))) {
                    option(item.get("value"), Some(&json!(format!("{}년", js_string(item.get("label"))))))
                } else {
                    option(item.get("value"), item.get("label"))
                }
            })
            .collect();
        let mut weekdays: Vec<Value> = ["일", "월", "화", "수", "목", "금", "토"].iter().map(|d| named(&format!("{d}요일"), &format!("{d}요일"))).collect();
        weekdays.push(named("기타", "기타"));
        Ok(json!({
            "genres": unique.into_values().collect::<Vec<_>>(),
            "formats": [named("TV", "TV 애니"), named("Movie", "극장판")],
            "year": true, "season": false, "yearOptions": year_options,
            "extraFilters": [
                { "key": "status", "label": "방영 상태", "options": [named("방영중", "방영 중"), named("종영", "완결")] },
                { "key": "weekday", "label": "방영 요일", "options": weekdays },
                { "key": "order", "label": "정렬", "options": ORDERS.iter().map(|(v, n)| named(v, n)).collect::<Vec<_>>() },
            ],
            "sorts": ["default", "updated"], "note": FACETS_NOTE,
        }))
    })
    .await
}

/// catalog:browse: the site's own filter (/?types[]=…&genres[]=…&years[]=…&weekday=…&sort=…&page=N).
async fn browse(app: &Arc<App>, request: Map<String, Value>) -> Answer {
    let taxonomy = facets(app).await?;
    let values = |key: &str| -> Vec<String> { taxonomy.get(key).and_then(Value::as_array).into_iter().flatten().map(|o| js_string(o.get("value"))).collect() };
    let field = |key: &str| request.get(key).map(text).unwrap_or_default();
    let (genre, format, year, season) = (field("genre"), field("format"), field("year"), field("season"));
    if !genre.is_empty() && !values("genres").contains(&genre) {
        return Err("장르를 다시 선택해 주세요.".into());
    }
    if !format.is_empty() && !values("formats").contains(&format) {
        return Err("작품 형태를 다시 선택해 주세요.".into());
    }
    let years = values("yearOptions");
    if !year.is_empty() && (if years.is_empty() { !year.chars().all(|c| c.is_ascii_digit()) || js_number(Some(&json!(year))) <= 0.0 } else { !years.contains(&year) }) {
        return Err("연도를 다시 선택해 주세요.".into());
    }
    if !season.is_empty() {
        return Err("분기와 연도를 함께 선택해 주세요.".into());
    }
    let mut extras: Map<String, Value> = Map::new();
    let filters = taxonomy.get("extraFilters").and_then(Value::as_array).cloned().unwrap_or_default();
    for filter in &filters {
        let key = js_string(filter.get("key"));
        let value = match request.get(&key) {
            None | Some(Value::Null) => String::new(),
            Some(v) => js_trim(&js_string(Some(v))).to_string(),
        };
        if value.is_empty() {
            continue;
        }
        let options: Vec<String> = filter.get("options").and_then(Value::as_array).into_iter().flatten().map(|o| js_string(o.get("value"))).collect();
        if !options.contains(&value) {
            return Err(format!("{}를 다시 선택해 주세요.", js_string(filter.get("label"))));
        }
        extras.insert(key, json!(value));
    }
    for key in ["status", "country", "source", "adult", "tag", "scoreMin", "scoreMax", "weekday", "order", "studio", "character", "staff", "audio", "rating", "sub"] {
        if request.get(key).is_some_and(|v| v != "") && !filters.iter().any(|f| f.get("key").and_then(Value::as_str) == Some(key)) {
            return Err("이 소스에서 지원하지 않는 필터입니다.".into());
        }
    }
    let extra = |key: &str| extras.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    let (status, weekday, order) = (extra("status"), extra("weekday"), extra("order"));
    let offset = number_or(request.get("offset"), 0.0).trunc().max(0.0);
    let number = offset.max(1.0);
    if format == "Movie" && (!status.is_empty() || !weekday.is_empty()) {
        return Err("극장판에는 방영 상태·요일 조건을 적용할 수 없습니다.".into());
    }
    if !weekday.is_empty() && status == "종영" {
        return Err("요일은 방영 중 작품과 함께 선택해 주세요.".into());
    }
    let types: Vec<&str> = if format == "Movie" {
        vec!["극장판"]
    } else if !weekday.is_empty() {
        vec!["방영중"]
    } else if !status.is_empty() {
        vec![status.as_str()]
    } else if format == "TV" {
        vec!["방영중", "종영"]
    } else {
        vec![]
    };
    let address = {
        let keys: Vec<String> = (0..types.len()).map(|at| format!("types[{at}]")).collect();
        let number_text = js_number_format(number);
        let mut pairs: Vec<(&str, &str)> = keys.iter().map(String::as_str).zip(types.iter().copied()).collect();
        if !genre.is_empty() {
            pairs.push(("genres[0]", &genre));
        }
        if !year.is_empty() {
            pairs.push(("years[0]", &year));
        }
        if !weekday.is_empty() {
            pairs.push(("weekday", &weekday));
        }
        pairs.push(("sort", if order.is_empty() { "update-desc" } else { &order }));
        pairs.push(("page", &number_text));
        format!("{WEB}/?{}", query(&pairs))
    };
    let day_ids = async {
        if weekday.is_empty() {
            return Ok(None);
        }
        let key = format!("ohli24:weekday:{weekday}");
        let wanted = weekday.clone();
        kept(app, |a| &a.ipc.sites.ohli24.weekday, key, 300_000.0, usize::MAX, move |app| async move {
            let root = page(&app, &format!("{WEB}/{}?{}", encode_component("방영중"), query(&[("weekday", &wanted)]))).await?;
            match root.get("items").and_then(Value::as_array) {
                Some(items) if root.get("sca").and_then(Value::as_str) == Some(wanted.as_str()) => Ok(Value::Array(items.iter().map(|raw| anime(raw)["mal_id"].clone()).collect())),
                _ => Err("애니24 요일 분류를 읽지 못했습니다.".into()),
            }
        })
        .await
        .map(Some)
    };
    let (root, day_ids) = tokio::try_join!(page(app, &address), day_ids)?;
    let comics = root.get("comics").filter(|c| truthy(c));
    let list = comics.and_then(|c| c.get("data")).and_then(Value::as_array).ok_or("애니24 필터 결과를 읽지 못했습니다.")?;
    let ids: Option<HashSet<String>> = day_ids.map(|ids| ids.as_array().into_iter().flatten().map(Value::to_string).collect());
    let data: Vec<Value> = list.iter().map(anime).filter(|item| ids.as_ref().is_none_or(|ids| ids.contains(&item["mal_id"].to_string()))).collect();
    let total = if ids.is_some() { Value::Null } else { json_number(js_number(comics.and_then(|c| c.get("total")))) };
    Ok(json!({ "data": data, "total": total, "nextOffset": json_number(number + 1.0), "done": !comics.and_then(|c| c.get("next_page_url")).is_some_and(truthy) }))
}

/// 방영표 rows of a weekday (0 Sunday): /방영중?weekday=X요일.
pub(super) async fn schedule_items(app: &App, day: i64) -> Result<Vec<Value>, String> {
    let weekday = format!("{}요일", ["일", "월", "화", "수", "목", "금", "토"][day as usize]);
    let root = page(app, &format!("{WEB}/{}?{}", encode_component("방영중"), query(&[("weekday", &weekday)]))).await?;
    match root.get("items").and_then(Value::as_array) {
        Some(items) if root.get("sca").and_then(Value::as_str) == Some(weekday.as_str()) => Ok(items.iter().map(|raw| schedule_entry(anime(raw))).collect()),
        _ => Err("애니24 요일 목록을 읽지 못했습니다.".into()),
    }
}

/// provider:detail: a series' info, story and every episode (100 a page); one saved from elsewhere is found by its title.
pub(crate) async fn detail(app: &Arc<App>, anime_in: Map<String, Value>) -> Answer {
    let named = [anime_in.get("url"), anime_in.get("id")].into_iter().flatten().find(|v| truthy(v)).or(anime_in.get("mal_id"));
    let key = format!("ohli24|{}", js_string(named));
    kept(app, |a| &a.ipc.sites.detail, key, 300_000.0, 200, move |app| async move { load_detail(&app, anime_in).await }).await
}

async fn load_detail(app: &Arc<App>, given: Map<String, Value>) -> Answer {
    static OWN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^https?://(?:(?:ani|www|a[0-9]+)\.)?ohli24\.com/c/").unwrap());
    static SLUG_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([0-9]+(?:\.[0-9]+)?)[\s\u{feff}]*화[\s\u{feff}]*$").unwrap());
    static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]{4}").unwrap());
    let url = given.get("url").map(text).unwrap_or_default();
    let own = OWN.is_match(&url);
    let slug = if own {
        let parsed = url::Url::parse(&url).map_err(|_| "Invalid URL".to_string())?;
        let rest = parsed.path().get(3..).unwrap_or("").to_string();
        percent_encoding::percent_decode_str(&rest).decode_utf8().map_err(|_| "URI malformed".to_string())?.into_owned()
    } else {
        first(&[given.get("title"), given.get("id")])
    };
    let props = match page(app, &path(&["c", &slug])).await.and_then(|p| if p.get("comic").is_some_and(truthy) { Ok(p) } else { Err("애니24에서 이 작품을 찾지 못했습니다.".to_string()) }) {
        Ok(props) => props,
        Err(error) if own => return Err(error),
        Err(error) => {
            let wanted = compare_key(&slug);
            let hit = search(app, &slug).await.into_iter().find(|item| compare_key(&item.get("title").map(text).unwrap_or_default()) == wanted).ok_or(error)?;
            page(app, &hit.get("url").map(text).unwrap_or_default()).await?
        }
    };
    let comic = match props.get("comic") {
        Some(Value::Null) => return Err("Cannot read properties of null (reading 'original_title')".into()),
        None => return Err("Cannot read properties of undefined (reading 'original_title')".into()),
        Some(comic) => comic.clone(),
    };
    let rows = info(Some(&comic));
    let mut list: Vec<Value> = props.get("episodes").and_then(|e| e.get("data")).and_then(Value::as_array).cloned().unwrap_or_default();
    // The AniList lookup and the rest of a long series' episode pages go out together.
    let native = first(&[comic.get("original_title"), rows.get("원제"), given.get("title_japanese")]);
    let lookup = (!native.is_empty() && !has_hangul(&native)).then(|| {
        let year = YEAR.find(&first(&[rows.get("방영일")])).map(|m| m.as_str().to_string());
        tokio::spawn(anilist_ids(app.clone(), native.clone(), year))
    });
    let last = props.get("episodes").and_then(|e| e.get("last_page")).filter(|v| truthy(v)).map_or(1.0, |v| js_number(Some(v)));
    let more = if last.is_nan() { 0 } else { ((last - 1.0).max(0.0).trunc() as usize).min(1000) };
    let series = path(&["c", &js_string(comic.get("slug"))]);
    let pages = futures_util::future::join_all((0..more).map(|at| {
        let address = format!("{series}?page={}", at + 2);
        async move { page(app, &address).await }
    }))
    .await;
    for more in pages {
        list.extend(more?.get("episodes").and_then(|e| e.get("data")).and_then(Value::as_array).cloned().unwrap_or_default());
    }
    // An episode titled by name alone takes its number from its address, or else from its place in the site's order.
    let mut listed: Vec<Map<String, Value>> = list
        .iter()
        .map(|item| {
            let mut episode = episode_label_info(item.get("title"));
            if !episode.get("number").is_some_and(truthy) && !episode.contains_key("special") {
                let slug_text = item.get("slug").map(text).unwrap_or_default();
                if let Some(n) = SLUG_NUMBER.captures(&slug_text).and_then(|c| c[1].parse::<f64>().ok()).filter(|n| *n != 0.0) {
                    episode.insert("number".into(), json_number(n));
                }
            }
            episode.insert("url".into(), json!(path(&["e", &js_string(item.get("slug"))])));
            episode.insert("dub".into(), json!(false));
            episode.insert("provider".into(), json!("ohli24"));
            episode.insert("order".into(), json_number(number_or(item.get("sort"), 0.0)));
            let aired = day(item.get("published_at"));
            if !aired.is_empty() {
                episode.insert("airedDate".into(), json!(aired));
            }
            episode
        })
        .collect();
    let order = |e: &Map<String, Value>| js_number(e.get("order"));
    let mut by_order: Vec<usize> = (0..listed.len()).collect();
    by_order.sort_by(|&a, &b| order(&listed[a]).partial_cmp(&order(&listed[b])).unwrap_or(std::cmp::Ordering::Equal));
    number_titled_in(&mut listed, &by_order);
    let special = |e: &Map<String, Value>| f64::from(u8::from(e.get("special").is_some_and(truthy)));
    let number = |e: &Map<String, Value>| number_or(e.get("number"), 0.0);
    listed.sort_by(|a, b| {
        let difference = special(a) - special(b);
        let difference = if difference != 0.0 { difference } else { number(a) - number(b) };
        let difference = if difference != 0.0 { difference } else { order(a) - order(b) };
        difference.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut episodes: Vec<Map<String, Value>> = listed.into_iter().map(|e| e.into_iter().filter(|(k, _)| k != "order").collect()).collect();
    // A movie is its one episode, whatever the site calls it: 1화.
    if comic.get("category").and_then(Value::as_str) == Some("극장판") && episodes.len() == 1 {
        let only: Map<String, Value> = episodes.remove(0).into_iter().filter(|(k, _)| k != "special").collect();
        let mut only = only;
        only.insert("name".into(), json!("1"));
        only.insert("number".into(), json!(1));
        episodes.push(only);
    }
    // Waited for briefly: OP/ED times and downloads look the ids up again by the original title.
    let ids = match lookup {
        Some(task) => tokio::time::timeout(Duration::from_millis(1500), task).await.ok().and_then(Result::ok).flatten(),
        None => None,
    };
    if let Some(ids) = ids.as_ref().and_then(Value::as_object) {
        for episode in episodes.iter_mut().filter(|e| !e.get("special").is_some_and(truthy)) {
            episode.extend(ids.clone());
        }
    }
    let mut source = comic.as_object().cloned().unwrap_or_default();
    source.insert("episodes_count".into(), json!(episodes.len()));
    let card = anime(&Value::Object(source));
    let mut data = given.clone();
    if let Some(ids) = ids.as_ref().and_then(Value::as_object) {
        data.extend(ids.clone());
    }
    data.insert("title".into(), card["title"].clone());
    data.insert("title_japanese".into(), json!(native));
    if card["images"]["webp"]["large_image_url"].as_str().is_some_and(|u| !u.is_empty()) {
        data.insert("images".into(), card["images"].clone());
    } else if let Some(images) = given.get("images") {
        data.insert("images".into(), images.clone());
    }
    let synopsis = card["synopsis"].as_str().filter(|s| !s.is_empty()).map(|s| json!(s)).or_else(|| given.get("synopsis").filter(|v| truthy(v)).cloned()).unwrap_or(json!(""));
    data.insert("synopsis".into(), synopsis);
    let genres = if card["genres"].as_array().is_some_and(|g| !g.is_empty()) {
        card["genres"].clone()
    } else {
        Value::Array(first(&[rows.get("장르")]).split(',').map(|name| js_trim(name).to_string()).filter(|n| !n.is_empty()).map(|name| json!({ "name": name })).collect())
    };
    data.insert("genres".into(), genres);
    let year = card["year"].as_str().filter(|s| !s.is_empty()).map(|s| json!(s)).or_else(|| given.get("year").filter(|v| truthy(v)).cloned()).unwrap_or(json!(""));
    data.insert("year".into(), year);
    data.insert("aired".into(), json!(first(&[rows.get("방영일")])));
    data.insert("type".into(), card["type"].clone());
    data.insert("status".into(), card["status"].clone());
    data.insert("url".into(), card["url"].clone());
    let available = episodes.iter().filter_map(|e| e.get("number").and_then(Value::as_f64)).filter(|n| n.is_finite() && n.fract() == 0.0).fold(0.0f64, f64::max);
    data.insert("availableEpisodes".into(), json_number(available));
    data.insert("totalEpisodes".into(), card["totalEpisodes"].clone());
    let count = if truthy(&card["totalEpisodes"]) { card["totalEpisodes"].clone() } else { json!(episodes.len()) };
    data.insert("episodes".into(), count);
    let unavailable = episodes.is_empty();
    Ok(json!({ "data": data, "episodes": episodes, "unavailable": unavailable }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(live("https://ani.ohli24.com/c/x"), "https://a101.ohli24.com/c/x");
        assert_eq!(live("http://www.ohli24.com"), "https://a101.ohli24.com");
        assert_eq!(live("https://ani.ohli24.com.evil/c/x"), "https://ani.ohli24.com.evil/c/x");
        assert_eq!(path(&["c", "원 피스!"]), "https://ani.ohli24.com/c/%EC%9B%90%20%ED%94%BC%EC%8A%A4!");
        assert_eq!(query(&[("types[0]", "방영중"), ("keyword", "a b")]), "types%5B0%5D=%EB%B0%A9%EC%98%81%EC%A4%91&keyword=a+b");
        assert_eq!(plain("<p>a<br/>&lt;b&gt; &amp;nbsp;</p>\n\n  c "), "a\n<b> &nbsp;\nc");
    }

    #[test]
    fn cards() {
        let card = anime(&json!({ "slug": "s", "title": "제목", "main_right": "49화", "main_left": "2026-11-23", "genres": [{ "name": " 액션 " }, "판타지", null, ""], "thumbnail": "a.jpg", "rating": "4.5" }));
        assert_eq!(card["availableEpisodes"], json!(49));
        assert_eq!(card["year"], json!("2026"));
        assert_eq!(card["genres"], json!([{ "name": "액션" }, { "name": "판타지" }, { "name": "null" }]));
        assert_eq!(card["score"], json!(4.5));
        assert_eq!(card["type"], json!("TV"));
        assert_eq!(card["images"]["webp"]["large_image_url"], json!("https://a101.ohli24.com/storage/a.jpg"));
        let movie = anime(&json!({ "title": "극장", "main_right": "42분", "tags_string": "a, ,b", "eps": "3화" }));
        assert_eq!(movie["type"], json!("Movie"));
        assert_eq!(movie["status"], json!("방영중"));
        assert_eq!(movie["episodes"], json!(3));
        assert_eq!(movie["genres"], json!([{ "name": "a" }, { "name": "b" }]));
    }

    #[test]
    fn html_fixture_and_malformed_inputs() {
        assert_eq!(plain(""), "");
        assert_eq!(plain("<div><p>줄1<br>줄2</p><p>&quot;인용&quot; &amp; &lt;태그&gt;</p></div>"), "줄1\n줄2\"인용\" & <태그>");
        let empty = anime(&json!({}));
        assert_eq!(empty["provider"], json!("ohli24"));
        assert_eq!(empty["type"], json!("TV"));
        assert!(empty["genres"].as_array().is_some_and(Vec::is_empty));
    }
}
