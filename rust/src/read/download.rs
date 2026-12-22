//! Chapters kept for reading offline: <downloads>/reading/<work>/<chapter>/ with a manga's pages (0001.jpg, …) or a
//! novel's chapter.html and its pictures. The list is <user_data>/read-downloads.json; one chapter at a time is
//! fetched, and what was under way when the app closed goes on at the next start.

use super::media_proxy::{load, picture_kind, Source};
use super::Ref;
use crate::ext::{self, file_name, read_json, write_json};
use crate::ipc::text;
use crate::server::App;
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Pages of a chapter fetched at once.
const PARALLEL: usize = 3;
const TRIES: u32 = 3;

#[derive(Default)]
pub struct State {
    items: Mutex<Option<Vec<Value>>>,
    running: AtomicBool,
}

fn file(app: &App) -> PathBuf {
    app.config.user_data.join("read-downloads.json")
}

fn root(app: &App) -> PathBuf {
    crate::ipc::downloads::current_root(app).map(PathBuf::from).unwrap_or_else(|| app.config.downloads.clone()).join("reading")
}

fn with<T>(app: &App, change: bool, f: impl FnOnce(&mut Vec<Value>) -> T) -> T {
    let mut items = app.ipc.read.downloads.items.lock();
    let items = items.get_or_insert_with(|| read_json(&file(app)).as_array().cloned().unwrap_or_default());
    let out = f(items);
    if change {
        if let Err(error) = write_json(&file(app), &json!(items)) {
            log::warn!("[read] download list: {error}");
        }
    }
    out
}

fn is(item: &Value, work: &str, chapter: &str) -> bool {
    item["work"] == work && (chapter.is_empty() || item["chapter"] == chapter)
}

pub fn list(app: &App) -> Vec<Value> {
    with(app, false, |items| items.clone())
}

/// The folder of a chapter that is wholly here.
pub fn folder(app: &App, work: &str, chapter: &str) -> Option<PathBuf> {
    let dir = with(app, false, |items| items.iter().find(|i| is(i, work, chapter) && i["status"] == "done").map(|i| text(&i["dir"])))?;
    Some(PathBuf::from(dir)).filter(|d| d.is_dir())
}

pub fn cover(app: &App, work: &str) -> Option<PathBuf> {
    let dir = with(app, false, |items| items.iter().find(|i| is(i, work, "")).map(|i| text(&i["dir"])))?;
    Some(Path::new(&dir).parent()?.join("cover")).filter(|c| c.is_file())
}

/// A chapter's change kept (`save`) and told to the page.
fn update(app: &App, work: &str, chapter: &str, save: bool, f: impl FnOnce(&mut Value)) {
    let item = with(app, save, |items| {
        let item = items.iter_mut().find(|i| is(i, work, chapter))?;
        f(item);
        Some(item.clone())
    });
    if let Some(item) = item {
        app.send("read:download-progress", &item);
    }
}

/// Puts chapters in the queue; those that failed are tried again, those here or waiting stay.
pub fn start(app: &Arc<App>, work: &Ref, about: &Value, chapters: &[Value]) -> Vec<Value> {
    let root = root(app).join(file_name(&work.id));
    with(app, true, |items| {
        for chapter in chapters {
            let url = text(&chapter["url"]);
            if url.is_empty() {
                continue;
            }
            if let Some(item) = items.iter_mut().find(|i| is(i, &work.id, &url)) {
                if item["status"] == "error" {
                    item["status"] = json!("queued");
                }
                continue;
            }
            items.push(json!({
                "work": work.id, "ext": work.ext, "url": work.url, "media": about["media"], "title": about["title"], "coverUrl": about["coverUrl"],
                "chapter": url, "name": chapter["name"], "number": chapter["number"], "dir": root.join(file_name(&url)).to_string_lossy(),
                "status": "queued", "done": 0, "total": 0, "size": 0, "at": ext::utils::now_ms(),
            }));
        }
    });
    resume(app);
    list(app)
}

/// Removes chapters (all of the work's when none is named), under way or finished, with their files.
pub fn delete(app: &App, work: &str, chapters: &[String]) -> Vec<Value> {
    let gone: Vec<Value> = with(app, true, |items| {
        let (gone, stay) = std::mem::take(items).into_iter().partition(|i| is(i, work, "") && (chapters.is_empty() || chapters.iter().any(|c| i["chapter"] == *c)));
        *items = stay;
        gone
    });
    for item in &gone {
        let dir = PathBuf::from(text(&item["dir"]));
        let _ = std::fs::remove_dir_all(&dir);
        // The work's own folder when that was its last chapter.
        if !with(app, false, |items| items.iter().any(|i| is(i, work, ""))) {
            if let Some(parent) = dir.parent() {
                let _ = std::fs::remove_file(parent.join("cover"));
                let _ = std::fs::remove_dir(parent);
            }
        }
    }
    list(app)
}

/// Starts the queue when something waits in it.
pub fn resume(app: &Arc<App>) {
    let state = &app.ipc.read.downloads;
    if state.running.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            // One that was under way when the app closed goes first.
            let next = with(&app, false, |items| items.iter().find(|i| i["status"] == "downloading").or_else(|| items.iter().find(|i| i["status"] == "queued")).cloned());
            let Some(item) = next else {
                app.ipc.read.downloads.running.store(false, Ordering::SeqCst);
                // Put in the queue between the look and the line above: `resume` thought this still ran.
                if with(&app, false, |items| items.iter().any(|i| i["status"] == "queued")) && !app.ipc.read.downloads.running.swap(true, Ordering::SeqCst) {
                    continue;
                }
                break;
            };
            let (work, chapter) = (text(&item["work"]), text(&item["chapter"]));
            update(&app, &work, &chapter, true, |i| i["status"] = json!("downloading"));
            let result = fetch(&app, &item).await;
            match result {
                Ok(size) => update(&app, &work, &chapter, true, |i| {
                    i["status"] = json!("done");
                    i["size"] = json!(size);
                    i["error"] = Value::Null;
                }),
                Err(error) => {
                    log::warn!("[read] download {}: {error}", text(&item["name"]));
                    update(&app, &work, &chapter, true, |i| {
                        i["status"] = json!("error");
                        i["error"] = json!(error);
                    });
                }
            }
            // Deleted while it was fetched: what was written since goes too.
            if !with(&app, false, |items| items.iter().any(|i| is(i, &work, &chapter))) {
                let _ = std::fs::remove_dir_all(text(&item["dir"]));
            }
        }
    });
}

async fn picture(app: &Arc<App>, source: Source) -> Result<Vec<u8>, String> {
    let mut wait = Duration::from_millis(600);
    for attempt in 1.. {
        let error = match load(app, source.clone()).await {
            Ok(bytes) if picture_kind(&bytes).is_some() => return Ok(bytes),
            Ok(_) => "이미지가 아닌 응답을 받았어요.".to_string(),
            Err((_, error)) => error,
        };
        if attempt >= TRIES {
            return Err(error);
        }
        tokio::time::sleep(wait).await;
        wait *= 3;
    }
    unreachable!()
}

fn extension(bytes: &[u8]) -> &'static str {
    picture_kind(bytes).and_then(|k| k.rsplit('/').next()).map(|k| if k == "svg+xml" { "svg" } else { k }).unwrap_or("bin")
}

/// The sources fetched into `dir` as <n>.<kind>; those there already are kept. [file name] and all their bytes.
async fn pictures(app: &Arc<App>, item: &Value, dir: &Path, sources: Vec<Source>) -> Result<(Vec<String>, u64), String> {
    let (work, chapter) = (text(&item["work"]), text(&item["chapter"]));
    let total = sources.len();
    let mut names: Vec<Option<String>> = vec![None; total];
    let mut size = 0;
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let number = name.split('.').next().and_then(|n| n.parse::<usize>().ok()).filter(|n| (1..=total).contains(n));
        if let Some(number) = number.filter(|_| !name.ends_with(".tmp")) {
            size += entry.metadata().map(|m| m.len()).unwrap_or(0);
            names[number - 1] = Some(name);
        }
    }
    let mut done = names.iter().flatten().count();
    update(app, &work, &chapter, false, |i| {
        i["done"] = json!(done);
        i["total"] = json!(total);
    });
    let missing: Vec<(usize, Source)> = sources.into_iter().enumerate().filter(|(n, _)| names[*n].is_none()).collect();
    let mut stream = futures_util::stream::iter(missing.into_iter().map(|(n, source)| async move { (n, picture(app, source).await) })).buffer_unordered(PARALLEL);
    while let Some((n, bytes)) = stream.next().await {
        if !with(app, false, |items| items.iter().any(|i| is(i, &work, &chapter))) {
            return Err("취소했어요.".into());
        }
        let bytes = bytes.map_err(|e| format!("{}번째 이미지: {e}", n + 1))?;
        let name = format!("{:04}.{}", n + 1, extension(&bytes));
        size += bytes.len() as u64;
        crate::files::write_atomic(&dir.join(&name), bytes).map_err(|e| format!("저장하지 못했어요: {e}"))?;
        names[n] = Some(name);
        done += 1;
        update(app, &work, &chapter, false, |i| i["done"] = json!(done));
    }
    Ok((names.into_iter().flatten().collect(), size))
}

async fn fetch(app: &Arc<App>, item: &Value) -> Result<u64, String> {
    let dir = PathBuf::from(text(&item["dir"]));
    std::fs::create_dir_all(&dir).map_err(|e| format!("저장 폴더를 만들지 못했어요: {e}"))?;
    let ext = text(&item["ext"]);
    let cover = dir.parent().map(|p| p.join("cover")).unwrap_or_default();
    if !cover.exists() && !text(&item["coverUrl"]).is_empty() {
        if let Ok(bytes) = picture(app, Source::Remote { ext: ext.clone(), url: text(&item["coverUrl"]), headers: Vec::new() }).await {
            let _ = crate::files::write_atomic(&cover, bytes);
        }
    }
    let chapter = text(&item["chapter"]);
    if item["media"] == "novel" {
        let html = ext::chapter(app, &ext, &text(&item["name"]), &chapter).await?;
        let addresses = super::picture_addresses(&html, &super::base(app, &ext, &chapter));
        let sources = addresses.iter().map(|url| Source::Remote { ext: ext.clone(), url: url.clone(), headers: Vec::new() }).collect();
        // A picture of a novel that is gone does not keep its text from being saved.
        let (names, size) = match pictures(app, item, &dir, sources).await {
            Ok(found) => found,
            Err(error) if !with(app, false, |items| items.iter().any(|i| is(i, &text(&item["work"]), &chapter))) => return Err(error),
            Err(_) => (Vec::new(), 0),
        };
        let map: serde_json::Map<String, Value> = if names.len() == addresses.len() { addresses.into_iter().zip(names.into_iter().map(Value::String)).collect() } else { Default::default() };
        write_json(&dir.join("pictures.json"), &Value::Object(map))?;
        crate::files::write_atomic(&dir.join("chapter.html"), &html).map_err(|e| format!("저장하지 못했어요: {e}"))?;
        return Ok(size + html.len() as u64);
    }
    let sources = ext::pages(app, &ext, &chapter).await?.into_iter().map(|(url, headers)| Source::Remote { ext: ext.clone(), url, headers }).collect();
    Ok(pictures(app, item, &dir, sources).await?.1)
}

/// A downloaded manga chapter's pages in order.
pub fn pages(dir: &Path) -> Vec<PathBuf> {
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e != "tmp" && e != "json")).collect();
    names.sort();
    names
}
