//! A novel chapter's AI translation, by the engines 자막 자동 번역 is set up with (cloud or on the phone, with the same
//! fallbacks, prompts and limits). The paragraphs go to ipc/translate as the lines of a file; what comes back is kept in
//! <user_data>/read-translations/<work>/<chapter>.json and told to the page paragraph by paragraph.

use super::{ChapterText, Ref};
use crate::ext::{file_name, read_json, write_json};
use crate::ipc::translate::run;
use crate::server::App;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// A longer paragraph is sent in parts: an answer has a length a small model cannot go over.
const PART: usize = 400;

/// A part of a paragraph: its pid and its text.
type Parts = Vec<(usize, String)>;

struct Running {
    id: f64,
    parts: Parts,
    got: HashMap<String, String>,
    sent: std::collections::HashSet<usize>,
}

#[derive(Default)]
pub struct State {
    running: Mutex<HashMap<String, Running>>,
    next: Mutex<f64>,
}

fn dir(app: &App, work: &str) -> PathBuf {
    app.config.user_data.join("read-translations").join(file_name(work))
}

fn file(app: &App, work: &str, chapter: &str) -> PathBuf {
    dir(app, work).join(format!("{}.json", file_name(chapter)))
}

/// Paragraphs cut at the ends of sentences into parts of PART letters or so.
fn parts(paragraphs: &[String]) -> Parts {
    let mut out = Vec::new();
    for (pid, paragraph) in paragraphs.iter().enumerate() {
        // As a cue gives it back.
        let paragraph = paragraph.replace("-->", "→");
        let mut part = String::new();
        let mut size = 0;
        let mut rest = paragraph.chars().peekable();
        while let Some(c) = rest.next() {
            part.push(c);
            size += 1;
            let end = matches!(c, '。' | '！' | '？' | '」' | '』') || (matches!(c, '.' | '!' | '?' | '"' | '”' | '…') && rest.peek().is_none_or(|n| n.is_whitespace()));
            if (size >= PART && end && !rest.peek().is_some_and(|n| matches!(n, '」' | '』' | '。' | '！' | '？'))) || (size >= PART * 2 && c.is_whitespace()) || size >= PART * 3 {
                out.push((pid, std::mem::take(&mut part).trim().to_string()));
                size = 0;
            }
        }
        if !part.trim().is_empty() {
            out.push((pid, part.trim().to_string()));
        }
    }
    out
}

fn stamp(second: usize) -> String {
    format!("{:02}:{:02}:{:02}.000", second / 3600, second / 60 % 60, second % 60)
}

fn vtt(parts: &Parts) -> String {
    let cues: Vec<String> = parts.iter().enumerate().map(|(i, (_, text))| format!("{} --> {}\n{}", stamp(i), stamp(i + 1), run::cue_text(text))).collect();
    format!("WEBVTT\n\n{}\n", cues.join("\n\n"))
}

/// The paragraphs every part of which came.
fn whole(parts: &Parts, translated: impl Fn(usize, &str) -> Option<String>) -> Vec<(usize, String)> {
    let mut out: Vec<(usize, Option<Vec<String>>)> = Vec::new();
    for (i, (pid, text)) in parts.iter().enumerate() {
        // A line with no letters ("* * *") is not sent, and stands as it is.
        let part = if text.chars().any(char::is_alphabetic) { translated(i, text) } else { Some(text.clone()) };
        if out.last().is_none_or(|(p, _)| p != pid) {
            out.push((*pid, Some(Vec::new())));
        }
        let last = out.last_mut().expect("pushed above");
        last.1 = match (last.1.take(), part) {
            (Some(mut all), Some(part)) => {
                all.push(part);
                Some(all)
            }
            _ => None,
        };
    }
    out.into_iter().filter_map(|(pid, parts)| parts.map(|p| (pid, p.join(" ")))).collect()
}

fn lines(list: Vec<(usize, String)>) -> Value {
    Value::Object(list.into_iter().map(|(pid, text)| (pid.to_string(), Value::String(text))).collect::<Map<_, _>>())
}

/// A run's news (run.rs tell): its lines, by their texts, told as paragraphs.
pub(crate) fn progress(app: &App, key: &str, fields: &Map<String, Value>) {
    let mut out = fields.clone();
    out.insert("id".into(), json!(key));
    if let Some(Value::Array(items)) = out.shift_remove("lines") {
        let mut running = app.ipc.read.translate.running.lock();
        let Some(run) = running.get_mut(key) else { return };
        for item in &items {
            if let (Some(raw), Some(text)) = (item["raw"].as_str(), item["text"].as_str()) {
                run.got.insert(raw.to_string(), text.to_string());
            }
        }
        let fresh: Vec<(usize, String)> = whole(&run.parts, |_, raw| run.got.get(raw).cloned()).into_iter().filter(|(pid, _)| !run.sent.contains(pid)).collect();
        run.sent.extend(fresh.iter().map(|(pid, _)| *pid));
        out.insert("lines".into(), lines(fresh));
    }
    app.send("read:translate-progress", &Value::Object(out));
}

pub fn key(work: &str, chapter: &str) -> String {
    format!("{work}/{}", file_name(chapter))
}

pub fn kept(app: &App, work: &str, chapter: &str) -> Value {
    read_json(&file(app, work, chapter))
}

/// The chapter translated, or what is kept of the same text; {id, lines: {pid: text}, model, failed}.
pub async fn start(app: &Arc<App>, work: &Ref, chapter: &str, text: &ChapterText, about: Value, options: &Value) -> Result<Value, String> {
    let fresh = crate::ipc::truthy(&options["fresh"]);
    let before = kept(app, &work.id, chapter);
    if !fresh && before["hash"] == json!(text.hash) && before["failed"] == json!(0) {
        return Ok(before);
    }
    let parts = parts(&text.text.paragraphs);
    if !parts.iter().any(|(_, t)| t.chars().any(char::is_alphabetic)) {
        return Err("번역할 글이 없어요.".into());
    }
    let key = key(&work.id, chapter);
    let id = {
        let mut next = app.ipc.read.translate.next.lock();
        // The player's runs have ids of 0 and more.
        *next -= 1.0;
        *next
    };
    {
        let mut running = app.ipc.read.translate.running.lock();
        if running.contains_key(&key) {
            return Err("이미 번역하고 있어요.".into());
        }
        running.insert(key.clone(), Running { id, parts: parts.clone(), got: HashMap::new(), sent: Default::default() });
    }
    let source = dir(app, &work.id).join(format!("{}.vtt", file_name(chapter)));
    let result = async {
        crate::files::write_atomic(&source, vtt(&parts)).map_err(|e| e.to_string())?;
        let title = crate::ipc::text(&about["title"]);
        let context = json!({ "kind": "novel", "genres": about["genres"], "synopsis": crate::ipc::text(&about["description"]).chars().take(800).collect::<String>() });
        let mut o = run::Options::new(source.clone(), title, crate::ipc::text(&options["provider"]), context);
        o.fresh = fresh;
        run::translate_with_kind(app, o, Some(id), Some(json!(format!("read:{key}"))), run::ListenerKind::Download).await
    }
    .await;
    app.ipc.read.translate.running.lock().remove(&key);
    let _ = std::fs::remove_file(&source);
    let result = result?;
    let path = PathBuf::from(crate::ipc::text(&result["path"]));
    let got: HashMap<usize, String> = run::cue_lines(&path).into_iter().map(|(at, text)| (at as usize, text)).collect();
    // What it wrote for the subtitles' folder is kept here instead.
    let _ = std::fs::remove_file(&path);
    let failed = result["failed"].as_u64().unwrap_or(0);
    // A line that did not come stands in the file as it was.
    let list = whole(&parts, |i, raw| got.get(&i).filter(|t| failed == 0 || t.as_str() != raw).cloned());
    let out = json!({
        "id": key, "hash": text.hash, "lines": lines(list), "failed": failed, "model": result["model"], "engine": result["engine"], "note": result["fallbackNote"], "at": crate::ext::utils::now_ms(),
    });
    write_json(&file(app, &work.id, chapter), &out)?;
    Ok(out)
}

pub fn cancel(app: &App, work: &str, chapter: &str) {
    let id = app.ipc.read.translate.running.lock().get(&key(work, chapter)).map(|r| r.id);
    if id.is_some() {
        run::cancel(app, id);
    }
}

/// One chapter's translation, or every one of the work's.
pub fn clear(app: &App, work: &str, chapter: &str) {
    if chapter.is_empty() {
        let _ = std::fs::remove_dir_all(dir(app, work));
    } else {
        let _ = std::fs::remove_file(file(app, work, chapter));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_there_and_back() {
        let long = "그는 말했다. ".repeat(100);
        let paragraphs = vec!["A <b> & \"x\" --> y".to_string(), "* * *".into(), long.trim().to_string(), "같은 줄".into(), "같은 줄".into()];
        let made = parts(&paragraphs);
        assert!(made.len() > 5 && made.iter().all(|(_, t)| t.chars().count() <= PART + 20), "{:?}", made.len());
        let dir = std::env::temp_dir().join(format!("lilac-read-translate-{}.vtt", std::process::id()));
        std::fs::write(&dir, vtt(&made)).unwrap();
        let read: HashMap<usize, String> = run::cue_lines(&dir).into_iter().map(|(at, t)| (at as usize, t)).collect();
        let _ = std::fs::remove_file(&dir);
        let back = whole(&made, |i, _| read.get(&i).cloned());
        assert_eq!(back.len(), 5);
        assert_eq!((back[0].1.as_str(), back[2].1.as_str(), back[4].0), ("A <b> & \"x\" → y", long.trim(), 4));
        // One part missing: the paragraph is not whole.
        assert_eq!(whole(&made, |i, t| (i != 3).then(|| t.to_string())).len(), 4);
    }

    #[test]
    fn long_text_without_an_end() {
        let made = parts(&["あ".repeat(3000)]);
        assert!(made.iter().all(|(_, t)| t.chars().count() <= PART * 3));
        assert_eq!(made.iter().map(|(_, t)| t.chars().count()).sum::<usize>(), 3000);
        assert_eq!(parts(&["「はい。」と".repeat(200)]).iter().filter(|(_, t)| t.starts_with('」')).count(), 0);
    }
}
