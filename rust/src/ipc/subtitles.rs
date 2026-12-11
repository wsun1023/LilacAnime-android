//! Saved subtitles per episode and source (subtitle-store.cjs): every subtitle the player applies is remembered so it
//! can be reused offline, switched, or deleted later; and 설정 > 자막 캐시, the files under subtitles/ that no saved
//! subtitle uses.
//!
//! Rust keeps the store; Node's code that saves or reads it (downloads, the sync, the translation) asks here through
//! android-subtitle-store.cjs. Old VTT copies (made before converter 2) are made again by Node, whose subtitle
//! converters are not ported yet (subtitle-store:reconvert).

use super::{js_string, text, truthy, Answer};
use crate::files::file_url;
use crate::server::App;
use serde_json::{json, Map, Value};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SOURCES: [&str; 13] = ["linkkf", "reanime", "kairan", "csora", "anissia", "aniall", "blog", "jimaku", "user", "provider", "download", "gemini", "whisper"];
const MINUTE: f64 = 60.0 * 1000.0;

type Data = Map<String, Value>;

fn store_file(app: &App) -> PathBuf {
    app.config.user_data.join("subtitle-store.json")
}

fn managed_root(app: &App) -> PathBuf {
    app.config.user_data.join("subtitles")
}

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0)
}

/// path.resolve: absolute, with `.` and `..` worked out.
fn resolve(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(path) };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn exists(value: &Value) -> bool {
    value.as_str().is_some_and(|p| !p.is_empty() && Path::new(p).exists())
}

/// The store, read from disk the first time.
fn with_data<T>(app: &App, f: impl FnOnce(&mut Data) -> T) -> T {
    let mut guard = app.ipc.subtitles.lock();
    let data = guard.get_or_insert_with(|| {
        std::fs::read(store_file(app))
            .ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    });
    f(data)
}

/// Written as subtitle-store.cjs did (JSON indented by one space).
fn write(app: &App, data: &Data) {
    let file = store_file(app);
    let mut out = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(b" "));
    if serde::Serialize::serialize(data, &mut serializer).is_err() {
        return;
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(error) = std::fs::write(&file, out) {
        log::warn!("subtitle store: {error}");
    }
}

fn items(data: &Data, key: &str) -> Vec<Value> {
    data.get(key).and_then(Value::as_array).cloned().unwrap_or_default()
}

fn with_urls(entry: &Value) -> Value {
    let mut out = entry.as_object().cloned().unwrap_or_default();
    let path = entry.get("path").map(|p| js_string(Some(p))).unwrap_or_default();
    out.insert("url".into(), Value::String(file_url(&path)));
    let mut ass = entry.get("assPath").filter(|p| truthy(p) && exists(p)).cloned();
    if entry.get("source").and_then(Value::as_str) == Some("gemini") {
        let from = entry.get("from").map(|p| js_string(Some(p))).unwrap_or_default();
        let from = std::path::Path::new(&from);
        let source = crate::ipc::subfile::translatable_ass_source(from);
        let made = std::path::Path::new(&path).with_extension("ass");
        if source.is_none() && crate::ipc::subfile::ass_source(from).is_some() {
            // A TV caption's translation: shown as VTT (an ASS made for it before is not used).
            ass = None;
            out.insert("assPath".into(), Value::Null);
        } else if let (None, Some(source), true) = (&ass, &source, made.is_file()) {
            // A translation saved before its ASS was kept: the ASS made beside it (fonts the source's).
            ass = Some(json!(made.to_string_lossy()));
            out.insert("assPath".into(), ass.clone().unwrap());
            out.insert("fonts".into(), Value::Array(crate::ipc::subfile::ass_fonts(source.parent().unwrap_or(std::path::Path::new(".")))));
        }
    }
    out.insert("assUrl".into(), ass.map(|p| Value::String(file_url(&js_string(Some(&p))))).unwrap_or(Value::Null));
    let from = entry.get("from").filter(|p| truthy(p) && exists(p)).cloned().unwrap_or(Value::Null);
    out.insert("from".into(), from);
    Value::Object(out)
}

/// Old VTT copies are made again from the SMI / SRT / ASS file beside them (reconvertSubtitle), in the background (the
/// entry is given now).
fn reconvert(app: &Arc<App>, file: String) {
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let Some(base) = file.len().checked_sub(4).filter(|&i| file.is_char_boundary(i) && file[i..].eq_ignore_ascii_case(".vtt")).map(|i| &file[..i]) else { return };
        for ext in [".smi", ".sami", ".srt", ".ass", ".ssa"] {
            let original = std::path::PathBuf::from(format!("{base}{ext}"));
            if original.exists() {
                match ext {
                    ".smi" | ".sami" => drop(crate::ipc::subfile::smi_to_vtt(&original)),
                    ".srt" => drop(crate::ipc::subfile::srt_to_vtt(&original)),
                    _ => drop(crate::ipc::subfile::ass_to_vtt(&app, &original)),
                }
                return;
            }
        }
    });
}

/// Every episode with saved subtitles (자막 저장's list).
pub(crate) fn keys(app: &App) -> Vec<String> {
    with_data(app, |data| data.keys().cloned().collect())
}

/// An episode's saved subtitles whose files are still there, newest first, as the page gets them (자막 내보내기).
pub(crate) fn saved(app: &App, key: &str) -> Vec<Value> {
    with_data(app, |data| items(data, key)).iter().filter(|e| e.get("path").is_some_and(|p| truthy(p) && exists(p))).map(with_urls).collect()
}

pub fn list(app: &Arc<App>, key: &str) -> Answer {
    let mut remake = Vec::new();
    let out = with_data(app, |data| {
        let all = items(data, key);
        let mut entries: Vec<Value> = all.iter().filter(|e| e.get("path").is_some_and(|p| truthy(p) && exists(p))).cloned().collect();
        let mut changed = entries.len() != all.len();
        // VTT made before converter 2 lost the lines after a <br> (SMI), a "<" or a "-->": made again once.
        for entry in entries.iter_mut() {
            let converter = entry.get("converter").and_then(Value::as_f64).unwrap_or(0.0);
            if converter < 2.0 {
                remake.push(text(entry.get("path").unwrap_or(&Value::Null)));
                entry["converter"] = json!(2);
                changed = true;
            }
        }
        if changed {
            data.insert(key.to_string(), Value::Array(entries.clone()));
            write(app, data);
        }
        entries.iter().map(with_urls).collect::<Vec<_>>()
    });
    for file in remake {
        reconvert(app, file);
    }
    Ok(Value::Array(out))
}

fn random_part() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let mut n = hasher.finish();
    let mut out = String::new();
    for _ in 0..5 {
        out.push(std::char::from_digit((n % 36) as u32, 36).unwrap());
        n /= 36;
    }
    out
}

/// One machine translation per episode and engine ("Gemini 번역 (Jimaku)"): the newest takes the place of the older
/// one by the same engine. `behind`: made in the background beside the subtitle on screen, so it does not come first.
pub fn save(app: &App, key: &str, entry: Option<&Value>) -> Answer {
    let empty = Value::Object(Map::new());
    let entry = match entry {
        None => &empty,
        Some(Value::Null) => return Err("Cannot read properties of null (reading 'path')".into()),
        Some(entry) => entry,
    };
    let field = |name: &str| entry.get(name).unwrap_or(&Value::Null);
    if key.is_empty() || !truthy(field("path")) || !exists(field("path")) {
        return Ok(Value::Null);
    }
    let source = field("source").as_str().filter(|s| SOURCES.contains(s)).unwrap_or("user").to_string();
    let engine = |item: &Value| -> String {
        let label = text(item.get("label").unwrap_or(&Value::Null));
        label.split(" 번역").next().unwrap_or("").to_string()
    };
    let mut saved = Map::new();
    saved.insert("id".into(), Value::String(format!("sub_{}_{}", now_ms() as u64, random_part())));
    saved.insert("source".into(), Value::String(source.clone()));
    let label = if truthy(field("label")) { js_string(Some(field("label"))) } else { source.clone() };
    saved.insert("label".into(), Value::String(label));
    saved.insert("path".into(), field("path").clone());
    saved.insert("assPath".into(), if truthy(field("assPath")) { field("assPath").clone() } else { Value::Null });
    saved.insert("fonts".into(), if field("fonts").is_array() { field("fonts").clone() } else { json!([]) });
    saved.insert("saved".into(), json!(now_ms() as u64));
    saved.insert("converter".into(), json!(2));
    if truthy(field("from")) {
        saved.insert("from".into(), Value::String(js_string(Some(field("from")))));
        saved.insert("fromName".into(), Value::String(text(field("fromName"))));
    }
    let saved = Value::Object(saved);
    with_data(app, |data| {
        let list: Vec<Value> = items(data, key)
            .into_iter()
            .filter(|item| {
                let same_source = item.get("source").and_then(Value::as_str) == Some(source.as_str());
                let same_path = item.get("path") == Some(field("path"));
                !(same_source && (same_path || (source == "gemini" && engine(item) == engine(entry))))
            })
            .collect();
        let mut next: Vec<Value> = if truthy(field("behind")) {
            list.into_iter().take(19).chain(std::iter::once(saved.clone())).collect()
        } else {
            std::iter::once(saved.clone()).chain(list).collect()
        };
        next.truncate(20);
        data.insert(key.to_string(), Value::Array(next));
        write(app, data);
    });
    Ok(with_urls(&saved))
}

pub fn remove(app: &App, key: &str, id: &str) -> Answer {
    let root = resolve(&managed_root(app));
    let removed = with_data(app, |data| {
        let list = items(data, key);
        let Some(entry) = list.iter().find(|item| item.get("id").and_then(Value::as_str) == Some(id)).cloned() else {
            return false;
        };
        let rest: Vec<Value> = list.into_iter().filter(|item| item.get("id").and_then(Value::as_str) != Some(id)).collect();
        if rest.is_empty() {
            data.remove(key);
        } else {
            data.insert(key.to_string(), Value::Array(rest));
        }
        write(app, data);
        // Only files the app downloaded itself; user-picked files stay where they are.
        let still_used = |file: &Value| data.values().any(|items| items.as_array().is_some_and(|items| items.iter().any(|item| item.get("path") == Some(file) || item.get("assPath") == Some(file))));
        for file in [entry.get("path"), entry.get("assPath")].into_iter().flatten() {
            if !truthy(file) {
                continue;
            }
            let path = resolve(Path::new(&js_string(Some(file))));
            if path.starts_with(&root) && path != root && !still_used(file) {
                let _ = std::fs::remove_file(path);
            }
        }
        true
    });
    Ok(Value::Bool(removed))
}

/// The whole store (Node's subtitle:translate looks for the user's own files in it).
pub fn data(app: &App) -> Answer {
    Ok(with_data(app, |data| Value::Object(data.clone())))
}

struct CacheFile {
    file: PathBuf,
    size: u64,
    unused: bool,
}

/// The files under subtitles/ that no saved subtitle uses. A saved ASS subtitle keeps its whole folder (its fonts sit
/// next to it); a file changed within the hour may belong to a translation still running. `all`: every file, the saved
/// ones too (모든 자막 지우기), except what changed in the last ten minutes.
fn unused(app: &App, data: &Data, older_than: f64, all: bool) -> Vec<CacheFile> {
    let root = resolve(&managed_root(app));
    let translations = root.join("translated");
    let mut used = std::collections::HashSet::new();
    let mut folders = std::collections::HashSet::new();
    if !all {
        for list in data.values() {
            for item in list.as_array().into_iter().flatten() {
                for file in [item.get("path"), item.get("assPath")].into_iter().flatten().filter(|f| truthy(f)) {
                    let path = resolve(Path::new(&js_string(Some(file))));
                    let lower = path.to_string_lossy().to_ascii_lowercase();
                    if lower.ends_with(".ass") || lower.ends_with(".ssa") {
                        if let Some(dir) = path.parent().filter(|dir| *dir != translations) {
                            folders.insert(dir.to_path_buf());
                        }
                    }
                    used.insert(path);
                }
            }
        }
    }
    let keep = older_than.max(if all { 10.0 * MINUTE } else { 60.0 * MINUTE });
    let now = now_ms();
    let mut files = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let file = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(file);
                continue;
            }
            let Ok(meta) = std::fs::metadata(&file) else { continue };
            let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as f64).unwrap_or(0.0);
            let unused = !used.contains(&file) && !folders.contains(&dir) && now - modified > keep;
            files.push(CacheFile { file, size: meta.len(), unused });
        }
    }
    files
}

fn usage_of(app: &App, data: &Data) -> (u64, u64) {
    let files = unused(app, data, 0.0, false);
    (files.iter().map(|f| f.size).sum(), files.iter().filter(|f| f.unused).map(|f| f.size).sum())
}

fn clean_with(app: &App, data: &Data, older_than: f64, all: bool) -> (u64, u64) {
    let (mut removed, mut bytes) = (0u64, 0u64);
    for item in unused(app, data, older_than, all).into_iter().filter(|f| f.unused) {
        if std::fs::remove_file(&item.file).is_ok() {
            removed += 1;
            bytes += item.size;
        }
    }
    // Folders left empty go too.
    fn prune(dir: &Path, root: &Path) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    prune(&entry.path(), root);
                }
            }
        }
        if dir != root {
            let _ = std::fs::remove_dir(dir);
        }
    }
    let root = resolve(&managed_root(app));
    prune(&root, &root);
    (removed, bytes)
}

pub fn usage(app: &App) -> Answer {
    let (total, removable) = with_data(app, |data| usage_of(app, data));
    Ok(json!({ "total": total, "removable": removable }))
}

pub fn clean(app: &App) -> Answer {
    with_data(app, |data| {
        let (removed, bytes) = clean_with(app, data, 0.0, false);
        let (total, removable) = usage_of(app, data);
        Ok(json!({ "removed": removed, "bytes": bytes, "total": total, "removable": removable }))
    })
}

/// 모든 자막 지우기: the saved subtitles of every episode are forgotten and their files removed with the rest.
pub fn clear_all(app: &App) -> Answer {
    with_data(app, |data| {
        data.clear();
        write(app, data);
        let (removed, bytes) = clean_with(app, data, 0.0, true);
        let (total, removable) = usage_of(app, data);
        Ok(json!({ "removed": removed, "bytes": bytes, "total": total, "removable": removable }))
    })
}

/// A minute after start, the unused files a month old go by themselves.
pub fn clean_later(app: Arc<App>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let _ = tokio::task::spawn_blocking(move || with_data(&app, |data| clean_with(&app, data, 30.0 * 24.0 * 60.0 * MINUTE, false))).await;
    });
}
