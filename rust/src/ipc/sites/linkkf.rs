//! Linkkf (링크애니프): its home list, a show's page, 요일별 편성, the home sections, 필터, the view counter, a show's
//! related series and its episode servers (main.cjs' linkkf:* handlers). linkkf:search (the catalog index) and
//! linkkf:resolve (the player page) are still Node's.

use super::super::meta::titles::js_trim;
use super::super::{js_number, js_number_format, js_string, json_number, text, truthy, Answer};
use crate::server::App;
use serde_json::{json, Map, Value};
use std::time::Duration;

pub(crate) const LINKKF_WEB: &str = "https://linkkf.app";
const IMAGE_PROXY: &str = "https://rez1.ims1.top/";
const SCHEDULE_TAGS: [u32; 7] = [21189, 21190, 21191, 21192, 21193, 21194, 21195]; // 월~일
const SEASON_TYPES: [(&str, u32); 3] = [("pv", 5086), ("movie", 5061), ("adult16", 5085)];

fn base(name: &str, default: &str) -> String {
    std::env::var(name).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.to_string())
}

pub(super) fn api() -> String {
    base("LILAC_LINKKF_API", "https://linkkf1.5imgdarr.top/api")
}

fn episode_api() -> String {
    base("LILAC_LINKKF_EPISODE_API", "https://linkkfep1.5imgdarr.top")
}

fn encode(value: &str) -> String {
    crate::files::encode_component(value)
}

pub async fn call(app: &App, channel: &str, args: &[Value]) -> Option<Answer> {
    let opt = |i: usize| args.get(i);
    Some(match channel {
        "linkkf:home" => home(app, opt(0), opt(1)).await,
        "linkkf:detail" => detail(app, opt(0)).await,
        "linkkf:schedule" => Ok(schedule(app).await),
        "linkkf:sections" => Ok(sections(app).await),
        "linkkf:filter-tags" => filter_tags(app).await,
        "linkkf:filter" => match opt(0) {
            Some(Value::Null) => Err("Cannot read properties of null (reading 'page')".into()),
            request => filter(app, request.and_then(Value::as_object).cloned().unwrap_or_default()).await,
        },
        "linkkf:record-view" => Ok(record_view(app, opt(0)).await),
        "linkkf:extras" => extras(app, opt(0)).await,
        "linkkf:episodes" => servers(app, opt(0)).await,
        _ => return None,
    })
}

/// linkkfFetch: as Android's LinkkfApiClient, 30 s a call, 3 attempts 350/700 ms apart.
pub(crate) async fn fetch(app: &App, url: &str) -> Result<Value, String> {
    let mut last: Option<String> = None;
    let mut timed_out = false;
    for attempt in 0..3u64 {
        let work = async {
            let response = app
                .web
                .get(url)
                .header("User-Agent", crate::ipc::downloads::transfer::USER_AGENT)
                .header("Accept", "application/json,text/plain,*/*")
                .header("Referer", format!("{LINKKF_WEB}/"))
                .send()
                .await
                .map_err(|_| "fetch failed".to_string())?;
            if !response.status().is_success() {
                return Err(format!("Linkkf HTTP {}", response.status().as_u16()));
            }
            let bytes = response.bytes().await.map_err(|_| "fetch failed".to_string())?;
            serde_json::from_slice::<Value>(&bytes).map_err(|e| json_error(&bytes, &e))
        };
        match tokio::time::timeout(Duration::from_secs(30), work).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(error)) => {
                last = Some(error);
                timed_out = false;
            }
            Err(_) => {
                last = None;
                timed_out = true;
            }
        }
        if attempt < 2 {
            tokio::time::sleep(Duration::from_millis(350 * (attempt + 1))).await;
        }
    }
    Err(if timed_out { "Linkkf 서버 응답 시간이 초과되었습니다.".into() } else { format!("Linkkf 연결 실패: {}", last.unwrap_or_else(|| "알 수 없는 오류".into())) })
}

/// JSON.parse's message on Android's Node 18 ("Unexpected token < in JSON at position 0").
pub fn json_error(bytes: &[u8], error: &serde_json::Error) -> String {
    let text = String::from_utf8_lossy(bytes);
    if error.is_eof() || text.trim().is_empty() {
        return "Unexpected end of JSON input".into();
    }
    // serde_json's line and column (1-based, in characters) to the character there.
    let line = text.split('\n').nth(error.line().saturating_sub(1)).unwrap_or("");
    let before: usize = text.split('\n').take(error.line().saturating_sub(1)).map(|l| l.chars().count() + 1).sum();
    let column = error.column().saturating_sub(1);
    match line.chars().nth(column) {
        Some(c) => format!("Unexpected token {c} in JSON at position {}", before + column),
        None => "Unexpected end of JSON input".into(),
    }
}

/// A Linkkf poster through its image proxy.
fn image(url: &str) -> String {
    if url.is_empty() || url.starts_with(IMAGE_PROXY) {
        return url.to_string();
    }
    let url = if url.starts_with("//") { format!("https:{url}") } else { url.to_string() };
    if url.starts_with("http://") || url.starts_with("https://") {
        format!("{IMAGE_PROXY}350x/{url}")
    } else {
        url
    }
}

/// /[,|/]/ parts, trimmed, the empty ones left out.
fn split(value: &str) -> Vec<String> {
    value.split([',', '|', '/']).map(|part| js_trim(part).to_string()).filter(|part| !part.is_empty()).collect()
}

/// Number(value)||null
fn number_or_null(value: &str) -> Value {
    let n = js_number(Some(&Value::String(value.to_string())));
    if n == 0.0 || n.is_nan() { Value::Null } else { json_number(n) }
}

/// linkkfAnime: a Linkkf post as the page's work.
pub(super) fn anime(item: &Value) -> Value {
    let first = |keys: &[&str]| keys.iter().map(|key| js_trim(&item.get(*key).map(text).unwrap_or_default()).to_string()).find(|v| !v.is_empty()).unwrap_or_default();
    let id = first(&["postid"]);
    let names = |value: String| split(&value).into_iter().map(|name| json!({ "name": name })).collect::<Vec<_>>();
    let season_type = first(&["postseasontype"]);
    json!({
        "provider": "linkkf",
        "id": id,
        "mal_id": format!("linkkf:{id}"),
        "title": first(&["postname", "name"]),
        "title_english": first(&["english"]),
        "title_japanese": first(&["native"]),
        "images": { "webp": { "large_image_url": image(&first(&["postthum", "thumb"])) } },
        "score": null,
        "year": first(&["postyear"]),
        "type": if season_type.is_empty() { "Anime".to_string() } else { season_type },
        "episodes": null,
        "synopsis": first(&["postcontent", "description", "synopsis"]),
        "genres": names(first(&["postanigenres", "genres"])),
        "studios": names(first(&["poststudios"])),
        "url": format!("{LINKKF_WEB}/up/{id}/"),
        "anilistId": number_or_null(&first(&["anilistid", "anilist_id", "postanilistid", "postanilist", "anilistId", "anilist"])),
        "seriesTagIds": split(&first(&["postanisstagid"])).iter().map(|tag| number_or_null(tag)).filter(|v| !v.is_null()).collect::<Vec<_>>(),
        "aired": first(&["postdate", "datepub"]),
        "source": first(&["anisource"]),
        "romaji": first(&["romaji"]),
        "synonyms": first(&["anisynonyms"]),
        "note": first(&["postnote", "postnoti"]),
    })
}

/// (root.data || []) as works.
fn works(root: &Value) -> Vec<Value> {
    root.get("data").and_then(Value::as_array).map(|list| list.iter().map(anime).collect()).unwrap_or_default()
}

/// Number(value) as JavaScript writes it, a missing argument being its default.
fn number_text(value: Option<&Value>, default: f64) -> String {
    js_number_format(match value {
        None => default,
        Some(v) => js_number(Some(v)),
    })
}

async fn home(app: &App, page: Option<&Value>, limit: Option<&Value>) -> Answer {
    let url = format!("{}/filter.php?page={}&limit={}", api(), number_text(page, 1.0), number_text(limit, 20.0));
    let root = fetch(app, &url).await?;
    Ok(json!({ "data": works(&root) }))
}

async fn detail(app: &App, post_id: Option<&Value>) -> Answer {
    let root = fetch(app, &format!("{}/single.php?postid={}", api(), encode(&js_string(post_id)))).await?;
    let data = root.get("data").filter(|d| truthy(d)).cloned().unwrap_or_else(|| json!({}));
    Ok(json!({ "data": anime(&data) }))
}

/// 방영표 rows of a weekday (0 Sunday) for provider:schedule.
pub(super) async fn schedule_items(app: &App, day: i64) -> Result<Vec<Value>, String> {
    let tag = SCHEDULE_TAGS[((day + 6) % 7) as usize];
    let root = fetch(app, &format!("{}/singlefilter.php?categorytagid={tag}&limit=200", api())).await?;
    let list = root.get("data").and_then(Value::as_array).ok_or("Linkkf 요일 목록을 읽지 못했습니다.")?;
    Ok(list.iter().map(|raw| super::schedule_entry(anime(raw))).collect())
}

/// 요일별 편성: Monday to Sunday, a day that fails being empty.
async fn schedule(app: &App) -> Value {
    let days = futures_util::future::join_all(SCHEDULE_TAGS.iter().map(|tag| async move {
        match fetch(app, &format!("{}/singlefilter.php?categorytagid={tag}&limit=50", api())).await {
            Ok(root) => Value::Array(works(&root)),
            Err(_) => json!([]),
        }
    }))
    .await;
    Value::Array(days)
}

/// The home sections: PV, 극장판, 16+ (ten each).
async fn sections(app: &App) -> Value {
    let lists = futures_util::future::join_all(SEASON_TYPES.iter().map(|(_, tag)| {
        let request = json!({ "page": 1, "limit": 10, "seasonTypeIds": [tag] }).as_object().unwrap().clone();
        async move { filter(app, request).await.ok().and_then(|r| r.get("data").cloned()).unwrap_or_else(|| json!([])) }
    }))
    .await;
    Value::Object(SEASON_TYPES.iter().map(|(key, _)| key.to_string()).zip(lists).collect())
}

pub(super) async fn filter_tags(app: &App) -> Answer {
    let load = |taxonomy: &'static str| async move {
        let url = format!("{}/link/api.php?taxonomy={}&limit=200&orderby=name&order=ASC", api(), encode(taxonomy));
        let root = fetch(app, &url).await?;
        Ok::<Vec<Value>, String>(
            root.get("terms")
                .and_then(Value::as_array)
                .map(|terms| {
                    terms.iter()
                        .map(|term| {
                            let id = js_number(term.get("tag_ID"));
                            let count = js_number(term.get("count"));
                            (
                                if id.is_nan() { 0.0 } else { id },
                                js_trim(&term.get("name").map(text).unwrap_or_default()).to_string(),
                                if count.is_nan() { 0.0 } else { count },
                            )
                        })
                        .filter(|(id, name, _)| *id > 0.0 && !name.is_empty())
                        .map(|(id, name, count)| json!({ "id": json_number(id), "name": name, "count": json_number(count) }))
                        .collect()
                })
                .unwrap_or_default(),
        )
    };
    let (formats, genres, years) = tokio::join!(load("anime-seasontype"), load("anigenres"), load("anime-seasonys"));
    let mut years = years?;
    years.reverse();
    Ok(json!({ "formats": formats?, "genres": genres?, "years": years }))
}

/// 필터: a page of works by format, genre and year (tag ids).
pub(super) async fn filter(app: &App, request: Map<String, Value>) -> Answer {
    let or = |name: &str, default: f64| {
        let n = request.get(name).map_or(default, |v| js_number(Some(v)));
        if n == 0.0 || n.is_nan() { default } else { n }
    };
    let (page, limit) = (or("page", 1.0), or("limit", 20.0));
    let ids = |name: &str| -> String {
        request
            .get(name)
            .and_then(Value::as_array)
            .map(|list| list.iter().map(|v| js_number(Some(v))).filter(|n| *n != 0.0 && !n.is_nan()).map(js_number_format).collect::<Vec<_>>().join(","))
            .unwrap_or_default()
    };
    let query = {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("page", &js_number_format(page));
        query.append_pair("limit", &js_number_format(limit));
        for (name, param) in [("seasonTypeIds", "postseasontypetagid"), ("genreIds", "postanigenrestagid"), ("yearIds", "postyeartagid")] {
            let list = ids(name);
            if !list.is_empty() {
                query.append_pair(param, &list);
            }
        }
        query.finish()
    };
    let root = fetch(app, &format!("{}/singlefilter.php?{query}", api())).await?;
    let pagination = root.get("pagination").filter(|p| truthy(p));
    let field = |name: &str| {
        let n = js_number(pagination.and_then(|p| p.get(name)));
        (n != 0.0 && !n.is_nan()).then_some(n)
    };
    let data: Vec<Value> = works(&root).into_iter().filter(|work| work["id"] != "").collect();
    Ok(json!({
        "data": data,
        "page": json_number(field("current_page").unwrap_or(page)),
        "totalPages": json_number(field("total_pages").unwrap_or(1.0)),
        "total": json_number(field("total_results").unwrap_or(0.0)),
    }))
}

/// The view counters of a show, or null.
async fn stats(app: &App, id: &str) -> Value {
    let Ok(root) = fetch(app, &format!("{}/view.php?action=get&id={}", api(), encode(id))).await else { return Value::Null };
    let data = root.get("data").filter(|d| truthy(d));
    match data {
        Some(data) if root.get("status").and_then(Value::as_str) == Some("success") => {
            let count = |name: &str| {
                let n = js_number(data.get(name));
                json_number(if n.is_nan() { 0.0 } else { n })
            };
            json!({ "day": count("day_views"), "week": count("week_views"), "month": count("month_views"), "total": count("total_views") })
        }
        _ => Value::Null,
    }
}

/// As Android, a view is recorded after the detail page has been open for 9 s; then the counters.
async fn record_view(app: &App, post_id: Option<&Value>) -> Value {
    let id = js_trim(&post_id.map(text).unwrap_or_default()).to_string();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Value::Null;
    }
    // The form as fetch sends a FormData; the counters are best effort.
    let boundary = format!("----formdata-lilac-{:016x}", rand_number());
    let body = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"action\"\r\n\r\nrecord\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"id\"\r\n\r\n{id}\r\n--{boundary}--\r\n");
    let _ = app
        .web
        .post(format!("{}/view.php", api()))
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .header("User-Agent", crate::ipc::downloads::transfer::USER_AGENT)
        .header("Referer", format!("{LINKKF_WEB}/up/{id}/"))
        .body(body)
        .send()
        .await;
    stats(app, &id).await
}

fn rand_number() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    hasher.finish()
}

/// A show's counters and the other works of its series (most first).
async fn extras(app: &App, anime_arg: Option<&Value>) -> Answer {
    if anime_arg.is_some_and(Value::is_null) {
        return Err("Cannot read properties of null (reading 'id')".into());
    }
    let work = anime_arg.cloned().unwrap_or_else(|| json!({}));
    let post_id = work.get("id").map(text).unwrap_or_default();
    let tags: Vec<Value> = work.get("seriesTagIds").and_then(Value::as_array).cloned().unwrap_or_default();
    let (stats, related) = tokio::join!(stats(app, &post_id), async {
        futures_util::future::join_all(tags.iter().map(|tag| {
            let post_id = post_id.clone();
            async move {
                let tag_number = js_number_format(js_number(Some(tag)));
                let tax = fetch(app, &format!("{}/link/tax.php?taxonomy=anime-aniss&tag_ID={tag_number}", api())).await.ok()?;
                let term = tax.get("terms").and_then(Value::as_array).and_then(|t| t.first()).cloned().unwrap_or_else(|| json!({}));
                let root = fetch(app, &format!("{}/singlefilter.php?postanisstagid={tag_number}&limit=25", api())).await.ok()?;
                let items: Vec<Value> = works(&root).into_iter().filter(|item| item["id"] != "" && item["id"] != post_id.as_str()).collect();
                if items.is_empty() {
                    return None;
                }
                let name = js_trim(&term.get("name").map(text).unwrap_or_default()).to_string();
                let count = js_number(term.get("count"));
                Some(json!({
                    "id": json_number(js_number(Some(tag))),
                    "name": if name.is_empty() { format!("Series {}", js_string(Some(tag))) } else { name },
                    "count": json_number(if count.is_nan() { 0.0 } else { count }),
                    "items": items,
                }))
            }
        }))
        .await
    });
    let mut related: Vec<Value> = related.into_iter().flatten().collect();
    related.sort_by(|a, b| js_number(b.get("count")).partial_cmp(&js_number(a.get("count"))).unwrap_or(std::cmp::Ordering::Equal));
    Ok(json!({ "stats": stats, "related": related }))
}

/// A show's episode servers, each with its numbered episodes (the empty ones left out).
pub(crate) async fn servers(app: &App, post_id: Option<&Value>) -> Answer {
    let root = fetch(app, &format!("{}/api2.php?epid={}", episode_api(), encode(&js_string(post_id)))).await?;
    let post = post_id.cloned();
    let list = root.as_array().cloned().unwrap_or_default();
    let mut out = Vec::new();
    for server in list {
        let server_id = server.get("id");
        let mut episodes: Vec<Map<String, Value>> = server
            .get("server_data")
            .and_then(Value::as_array)
            .map(|items| {
                items.iter()
                    .map(|item| {
                        let slug = item.get("slug").map(text).unwrap_or_default();
                        let name = item.get("name").filter(|v| truthy(v)).or_else(|| item.get("slug")).map(text).unwrap_or_default();
                        let number = super::episode_label_number(item.get("name")).or_else(|| super::episode_label_number(item.get("slug")));
                        let token = match item.get("link").filter(|v| truthy(v)) {
                            Some(link) => js_string(Some(link)),
                            None => format!("{}v{}_{slug}", js_string(post.as_ref()), js_string(server_id)),
                        };
                        let mut episode = Map::new();
                        episode.insert("name".into(), json!(name));
                        episode.insert("slug".into(), json!(slug));
                        episode.insert("number".into(), number.map_or(Value::Null, json_number));
                        episode.insert("token".into(), json!(token));
                        if let Some(post) = &post {
                            episode.insert("postId".into(), post.clone());
                        }
                        episode
                    })
                    .collect()
            })
            .unwrap_or_default();
        super::number_titled_episodes(&mut episodes);
        if episodes.is_empty() {
            continue;
        }
        let mut entry = Map::new();
        if let Some(id) = server_id {
            entry.insert("id".into(), id.clone());
        }
        let name = server.get("server_name").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!(format!("Server {}", js_string(server_id))));
        entry.insert("name".into(), name);
        entry.insert("episodes".into(), Value::Array(episodes.into_iter().map(Value::Object).collect()));
        out.push(Value::Object(entry));
    }
    Ok(Value::Array(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn works() {
        assert_eq!(image("//img/a.jpg"), "https://rez1.ims1.top/350x/https://img/a.jpg");
        assert_eq!(image("https://rez1.ims1.top/x.jpg"), "https://rez1.ims1.top/x.jpg");
        assert_eq!(image("/local.jpg"), "/local.jpg");
        let work = anime(&json!({ "postid": 12, "name": " 이름 ", "postanigenres": "액션, 판타지|모험", "postanisstagid": "3,x,0,5", "anilistid": "154587" }));
        assert_eq!(work["id"], "12");
        assert_eq!(work["title"], "이름");
        assert_eq!(work["type"], "Anime");
        assert_eq!(work["genres"], json!([{ "name": "액션" }, { "name": "판타지" }, { "name": "모험" }]));
        assert_eq!(work["seriesTagIds"], json!([3, 5]));
        assert_eq!(work["anilistId"], 154587);
        let error = |text: &str| json_error(text.as_bytes(), &serde_json::from_str::<Value>(text).unwrap_err());
        assert_eq!(error("<html>"), "Unexpected token < in JSON at position 0");
        assert_eq!(error(""), "Unexpected end of JSON input");
        assert_eq!(error("{\"a\": 1"), "Unexpected end of JSON input");
    }
}

