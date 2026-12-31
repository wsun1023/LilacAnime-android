//! The catalog pages over the sources (main.cjs' homeShows, provider:catalog, sortedCatalog and providerDetail;
//! catalog-browser.cjs; catalog-updates.cjs), for RE:Anime, Miruro, Animenosub, 링크애니 and Linkkf. 애니24 answers its
//! own (ohli24.rs). RE:Anime's and Linkkf's sorted lists read the catalog index (index.rs).

use super::{animenosub, js_max, kept, linkani, linkkf, local_now, miruro, moeni, number_or, reanime};
use crate::ipc::{js_number, js_number_format, js_string, json_number, text, truthy, Answer};
use crate::server::App;
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub const SORTED_PAGE: f64 = 36.0;
const SEASONS: [&str; 4] = ["WINTER", "SPRING", "SUMMER", "FALL"];

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let arg = |i: usize| args.get(i);
    match channel {
        "provider:season" | "provider:airing" => {
            let provider = arg(0)?.as_str()?;
            Some(home(app, provider, channel == "provider:season").await)
        }
        "provider:catalog" => catalog(app, arg(0)?.as_str()?, arg(1), arg(2), arg(3)).await,
        "provider:detail" => Some(detail(app, arg(0)?.as_object()?.clone()).await),
        "catalog:updates" => Some(updates(app, &arg(0).map(text).unwrap_or_default(), arg(1)).await),
        "catalog:facets" => Some(facets(app, &arg(0).map(text).unwrap_or_default()).await),
        "catalog:browse" => {
            let request = arg(1).filter(|r| truthy(r)).and_then(Value::as_object).cloned().unwrap_or_default();
            browse(app, &arg(0).map(text).unwrap_or_default(), request).await
        }
        _ => None,
    }
}

// ------------------------------------------------------------------------------------------------- home & lists

/// The anime calendar's season of now: (year, 0 winter … 3 fall).
pub fn season_now() -> (i64, usize) {
    let (year, month, _) = local_now();
    (year, (month / 3) as usize)
}

pub fn season_name(index: usize) -> &'static str {
    SEASONS[index]
}

pub fn season_label(year: i64, index: usize) -> String {
    format!("{year} {}", ["겨울", "봄", "여름", "가을"][index])
}

/// provider:season / provider:airing: kept ten minutes, shared while asked.
async fn home(app: &Arc<App>, provider: &str, season: bool) -> Answer {
    let key = format!("{provider}|{}", if season { "season" } else { "airing" });
    let provider = provider.to_string();
    kept(app, |a| &a.ipc.sites.home, key, 600_000.0, usize::MAX, move |app| async move {
        match provider.as_str() {
            "reanime" => reanime::home(&app, season).await,
            "miruro" => miruro::home(&app, season).await,
            "animenosub" => animenosub::home(&app, season).await,
            "moeni" => moeni::home(&app, season).await,
            "linkani" => linkani::home(&app, season).await,
            _ => Err("지원하지 않는 콘텐츠 소스입니다.".into()),
        }
    })
    .await
}

/// provider:catalog: a search or the source's list, page by page; with a sort (and no search), sortedCatalog.
async fn catalog(app: &Arc<App>, provider: &str, query: Option<&Value>, offset: Option<&Value>, sort: Option<&Value>) -> Option<Answer> {
    let query = query.cloned().unwrap_or(json!(""));
    let offset = offset.cloned().unwrap_or(json!(0));
    let sort = sort.cloned().unwrap_or(json!(""));
    if truthy(&sort) && !truthy(&query) {
        return sorted(app, provider, &js_string(Some(&sort)), &offset).await;
    }
    let query = if truthy(&query) { Some(js_string(Some(&query))) } else { None };
    Some(match provider {
        "reanime" => reanime::catalog(app, query.as_deref(), &offset).await,
        "animenosub" => animenosub::catalog(app, query.as_deref(), &offset).await,
        "moeni" => moeni::catalog(app, query.as_deref(), &offset).await,
        "linkani" => linkani::catalog(app, query.as_deref(), &offset).await,
        "miruro" => miruro::catalog(app, query.as_deref(), &offset).await,
        _ => Err("지원하지 않는 콘텐츠 소스입니다.".into()),
    })
}

async fn sorted(app: &Arc<App>, provider: &str, sort: &str, offset: &Value) -> Option<Answer> {
    if sort == "updated" {
        return Some(updates(app, provider, Some(offset)).await);
    }
    Some(match provider {
        "reanime" | "linkkf" => super::index::sorted_page(app, provider, sort, offset),
        "miruro" => miruro::sorted(app, sort, offset).await,
        "moeni" if sort == "popular" => moeni::popular(app).await,
        "linkani" if sort == "popular" => linkani::popular(app, offset).await,
        "animenosub" => animenosub::sorted(app, sort, offset).await,
        _ => Err("이 소스는 정렬을 지원하지 않습니다.".into()),
    })
}

/// A page of a whole list (slice(at, at + 36)).
pub fn slice_page(list: &[Value], at: f64) -> Vec<Value> {
    let start = (at.trunc().max(0.0) as usize).min(list.len());
    let end = ((at + SORTED_PAGE).trunc().max(0.0) as usize).min(list.len()).max(start);
    list[start..end].to_vec()
}

/// provider:detail (providerDetail): kept five minutes (200 at most), shared while asked.
async fn detail(app: &Arc<App>, anime: Map<String, Value>) -> Answer {
    let named = [anime.get("url"), anime.get("id")].into_iter().flatten().find(|v| truthy(v)).or(anime.get("mal_id"));
    let key = format!("{}|{}", js_string(anime.get("provider")), js_string(named));
    kept(app, |a| &a.ipc.sites.detail, key, 300_000.0, 200, move |app| async move {
        match anime.get("provider").and_then(Value::as_str) {
            Some("miruro") => miruro::detail(&app, anime).await,
            Some("moeni") => moeni::detail(&app, anime).await,
            Some("linkani") => linkani::detail(&app, anime).await,
            Some("reanime") => reanime::detail(&app, anime).await,
            _ => animenosub::detail(&app, anime).await,
        }
    })
    .await
}

// ---------------------------------------------------------------------------------------------------- 내 목록

const LIBRARY_SOURCES: [&str; 6] = ["moeni", "reanime", "miruro", "animenosub", "ohli24", "linkani"];

/// library:refresh: what saved works have now, read from their pages, three at a time, 40 a call, in the order they
/// come; a work that cannot be read is left out.
pub async fn library_refresh(app: &Arc<App>, list: Option<&Value>) -> Value {
    use futures_util::StreamExt;
    let items: Vec<Map<String, Value>> = list
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter(|anime| {
            anime.get("provider").and_then(Value::as_str).is_some_and(|p| LIBRARY_SOURCES.contains(&p))
                && !matches!(anime.get("mal_id"), None | Some(Value::Null))
                && (anime.get("url").is_some_and(truthy) || anime.get("id").is_some_and(truthy))
        })
        .take(40)
        .cloned()
        .collect();
    let results: Vec<Option<Value>> = futures_util::stream::iter(items)
        .map(|anime| {
            let app = app.clone();
            async move {
                let mal_id = anime.get("mal_id").cloned().unwrap_or(Value::Null);
                let answer = if anime.get("provider").and_then(Value::as_str) == Some("ohli24") {
                    super::ohli24::call(&app, "provider:detail", &[Value::Object(anime)]).await?
                } else {
                    detail(&app, anime).await
                };
                let answer = answer.ok()?;
                let mut out = Map::new();
                out.insert("mal_id".into(), mal_id);
                out.extend(library_facts(answer.get("data").unwrap_or(&Value::Null), answer.get("episodes"), super::now_ms()));
                Some(Value::Object(out))
            }
        })
        .buffer_unordered(3)
        .collect()
        .await;
    Value::Array(results.into_iter().flatten().collect())
}

/// libraryFacts: a saved work's counts as its page gives them, and the day of its latest episode that is out.
fn library_facts(data: &Value, episodes: Option<&Value>, now: f64) -> Map<String, Value> {
    let mut latest = 0.0;
    for episode in episodes.and_then(Value::as_array).into_iter().flatten() {
        if episode.get("playable") == Some(&Value::Bool(false)) {
            continue;
        }
        let aired = episode.get("airedDate").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
        if let Some(time) = super::parse_date(&aired) {
            if time <= now + 12.0 * 3_600_000.0 && time > latest {
                latest = time;
            }
        }
    }
    let count = |value: Option<&Value>| match value {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(s)) if s.is_empty() => Value::Null,
        Some(v) => {
            let n = js_number(Some(v));
            if n.is_finite() { json_number(n.max(0.0)) } else { Value::Null }
        }
    };
    let mut facts = Map::new();
    facts.insert("availableEpisodes".into(), count(data.get("availableEpisodes")));
    facts.insert("totalEpisodes".into(), count(data.get("totalEpisodes")));
    facts.insert("episodes".into(), count(data.get("episodes")));
    facts.insert("status".into(), json!(data.get("status").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default()));
    for key in ["subbed", "dubbed"] {
        if !matches!(data.get(key), None | Some(Value::Null)) {
            facts.insert(key.into(), count(data.get(key)));
        }
    }
    facts.insert("updatedAt".into(), json!(if latest != 0.0 { super::iso_string(latest) } else { String::new() }));
    facts
}

// ------------------------------------------------------------------------------------------------------ updates

/// catalog:updates (catalog-updates.cjs' page).
pub async fn updates(app: &Arc<App>, provider: &str, offset: Option<&Value>) -> Answer {
    if !matches!(provider, "reanime" | "miruro" | "animenosub" | "ohli24" | "linkani") {
        return Err("이 소스는 회차 업데이트순을 제공하지 않습니다.".into());
    }
    let at = number_or(offset, 0.0).max(0.0);
    if matches!(provider, "reanime" | "miruro") {
        let all = snapshot(app, provider).await?;
        let all = all.as_array().cloned().unwrap_or_default();
        let note = if provider == "miruro" { "최근 2주간 방영된 회차 기준입니다." } else { "소스의 최근 회차 업데이트 목록입니다." };
        return Ok(json!({ "data": slice_page(&all, at), "nextOffset": json_number(at + SORTED_PAGE), "total": all.len(), "done": at + SORTED_PAGE >= all.len() as f64, "note": note }));
    }
    let number = at.max(1.0);
    let owned = provider.to_string();
    kept(app, |a| &a.ipc.sites.updates, format!("{provider}:{}", js_number_format(number)), 300_000.0, usize::MAX, move |app| async move {
        let data = match owned.as_str() {
            "animenosub" => animenosub::updates_page(&app, number).await?,
            "linkani" => linkani::updates_page(&app, number).await?,
            _ => return super::ohli24::call(&app, "catalog:updates", &[json!("ohli24"), json_number(number)]).await.unwrap_or_else(|| Err(String::new())),
        };
        let done = data.is_empty();
        Ok(json!({ "data": data, "nextOffset": json_number(number + 1.0), "done": done, "note": "소스의 최근 회차 업데이트 목록입니다." }))
    })
    .await
}

/// A source's latest-episode list, newest first (five minutes).
pub async fn snapshot(app: &Arc<App>, provider: &str) -> Result<Value, String> {
    let owned = provider.to_string();
    kept(app, |a| &a.ipc.sites.updates, format!("{provider}:snapshot"), 300_000.0, usize::MAX, move |app| async move {
        if owned == "reanime" { reanime::snapshot(&app).await } else { miruro::snapshot(&app).await }
    })
    .await
}

// ------------------------------------------------------------------------------------------------------- facets

pub fn option(value: &str, name: &str) -> Value {
    json!({ "value": value, "name": name })
}

pub fn select_filter(key: &str, label: &str, options: Vec<Value>) -> Value {
    json!({ "key": key, "label": label, "options": options })
}

/// unique: the last of a value wins, at the first one's place.
pub fn unique(options: Vec<Value>) -> Vec<Value> {
    let mut map: indexmap::IndexMap<String, Value> = indexmap::IndexMap::new();
    for item in options {
        map.insert(js_string(item.get("value")), item);
    }
    map.into_values().collect()
}

/// genreName: the Korean name of a genre the sources write in English.
pub fn genre_name(name: &str) -> String {
    const NAMES: [(&str, &str); 18] = [("action", "액션"), ("adventure", "모험"), ("comedy", "코미디"), ("drama", "드라마"), ("fantasy", "판타지"), ("horror", "공포"), ("mystery", "미스터리"), ("romance", "로맨스"), ("sci-fi", "SF"), ("slice of life", "일상"), ("sports", "스포츠"), ("supernatural", "초자연"), ("psychological", "심리"), ("thriller", "스릴러"), ("music", "음악"), ("mecha", "메카"), ("ecchi", "에치"), ("mahou shoujo", "마법소녀")];
    let lower = name.to_lowercase();
    let spaced = lower.replace('-', " ");
    NAMES.iter().find(|(k, _)| *k == spaced).or_else(|| NAMES.iter().find(|(k, _)| *k == lower)).map_or(name.to_string(), |(_, v)| v.to_string())
}

/// formatName
pub fn format_name(name: &str) -> String {
    const NAMES: [(&str, &str); 12] = [("TV", "TV 애니"), ("MOVIE", "극장판"), ("OVA", "OVA"), ("ONA", "웹 애니"), ("SPECIAL", "스페셜"), ("TV_SHORT", "단편 TV"), ("MUSIC", "뮤직비디오"), ("LIVE ACTION", "실사"), ("BD", "BD"), ("CM", "광고"), ("PV", "프로모션 영상"), ("TV SPECIAL", "TV 스페셜")];
    let upper = name.to_uppercase();
    NAMES.iter().find(|(k, _)| *k == upper).map_or(name.to_string(), |(_, v)| v.to_string())
}

/// What every source's 상세 필터 starts from.
pub fn base_facets() -> Map<String, Value> {
    json!({ "genres": [], "formats": [], "year": false, "season": false, "yearOptions": [], "extraFilters": [], "sorts": ["default"], "note": "" }).as_object().cloned().unwrap_or_default()
}

/// catalog:facets: kept ten minutes, shared while asked.
pub async fn facets(app: &Arc<App>, provider: &str) -> Answer {
    let owned = provider.to_string();
    kept(app, |a| &a.ipc.sites.facets, provider.to_string(), 600_000.0, usize::MAX, move |app| async move {
        match owned.as_str() {
            "reanime" => reanime::facets(&app).await,
            "animenosub" => animenosub::facets(&app).await,
            "linkkf" => linkkf_facets(&app).await,
            "miruro" => Ok(miruro::facets()),
            "linkani" => linkani::facets(&app).await,
            _ => Err("이 콘텐츠 소스는 상세 필터를 지원하지 않습니다.".into()),
        }
    })
    .await
}

async fn linkkf_facets(app: &App) -> Answer {
    let tags = linkkf::filter_tags(app).await?;
    let list = |key: &str| tags.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let (genres, formats, years) = (list("genres"), list("formats"), list("years"));
    if genres.is_empty() && formats.is_empty() && years.is_empty() {
        return Err("Linkkf 분류를 불러오지 못했습니다.".into());
    }
    let convert = |items: &[Value]| items.iter().map(|tag| option(&js_string(tag.get("id")), &js_string(tag.get("name")))).collect::<Vec<_>>();
    let mut out = base_facets();
    out.insert("genres".into(), json!(convert(&genres)));
    out.insert("formats".into(), json!(convert(&formats)));
    out.insert("year".into(), json!(!years.is_empty()));
    out.insert("yearOptions".into(), json!(convert(&years)));
    out.insert("note".into(), json!("연도는 Linkkf의 분류를 따릅니다. 별도의 분기 정보는 제공하지 않습니다."));
    Ok(Value::Object(out))
}

// ------------------------------------------------------------------------------------------------------- browse

/// A 상세 필터 request as checked against the source's facets.
pub struct Filters {
    pub taxonomy: Value,
    pub genre: String,
    pub format: String,
    pub year: String,
    pub season: String,
    pub extras: indexmap::IndexMap<String, String>,
    pub sort: String,
    pub offset: f64,
    pub request: Map<String, Value>,
}

impl Filters {
    pub fn extra(&self, key: &str) -> Option<&str> {
        self.extras.get(key).map(String::as_str)
    }
}

/// catalog:browse.
async fn browse(app: &Arc<App>, provider: &str, request: Map<String, Value>) -> Option<Answer> {
    let taxonomy = match facets(app, provider).await {
        Ok(t) => t,
        Err(e) => return Some(Err(e)),
    };
    let filters = match check(provider, taxonomy, request) {
        Ok(f) => f,
        Err(e) => return Some(Err(e)),
    };
    Some(match provider {
        "reanime" => reanime::browse(app, filters).await,
        "miruro" => miruro::browse(app, filters).await,
        "linkkf" => linkkf_browse(app, filters).await,
        "animenosub" => animenosub::browse(app, filters).await,
        _ => linkani::browse(app, filters).await,
    })
}

fn check(provider: &str, taxonomy: Value, request: Map<String, Value>) -> Result<Filters, String> {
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
    let has_year = taxonomy.get("year").is_some_and(truthy);
    if !year.is_empty() && (!has_year || (if years.is_empty() { !year.chars().all(|c| c.is_ascii_digit()) || js_number(Some(&json!(year))) <= 0.0 } else { !years.contains(&year) })) {
        return Err("연도를 다시 선택해 주세요.".into());
    }
    if !season.is_empty() && (!taxonomy.get("season").is_some_and(truthy) || !SEASONS.contains(&season.as_str()) || year.is_empty()) {
        return Err("분기와 연도를 함께 선택해 주세요.".into());
    }
    let filters = taxonomy.get("extraFilters").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut extras = indexmap::IndexMap::new();
    for filter in &filters {
        let key = js_string(filter.get("key"));
        let label = js_string(filter.get("label"));
        let value = match request.get(&key) {
            None | Some(Value::Null) => String::new(),
            Some(v) => super::super::meta::titles::js_trim(&js_string(Some(v))).to_string(),
        };
        if value.is_empty() {
            continue;
        }
        if let Some(options) = filter.get("options").and_then(Value::as_array) {
            if !options.iter().any(|o| js_string(o.get("value")) == value) {
                return Err(format!("{label}를 다시 선택해 주세요."));
            }
        }
        if filter.get("type").and_then(Value::as_str) == Some("number") {
            let n = js_number(Some(&json!(value)));
            if !n.is_finite() || n < js_number(filter.get("min")) || n > js_number(filter.get("max")) {
                return Err(format!("{label} 범위를 확인해 주세요."));
            }
        }
        if filter.get("maxLength").is_some_and(truthy) && value.encode_utf16().count() as f64 > js_number(filter.get("maxLength")) {
            return Err(format!("{label} 입력이 너무 깁니다."));
        }
        extras.insert(key, value);
    }
    for key in ["status", "country", "source", "adult", "tag", "scoreMin", "scoreMax", "weekday", "order", "studio", "character", "staff", "audio", "rating", "sub"] {
        if request.get(key).is_some_and(|v| v != "") && !filters.iter().any(|f| f.get("key").and_then(Value::as_str) == Some(key)) {
            return Err("이 소스에서 지원하지 않는 필터입니다.".into());
        }
    }
    if let (Some(min), Some(max)) = (extras.get("scoreMin"), extras.get("scoreMax")) {
        if js_number(Some(&json!(min))) > js_number(Some(&json!(max))) {
            return Err("최소 평점은 최대 평점보다 작거나 같아야 합니다.".into());
        }
    }
    let sorts: Vec<String> = taxonomy.get("sorts").and_then(Value::as_array).into_iter().flatten().map(|s| js_string(Some(s))).collect();
    let sort = request.get("sort").and_then(Value::as_str).filter(|s| sorts.iter().any(|x| x == s)).map(str::to_string).unwrap_or_else(|| sorts.first().cloned().unwrap_or_default());
    if provider == "reanime" && sort == "updated" && !extras.is_empty() {
        return Err("RE:Anime의 추가 조건은 인기순·최신순·평점순에서 사용할 수 있습니다.".into());
    }
    let offset = number_or(request.get("offset"), 0.0).trunc().max(0.0);
    Ok(Filters { taxonomy, genre, format, year, season, extras, sort, offset, request })
}

async fn linkkf_browse(app: &App, f: Filters) -> Answer {
    let page = f.offset.max(1.0);
    let ids = |v: &str| if v.is_empty() { json!([]) } else { json!([json_number(js_number(Some(&json!(v))))]) };
    let request = json!({ "page": json_number(page), "limit": 36, "seasonTypeIds": ids(&f.format), "genreIds": ids(&f.genre), "yearIds": ids(&f.year) });
    let root = linkkf::filter(app, request.as_object().cloned().unwrap_or_default()).await?;
    let mut out = root.as_object().cloned().unwrap_or_default();
    let empty = out.get("data").and_then(Value::as_array).is_none_or(Vec::is_empty);
    let total_pages = number_or(out.get("totalPages"), 1.0);
    out.insert("nextOffset".into(), json_number(page + 1.0));
    out.insert("done".into(), json!(empty || page >= total_pages));
    Ok(Value::Object(out))
}

/// Math.max(0, …numbers)
pub fn highest(numbers: impl IntoIterator<Item = f64>) -> f64 {
    js_max(std::iter::once(0.0).chain(numbers))
}
