//! 만화·소설: what is read, wherever it comes from. A work is told by {ext, url} (an extension's, or "local" and the
//! file's id); its chapters, pictures and text are asked of the extension (ext/), of what was downloaded, or of the file
//! itself. IPC `read:*`.

pub mod download;
pub mod epub;
pub mod library;
pub mod local;
pub mod media_proxy;
pub mod sanitize;
pub mod translate;

use crate::ext;
use crate::ipc::{text, truthy, Answer};
use crate::server::App;
use media_proxy::Source;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a work's detail stays fresh in RAM before a background refresh is requested.
const DETAIL_FRESH: Duration = Duration::from_secs(3 * 60);
const DETAIL_CACHE_LIMIT: usize = 40;

#[derive(Default)]
pub struct State {
    pub library: library::Library,
    pub media: media_proxy::Table,
    pub downloads: download::State,
    pub translate: translate::State,
    /// The last works opened (with fetch time), kept for fast reopening and offline fallback.
    details: Mutex<VecDeque<(String, Value, Instant)>>,
    /// The last novel chapters opened: the translation reads the same text.
    chapters: Mutex<VecDeque<(String, Arc<ChapterText>)>>,
}

pub struct ChapterText {
    pub text: sanitize::Text,
    /// Of its paragraphs: a translation belongs to this text.
    pub hash: String,
    pub downloaded: bool,
}

#[derive(Clone)]
pub struct Ref {
    pub id: String,
    pub ext: String,
    pub url: String,
}

impl Ref {
    fn of(work: &Value) -> Result<Self, String> {
        let (ext, url) = (text(&work["ext"]), text(&work["url"]));
        if ext.is_empty() || url.is_empty() {
            return Err("작품 정보가 없어요.".into());
        }
        Ok(Self { id: library::id_of(&ext, &url), ext, url })
    }
    fn local(&self) -> bool {
        self.ext == "local"
    }
}

/// Goes on with the downloads of last time.
pub fn start(app: &Arc<App>) {
    download::resume(app);
}

fn remember<T: Clone>(list: &Mutex<VecDeque<(String, T)>>, id: &str, value: T, most: usize) {
    let mut list = list.lock();
    list.retain(|(k, _)| k != id);
    list.push_back((id.to_string(), value));
    while list.len() > most {
        list.pop_front();
    }
}

fn recall<T: Clone>(list: &Mutex<VecDeque<(String, T)>>, id: &str) -> Option<T> {
    list.lock().iter().find(|(k, _)| k == id).map(|(_, v)| v.clone())
}

fn remember_detail(list: &Mutex<VecDeque<(String, Value, Instant)>>, id: &str, value: Value) {
    let mut list = list.lock();
    list.retain(|(k, _, _)| k != id);
    list.push_back((id.to_string(), value, Instant::now()));
    while list.len() > DETAIL_CACHE_LIMIT {
        list.pop_front();
    }
}

fn recall_detail(list: &Mutex<VecDeque<(String, Value, Instant)>>, id: &str) -> Option<(Value, Instant)> {
    list.lock().iter().find(|(k, _, _)| k == id).map(|(_, v, at)| (v.clone(), *at))
}

fn detail_file(app: &App, id: &str) -> PathBuf {
    app.config.user_data.join("read-details").join(format!("{}.json", ext::file_name(id)))
}

/// A work of the list, or one read or downloaded, can be opened without its source: what it said last is kept.
fn keep_detail(app: &App, id: &str) {
    if let Some((detail, _)) = recall_detail(&app.ipc.read.details, id) {
        let _ = ext::write_json(&detail_file(app, id), &detail);
    }
}

fn local_file(app: &App, id: &str) -> Result<PathBuf, String> {
    local::work_file(&app.config.user_data, id).ok_or("파일이 없어요. 다시 추가해 주세요.".into())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

/// The address the page shows a work's cover by ('' for none).
fn cover(app: &App, work: &Ref, url: &str, entry: &str) -> String {
    let media = &app.ipc.read.media;
    if work.local() {
        return match local::work_file(&app.config.user_data, &work.id) {
            Some(file) if !entry.is_empty() => media.address(Source::Packed { file, entry: entry.into() }),
            _ => String::new(),
        };
    }
    if let Some(file) = download::cover(app, &work.id) {
        return media.address(Source::File(file));
    }
    if url.is_empty() { String::new() } else { media.address(Source::Remote { ext: work.ext.clone(), url: url.into(), headers: Vec::new() }) }
}

fn dress(app: &App, ext: &str, mut page: Value) -> Value {
    for item in page["items"].as_array_mut().into_iter().flatten() {
        let work = Ref { id: library::id_of(ext, &text(&item["url"])), ext: ext.into(), url: text(&item["url"]) };
        item["cover"] = json!(cover(app, &work, &text(&item["coverUrl"]), ""));
        item["ext"] = json!(ext);
        let known = library::get(app, &work.id);
        item["favorite"] = json!(known.is_some_and(|k| truthy(&k["favorite"])));
        item["id"] = json!(work.id);
    }
    page
}

async fn list(app: &Arc<App>, ext: &str, kind: &str, query: &str, page: &Value, filters: &Value) -> Answer {
    let number = page.as_u64().unwrap_or(1);
    Ok(dress(app, ext, ext::page(app, ext, kind, query, number, filters).await?))
}

async fn detail(app: &Arc<App>, work: &Value, mode: &str) -> Answer {
    let r = Ref::of(work)?;
    let known = library::get(app, &r.id).unwrap_or(Value::Null);
    let mut stale = Value::Null;
    let mut refreshing = false;
    let mut out = if r.local() {
        let file = local_file(app, &r.id)?;
        let chapters = blocking(move || local::chapters(&file)).await?;
        let mut chapters: Vec<Value> = chapters.into_iter().enumerate().map(|(i, (url, name))| json!({ "name": name, "url": url, "number": i + 1, "date": null, "scanlator": "" })).collect();
        chapters.reverse();
        json!({ "title": known["title"], "url": r.url, "author": known["author"], "artist": "", "description": known["description"], "genres": [], "status": "unknown", "media": known["media"], "chapters": chapters })
    } else {
        let cached = if mode == "cached" {
            if let Some((saved, at)) = recall_detail(&app.ipc.read.details, &r.id) {
                refreshing = at.elapsed() >= DETAIL_FRESH;
                Some(saved)
            } else {
                let kept = ext::read_json(&detail_file(app, &r.id));
                if !kept.is_null() {
                    refreshing = true;
                    Some(kept)
                } else {
                    None
                }
            }
        } else {
            None
        };
        if let Some(saved) = cached {
            saved
        } else {
            match ext::detail(app, &r.ext, &r.url).await {
                Ok(mut detail) => {
                    for name in ["title", "coverUrl"] {
                        if text(&detail[name]).is_empty() {
                            detail[name] = work[name].clone();
                        }
                    }
                    detail["media"] = ext::info(app, &r.ext).map(|e| e["media"].clone()).unwrap_or_default();
                    remember_detail(&app.ipc.read.details, &r.id, detail.clone());
                    if !known.is_null() {
                        keep_detail(app, &r.id);
                    }
                    detail
                }
                Err(error) => {
                    let kept = recall_detail(&app.ipc.read.details, &r.id).map(|(v, _)| v).unwrap_or_else(|| ext::read_json(&detail_file(app, &r.id)));
                    if kept.is_null() {
                        return Err(error);
                    }
                    stale = json!(error);
                    kept
                }
            }
        }
    };
    let downloads: std::collections::HashMap<String, Value> = download::list(app).into_iter().filter(|d| d["work"] == r.id).map(|d| (text(&d["chapter"]), d["status"].clone())).collect();
    for chapter in out["chapters"].as_array_mut().into_iter().flatten() {
        let url = text(&chapter["url"]);
        chapter["progress"] = known["chapters"][&url].clone();
        chapter["download"] = json!(downloads.get(&url));
    }
    out["cover"] = json!(cover(app, &r, &text(&out["coverUrl"]), &text(&known["coverEntry"])));
    out["id"] = json!(r.id);
    out["ext"] = json!(r.ext);
    out["url"] = json!(r.url);
    out["favorite"] = json!(truthy(&known["favorite"]));
    out["last"] = known["last"].clone();
    out["anilistId"] = known["anilistId"].clone();
    out["stale"] = stale;
    out["refreshing"] = json!(refreshing);
    out["source"] = json!(if r.local() { "내 파일".to_string() } else { ext::info(app, &r.ext).map(|e| text(&e["name"])).unwrap_or_default() });
    // The page's own address on the source's site, for 원본 보기.
    out["link"] = json!(if r.local() { None } else { url::Url::parse(&r.url).ok().or_else(|| url::Url::parse(&ext::site(app, &r.ext)).ok()?.join(&r.url).ok()).filter(|u| matches!(u.scheme(), "http" | "https")).map(|u| u.to_string()) });
    Ok(out)
}

/// A manga chapter's pages as the page's <img> addresses.
async fn pages(app: &Arc<App>, work: &Value, chapter: &str) -> Answer {
    let r = Ref::of(work)?;
    let media = &app.ipc.read.media;
    if r.local() {
        let file = local_file(app, &r.id)?;
        let (from, chapter) = (file.clone(), chapter.to_string());
        let pages = blocking(move || local::chapter_pages(&from, &chapter)).await?;
        let keys: Vec<String> = pages.into_iter().map(|entry| media.put(Source::Packed { file: file.clone(), entry })).collect();
        let addresses: Vec<String> = keys.iter().map(|k| format!("/__lilac_media?k={k}")).collect();
        media.register_sequence(app, keys);
        return Ok(json!({ "pages": addresses, "downloaded": true }));
    }
    if let Some(dir) = download::folder(app, &r.id, chapter) {
        let pages = download::pages(&dir);
        if !pages.is_empty() {
            return Ok(json!({ "pages": pages.into_iter().map(|p| media.address(Source::File(p))).collect::<Vec<_>>(), "downloaded": true }));
        }
    }
    let pages = ext::pages(app, &r.ext, chapter).await?;
    // Warm up image headers once before concurrent page fetches start so they don't stampede QuickJS.
    if pages.iter().any(|(_, h)| h.is_empty()) {
        let _ = ext::image_headers(app, &r.ext).await;
    }
    let keys: Vec<String> = pages.into_iter().map(|(url, headers)| media.put(Source::Remote { ext: r.ext.clone(), url, headers })).collect();
    let addresses: Vec<String> = keys.iter().map(|k| format!("/__lilac_media?k={k}")).collect();
    media.register_sequence(app, keys);
    Ok(json!({ "pages": addresses, "downloaded": false }))
}

/// What a chapter's relative addresses are relative to.
pub(crate) fn base(app: &App, ext: &str, chapter: &str) -> String {
    let site = ext::site(app, ext);
    url::Url::parse(chapter).or_else(|_| url::Url::parse(&site).and_then(|s| s.join(chapter))).map(|u| u.to_string()).unwrap_or(site)
}

fn absolute(base: &str, src: &str) -> Option<String> {
    let url = url::Url::parse(src).or_else(|_| url::Url::parse(base).and_then(|b| b.join(src))).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.to_string())
}

/// The pictures in a chapter's text, each once.
pub(crate) fn picture_addresses(html: &str, base: &str) -> Vec<String> {
    let found: Arc<Mutex<Vec<String>>> = Arc::default();
    let (list, base) = (found.clone(), base.to_string());
    sanitize::clean(
        html,
        Arc::new(move |src| {
            let address = absolute(&base, src)?;
            let mut list = list.lock();
            if !list.contains(&address) {
                list.push(address);
            }
            None
        }),
    );
    let list = found.lock().clone();
    list
}

async fn chapter_text(app: &Arc<App>, r: &Ref, chapter: &str, name: &str) -> Result<Arc<ChapterText>, String> {
    let key = translate::key(&r.id, chapter);
    if let Some(known) = recall(&app.ipc.read.chapters, &key) {
        return Ok(known);
    }
    let app2 = app.clone();
    let (text, downloaded) = if r.local() {
        let (file, chapter) = (local_file(app, &r.id)?, chapter.to_string());
        let packed = file.clone();
        (blocking(move || local::chapter_text(&file, &chapter, move |entry| app2.ipc.read.media.address(Source::Packed { file: packed.clone(), entry }))).await?, true)
    } else {
        let folder = download::folder(app, &r.id, chapter);
        let saved = folder.as_ref().and_then(|d| std::fs::read_to_string(d.join("chapter.html")).ok());
        let downloaded = saved.is_some();
        let html = match saved {
            Some(html) => html,
            None => ext::chapter(app, &r.ext, name, chapter).await?,
        };
        let files = folder.as_ref().filter(|_| downloaded).map(|d| ext::read_json(&d.join("pictures.json"))).unwrap_or_default();
        let (base, ext) = (base(app, &r.ext, chapter), r.ext.clone());
        let picture = Arc::new(move |src: &str| {
            let url = absolute(&base, src)?;
            let here = folder.as_ref().zip(files[&url].as_str()).map(|(dir, name)| dir.join(name)).filter(|f| f.is_file());
            Some(app2.ipc.read.media.address(match here {
                Some(file) => Source::File(file),
                None => Source::Remote { ext: ext.clone(), url, headers: Vec::new() },
            }))
        });
        (blocking(move || Ok(sanitize::clean(&html, picture))).await?, downloaded)
    };
    if text.html.is_empty() {
        return Err("이 회차의 본문이 비어 있어요.".into());
    }
    let hash = ext::crypto::sha256_hex(text.paragraphs.join("\n").as_bytes())[..24].to_string();
    let made = Arc::new(ChapterText { text, hash, downloaded });
    remember(&app.ipc.read.chapters, &key, made.clone(), 6);
    Ok(made)
}

async fn import(app: &Arc<App>) -> Answer {
    let Some(path) = crate::ipc::files::pick(app, "만화·소설 파일 선택", "Books", &local::EXTENSIONS).await else { return Ok(Value::Null) };
    import_file(app, PathBuf::from(path)).await
}

async fn import_file(app: &Arc<App>, path: PathBuf) -> Answer {
    let user_data = app.config.user_data.clone();
    // The picker leaves its copy in the app's cache: once it is ours, that one is only in the way.
    let picked = path.parent().and_then(|p| p.file_name()).is_some_and(|n| n == "picked");
    let made = blocking(move || {
        let made = local::import(&user_data, &path);
        if picked {
            let _ = std::fs::remove_file(&path);
        }
        let made = made?;
        let entry = local::work_file(&user_data, &text(&made["id"])).and_then(|f| local::cover(&f)).unwrap_or_default();
        Ok((made, entry))
    })
    .await?;
    let (mut work, entry) = made;
    work["ext"] = json!("local");
    work["url"] = work["id"].clone();
    let record = library::change(app, &work, |record| {
        record.insert("coverEntry".into(), json!(entry));
        record.insert("description".into(), work["description"].clone());
        record.insert("favorite".into(), json!(true));
    })?;
    // Opened before under the same id: its old text goes.
    app.ipc.read.chapters.lock().clear();
    Ok(shown(app, record))
}

/// A record as the lists show it: with its cover's address, without each chapter's place.
fn shown(app: &App, mut record: Value) -> Value {
    let r = Ref { id: text(&record["id"]), ext: text(&record["ext"]), url: text(&record["url"]) };
    record["cover"] = json!(cover(app, &r, &text(&record["coverUrl"]), &text(&record["coverEntry"])));
    let read = record["chapters"].as_object().map(|c| c.values().filter(|p| truthy(&p["done"])).count()).unwrap_or(0);
    let last = record["chapters"][&text(&record["last"]["url"])].clone();
    if let Some(record) = record.as_object_mut() {
        record.shift_remove("chapters");
        record.insert("read".into(), json!(read));
        record.insert("lastProgress".into(), last);
        if r.local() {
            record.insert("source".into(), json!("내 파일"));
        } else if let Some(info) = ext::info(app, &r.ext) {
            record.insert("source".into(), info["name"].clone());
        }
    }
    record
}

fn strings(value: &Value) -> Vec<String> {
    match value {
        Value::Array(list) => list.iter().map(text).filter(|t| !t.is_empty()).collect(),
        Value::Null => Vec::new(),
        one => vec![text(one)].into_iter().filter(|t| !t.is_empty()).collect(),
    }
}

/// What the page knows of a work, filled in with what was last heard of it.
fn about(app: &App, r: &Ref, work: &Value) -> Value {
    let mut about = recall_detail(&app.ipc.read.details, &r.id).map(|(v, _)| v).unwrap_or_else(|| ext::read_json(&detail_file(app, &r.id)));
    if let Some(record) = library::get(app, &r.id).filter(|_| about.is_null()) {
        about = record;
    }
    for name in ["title", "coverUrl", "media"] {
        if text(&about[name]).is_empty() {
            about[name] = work[name].clone();
        }
    }
    about
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
    let first = text(arg(0));
    let record = |changed: Result<Value, String>| {
        changed.map(|record| {
            keep_detail(app, &text(&record["id"]));
            shown(app, record)
        })
    };
    // (work, chapter): what most of the chapter calls begin with.
    let of = || Ref::of(arg(0));
    Some(match channel {
        "read:popular" => list(app, &first, "popular", "", arg(1), arg(2)).await,
        "read:latest" => list(app, &first, "latest", "", arg(1), arg(2)).await,
        "read:search" => list(app, &first, "search", &text(arg(1)), arg(2), arg(3)).await,
        "read:filters" => ext::filters(app, &first).await,
        "read:detail" => detail(app, arg(0), &text(arg(1))).await,
        "read:pages" => pages(app, arg(0), &text(arg(1))).await,
        "read:chapter" => match of() {
            Ok(r) => chapter_text(app, &r, &text(arg(1)), &text(arg(2))).await.map(|t| json!({ "html": t.text.html, "count": t.text.paragraphs.len(), "hash": t.hash, "downloaded": t.downloaded, "translation": translate::kept(app, &r.id, &text(arg(1))) })),
            Err(e) => Err(e),
        },
        "read:local-import" => import(app).await,
        "read:local-remove" => {
            if library::get(app, &first).is_some_and(|r| r["ext"] == "local") {
                let _ = std::fs::remove_dir_all(local::work_dir(&app.config.user_data, &first));
                translate::clear(app, &first, "");
                app.ipc.read.chapters.lock().clear();
                library::remove(app, &first).map(|_| Value::Bool(true))
            } else {
                Err("추가한 파일이 아니에요.".into())
            }
        }
        "read:library" => Ok(json!(library::list(app).into_iter().filter(|r| truthy(&r["favorite"]) || r["ext"] == "local").map(|r| shown(app, r)).collect::<Vec<_>>())),
        "read:history" => {
            let mut list: Vec<Value> = library::list(app).into_iter().filter(|r| r["readAt"].is_number()).collect();
            list.sort_by_key(|r| std::cmp::Reverse(r["readAt"].as_i64()));
            Ok(json!(list.into_iter().take(300).map(|r| shown(app, r)).collect::<Vec<_>>()))
        }
        "read:history-remove" => library::forget_history(app, &first).map(|_| Value::Bool(true)),
        "read:favorite" => record(library::favorite(app, arg(0), truthy(arg(1)))),
        "read:progress" => record(library::progress(app, arg(0), arg(1))),
        "read:mark" => record(library::mark(app, arg(0), &strings(arg(1)), truthy(arg(2)))),
        "read:anilist-link" => record(library::change(app, arg(0), |r| {
            r.insert("anilistId".into(), json!(arg(1).as_i64()));
        })),
        "read:download-start" => match of() {
            Ok(r) if !r.local() => {
                let about = about(app, &r, arg(0));
                if text(&about["media"]).is_empty() {
                    return Some(Err("작품 정보를 먼저 불러와 주세요.".into()));
                }
                let _ = ext::write_json(&detail_file(app, &r.id), &about);
                Ok(json!(download::start(app, &r, &about, arg(1).as_array().map(Vec::as_slice).unwrap_or(&[]))))
            }
            Ok(_) => Err("이미 기기에 있는 파일이에요.".into()),
            Err(e) => Err(e),
        },
        "read:download-cancel" | "read:download-delete" => {
            app.ipc.read.chapters.lock().clear();
            Ok(json!(download::delete(app, &first, &strings(arg(1)))))
        }
        "read:download-list" => Ok(json!(download::list(app))),
        "read:translate-start" => {
            let run = async {
                let r = of()?;
                let chapter = text(arg(1));
                let text = chapter_text(app, &r, &chapter, &crate::ipc::text(arg(2))).await?;
                translate::start(app, &r, &chapter, &text, about(app, &r, arg(0)), arg(3)).await
            };
            run.await
        }
        "read:translate-cancel" => of().map(|r| {
            translate::cancel(app, &r.id, &text(arg(1)));
            Value::Bool(true)
        }),
        "read:translate-get" => of().map(|r| translate::kept(app, &r.id, &text(arg(1)))),
        "read:translate-clear" => of().map(|r| {
            translate::clear(app, &r.id, &text(arg(1)));
            Value::Bool(true)
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
