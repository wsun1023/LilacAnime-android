//! The catalog index (main.cjs' CATALOGS and buildCatalogIndexes): the whole list of the source in use (RE:Anime,
//! Animenosub, Linkkf), kept in {provider}-index.json and refreshed daily in the background, and the Korean names of
//! its works (Wikidata in bulk for RE:Anime, then TMDB one by one; Linkkf's are Korean already), kept in the display
//! title store. It answers the Korean catalog search, RE:Anime's and Linkkf's whole-catalog orders, RE:Anime's
//! release order with filters, Linkkf's search, and Node's Korean-site subtitle lookup (catalog-index:items).

use super::{animenosub, catalog, key_of, linkkf, now_ms, number_or, reanime, LOCAL_OFFSET_MS};
use catalog::slice_page as slice_page_at;
use crate::ipc::meta::display::{self, index_korean, with_store};
use crate::ipc::meta::titles::{compare_key, compare_key_of, has_hangul, js_len, js_space};
use crate::ipc::meta::{read_cache, tmdb_key, write_cache};
use crate::ipc::{js_number, js_string, json_number, text, truthy, Answer};
use crate::server::App;
use futures_util::StreamExt;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

const DAY: f64 = 86_400_000.0;
const SOURCES: [(&str, &str); 3] = [("reanime", "Re:Anime"), ("animenosub", "Animenosub"), ("linkkf", "Linkkf")];

fn label(provider: &str) -> Option<&'static str> {
    SOURCES.iter().find(|(p, _)| *p == provider).map(|(_, l)| *l)
}

pub struct Index {
    pub items: Arc<Vec<Value>>,
    updated: f64,
    wikidata: f64,
    metadata_version: f64,
    tried: Map<String, Value>,
    status: String,
    tmdb_error: Value,
    tmdb_retry_at: f64,
}

#[derive(Default)]
pub struct State {
    indexes: Mutex<HashMap<String, Index>>,
    /// activeCatalogSource: the source in use; only that one loads.
    active: Mutex<String>,
    running: AtomicBool,
    catalog_retry: Mutex<Option<JoinHandle<()>>>,
    title_retry: Mutex<Option<JoinHandle<()>>>,
    interval: AtomicBool,
    /// Whole-catalog orders by provider:sort, with the list they were made from.
    sorted: Mutex<HashMap<String, (Arc<Vec<Value>>, Arc<Vec<Value>>)>>,
    saves: Mutex<HashMap<String, u64>>,
    save_number: AtomicU64,
}

fn state(app: &App) -> &State {
    &app.ipc.sites.index
}

fn active(app: &App) -> String {
    state(app).active.lock().unwrap().clone()
}

/// catalogIndex: a provider's index, read from disk on first use.
fn with_index<T>(app: &App, provider: &str, f: impl FnOnce(&mut Index) -> T) -> T {
    let mut indexes = state(app).indexes.lock().unwrap();
    let index = indexes.entry(provider.to_string()).or_insert_with(|| {
        let file = read_cache(app, &format!("{provider}-index.json"));
        let mut index = Index {
            items: Arc::new(file.get("items").and_then(Value::as_array).cloned().unwrap_or_default()),
            updated: js_number(file.get("updated")),
            wikidata: js_number(file.get("wikidata")),
            metadata_version: js_number(file.get("metadataVersion")),
            tried: file.get("tried").and_then(Value::as_object).cloned().unwrap_or_default(),
            status: "idle".into(),
            tmdb_error: Value::Null,
            tmdb_retry_at: 0.0,
        };
        let file_status = file.get("status").filter(|v| truthy(v)).map(text);
        if let Some(status) = file_status {
            index.status = status;
        }
        if index.updated.is_nan() {
            index.updated = 0.0;
        }
        if index.wikidata.is_nan() {
            index.wikidata = 0.0;
        }
        if provider == "reanime" && !(number_or(Some(&json_number(index.metadata_version)), 0.0) >= 1.0) {
            index.items = Arc::new(Vec::new());
            index.updated = 0.0;
            index.metadata_version = 1.0;
        }
        for (key, value) in read_cache(app, &format!("{provider}-tried.json")) {
            index.tried.insert(key, value);
        }
        index
    });
    f(index)
}

pub fn items(app: &App, provider: &str) -> Arc<Vec<Value>> {
    with_index(app, provider, |index| index.items.clone())
}

/// catalog-index:refs (Node's Korean-site subtitle lookup): each entry's id, AniList id and Japanese title.
pub fn refs(app: &App, provider: &str) -> Value {
    if label(provider).is_none() {
        return json!([]);
    }
    let pick = |item: &Value, key: &str| item.get(key).cloned().unwrap_or(Value::Null);
    Value::Array(items(app, provider).iter().map(|item| json!({ "id": pick(item, "id"), "anilistId": pick(item, "anilistId"), "title_japanese": pick(item, "title_japanese") })).collect())
}

/// saveCatalogFile: written two seconds after the last change.
fn save_file(app: &Arc<App>, name: String, value: fn(&App, &str) -> Map<String, Value>, provider: String) {
    let number = state(app).save_number.fetch_add(1, Ordering::SeqCst) + 1;
    state(app).saves.lock().unwrap().insert(name.clone(), number);
    let app = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        if state(&app).saves.lock().unwrap().get(&name) == Some(&number) {
            let data = value(&app, &provider);
            write_cache(&app, &format!("{name}.json"), &data);
        }
    });
}

fn save_index(app: &Arc<App>, provider: &str) {
    save_file(app, format!("{provider}-index"), |app, provider| {
        with_index(app, provider, |i| {
            let mut map = Map::new();
            map.insert("items".into(), Value::Array(i.items.as_ref().clone()));
            map.insert("updated".into(), json_number(i.updated));
            map.insert("wikidata".into(), json_number(i.wikidata));
            map.insert("metadataVersion".into(), json_number(if i.metadata_version.is_nan() || i.metadata_version == 0.0 { 0.0 } else { i.metadata_version }));
            map
        })
    }, provider.to_string());
}

fn save_tried(app: &Arc<App>, provider: &str) {
    save_file(app, format!("{provider}-tried"), |app, provider| with_index(app, provider, |i| i.tried.clone()), provider.to_string());
}

// ------------------------------------------------------------------------------------------------------- state

/// catalogIndexState: the source in use, how far its list and Korean names are.
pub fn index_state(app: &App) -> Value {
    let active = active(app);
    with_store(app, |store| index_state_with(app, &active, store))
}

fn index_state_with(app: &App, active: &str, store: &Map<String, Value>) -> Value {
    let sources: Vec<Value> = SOURCES
        .iter()
        .filter(|(p, _)| *p == active)
        .map(|(provider, label)| {
            with_index(app, provider, |index| {
                let korean = if *provider == "linkkf" { Value::Null } else { json!(index.items.iter().filter(|item| !index_korean(store, provider, item).is_empty()).count()) };
                json!({
                    "provider": provider, "label": label, "status": index.status,
                    "error": if truthy(&index.tmdb_error) { index.tmdb_error.clone() } else { Value::Null },
                    "retryAt": if index.tmdb_retry_at.is_nan() { json!(0) } else { json_number(index.tmdb_retry_at) },
                    "total": index.items.len(), "korean": korean,
                })
            })
        })
        .collect();
    json!({ "tmdb": !tmdb_key(app).is_empty(), "sources": sources })
}

fn report(app: &App, provider: &str, status: &str) {
    with_index(app, provider, |i| i.status = status.to_string());
    app.send("catalog-index:state", &index_state(app));
}

/// storeIndexKorean: the bare name kept (cleaned and given its season when shown); src says where it came from.
fn store_korean(app: &App, provider: &str, item: &Value, ko: &str, src: &str) {
    if display::with_season(ko, item.get("title"), item.get("type")).is_empty() {
        return;
    }
    let key = format!("{provider}:{}", js_string(item.get("id")));
    with_store(app, |store| {
        let en = store.get(&key).and_then(|e| e.get("en")).filter(|v| truthy(v)).cloned().or_else(|| item.get("title").cloned());
        let mut entry = Map::new();
        entry.insert("ko".into(), json!(ko));
        if let Some(en) = en {
            entry.insert("en".into(), en);
        }
        entry.insert("src".into(), json!(src));
        entry.insert("time".into(), json_number(now_ms()));
        store.insert(key, Value::Object(entry));
    });
}

// -------------------------------------------------------------------------------------------------- the lists

/// fetchReanimeCatalog: about 20,000 entries, 100 a request, four at a time, most popular first.
async fn fetch_reanime(app: &Arc<App>) -> Result<Vec<Value>, String> {
    let web = reanime::WEB;
    let page = |offset: f64| {
        let app = app.clone();
        async move { super::provider_fetch(&app, &format!("{web}/api/v1/search?limit=100&offset={}", crate::ipc::js_number_format(offset)), true, Some(&format!("{web}/search"))).await }
    };
    let first = page(0.0).await?;
    let total = number_or(first.get("total"), 0.0);
    let mut offsets = Vec::new();
    let mut offset = 100.0;
    while offset < total {
        offsets.push(offset);
        offset += 100.0;
    }
    let rest: Vec<Option<Value>> = futures_util::stream::iter(offsets)
        .map(|offset| {
            let (app, page) = (app.clone(), page.clone());
            async move {
                if active(&app) != "reanime" {
                    return None;
                }
                for _ in 0..2 {
                    if let Ok(root) = page(offset).await {
                        return Some(root);
                    }
                }
                None
            }
        })
        .buffered(4)
        .collect()
        .await;
    let mut items: indexmap::IndexMap<String, Value> = indexmap::IndexMap::new();
    for root in std::iter::once(first).chain(rest.into_iter().flatten()) {
        let popularity: HashMap<String, f64> = root.get("results").and_then(Value::as_array).into_iter().flatten().map(|raw| (js_string(raw.get("anime_id")), number_or(raw.get("popularity"), 0.0))).collect();
        for mut item in reanime::items(&root) {
            let id = js_string(item.get("id"));
            if let Some(map) = item.as_object_mut() {
                map.shift_remove("synopsis");
                map.insert("popularity".into(), json_number(popularity.get(&id).copied().unwrap_or(0.0)));
            }
            items.insert(key_of(item.get("id")), item);
        }
    }
    if total == 0.0 || (items.len() as f64) < total * 0.9 {
        return Err(format!("Re:Anime 목록을 다 받지 못했습니다 ({}/{}).", items.len(), crate::ipc::js_number_format(total)));
    }
    let mut list: Vec<Value> = items.into_values().collect();
    list.sort_by(|a, b| super::by(js_number(b.get("popularity")) - js_number(a.get("popularity"))));
    Ok(list)
}

/// "im-looking-for-a-zombie" → "Im Looking For A Zombie" (/\b\w/g upper-cased).
fn slug_title(slug: &str) -> String {
    static DASHES: LazyLock<Regex> = LazyLock::new(|| Regex::new("-+").unwrap());
    let spaced = DASHES.replace_all(slug, " ");
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::new();
    let mut previous = false;
    for c in spaced.chars() {
        let now = word(c);
        if now && !previous {
            out.push(c.to_ascii_uppercase());
        } else {
            out.push(c);
        }
        previous = now;
    }
    out
}

/// fetchAnimenosubCatalog: every series in the anime sitemaps (newest first); a known entry kept as it was.
async fn fetch_animenosub(app: &Arc<App>, previous: &[Value]) -> Result<Vec<Value>, String> {
    static MAPS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<loc>([^<]*/anime-sitemap\d*\.xml)</loc>").unwrap());
    static URLS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<url>(.*?)</url>").unwrap());
    static SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<loc>[^<]*/anime/([^/<]+)/?</loc>").unwrap());
    static POSTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<image:loc>([^<]*)</image:loc>").unwrap());
    let web = animenosub::WEB;
    let fetch = |url: String| {
        let app = app.clone();
        async move { super::provider_fetch(&app, &url, false, Some(&format!("{web}/"))).await.map(|v| super::js_text(&v)) }
    };
    let known: HashMap<String, &Value> = previous.iter().map(|item| (js_string(item.get("id")), item)).collect();
    let index = fetch(format!("{web}/sitemap_index.xml")).await?;
    let maps: Vec<String> = MAPS.captures_iter(&index).map(|c| c[1].to_string()).collect();
    if maps.is_empty() {
        return Err("Animenosub 사이트맵을 찾지 못했습니다.".into());
    }
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for map in maps {
        if active(app) != "animenosub" {
            return Err("다른 소스로 바뀌었습니다.".into());
        }
        let xml = fetch(map).await?;
        for block in URLS.captures_iter(&xml) {
            let Some(slug) = SLUG.captures(&block[1]).map(|c| c[1].to_lowercase()) else { continue };
            if slug.is_empty() || !seen.insert(slug.clone()) {
                continue;
            }
            if let Some(old) = known.get(&slug) {
                items.push((*old).clone());
                continue;
            }
            let poster = POSTER.captures(&block[1]).map(|c| c[1].to_string()).unwrap_or_default();
            items.push(json!({
                "provider": "animenosub", "id": slug, "mal_id": format!("animenosub:{slug}"), "title": slug_title(&slug), "title_english": "",
                "images": { "webp": { "large_image_url": poster } }, "score": null, "year": "", "type": "Anime", "episodes": null, "genres": [], "studios": [],
                "url": format!("{web}/anime/{slug}/"), "slugTitle": true,
            }));
        }
    }
    Ok(items)
}

/// animenosubRealTitle: the series page's title for an entry named from its address.
async fn real_title(app: &Arc<App>, item: &Value) -> Result<Option<String>, String> {
    if !item.get("slugTitle").is_some_and(truthy) {
        return Ok(None);
    }
    let url = js_string(item.get("url"));
    let html = super::provider_fetch(app, &url, false, Some(&format!("{}/", animenosub::WEB))).await.map(|v| super::js_text(&v))?;
    let data = animenosub::detail_of(&html, item.as_object().unwrap_or(&Map::new()));
    Ok(data.get("title").filter(|v| truthy(v)).cloned().map(|v| text(&v)))
}

/// downloadLinkkfCatalog: filter.php, 100 a page, four pages at a time until one comes short.
async fn download_linkkf(app: &Arc<App>) -> Result<Vec<Value>, String> {
    let mut found: indexmap::IndexMap<String, Value> = indexmap::IndexMap::new();
    let api = linkkf::api();
    let mut page = 1;
    while page <= 400 {
        let batch = futures_util::future::join_all((0..4).map(|offset| {
            let url = format!("{api}/filter.php?page={}&limit=100", page + offset);
            async move { linkkf::fetch(app, &url).await.ok().map(|root| root.get("data").and_then(Value::as_array).into_iter().flatten().map(linkkf::anime).collect::<Vec<Value>>()) }
        }))
        .await;
        if batch.iter().all(Option::is_none) {
            return Err("Linkkf 목록을 불러오지 못했습니다.".into());
        }
        for item in batch.iter().flatten().flatten() {
            if item.get("id").is_some_and(truthy) {
                found.insert(key_of(item.get("id")), item.clone());
            }
        }
        if batch.iter().any(|items| items.as_ref().is_none_or(|i| i.len() < 100)) {
            break;
        }
        page += 4;
    }
    Ok(found.into_values().collect())
}

/// linkkfCatalog: the Linkkf list, downloaded here when not loaded yet.
async fn linkkf_catalog(app: &Arc<App>) -> Result<Arc<Vec<Value>>, String> {
    let have = items(app, "linkkf");
    if !have.is_empty() {
        return Ok(have);
    }
    let list = Arc::new(download_linkkf(app).await?);
    with_index(app, "linkkf", |i| {
        i.items = list.clone();
        i.updated = now_ms();
    });
    save_index(app, "linkkf");
    Ok(list)
}

async fn fetch_list(app: &Arc<App>, provider: &str) -> Result<Vec<Value>, String> {
    match provider {
        "reanime" => fetch_reanime(app).await,
        "animenosub" => {
            let previous = items(app, provider);
            fetch_animenosub(app, &previous).await
        }
        _ => download_linkkf(app).await,
    }
}

type Slot = fn(&State) -> &Mutex<Option<JoinHandle<()>>>;

/// A build after `wait` ms in place of the one set before (clearTimeout + setTimeout). The task takes itself out of the
/// slot before it builds, so that the build does not cancel itself when it sets the next one.
fn later(which: Slot, app: &Arc<App>, wait: f64) {
    let owner = app.clone();
    let task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(wait.max(0.0) as u64)).await;
        which(state(&owner)).lock().unwrap().take();
        build(owner).await;
    });
    if let Some(old) = which(state(app)).lock().unwrap().replace(task) {
        old.abort();
    }
}

/// refreshCatalogList: the list once a day (the previous one kept when the download fails, tried again in 30
/// minutes); RE:Anime's Korean names from Wikidata once a week.
async fn refresh_list(app: &Arc<App>, provider: &str) {
    let (count, updated, wikidata) = with_index(app, provider, |i| (i.items.len(), i.updated, i.wikidata));
    if count > 0 && now_ms() - updated < DAY {
        return;
    }
    report(app, provider, "catalog");
    match fetch_list(app, provider).await {
        Ok(list) => {
            with_index(app, provider, |i| {
                i.items = Arc::new(list);
                i.updated = now_ms();
            });
            save_index(app, provider);
        }
        Err(_) => later(|s| &s.catalog_retry, app, 30.0 * 60_000.0),
    }
    let list = items(app, provider);
    if provider == "reanime" && !list.is_empty() && now_ms() - wikidata > 7.0 * DAY {
        report(app, provider, "wikidata");
        if let Ok(map) = display::wikidata_korean_by_anilist(app).await {
            let store = display::store(app);
            for item in list.iter() {
                let id = item.get("anilistId").and_then(Value::as_f64).filter(|n| *n != 0.0 && n.fract() == 0.0);
                if let Some(ko) = id.and_then(|id| map.get(&(id as i64))) {
                    if index_korean(&store, provider, item).is_empty() {
                        store_korean(app, provider, item, ko, "wikidata");
                    }
                }
            }
            display::save_soon(app);
            with_index(app, provider, |i| i.wikidata = now_ms());
            save_index(app, provider);
        }
    }
    let empty = items(app, provider).is_empty();
    report(app, provider, if empty { "error" } else { "waiting" });
}

/// lookupCatalogKorean: TMDB's Korean name of every entry without one, six at a time (the shared TMDB client spaces
/// the requests); an entry searched without a result is not searched again for 30 days. Stops at the first failure
/// and tries again when TMDB allows.
async fn lookup_korean(app: &Arc<App>, provider: &str) -> bool {
    if provider == "linkkf" {
        return true;
    }
    if let Some(old) = state(app).title_retry.lock().unwrap().take() {
        old.abort();
    }
    let store = display::store(app);
    let list = items(app, provider);
    let mut queue: std::collections::VecDeque<Value> = with_index(app, provider, |i| {
        list.iter()
            .filter(|item| {
                let tried = i.tried.get(&js_string(item.get("id"))).map(|t| number_or(t.get("time"), 0.0)).unwrap_or(0.0);
                index_korean(&store, provider, item).is_empty() && !(now_ms() - tried < 30.0 * DAY)
            })
            .cloned()
            .collect()
    });
    drop(store);
    with_index(app, provider, |i| {
        i.tmdb_error = Value::Null;
        i.tmdb_retry_at = 0.0;
    });
    let (mut done, mut titled, mut failed) = (0u64, false, false);
    while !tmdb_key(app).is_empty() && !queue.is_empty() && active(app) == provider && !failed {
        report(app, provider, "tmdb");
        let batch: Vec<Value> = (0..6).filter_map(|_| queue.pop_front()).collect();
        let results = futures_util::future::join_all(batch.into_iter().map(|mut item| async move {
            let mut titled = false;
            if item.get("slugTitle").is_some_and(truthy) {
                match real_title(app, &item).await {
                    Ok(Some(title)) => {
                        set_title(app, provider, &item, &title);
                        if let Some(map) = item.as_object_mut() {
                            map.insert("title".into(), json!(title));
                            map.shift_remove("slugTitle");
                        }
                        titled = true;
                    }
                    Ok(None) => titled = true,
                    Err(_) => return (titled, Err(("source", 0.0, 0.0))),
                }
            }
            match display::tmdb_korean_titles(app, &[item.get("title")], true, true).await {
                Ok(names) => {
                    with_index(app, provider, |i| {
                        i.tried.insert(js_string(item.get("id")), json!({ "time": json_number(now_ms()) }));
                    });
                    if let Some(ko) = names.into_iter().find(|n| has_hangul(n)) {
                        store_korean(app, provider, &item, &ko, "tmdb");
                    }
                    (titled, Ok(()))
                }
                Err(e) => {
                    let code = if ["auth", "rate-limit", "timeout", "network", "response", "http"].contains(&e.code) { e.code } else { "network" };
                    (titled, Err((code, f64::from(e.status), e.retry_after_ms)))
                }
            }
        }))
        .await;
        for (was_titled, result) in results {
            titled |= was_titled;
            if let Err((code, status, retry_after)) = result {
                failed = true;
                with_index(app, provider, |i| {
                    if !truthy(&i.tmdb_error) || code == "auth" {
                        i.tmdb_error = json!({ "code": code, "status": status as i64 });
                    }
                    let wait = (if code == "auth" { 30.0 * 60_000.0 } else { 60_000.0_f64 }).max(if retry_after.is_nan() { 0.0 } else { retry_after });
                    i.tmdb_retry_at = i.tmdb_retry_at.max(now_ms() + wait);
                });
            }
        }
        done += 1;
        if done % 50 == 0 {
            display::save_soon(app);
            save_tried(app, provider);
            if titled {
                save_index(app, provider);
                titled = false;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    if done > 0 {
        display::save_soon(app);
        save_tried(app, provider);
        if titled {
            save_index(app, provider);
        }
    }
    if failed && active(app) == provider && !tmdb_key(app).is_empty() {
        let at = with_index(app, provider, |i| i.tmdb_retry_at);
        later(|s| &s.title_retry, app, at - now_ms());
    }
    !failed
}

/// The series page's title put on the index's entry.
fn set_title(app: &App, provider: &str, item: &Value, title: &str) {
    with_index(app, provider, |i| {
        let id = item.get("id");
        let list = Arc::make_mut(&mut i.items);
        if let Some(entry) = list.iter_mut().find(|e| e.get("id") == id).and_then(Value::as_object_mut) {
            entry.insert("title".into(), json!(title));
            entry.shift_remove("slugTitle");
        }
    });
}

/// buildCatalogIndexes: the list, then the Korean names, of the source in use (again when it changed meanwhile).
pub async fn build(app: Arc<App>) {
    if state(&app).running.swap(true, Ordering::SeqCst) {
        return;
    }
    struct Running(Arc<App>);
    impl Drop for Running {
        fn drop(&mut self) {
            state(&self.0).running.store(false, Ordering::SeqCst);
        }
    }
    let _running = Running(app.clone());
    let mut provider = active(&app);
    while label(&provider).is_some() {
        refresh_list(&app, &provider).await;
        let complete = lookup_korean(&app, &provider).await;
        if active(&app) == provider {
            let empty = items(&app, &provider).is_empty();
            report(&app, &provider, if !complete { "tmdb-error" } else if empty { "error" } else { "ready" });
        }
        let now = active(&app);
        if now == provider {
            break;
        }
        provider = now;
    }
}

pub fn build_soon(app: &Arc<App>) {
    tokio::spawn(build(app.clone()));
}

/// catalog:activate: the source in use; its index loads in the background (and every six hours).
pub fn activate(app: &Arc<App>, provider: Option<&Value>) -> Value {
    let provider = provider.filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
    *state(app).active.lock().unwrap() = provider.clone();
    if label(&provider).is_some() {
        with_index(app, &provider, |i| {
            if i.items.is_empty() || i.status == "idle" {
                i.status = "catalog".into();
            }
        });
        build_soon(app);
    }
    if !state(app).interval.swap(true, Ordering::SeqCst) {
        let app = app.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(6 * 3600));
            every.tick().await;
            loop {
                every.tick().await;
                build(app.clone()).await;
            }
        });
    }
    index_state(app)
}

// ------------------------------------------------------------------------------------------- lists from the index

/// Today as yyyymmdd (local).
fn today() -> f64 {
    let day = super::iso_day(now_ms() + LOCAL_OFFSET_MS);
    day.replace('-', "").parse().unwrap_or(0.0)
}

/// releaseDate (anime-metadata.js): the first day it aired, else its season's.
fn release_date(item: &Value) -> f64 {
    static DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{4})-(\d{2})(?:-(\d{2}))?").unwrap());
    let date = crate::ipc::sites::or(&[item.get("aired"), item.get("startedOn")]).map(|v| js_string(Some(v))).unwrap_or_default();
    if let Some(c) = DATE.captures(&date) {
        let n = |i: usize| c.get(i).map_or(0.0, |m| m.as_str().parse::<f64>().unwrap_or(0.0));
        return n(1) * 10000.0 + n(2) * 100.0 + if c.get(3).is_some() { n(3) } else { 1.0 };
    }
    let year = crate::ipc::sites::or(&[item.get("year")]).map_or(0.0, |v| js_number(Some(v)));
    let season = crate::ipc::sites::or(&[item.get("season")]).map(|v| js_string(Some(v)).to_uppercase()).unwrap_or_default();
    let month = match season.as_str() {
        "WINTER" => 1.0,
        "SPRING" => 4.0,
        "SUMMER" => 7.0,
        "FALL" => 10.0,
        _ => 0.0,
    };
    year * 10000.0 + month * 100.0 + 1.0
}

/// sortedFromIndex: the whole list in an order (popular, score, year: released ones only), kept while the list is.
pub fn sorted_from_index(app: &App, provider: &str, sort: &str) -> Option<Arc<Vec<Value>>> {
    let list = items(app, provider);
    if list.is_empty() {
        return None;
    }
    let key = format!("{provider}:{sort}");
    if let Some((from, sorted)) = state(app).sorted.lock().unwrap().get(&key) {
        if Arc::ptr_eq(from, &list) {
            return Some(sorted.clone());
        }
    }
    if !matches!(sort, "popular" | "score" | "year") {
        return None;
    }
    static NOT_YET: LazyLock<Regex> = LazyLock::new(|| Regex::new("(?i)not yet").unwrap());
    let number = |v: Option<&Value>| number_or(v, 0.0);
    let today = today();
    let released = |item: &Value| {
        let status = crate::ipc::sites::or(&[item.get("status")]).map(|v| js_string(Some(v))).unwrap_or_default();
        (number(item.get("availableEpisodes")) > 0.0 || !NOT_YET.is_match(&status)) && release_date(item) <= today
    };
    let mut order: Vec<(usize, &Value)> = list.iter().enumerate().filter(|(_, item)| sort != "year" || released(item)).collect();
    let popularity = |a: &Value, b: &Value| number(b.get("popularity")) - number(a.get("popularity"));
    order.sort_by(|(at_a, a), (at_b, b)| {
        let first = match sort {
            "popular" => popularity(a, b),
            "score" => {
                let s = number(b.get("score")) - number(a.get("score"));
                if s != 0.0 && !s.is_nan() { s } else { popularity(a, b) }
            }
            _ => {
                let r = release_date(b) - release_date(a);
                if r != 0.0 && !r.is_nan() { r } else { popularity(a, b) }
            }
        };
        if first != 0.0 && !first.is_nan() { super::by(first) } else { at_a.cmp(at_b) }
    });
    let sorted = Arc::new(order.into_iter().map(|(_, item)| item.clone()).collect::<Vec<Value>>());
    state(app).sorted.lock().unwrap().insert(key, (list, sorted.clone()));
    Some(sorted)
}

/// sortedCatalog for RE:Anime and Linkkf: a page of the whole list; pending while it loads.
pub fn sorted_page(app: &App, provider: &str, sort: &str, offset: &Value) -> Answer {
    let Some(list) = sorted_from_index(app, provider, sort) else {
        return Ok(json!({ "data": [], "offset": 0, "nextOffset": 0, "done": true, "pending": true }));
    };
    let at = number_or(Some(offset), 0.0).max(0.0);
    let end = at + catalog::SORTED_PAGE;
    Ok(json!({ "data": slice_page_at(&list, at), "offset": json_number(at), "nextOffset": json_number(end), "total": list.len(), "done": end >= list.len() as f64 }))
}

/// catalog-browser.cjs: RE:Anime's release order (without extra conditions) from the whole list.
pub fn reanime_release(app: &App, f: &catalog::Filters) -> Answer {
    let list = sorted_from_index(app, "reanime", "year").ok_or("전체 목록의 분기 정보를 불러오는 중입니다. 잠시 뒤 다시 적용해 주세요.")?;
    let items: Vec<Value> = list
        .iter()
        .filter(|item| {
            (f.genre.is_empty() || item.get("genres").and_then(Value::as_array).is_some_and(|g| g.iter().any(|v| v.get("name") == Some(&json!(f.genre)))))
                && (f.format.is_empty() || item.get("type") == Some(&json!(f.format)))
                && (f.year.is_empty() || js_string(item.get("year")) == f.year)
                && (f.season.is_empty() || item.get("season") == Some(&json!(f.season)))
        })
        .cloned()
        .collect();
    let end = f.offset + catalog::SORTED_PAGE;
    Ok(json!({ "data": slice_page_at(&items, f.offset), "total": items.len(), "nextOffset": json_number(end), "done": end >= items.len() as f64 }))
}

/// searchCatalogIndex: the Korean names found so far that contain the query, then (not for RE:Anime, whose Korean
/// names come from Wikidata in bulk) the entries whose own title contains an English name of the query.
pub async fn search(app: &Arc<App>, provider: &str, query: &str) -> Vec<Value> {
    let key = compare_key(query);
    if key.is_empty() || label(provider).is_none() {
        return Vec::new();
    }
    let list = items(app, provider);
    let store = display::store(app);
    let korean: Vec<usize> = list
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            let ko = index_korean(&store, provider, item);
            !ko.is_empty() && compare_key(&ko).contains(&key)
        })
        .map(|(at, _)| at)
        .collect();
    let english: Vec<String> = if provider == "reanime" {
        Vec::new()
    } else {
        display::variants(app, query).await.unwrap_or_default().into_iter().filter(|v| !has_hangul(v)).map(|v| compare_key(&v)).filter(|v| js_len(v) >= 6).collect()
    };
    let mut found: Vec<usize> = korean.clone();
    if !english.is_empty() {
        for (at, item) in list.iter().enumerate() {
            if korean.contains(&at) {
                continue;
            }
            let title = compare_key_of(item.get("title"));
            if english.iter().any(|v| title.contains(v.as_str())) {
                found.push(at);
            }
        }
    }
    found
        .into_iter()
        .take(60)
        .map(|at| {
            let mut item = list[at].clone();
            if let Some(map) = item.as_object_mut() {
                map.shift_remove("slugTitle");
                map.shift_remove("popularity");
            }
            item
        })
        .collect()
}

/// linkkfSearchKey: lower case, NFKC, without spaces and punctuation.
fn linkkf_key(value: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let lower: String = value.to_lowercase().nfkc().collect();
    lower.chars().filter(|c| !js_space(*c) && !"-_:·.,!?'\"()[]~".contains(*c)).collect()
}

/// linkkf:search: the whole Linkkf list searched by title and genre.
pub async fn linkkf_search(app: &Arc<App>, query: Option<&Value>) -> Answer {
    let key = linkkf_key(&query.map_or(String::new(), |q| js_string(Some(q))));
    if key.is_empty() {
        return Ok(json!({ "data": [] }));
    }
    let list = linkkf_catalog(app).await?;
    let data: Vec<Value> = list
        .iter()
        .filter(|a| {
            let mut values: Vec<Option<&Value>> = ["title", "title_english", "title_japanese", "romaji", "synonyms"].iter().map(|k| a.get(*k)).collect();
            let genres: Vec<&Value> = a.get("genres").filter(|g| truthy(g)).and_then(Value::as_array).into_iter().flatten().collect();
            let names: Vec<Option<&Value>> = genres.iter().map(|g| g.get("name")).collect();
            values.extend(names);
            values.iter().any(|v| linkkf_key(&v.map_or(String::new(), |v| js_string(Some(v)))).contains(&key))
        })
        .cloned()
        .collect();
    let total = data.len();
    Ok(json!({ "data": data, "total": total }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(slug_title("im-looking-for-a-zombie"), "Im Looking For A Zombie");
        assert_eq!(slug_title("re-zero--kara"), "Re Zero Kara");
        assert_eq!(linkkf_key("Re:Zero - 2기!"), "rezero2기");
        assert_eq!(release_date(&json!({ "aired": "2024-10-05" })), 20241005.0);
        assert_eq!(release_date(&json!({ "year": 2023, "season": "fall" })), 20231001.0);
        assert_eq!(release_date(&json!({})), 1.0);
    }
}
