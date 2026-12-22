//! 만화·소설's own list: <user_data>/read-library.json, {works: {<work id>: record}}. A record is a work that was put
//! in the list, read, or added as a file: its name and cover, how far each chapter was read, and what is shown when its
//! source cannot be asked. The anime lists, their history and the device sync know nothing of it.

use crate::ext::{self, read_json, write_json};
use crate::ipc::{text, truthy};
use crate::server::App;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

#[derive(Default)]
pub struct Library(Mutex<Option<Map<String, Value>>>);

fn file(app: &App) -> PathBuf {
    app.config.user_data.join("read-library.json")
}

/// A work's id: the file's own, or its source and address made one.
pub fn id_of(ext: &str, url: &str) -> String {
    if ext == "local" {
        return url.to_string();
    }
    ext::crypto::sha256_hex(format!("{ext}\n{url}").as_bytes())[..24].to_string()
}

pub fn with<T>(app: &App, change: bool, f: impl FnOnce(&mut Map<String, Value>) -> T) -> Result<T, String> {
    let mut kept = app.ipc.read.library.0.lock();
    let works = kept.get_or_insert_with(|| read_json(&file(app)).get("works").and_then(Value::as_object).cloned().unwrap_or_default());
    let out = f(works);
    if change {
        write_json(&file(app), &json!({ "version": 1, "works": works }))?;
    }
    Ok(out)
}

pub fn get(app: &App, id: &str) -> Option<Value> {
    with(app, false, |works| works.get(id).cloned()).ok().flatten()
}

/// The record of `work` ({ext, url, title, coverUrl, media, author}) changed by `f`; made first when there is none.
pub fn change(app: &App, work: &Value, f: impl FnOnce(&mut Map<String, Value>)) -> Result<Value, String> {
    let (ext, url) = (text(&work["ext"]), text(&work["url"]));
    if ext.is_empty() || url.is_empty() {
        return Err("작품 정보가 없어요.".into());
    }
    let id = id_of(&ext, &url);
    with(app, true, |works| {
        let record = works.entry(id.clone()).or_insert_with(|| json!({ "id": id, "ext": ext, "url": url, "media": "manga", "favorite": false, "chapters": {}, "addedAt": ext::utils::now_ms() }));
        let Some(record) = record.as_object_mut() else { return Value::Null };
        for name in ["title", "coverUrl", "media", "author", "source"] {
            let value = text(&work[name]);
            if !value.is_empty() {
                record.insert(name.into(), json!(value.chars().take(2000).collect::<String>()));
            }
        }
        f(record);
        Value::Object(record.clone())
    })
}

pub fn favorite(app: &App, work: &Value, on: bool) -> Result<Value, String> {
    change(app, work, |record| {
        record.insert("favorite".into(), json!(on));
        record.insert("favoriteAt".into(), if on { json!(ext::utils::now_ms()) } else { Value::Null });
    })
}

/// How far a chapter was read: {chapter, name, number, page, total, percent, done}. One that was finished stays so.
pub fn progress(app: &App, work: &Value, at: &Value) -> Result<Value, String> {
    let chapter = text(&at["chapter"]);
    if chapter.is_empty() {
        return Err("회차 정보가 없어요.".into());
    }
    change(app, work, |record| {
        let now = ext::utils::now_ms();
        record.insert("last".into(), json!({ "url": chapter, "name": text(&at["name"]), "number": at["number"] }));
        record.insert("readAt".into(), json!(now));
        let chapters = record.entry("chapters").or_insert_with(|| json!({}));
        let done = truthy(&at["done"]) || truthy(&chapters[&chapter]["done"]);
        chapters[&chapter] = json!({ "page": at["page"], "total": at["total"], "percent": at["percent"], "done": done, "at": now });
    })
}

pub fn mark(app: &App, work: &Value, chapters: &[String], done: bool) -> Result<Value, String> {
    change(app, work, |record| {
        let now = ext::utils::now_ms();
        let Some(all) = record.entry("chapters").or_insert_with(|| json!({})).as_object_mut() else { return };
        for chapter in chapters {
            if done {
                let mut one = all.get(chapter).cloned().unwrap_or_else(|| json!({}));
                one["done"] = json!(true);
                one["at"] = json!(now);
                all.insert(chapter.clone(), one);
            } else {
                all.shift_remove(chapter);
            }
        }
    })
}

/// 기록 지우기: how far it was read goes; the work stays when it is in the list or a file.
pub fn forget_history(app: &App, id: &str) -> Result<(), String> {
    with(app, true, |works| {
        let Some(record) = works.get_mut(id).and_then(Value::as_object_mut) else { return };
        for name in ["last", "readAt"] {
            record.shift_remove(name);
        }
        record.insert("chapters".into(), json!({}));
        let stays = record.get("favorite").is_some_and(truthy) || record.get("ext") == Some(&json!("local")) || record.get("anilistId").is_some_and(truthy);
        if !stays {
            works.shift_remove(id);
        }
    })
}

pub fn remove(app: &App, id: &str) -> Result<(), String> {
    with(app, true, |works| {
        works.shift_remove(id);
    })
}

pub fn list(app: &App) -> Vec<Value> {
    with(app, false, |works| works.values().cloned().collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_work_read_and_kept() {
        let (app, _dir) = ext::testing::app("library");
        let work = json!({ "ext": "my:1", "url": "/w/1", "title": "제목", "coverUrl": "https://x.example/c.jpg", "media": "manga" });
        let id = id_of("my:1", "/w/1");
        progress(&app, &work, &json!({ "chapter": "/c/1", "name": "1화", "number": 1, "page": 4, "total": 20, "done": true })).unwrap();
        progress(&app, &work, &json!({ "chapter": "/c/1", "name": "1화", "number": 1, "page": 2, "total": 20, "done": false })).unwrap();
        let record = get(&app, &id).unwrap();
        assert_eq!((record["chapters"]["/c/1"]["done"].as_bool(), record["chapters"]["/c/1"]["page"].as_i64()), (Some(true), Some(2)));
        mark(&app, &work, &["/c/1".into()], false).unwrap();
        mark(&app, &work, &["/c/2".into(), "/c/3".into()], true).unwrap();
        favorite(&app, &json!({ "ext": "my:1", "url": "/w/1" }), true).unwrap();
        // Read again from its file.
        *app.ipc.read.library.0.lock() = None;
        let record = get(&app, &id).unwrap();
        assert_eq!((record["title"].as_str(), record["favorite"].as_bool(), record["chapters"].as_object().unwrap().len()), (Some("제목"), Some(true), 2));
        forget_history(&app, &id).unwrap();
        assert!(get(&app, &id).unwrap()["last"].is_null());
        favorite(&app, &work, false).unwrap();
        forget_history(&app, &id).unwrap();
        assert!(list(&app).is_empty());
        assert!(progress(&app, &work, &json!({})).is_err() && favorite(&app, &json!({}), true).is_err());
    }
}
