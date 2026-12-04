//! Animenosub (animenosub.to, a WordPress anime theme): its cards (animenosubList), series page (animenosubDetail),
//! the episode links of a page (providerEpisodes, RE:Anime's last fallback too), and its parts of the home rails,
//! catalog, sorts, 업데이트순, 상세 필터 and 방영표.

use super::catalog::{self, base_facets, format_name, genre_name, highest, option, season_label, select_filter, unique, Filters};
use super::{absolute_url, dom, enc, js_text, number_or, or, provider_fetch, schedule_entry, week_kept, DOT};
use crate::ipc::meta::titles::{has_hangul, js_trim};
use crate::ipc::{js_number, js_number_format, js_string, json_number, text, truthy, Answer};
use crate::server::App;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

pub const WEB: &str = "https://animenosub.to";

async fn page(app: &App, url: &str) -> Result<String, String> {
    provider_fetch(app, url, false, Some(&format!("{WEB}/"))).await.map(|v| js_text(&v))
}

/// The cards' outer HTML, joined (as $.html(node) of each).
fn cards_html(doc: &scraper::Html, css: &str) -> (String, usize) {
    let cards = dom::all(doc, css);
    (cards.iter().map(|c| dom::outer_html(*c)).collect::<Vec<_>>().join(""), cards.len())
}

/// "…-episode-3-dub-uncensored" → its series' "-uncensored" (the first "-dub" taken out).
fn without_dub(suffix: &str) -> String {
    let lower = suffix.to_ascii_lowercase();
    let mut at = 0;
    while let Some(found) = lower[at..].find("-dub") {
        let start = at + found;
        let end = start + 4;
        if end == lower.len() || lower[end..].starts_with('-') {
            return format!("{}{}", &suffix[..start], &suffix[end..]);
        }
        at = start + 1;
    }
    suffix.to_string()
}

/// animenosubList: the works its links name (a series' page, or an episode's: "<series>-episode-N"), with the best picture.
pub fn list(html: &str, base: &str, only_results: bool) -> Vec<Value> {
    static SERIES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)-episode-[0-9]+[a-z]?((?:-[a-z]+)*)$").unwrap());
    static EPISODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)-episode-[0-9]+").unwrap());
    static EPISODE_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)-episode-([0-9]+)").unwrap());
    static BACKDROP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)background-image:[\s\u{feff}]*url\([\s\u{feff}]*['"]?([^'")]+)['"]?[\s\u{feff}]*\)"#).unwrap());
    static EPISODE_TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(?i)[\s\u{{feff}}]+episode[\s\u{{feff}}]+[0-9]+{DOT}*$")).unwrap());
    static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+").unwrap());
    static DASHES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[-_]+").unwrap());
    let doc = dom::load(html);
    let mut found: indexmap::IndexMap<String, Value> = indexmap::IndexMap::new();
    let mut backdrops: HashSet<String> = HashSet::new();
    for el in dom::all(&doc, "a[href]") {
        if only_results && dom::closest(el, "#sidebar, header, footer, nav").is_some() {
            continue;
        }
        let href = absolute_url(dom::attr(el, "href").unwrap_or(""), Some(base));
        if !href.starts_with(&format!("{WEB}/")) || (!href.contains("/anime/") && !EPISODE.is_match(&href)) {
            continue;
        }
        let Ok(parsed) = url::Url::parse(&href) else { continue };
        let episode_slug = parsed.path().split('/').filter(|s| !s.is_empty()).last().unwrap_or("").to_string();
        let series = if href.contains("/anime/") { episode_slug.clone() } else { SERIES.replace(&episode_slug, |c: &regex::Captures| without_dub(&c[1])).to_string() }.to_lowercase();
        if series.is_empty() || parsed.path() == "/anime/" {
            continue;
        }
        let container = dom::closest(el, "article,li,.item,.film-poster,.post,.ani,div");
        let img = dom::find_first(el, "img").or_else(|| container.and_then(|c| dom::find_first(c, "img")));
        let src = [dom::attr_of(img, "data-src"), dom::attr_of(img, "data-lazy-src"), dom::attr_of(img, "src")].into_iter().flatten().find(|s| !s.is_empty()).unwrap_or("").to_string();
        let backdrop = if src.is_empty() {
            let style = dom::closest(el, ".swiper-slide,article,li,.item").and_then(|b| dom::find_first(b, r#"[style*="background-image"]"#)).and_then(|b| dom::attr(b, "style")).unwrap_or("");
            BACKDROP.captures(style).map(|c| c[1].to_string()).unwrap_or_default()
        } else {
            String::new()
        };
        let picture = if !src.is_empty() { src.clone() } else { backdrop.clone() };
        let poster = if picture.is_empty() { String::new() } else { absolute_url(&picture, Some(base)) };
        let title = [
            dom::attr_of(img, "alt").map(str::to_string),
            container.and_then(|c| dom::find_first(c, "h1,h2,h3,h4,.title,.film-name,.post-title")).map(dom::text),
            Some(dom::text(el)),
        ]
        .into_iter()
        .flatten()
        .find(|t| !t.is_empty())
        .unwrap_or_default();
        let title = js_trim(&title).to_string();
        let title = js_trim(&EPISODE_TITLE.replace(&title, "")).to_string();
        let title = if title.is_empty() { DASHES.replace_all(&series, " ").to_string() } else { title };
        let id = format!("animenosub:{series}");
        let numbers: Vec<f64> = container.map(|c| dom::find(c, ".ans-num, .epx")).unwrap_or_default().into_iter().map(|n| DIGITS.find(&dom::text(n)).and_then(|m| m.as_str().parse::<f64>().ok()).filter(|v| *v != 0.0).unwrap_or(0.0)).collect();
        let from_slug = EPISODE_NUMBER.captures(&episode_slug).and_then(|c| c[1].parse::<f64>().ok()).unwrap_or(0.0);
        let uploaded = highest(numbers.into_iter().chain([from_slug]));
        let current = found.get(&id);
        let better = match current {
            None => true,
            Some(current) => !poster.is_empty() && (current["images"]["webp"]["large_image_url"].as_str().is_none_or(str::is_empty) || (backdrops.contains(&id) && !src.is_empty())),
        };
        if better {
            if !src.is_empty() || poster.is_empty() {
                backdrops.remove(&id);
            } else {
                backdrops.insert(id.clone());
            }
            let kind = js_trim(&container.and_then(|c| dom::find_first(c, ".typez")).map(dom::text).unwrap_or_default()).to_string();
            found.insert(id.clone(), json!({
                "provider": "animenosub", "id": series, "mal_id": id, "title": title, "title_english": "", "images": { "webp": { "large_image_url": poster } },
                "score": null, "year": "", "type": if kind.is_empty() { "Anime".to_string() } else { kind },
                "availableEpisodes": if uploaded == 0.0 { Value::Null } else { json_number(uploaded) }, "totalEpisodes": null, "episodes": null,
                "synopsis": "", "genres": [], "studios": [], "url": format!("{WEB}/anime/{series}/"),
            }));
        }
    }
    found.into_values().collect()
}

fn items(html: &str) -> Vec<Value> {
    list(html, &format!("{WEB}/"), false)
}

/// animenosubNative: the Japanese name among an "other names" line's.
fn native_of(text: &str) -> String {
    static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]*,[\s\u{feff}]*").unwrap());
    SPLIT
        .split(text)
        .map(|n| js_trim(n).to_string())
        .filter(|n| n.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c) || ('\u{3400}'..='\u{9fff}').contains(&c)) && !has_hangul(n))
        .last()
        .unwrap_or_default()
}

fn image_of(anime: &Map<String, Value>) -> String {
    or(&[anime.get("images").and_then(|i| i.get("webp")).and_then(|w| w.get("large_image_url"))]).map(js_text).unwrap_or_default()
}

/// animenosubDetail: the series page's title, story, genres, poster, Japanese name and year.
pub(super) fn detail_of(html: &str, original: &Map<String, Value>) -> Map<String, Value> {
    static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:19|20)[0-9]{2}").unwrap());
    static LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[:\s\u{feff}]").unwrap());
    let doc = dom::load(html);
    let heading = dom::text_of(dom::first(&doc, "h1,.film-name,.film-title,.anime-title,.post-title,.entry-title"));
    let title = js_trim(&if heading.is_empty() { original.get("title").map(text).unwrap_or_default() } else { heading }).to_string();
    let story = dom::text_of(dom::first(&doc, ".description,.desc,.synopsis,.film-description,.summary"));
    let story = if story.is_empty() { dom::attr_of(dom::first(&doc, "meta[name=description]"), "content").unwrap_or("").to_string() } else { story };
    let picture = [dom::attr_of(dom::first(&doc, "div.thumb img"), "src"), dom::attr_of(dom::first(&doc, "div.bigcover img"), "src")].into_iter().flatten().find(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| image_of(original));
    let base = original.get("url").map(js_text);
    let poster = absolute_url(&picture, base.as_deref());
    let mut genres: Vec<String> = Vec::new();
    for a in dom::all(&doc, r#"a[href*="/genre/"]"#) {
        let name = js_trim(&dom::text(a)).to_string();
        if !name.is_empty() && !genres.contains(&name) {
            genres.push(name);
        }
    }
    let native = native_of(&dom::text_of(dom::first(&doc, ".alter")));
    let info = |name: &str| {
        dom::all(&doc, ".spe span")
            .into_iter()
            .find(|span| LABEL.replace_all(&dom::text_of(dom::find_first(*span, "b")), "").to_lowercase() == name)
            .map(dom::text)
            .unwrap_or_default()
    };
    let (season, released) = (info("season"), info("released"));
    let year = YEAR.find(&season).or_else(|| YEAR.find(&released)).map(|m| json!(m.as_str())).or_else(|| or(&[original.get("year")]).cloned()).unwrap_or(json!(""));
    let mut out = original.clone();
    out.insert("title".into(), json!(title));
    out.insert("synopsis".into(), json!(js_trim(&story)));
    out.insert("genres".into(), json!(genres.iter().map(|n| json!({ "name": n })).collect::<Vec<_>>()));
    out.insert("images".into(), json!({ "webp": { "large_image_url": poster } }));
    if !native.is_empty() {
        out.insert("title_japanese".into(), json!(native));
    }
    out.insert("year".into(), year);
    out
}

/// A local date ("June 19, 2026", "2026-06-19") as new Date() reads it, as YYYY-MM-DD.
fn local_date(text: &str) -> String {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([A-Za-z]+)\.?\s+([0-9]{1,2}),?\s+([0-9]{4})$").unwrap());
    static ISO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([0-9]{4})-([0-9]{2})-([0-9]{2})$").unwrap());
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let text = js_trim(text);
    if let Some(c) = WORDS.captures(text) {
        let month = MONTHS.iter().position(|m| c[1].to_lowercase().starts_with(m));
        let day: u32 = c[2].parse().unwrap_or(0);
        if let Some(month) = month.filter(|_| (1..=31).contains(&day)) {
            return format!("{}-{:02}-{:02}", &c[3], month + 1, day);
        }
    }
    if let Some(c) = ISO.captures(text) {
        if super::parse_date(text).is_some() {
            return format!("{}-{}-{}", &c[1], &c[2], &c[3]);
        }
    }
    String::new()
}

/// providerEpisodes: the episode links of a page (Animenosub's "-episode-N", RE:Anime's /watch/…?ep=N).
pub fn provider_episodes(html: &str, provider: &str, anime: &Map<String, Value>) -> Vec<Map<String, Value>> {
    static NOSUB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)-episode-([0-9]+)([a-z]?)((?:-[a-z]+)*)/?$").unwrap());
    static WATCH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:episode|ep|#)?[\s\u{feff}]*([0-9]+)").unwrap());
    static DUB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|-)dub(?:-|$)").unwrap());
    let doc = dom::load(html);
    let base = anime.get("url").map(js_text);
    let mut episodes: Vec<Map<String, Value>> = Vec::new();
    for el in dom::all(&doc, "a[href]") {
        let href = absolute_url(dom::attr(el, "href").unwrap_or(""), base.as_deref());
        let Ok(parsed) = url::Url::parse(&href) else { continue };
        let found = if provider == "animenosub" {
            NOSUB.captures(parsed.path()).map(|c| (c[1].to_string(), c.get(2).map_or("", |m| m.as_str()).to_string(), c.get(3).map_or("", |m| m.as_str()).to_string()))
        } else if provider == "reanime" && parsed.path().contains("/watch/") {
            let ep = parsed.query_pairs().find(|(k, _)| k == "ep").map(|(_, v)| v.into_owned()).filter(|v| !v.is_empty()).unwrap_or_else(|| dom::text(el));
            WATCH.captures(&ep).map(|c| (c[1].to_string(), String::new(), String::new()))
        } else {
            None
        };
        let Some((digits, letter, suffix)) = found else { continue };
        let number = js_number(Some(&json!(digits)));
        let aired = if provider == "animenosub" { local_date(&dom::text_of(dom::find_first(el, ".epl-date"))) } else { String::new() };
        let mut episode = json!({
            "name": format!("{}{letter}", js_number_format(number)), "number": json_number(number), "url": href, "dub": DUB.is_match(&suffix), "provider": provider,
            "anilistId": or(&[anime.get("anilistId")]).cloned().unwrap_or(Value::Null),
        })
        .as_object()
        .cloned()
        .unwrap_or_default();
        if !aired.is_empty() {
            episode.insert("airedDate".into(), json!(aired));
        }
        episodes.push(episode);
    }
    let mut unique: indexmap::IndexMap<String, Map<String, Value>> = indexmap::IndexMap::new();
    for ep in episodes {
        let key = format!("{}:{}", js_string(ep.get("name")), js_string(ep.get("dub")));
        let replace = match unique.get(&key) {
            None => true,
            Some(known) => !known.get("airedDate").is_some_and(truthy) && ep.get("airedDate").is_some_and(truthy),
        };
        if replace {
            unique.insert(key, ep);
        }
    }
    let mut out: Vec<Map<String, Value>> = unique.into_values().collect();
    out.sort_by(|a, b| super::by(js_number(a.get("number")) - js_number(b.get("number"))));
    out
}

/// providerDetail of a page-based source (Animenosub; others' pages give their description only).
pub async fn detail(app: &App, anime: Map<String, Value>) -> Answer {
    let url = anime.get("url").map(js_text).unwrap_or_else(|| "undefined".into());
    let origin = url::Url::parse(&super::reanime_live(&url)).map_err(|_| "Invalid URL".to_string())?.origin().ascii_serialization();
    let html = js_text(&provider_fetch(app, &url, false, Some(&format!("{origin}/"))).await?);
    let provider = anime.get("provider").map(js_text).unwrap_or_else(|| "undefined".into());
    let mut detail = if provider == "animenosub" {
        detail_of(&html, &anime)
    } else {
        let doc = dom::load(&html);
        let mut d = anime.clone();
        match dom::attr_of(dom::first(&doc, "meta[name=description]"), "content").filter(|s| !s.is_empty()) {
            Some(meta) => {
                d.insert("synopsis".into(), json!(meta));
            }
            None => {
                if let Some(s) = anime.get("synopsis") {
                    d.insert("synopsis".into(), s.clone());
                }
            }
        }
        d
    };
    let episodes = provider_episodes(&html, &provider, &detail);
    if provider == "animenosub" {
        detail.insert("availableEpisodes".into(), json_number(highest(episodes.iter().map(|e| number_or(e.get("number"), 0.0)))));
    }
    Ok(json!({ "data": detail, "episodes": episodes, "unavailable": false }))
}

/// Home rails: this season's tag or the ongoing ones, most popular first (three pages), without "Upcoming".
pub async fn home(app: &App, season: bool) -> Answer {
    let (year, index) = catalog::season_now();
    let filter = if season { format!("season%5B0%5D={}-{year}", catalog::season_name(index).to_lowercase()) } else { "status=ongoing".into() };
    let pages = futures_util::future::join_all([1, 2, 3].map(|n| {
        let url = format!("{WEB}/anime/?{}{filter}&order=popular", if n > 1 { format!("page={n}&") } else { String::new() });
        async move { page(app, &url).await }
    }))
    .await;
    let mut data: Vec<Value> = Vec::new();
    for (at, html) in pages.into_iter().enumerate() {
        let html = match html {
            Ok(h) => h,
            Err(e) if at == 0 => return Err(e),
            Err(_) => String::new(),
        };
        let doc = dom::load(&html);
        let cards = dom::all(&doc, "article.bs");
        if cards.is_empty() {
            break;
        }
        let kept: String = cards
            .into_iter()
            .filter(|c| !dom::find(*c, ".ans-status-ribbon").into_iter().map(dom::text).collect::<String>().to_lowercase().contains("upcoming"))
            .map(dom::outer_html)
            .collect();
        for item in items(&kept) {
            if !data.iter().any(|known| known["mal_id"] == item["mal_id"]) {
                data.push(item);
            }
        }
    }
    Ok(json!({ "data": data, "label": if season { season_label(year, index) } else { String::new() } }))
}

/// provider:catalog: the site's search or its latest list, page by page.
pub async fn catalog(app: &App, query: Option<&str>, offset: &Value) -> Answer {
    let number = number_or(Some(offset), 1.0).max(1.0);
    let n = js_number_format(number);
    let url = match query {
        Some(q) if number > 1.0 => format!("{WEB}/page/{n}/?s={}", enc(q)),
        Some(q) => format!("{WEB}/?s={}", enc(q)),
        None if number == 1.0 => format!("{WEB}/"),
        None => format!("{WEB}/page/{n}/"),
    };
    let data = list(&page(app, &url).await?, &format!("{WEB}/"), query.is_some());
    let done = data.is_empty();
    Ok(json!({ "data": data, "offset": json_number(number), "nextOffset": json_number(number + 1.0), "done": done }))
}

/// sortedCatalog: the site's own orders.
pub async fn sorted(app: &App, sort: &str, offset: &Value) -> Answer {
    let number = number_or(Some(offset), 1.0).max(1.0);
    let order = match sort {
        "popular" => "popular",
        "score" => "rating",
        "year" => "latest",
        _ => "undefined",
    };
    let url = format!("{WEB}/anime/?{}order={order}", if number > 1.0 { format!("page={}&", js_number_format(number)) } else { String::new() });
    let html = page(app, &url).await?;
    let (cards, count) = cards_html(&dom::load(&html), "article.bs");
    Ok(json!({ "data": items(&cards), "offset": json_number(number), "nextOffset": json_number(number + 1.0), "done": count == 0 }))
}

pub async fn updates_page(app: &App, number: f64) -> Result<Vec<Value>, String> {
    let html = page(app, &format!("{WEB}/anime/?order=update&page={}", js_number_format(number))).await?;
    Ok(items(&cards_html(&dom::load(&html), "article.bs").0))
}

pub async fn facets(app: &App) -> Answer {
    let html = page(app, &format!("{WEB}/anime/")).await?;
    let doc = dom::load(&html);
    let values = |name: &str| -> Vec<(String, String)> {
        let options: Vec<Value> = dom::all(&doc, "input")
            .into_iter()
            .filter(|i| dom::attr(*i, "name") == Some(name))
            .map(|i| {
                let value = dom::attr(i, "value").unwrap_or("").to_string();
                let label = js_trim(&dom::parent(i).map(dom::text).unwrap_or_default()).to_string();
                option(&value, &if label.is_empty() { value.replace('-', " ") } else { label })
            })
            .filter(|o| o["value"] != "")
            .collect();
        unique(options).into_iter().map(|o| (js_string(o.get("value")), js_string(o.get("name")))).collect()
    };
    let seasons: Vec<String> = values("season[]").into_iter().map(|(v, _)| v).collect();
    let genres = values("genre[]");
    if genres.is_empty() && seasons.is_empty() {
        return Err("Animenosub 분류를 불러오지 못했습니다.".into());
    }
    static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-([0-9]{4})$").unwrap());
    let mut years: Vec<String> = Vec::new();
    for s in &seasons {
        if let Some(c) = YEAR.captures(s) {
            if !years.contains(&c[1].to_string()) {
                years.push(c[1].to_string());
            }
        }
    }
    years.sort_by(|a, b| super::by(js_number(Some(&json!(b))) - js_number(Some(&json!(a)))));
    let mapped = |name: &str, names: &[(&str, &str)]| -> Vec<Value> {
        values(name).into_iter().map(|(v, n)| option(&v, names.iter().find(|(k, _)| *k == v).map_or(n.as_str(), |(_, l)| l))).collect()
    };
    let mut out = base_facets();
    out.insert("genres".into(), json!(genres.iter().map(|(v, n)| option(v, &genre_name(n))).collect::<Vec<_>>()));
    out.insert("formats".into(), json!(values("type").iter().map(|(v, _)| option(v, &format_name(v))).collect::<Vec<_>>()));
    out.insert("year".into(), json!(!years.is_empty()));
    out.insert("season".into(), json!(!seasons.is_empty()));
    out.insert("seasons".into(), json!(seasons));
    out.insert("yearOptions".into(), json!(years.iter().map(|y| option(y, &format!("{y}년"))).collect::<Vec<_>>()));
    out.insert("sorts".into(), json!(["popular", "year", "updated", "score"]));
    let filters: Vec<Value> = vec![
        select_filter("studio", "제작사", values("studio[]").iter().map(|(v, n)| option(v, n)).collect()),
        select_filter("status", "방영 상태", mapped("status", &[("ongoing", "방영 중"), ("completed", "완결"), ("upcoming", "방영 예정"), ("hiatus", "휴방")])),
        select_filter("sub", "자막·더빙", mapped("sub", &[("sub", "자막"), ("dub", "더빙"), ("raw", "RAW")])),
        select_filter("order", "정렬", mapped("order", &[("title", "제목 A–Z"), ("titlereverse", "제목 Z–A"), ("update", "업데이트 최신순"), ("latest", "최신 등록순"), ("popular", "인기순"), ("rating", "평점순")])),
    ]
    .into_iter()
    .filter(|f| f["options"].as_array().is_some_and(|o| !o.is_empty()))
    .collect();
    out.insert("extraFilters".into(), json!(filters));
    Ok(Value::Object(out))
}

pub async fn browse(app: &App, f: Filters) -> Answer {
    let number = f.offset.max(1.0);
    let order = f.extra("order").map(str::to_string).unwrap_or_else(|| match f.sort.as_str() {
        "popular" => "popular".into(),
        "year" => "latest".into(),
        "updated" => "update".into(),
        "score" => "rating".into(),
        _ => "undefined".into(),
    });
    let n = js_number_format(number);
    let mut pairs: Vec<(String, String)> = vec![("page".into(), n.clone()), ("order".into(), order)];
    let mut push = |k: &str, v: &str| {
        if !v.is_empty() {
            pairs.push((k.into(), v.into()));
        }
    };
    push("genre[0]", &f.genre);
    push("type", &f.format);
    push("studio[0]", f.extra("studio").unwrap_or(""));
    push("status", f.extra("status").unwrap_or(""));
    push("sub", f.extra("sub").unwrap_or(""));
    if !f.year.is_empty() {
        let wanted = format!("{}-{}", f.season.to_lowercase(), f.year);
        let seasons: Vec<String> = f.taxonomy.get("seasons").and_then(Value::as_array).into_iter().flatten().map(js_text).filter(|v| v.ends_with(&format!("-{}", f.year)) && (f.season.is_empty() || *v == wanted)).collect();
        if seasons.is_empty() {
            return Ok(json!({ "data": [], "nextOffset": json_number(number), "done": true }));
        }
        for (i, v) in seasons.iter().enumerate() {
            pairs.push((format!("season[{i}]"), v.clone()));
        }
    }
    let q = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs.iter()).finish();
    let html = page(app, &format!("{WEB}/anime/?{q}")).await?;
    let (cards, count) = cards_html(&dom::load(&html), "article.bs");
    Ok(json!({ "data": items(&cards), "nextOffset": json_number(number + 1.0), "done": count == 0 }))
}

pub async fn schedule_items(app: &Arc<App>, day: i64, monday: &str) -> Result<Vec<Value>, String> {
    const DAYS: [&str; 7] = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];
    let html = week_kept(app, format!("animenosub:week:{monday}"), |app| async move {
        provider_fetch(&app, &format!("{WEB}/schedule/"), false, None).await
    })
    .await?;
    let doc = dom::load(&js_text(&html));
    if dom::first(&doc, ".schedulepage").is_none() {
        return Err("Animenosub 방영표를 읽지 못했습니다.".into());
    }
    Ok(dom::all(&doc, &format!(".schedulepage.sch_{} .bs", DAYS[day as usize])).into_iter().filter_map(|node| items(&dom::outer_html(node)).into_iter().next()).map(schedule_entry).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards() {
        let html = format!(r#"<div id="sidebar"><a href="{WEB}/anime/side/">Side</a></div>
            <article class="bs"><a href="/one-piece-episode-12-dub-uncensored/"><img data-src="/p.jpg" alt="One Piece Episode 12 Dub"></a><span class="epx">Ep 12</span><div class="typez">TV</div></article>
            <div class="swiper-slide"><div style="background-image: url('/b.jpg')"></div><a href="/anime/one-piece-uncensored/">x</a></div>"#);
        let list = list(&html, &format!("{WEB}/"), true);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["id"], json!("one-piece-uncensored"));
        assert_eq!(list[0]["title"], json!("One Piece"));
        assert_eq!(list[0]["availableEpisodes"], json!(12));
        assert_eq!(list[0]["images"]["webp"]["large_image_url"], json!(format!("{WEB}/p.jpg")));
        assert_eq!(native_of("Siedmiu, The Seven, マロニエ王国の七人の騎士"), "マロニエ王国の七人の騎士");
        assert_eq!(local_date("June 19, 2026"), "2026-06-19");
        assert_eq!(without_dub("-dub-uncensored"), "-uncensored");
    }
}
