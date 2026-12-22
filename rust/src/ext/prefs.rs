//! An extension's settings and what it keeps (`SharedPreferences`, `@libs/storage`): <user_data>/ext-prefs/<id>.json,
//! {key: value}. A value has 64 KB and a file 1 MB, so no extension fills the phone.

use crate::server::App;
use serde_json::{Map, Value};
use std::path::PathBuf;

const VALUE_LIMIT: usize = 64 * 1024;
const FILE_LIMIT: usize = 1024 * 1024;

fn file(app: &App, id: &str) -> PathBuf {
    app.config.user_data.join("ext-prefs").join(format!("{}.json", super::file_name(id)))
}

fn with<T>(app: &App, id: &str, f: impl FnOnce(&mut Map<String, Value>) -> Result<(T, bool), String>) -> Result<T, String> {
    let mut all = app.ipc.ext.prefs.lock();
    let map = all.entry(id.to_string()).or_insert_with(|| super::read_json(&file(app, id)).as_object().cloned().unwrap_or_default());
    let before = map.clone();
    let (out, changed) = f(map)?;
    if changed {
        let bytes = serde_json::to_vec(map).map_err(|e| e.to_string())?;
        if bytes.len() > FILE_LIMIT {
            *map = before;
            return Err("확장 저장 공간(1MB)을 넘었어요.".into());
        }
        crate::files::write_atomic(&file(app, id), bytes).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

pub fn get(app: &App, id: &str, key: &str) -> Value {
    with(app, id, |map| Ok((map.get(key).cloned().unwrap_or(Value::Null), false))).unwrap_or(Value::Null)
}

pub fn keys(app: &App, id: &str) -> Vec<String> {
    with(app, id, |map| Ok((map.keys().cloned().collect(), false))).unwrap_or_default()
}

pub fn set(app: &App, id: &str, key: &str, value: Value) -> Result<(), String> {
    if key.is_empty() || key.len() > 500 || value.to_string().len() > VALUE_LIMIT {
        return Err("저장할 값이 너무 커요 (64KB까지).".into());
    }
    with(app, id, |map| {
        let changed = map.get(key) != Some(&value);
        map.insert(key.to_string(), value);
        Ok(((), changed))
    })
}

pub fn delete(app: &App, id: &str, key: &str) -> Result<(), String> {
    with(app, id, |map| Ok(((), map.shift_remove(key).is_some())))
}

/// The extension is taken off: what it kept goes too.
pub fn forget(app: &App, id: &str) {
    app.ipc.ext.prefs.lock().remove(id);
    let _ = std::fs::remove_file(file(app, id));
}
