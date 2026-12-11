//! 자막 내보내기: the subtitle of the episode on screen, or of every episode of a series as one ZIP, with the fonts its
//! ASS uses, saved to the phone's Download/LilacAnime/자막 folder or handed to the share menu (Drive and others).
//!
//! An ASS is saved as ASS, an SRT / SMI the site gave as it was, and the app's own WebVTT copy as SRT (most players
//! read it). A machine translation that left lines untranslated (its file is "<hash>-partial-<time>.vtt") is not saved.

use super::{js_string, text, Answer};
use crate::files::allowed_file;
use crate::server::App;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where saved subtitles go, under the phone's Download folder.
const DEVICE_DIR: &str = "LilacAnime/자막";
const FONT_DIR: &str = "폰트";

/// A subtitle to save: where it is, the name it gets, and its text when it is made (SRT from the VTT copy).
#[derive(Debug, Clone, PartialEq)]
struct Picked {
    file: PathBuf,
    name: String,
    made: Option<String>,
    fonts: Vec<(PathBuf, String)>,
}

#[derive(Debug, Default)]
struct Collected {
    subtitles: Vec<Picked>,
    /// Episodes with no subtitle kept, and those whose only subtitle is an unfinished translation.
    missing: Vec<String>,
    partial: Vec<String>,
}

impl Collected {
    /// The fonts of every subtitle, each once (same file name and size); another font by a name already taken gets " (2)".
    fn fonts(&self) -> Vec<(PathBuf, String)> {
        let mut out: Vec<(PathBuf, String, u64)> = Vec::new();
        for (file, name) in self.subtitles.iter().flat_map(|s| s.fonts.iter()) {
            let size = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
            let name = clean_name(name);
            if out.iter().any(|(f, n, s)| f == file || (n.eq_ignore_ascii_case(&name) && *s == size)) {
                continue;
            }
            let mut unique = name.clone();
            let mut n = 2;
            while out.iter().any(|(_, taken, _)| taken.eq_ignore_ascii_case(&unique)) {
                unique = numbered(&name, n);
                n += 1;
            }
            out.push((file.clone(), unique, size));
        }
        out.into_iter().map(|(f, n, _)| (f, n)).collect()
    }
}

/// A name a file can have on a phone, on Windows and in Drive: no / \ : * ? " < > | or control characters, one space
/// at a time, at most 120 characters (its extension kept).
fn clean_name(name: &str) -> String {
    let swapped: String = name.chars().map(|c| if c.is_control() || "/\\:*?\"<>|".contains(c) { ' ' } else { c }).collect();
    let joined = swapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = joined.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if trimmed.chars().count() <= 120 {
        return trimmed.to_string();
    }
    let (stem, ext) = match trimmed.rfind('.') {
        Some(at) if trimmed.len() - at <= 8 => (&trimmed[..at], &trimmed[at..]),
        _ => (trimmed, ""),
    };
    let keep = 120usize.saturating_sub(ext.chars().count());
    format!("{}{ext}", stem.chars().take(keep).collect::<String>().trim_end())
}

fn numbered(name: &str, n: usize) -> String {
    match name.rfind('.') {
        Some(at) if at > 0 => format!("{} ({n}){}", &name[..at], &name[at..]),
        _ => format!("{name} ({n})"),
    }
}

/// "03화", "12.5화", a special's own name ("OVA"), or "" when the episode has neither.
fn episode_name(number: &Value) -> String {
    let n = match number {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => match s.trim().parse::<f64>() {
            Ok(n) => Some(n),
            Err(_) => return clean_name(s),
        },
        _ => None,
    };
    match n {
        Some(n) if n.is_finite() && n >= 0.0 && n.fract() == 0.0 => format!("{:02}화", n as u64),
        Some(n) if n.is_finite() && n >= 0.0 => format!("{n}화"),
        _ => String::new(),
    }
}

fn is_partial(entry: &Value) -> bool {
    ["path", "assPath"].iter().any(|k| {
        let path = js_string(entry.get(*k));
        Path::new(&path).file_name().is_some_and(|n| n.to_string_lossy().contains("-partial-"))
    })
}

/// The file to save for a subtitle entry: (file, extension, made text).
fn subtitle_file(app: &App, entry: &Value) -> Option<(PathBuf, String, Option<String>)> {
    let usable = |path: &str| (!path.is_empty() && allowed_file(app, path) && Path::new(path).is_file()).then(|| PathBuf::from(path));
    let ext = |file: &Path| file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if let Some(ass) = usable(&js_string(entry.get("assPath"))) {
        let e = ext(&ass);
        return Some((ass, if e == "ssa" { e } else { "ass".into() }, None));
    }
    let path = usable(&js_string(entry.get("path")))?;
    if ext(&path) != "vtt" {
        let e = ext(&path);
        return Some((path, e, None));
    }
    // The file the site gave, beside its VTT copy.
    for original in ["srt", "SRT", "smi", "SMI", "sami", "SAMI"] {
        let file = path.with_extension(original);
        if file.is_file() {
            return Some((file, original.to_lowercase(), None));
        }
    }
    let srt = vtt_to_srt(&super::subfile::read_text(&path));
    Some((path, "srt".into(), Some(srt)))
}

/// A WebVTT file as SRT: the header and NOTE / STYLE blocks out, cues numbered, "00:01.500" times made "00:00:01,500",
/// cue settings and the entities the VTT copy escaped undone.
pub(crate) fn vtt_to_srt(vtt: &str) -> String {
    let time = |t: &str| -> Option<String> {
        let t = t.trim();
        let (clock, ms) = t.split_once('.').unwrap_or((t, "0"));
        let parts: Vec<&str> = clock.split(':').collect();
        let (h, m, s) = match parts.as_slice() {
            [h, m, s] => (h.parse::<u64>().ok()?, m.parse::<u64>().ok()?, s.parse::<u64>().ok()?),
            [m, s] => (0, m.parse::<u64>().ok()?, s.parse::<u64>().ok()?),
            _ => return None,
        };
        let ms: u64 = format!("{ms:0<3}")[..3].parse().ok()?;
        Some(format!("{h:02}:{m:02}:{s:02},{ms:03}"))
    };
    let text = vtt.strip_prefix('\u{feff}').unwrap_or(vtt).replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();
    for block in text.split("\n\n") {
        let lines: Vec<&str> = block.lines().filter(|l| !l.trim().is_empty()).collect();
        let Some(at) = lines.iter().position(|l| l.contains("-->")) else { continue };
        let timing = lines[at];
        let (start, rest) = timing.split_once("-->").unwrap_or(("", ""));
        let end = rest.split_whitespace().next().unwrap_or("");
        let (Some(start), Some(end)) = (time(start), time(end)) else { continue };
        let body: Vec<String> = lines[at + 1..].iter().map(|l| l.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")).collect();
        if body.is_empty() {
            continue;
        }
        cues.push(format!("{}\n{start} --> {end}\n{}", cues.len() + 1, body.join("\n")));
    }
    let mut out = cues.join("\n\n");
    out.push('\n');
    out
}

/// One episode's subtitle: the newest kept one that is no unfinished translation.
fn pick(app: &App, title: &str, episode: &str, entries: &[Value]) -> Result<Picked, bool> {
    let mut partial = false;
    for entry in entries {
        if is_partial(entry) {
            partial = true;
            continue;
        }
        let Some((file, ext, made)) = subtitle_file(app, entry) else { continue };
        let label = text(entry.get("label").unwrap_or(&Value::Null));
        let mut name = title.to_string();
        if !episode.is_empty() {
            name = format!("{name} {episode}");
        }
        if !label.is_empty() {
            name = format!("{name} [{label}]");
        }
        // Jimaku's are Japanese; everything else the app keeps is Korean (or translated into it).
        let language = if entry.get("source").and_then(Value::as_str) == Some("jimaku") { "ja" } else { "ko" };
        let name = clean_name(&format!("{name}.{language}.{ext}"));
        let fonts = if matches!(ext.as_str(), "ass" | "ssa") { crate::ipc::fontlib::export_fonts(app, &file, entry.get("fonts").unwrap_or(&Value::Null)) } else { Vec::new() };
        return Ok(Picked { file, name, made, fonts });
    }
    Err(partial)
}

/// request: {title, current?: the subtitle on screen, number?: its episode's, episodes?: [{key, number}]}.
fn collect(app: &App, request: &Value) -> Result<(String, bool, Collected), String> {
    let title = clean_name(&text(request.get("title").unwrap_or(&Value::Null)));
    let title = if title.is_empty() { "자막".to_string() } else { title };
    let mut out = Collected::default();
    if let Some(current) = request.get("current").filter(|c| c.is_object()) {
        let episode = episode_name(request.get("number").unwrap_or(&Value::Null));
        match pick(app, &title, &episode, std::slice::from_ref(current)) {
            Ok(picked) => out.subtitles.push(picked),
            Err(true) => return Err("번역이 끝나지 않은 자막은 저장할 수 없어요. 번역을 끝까지 마친 뒤 저장해 주세요.".into()),
            Err(false) => return Err("저장할 자막 파일이 없어요.".into()),
        }
        return Ok((title, false, out));
    }
    let episodes = request.get("episodes").and_then(Value::as_array).ok_or("회차 목록이 없어요.")?;
    for episode in episodes {
        let key = text(episode.get("key").unwrap_or(&Value::Null));
        let number = episode.get("number").unwrap_or(&Value::Null);
        let name = episode_name(number);
        let shown = if name.is_empty() { text(number) } else { name.clone() };
        if key.is_empty() {
            continue;
        }
        match pick(app, &title, &name, &crate::ipc::subtitles::saved(app, &key)) {
            Ok(picked) => out.subtitles.push(picked),
            Err(true) => out.partial.push(shown),
            Err(false) => out.missing.push(shown),
        }
    }
    // Two episodes with one name (no numbers): the later gets " (2)".
    let mut taken: Vec<String> = Vec::new();
    for subtitle in &mut out.subtitles {
        let mut n = 2;
        let base = subtitle.name.clone();
        while taken.iter().any(|t| t.eq_ignore_ascii_case(&subtitle.name)) {
            subtitle.name = numbered(&base, n);
            n += 1;
        }
        taken.push(subtitle.name.clone());
    }
    // One episode is saved as its own file, more as one ZIP.
    let series = out.subtitles.len() + out.missing.len() + out.partial.len() > 1;
    Ok((title, series, out))
}

fn export_dir(app: &App) -> PathBuf {
    app.config.temp.clone().unwrap_or_else(|| app.config.user_data.join("tmp")).join("export")
}

fn write_out(file: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(file, data).map_err(|e| format!("파일을 만들지 못했어요: {e}"))
}

/// A file to hand over: the one on disk, and the folder (under Download) and name it gets.
struct Out {
    file: PathBuf,
    dir: String,
    name: String,
}

/// The files to save (device) or share for what was collected; made in the export folder where they need to be.
fn outputs(app: &App, title: &str, series: bool, collected: &Collected, share: bool, offset: i64) -> Result<Vec<Out>, String> {
    let dir = export_dir(app);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let fonts = collected.fonts();
    if series {
        let name = clean_name(&format!("{title} 자막.zip"));
        let zip = dir.join(&name);
        let mut entries: Vec<(String, ZipData)> = collected.subtitles.iter().map(|s| (s.name.clone(), s.made.clone().map(|m| ZipData::Bytes(m.into_bytes())).unwrap_or_else(|| ZipData::File(s.file.clone())))).collect();
        entries.extend(fonts.iter().map(|(file, name)| (format!("{FONT_DIR}/{name}"), ZipData::File(file.clone()))));
        write_zip(&zip, &entries, offset)?;
        return Ok(vec![Out { file: zip, dir: DEVICE_DIR.into(), name }]);
    }
    let subtitle = collected.subtitles.first().ok_or("저장할 자막 파일이 없어요.")?;
    let folder = format!("{DEVICE_DIR}/{title}");
    let mut out = Vec::new();
    // A made file, or any file to share (the share menu shows the file's own name), is written into the export folder.
    let file = if subtitle.made.is_some() || share {
        let copy = dir.join(&subtitle.name);
        match &subtitle.made {
            Some(made) => write_out(&copy, made.as_bytes())?,
            None => drop(std::fs::copy(&subtitle.file, &copy).map_err(|e| format!("파일을 만들지 못했어요: {e}"))?),
        }
        copy
    } else {
        subtitle.file.clone()
    };
    out.push(Out { file, dir: folder.clone(), name: subtitle.name.clone() });
    if fonts.is_empty() {
        return Ok(out);
    }
    if share {
        // The share menu takes no folders: the fonts go as one ZIP.
        let stem = subtitle.name.split(" [").next().unwrap_or(title).to_string();
        let name = clean_name(&format!("{stem} 폰트.zip"));
        let zip = dir.join(&name);
        write_zip(&zip, &fonts.iter().map(|(file, name)| (name.clone(), ZipData::File(file.clone()))).collect::<Vec<_>>(), offset)?;
        out.push(Out { file: zip, dir: folder, name });
    } else {
        out.extend(fonts.into_iter().map(|(file, name)| Out { file, dir: format!("{folder}/{FONT_DIR}"), name }));
    }
    Ok(out)
}

/// subtitle-export:run: request {title, current?: the subtitle on screen, number?: its episode's, episodes?: [{key,
/// number}]}, target "device" (Download/LilacAnime/자막) or "share" (the share menu), and
/// timeZone (minutes ahead of UTC, for the ZIP's file times).
/// {saved, where, missing, partial}, or {shared} for the share menu.
pub async fn run(app: &Arc<App>, request: Value) -> Answer {
    let share = request.get("target").and_then(Value::as_str) == Some("share");
    let offset = request.get("timeZone").and_then(Value::as_f64).filter(|n| n.is_finite()).unwrap_or(0.0) as i64;
    let worker = app.clone();
    let (outs, collected) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let (title, series, collected) = collect(&worker, &request)?;
        if collected.subtitles.is_empty() {
            return Err("저장할 자막이 있는 회차가 없어요.".into());
        }
        Ok((outputs(&worker, &title, series, &collected, share, offset)?, collected))
    })
    .await
    .map_err(|e| e.to_string())??;
    let skipped = json!({ "missing": collected.missing, "partial": collected.partial });
    if share {
        if !app.bridge.present() {
            return Err("공유는 휴대폰 앱에서만 할 수 있어요.".into());
        }
        let paths: Vec<String> = outs.iter().map(|o| o.file.to_string_lossy().into_owned()).collect();
        let answer = app.bridge.call("/files/share", json!({ "paths": paths, "title": "자막 보내기" })).await.ok_or("공유 메뉴를 열지 못했어요.")?;
        if let Some(error) = answer.get("error").and_then(Value::as_str) {
            return Err(error.to_string());
        }
        return Ok(json!({ "shared": outs.len(), "subtitles": collected.subtitles.len(), "skipped": skipped }));
    }
    let place = outs.first().map(|o| format!("Download/{}", o.dir)).unwrap_or_default();
    if !app.bridge.present() {
        // A PC: the app's downloads folder.
        for o in &outs {
            let target = app.config.downloads.join(&o.dir).join(&o.name);
            if let Some(dir) = target.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            std::fs::copy(&o.file, &target).map_err(|e| format!("저장하지 못했어요: {e}"))?;
        }
        return Ok(json!({ "saved": outs.len(), "subtitles": collected.subtitles.len(), "where": place, "skipped": skipped }));
    }
    let files: Vec<Value> = outs.iter().map(|o| json!({ "path": o.file.to_string_lossy(), "dir": o.dir, "name": o.name })).collect();
    let answer = app.bridge.call("/files/save", json!({ "files": files })).await.ok_or("저장하지 못했어요.")?;
    if let Some(error) = answer.get("error").and_then(Value::as_str) {
        return Err(error.to_string());
    }
    let saved = answer.get("saved").and_then(Value::as_array).map(Vec::len).unwrap_or(0);
    Ok(json!({ "saved": saved, "subtitles": collected.subtitles.len(), "where": place, "skipped": skipped }))
}

/// The episode a subtitle file is named for: "<작품> 03화 [출처].ko.ass" as saved here, else one episode its name gives.
fn episode_in_name(name: &str) -> Option<f64> {
    static SAVED: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"(?:^|[\s_])(\d{1,4}(?:\.\d)?)화(?:[\s_.\[]|$)").unwrap());
    if let Some(c) = SAVED.captures(name) {
        return c[1].parse().ok();
    }
    let stem = name.split(" [").next().unwrap_or(name);
    let found = super::subfind::matching::community_link_episodes(stem);
    (found.list.len() == 1).then(|| found.list[0])
}

/// The 출처 a saved subtitle's name keeps in brackets ("[Anissia 자막]").
fn label_in_name(name: &str) -> Option<String> {
    let start = name.rfind('[')?;
    let end = start + name[start..].find(']')?;
    let label = name[start + 1..end].trim();
    (!label.is_empty()).then(|| label.to_string())
}

fn same_episode(a: &Value, n: f64) -> bool {
    match a {
        Value::Number(x) => x.as_f64() == Some(n),
        Value::String(s) => s.trim().parse::<f64>().ok() == Some(n),
        _ => false,
    }
}

/// 내보낸 자막 다시 열기: an archive picked in "내 기기의 자막 파일 열기" (작품 전체 ZIP, 폰트 ZIP, or any subtitle ZIP),
/// unpacked into `dir`. Its fonts go into 공용 폰트 보관함; each subtitle named for an episode of request.episodes
/// ([{key, number}]) is kept for that episode; the one for request.number (or the only one) is given back to show now,
/// with {label, imported, fontsKept}. None when the file is no archive.
pub(crate) fn import_archive(app: &App, data: &[u8], dir: &Path, request: &Value) -> Result<Option<Value>, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let Some(files) = super::subfind::extract_community_archive(data, dir)? else { return Ok(None) };
    let ext = |f: &PathBuf| f.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let fonts: Vec<PathBuf> = files.iter().filter(|f| matches!(ext(f).as_str(), "ttf" | "otf" | "ttc")).cloned().collect();
    let fonts_kept = crate::ipc::fontlib::keep_fonts(app, &fonts);
    let subtitles: Vec<PathBuf> = files.iter().filter(|f| matches!(ext(f).as_str(), "ass" | "ssa" | "srt" | "smi" | "vtt")).cloned().collect();
    let episodes = request.get("episodes").and_then(Value::as_array).cloned().unwrap_or_default();
    let current = request.get("number").unwrap_or(&Value::Null);
    let mut imported = 0;
    let mut shown: Option<Value> = None;
    for file in &subtitles {
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let number = episode_in_name(&name);
        let label = label_in_name(&name).unwrap_or_else(|| "가져온 자막".into());
        let mut result = crate::ipc::subfile::result(app, file);
        result.insert("label".into(), json!(label));
        let entry = json!({ "source": "user", "label": label, "path": result["path"], "assPath": result["assPath"], "fonts": result["fonts"] });
        if let Some(episode) = number.and_then(|n| episodes.iter().find(|e| same_episode(e.get("number").unwrap_or(&Value::Null), n))) {
            let key = text(episode.get("key").unwrap_or(&Value::Null));
            if !key.is_empty() && crate::ipc::subtitles::save(app, &key, Some(&entry)).is_ok() {
                imported += 1;
            }
        }
        let for_now = number.is_some_and(|n| same_episode(current, n)) || subtitles.len() == 1;
        if for_now && shown.is_none() {
            shown = Some(Value::Object(result));
        }
    }
    if subtitles.is_empty() && fonts_kept == 0 {
        return Err("ZIP에 자막이나 폰트 파일이 없어요.".into());
    }
    let mut out = shown.unwrap_or_else(|| json!({ "path": null, "subtitles": subtitles.len() }));
    out["imported"] = json!(imported);
    out["fontsKept"] = json!(fonts_kept);
    Ok(Some(out))
}

/// <userData>/subtitle-works.json: the work each episode's subtitles belong to (설정 > 자막 > 자막 저장 lists them by
/// work): {works: {id: {title, image}}, episodes: {key: {work, number, name}}}. The page notes them as subtitles are
/// applied, and from 시청 기록 for those kept before.
fn works_file(app: &App) -> PathBuf {
    app.config.user_data.join("subtitle-works.json")
}

static WORKS_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

fn short(value: Option<&Value>, max: usize) -> String {
    text(value.unwrap_or(&Value::Null)).chars().take(max).collect()
}

/// A note ({work: {id, title, image}, episodes: [{key, number, name}]}) into the index. An episode already noted keeps
/// its work unless `replace` (the player's own note, which is the newest).
fn note_into(index: &mut Value, note: &Value, replace: bool) -> bool {
    let work = note.get("work").unwrap_or(&Value::Null);
    let id = short(work.get("id"), 300);
    if id.is_empty() {
        return false;
    }
    if !index.is_object() {
        *index = json!({});
    }
    let mut changed = false;
    let works = index.as_object_mut().unwrap().entry("works").or_insert_with(|| json!({}));
    if !works.is_object() {
        *works = json!({});
    }
    let known = works.get(&id).cloned().unwrap_or(json!({}));
    let pick = |field: &str, max: usize| {
        let given = short(work.get(field), max);
        let kept = short(known.get(field), max);
        if given.is_empty() || (!replace && !kept.is_empty()) { kept } else { given }
    };
    let entry = json!({ "title": pick("title", 300), "image": pick("image", 2000) });
    if works.get(&id) != Some(&entry) {
        works[id.as_str()] = entry;
        changed = true;
    }
    let episodes = index.as_object_mut().unwrap().entry("episodes").or_insert_with(|| json!({}));
    if !episodes.is_object() {
        *episodes = json!({});
    }
    for episode in note.get("episodes").and_then(Value::as_array).into_iter().flatten().take(5000) {
        let key = short(episode.get("key"), 2000);
        if key.is_empty() || (!replace && episodes.get(&key).is_some()) {
            continue;
        }
        let number = episode.get("number").filter(|n| n.is_number() || n.is_string()).cloned().unwrap_or(Value::Null);
        let entry = json!({ "work": id, "number": number, "name": short(episode.get("name"), 100) });
        if episodes.get(&key) != Some(&entry) {
            episodes[key.as_str()] = entry;
            changed = true;
        }
    }
    changed
}

fn with_works<T>(app: &App, f: impl FnOnce(&mut Value) -> (T, bool)) -> T {
    let _guard = WORKS_LOCK.lock();
    let file = works_file(app);
    let mut index: Value = std::fs::read(&file).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or_else(|| json!({}));
    let (out, changed) = f(&mut index);
    if changed {
        if let Err(error) = crate::files::write_atomic(&file, serde_json::to_vec(&index).unwrap_or_default()) {
            log::warn!("subtitle works: {error}");
        }
    }
    out
}

/// subtitle-export:note: the player's note of the work on screen and its episodes.
pub fn note(app: &App, note: &Value) -> Answer {
    with_works(app, |index| ((), note_into(index, note, true)));
    Ok(Value::Bool(true))
}

/// What an episode's kept subtitles give to save: (label, source, newest time, only unfinished translations).
fn episode_summary(app: &App, entries: &[Value]) -> Option<(String, String, f64, bool)> {
    let usable = |e: &Value, k: &str| {
        let path = js_string(e.get(k));
        !path.is_empty() && allowed_file(app, &path) && Path::new(&path).is_file()
    };
    let newest = entries.iter().filter_map(|e| e.get("saved").and_then(Value::as_f64)).fold(0.0, f64::max);
    let field = |e: &Value, k: &str| text(e.get(k).unwrap_or(&Value::Null));
    if let Some(entry) = entries.iter().find(|e| !is_partial(e) && (usable(e, "assPath") || usable(e, "path"))) {
        return Some((field(entry, "label"), field(entry, "source"), newest, false));
    }
    entries.iter().find(|e| is_partial(e)).map(|e| (field(e, "label"), field(e, "source"), newest, true))
}

fn number_order(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64().unwrap_or(f64::MAX),
        Value::String(s) => s.trim().parse().unwrap_or(f64::MAX),
        _ => f64::MAX,
    }
}

/// subtitle-export:works: request {notes: [note, …]} (from 시청 기록, for subtitles kept before notes were made). The
/// episodes with a subtitle kept, by work, the newest first: [{id, title, image, saved, episodes: [{key, number, name,
/// label, source, partial}]}]; episodes of no known work last, under id "".
pub async fn works(app: &Arc<App>, request: Value) -> Answer {
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let index = with_works(&app, |index| {
            let mut changed = false;
            for note in request.get("notes").and_then(Value::as_array).into_iter().flatten().take(1000) {
                changed |= note_into(index, note, false);
            }
            (index.clone(), changed)
        });
        let mut groups: indexmap::IndexMap<String, (Vec<Value>, f64)> = indexmap::IndexMap::new();
        for key in crate::ipc::subtitles::keys(&app) {
            let entries = crate::ipc::subtitles::saved(&app, &key);
            let Some((label, source, saved, partial)) = episode_summary(&app, &entries) else { continue };
            let noted = index.get("episodes").and_then(|e| e.get(&key)).cloned().unwrap_or(Value::Null);
            let work = noted.get("work").and_then(Value::as_str).filter(|id| index.get("works").and_then(|w| w.get(*id)).is_some()).unwrap_or("").to_string();
            let episode = json!({ "key": key, "number": noted.get("number").cloned().unwrap_or(Value::Null), "name": short(noted.get("name"), 100), "label": label, "source": source, "partial": partial });
            let group = groups.entry(work).or_insert_with(|| (Vec::new(), 0.0));
            group.0.push(episode);
            group.1 = group.1.max(saved);
        }
        let mut out: Vec<Value> = groups
            .into_iter()
            .map(|(id, (mut episodes, saved))| {
                episodes.sort_by(|a, b| number_order(&a["number"]).total_cmp(&number_order(&b["number"])));
                let work = index.get("works").and_then(|w| w.get(&id)).cloned().unwrap_or(Value::Null);
                json!({ "id": id, "title": short(work.get("title"), 300), "image": short(work.get("image"), 2000), "saved": saved, "episodes": episodes })
            })
            .collect();
        out.sort_by(|a, b| (a["id"] == "").cmp(&(b["id"] == "")).then(b["saved"].as_f64().unwrap_or(0.0).total_cmp(&a["saved"].as_f64().unwrap_or(0.0))));
        Ok(Value::Array(out))
    })
    .await
    .map_err(|e| e.to_string())?
}

enum ZipData {
    File(PathBuf),
    Bytes(Vec<u8>),
}

/// MS-DOS time and date of now, as a ZIP entry has them: local time, `offset` minutes ahead of UTC (the page's).
fn dos_time(offset: i64) -> (u16, u16) {
    let utc = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let secs = (utc + offset.clamp(-16 * 60, 16 * 60) * 60).max(0) as u64;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let time = (((rem / 3600) << 11) | ((rem / 60 % 60) << 5) | ((rem % 60) / 2)) as u16;
    let date = (((year - 1980).clamp(0, 127) << 9) | (month << 5) | day) as u16;
    (time, date)
}

/// A ZIP of the entries (deflated where that makes them smaller), names marked UTF-8 so Korean names stay readable.
fn write_zip(out: &Path, entries: &[(String, ZipData)], offset: i64) -> Result<(), String> {
    use flate2::write::DeflateEncoder;
    let file = std::fs::File::create(out).map_err(|e| format!("파일을 만들지 못했어요: {e}"))?;
    let mut writer = std::io::BufWriter::new(file);
    let (time, date) = dos_time(offset);
    let mut central = Vec::new();
    let mut offset: u64 = 0;
    let too_big = || "파일이 너무 커서 ZIP으로 묶을 수 없어요 (4GB 이상).".to_string();
    let io = |e: std::io::Error| format!("파일을 만들지 못했어요: {e}");
    for (name, data) in entries {
        let raw = match data {
            ZipData::File(path) => std::fs::read(path).map_err(io)?,
            ZipData::Bytes(bytes) => bytes.clone(),
        };
        let mut crc = flate2::Crc::new();
        crc.update(&raw);
        let mut encoder = DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&raw).map_err(io)?;
        let deflated = encoder.finish().map_err(io)?;
        let (method, body): (u16, &[u8]) = if deflated.len() < raw.len() { (8, &deflated) } else { (0, &raw) };
        let name_bytes = name.as_bytes();
        let size = u32::try_from(raw.len()).map_err(|_| too_big())?;
        let packed = u32::try_from(body.len()).map_err(|_| too_big())?;
        let at = u32::try_from(offset).map_err(|_| too_big())?;
        let mut header = Vec::with_capacity(30 + name_bytes.len());
        header.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        header.extend_from_slice(&20u16.to_le_bytes()); // version needed
        header.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 names
        header.extend_from_slice(&method.to_le_bytes());
        header.extend_from_slice(&time.to_le_bytes());
        header.extend_from_slice(&date.to_le_bytes());
        header.extend_from_slice(&crc.sum().to_le_bytes());
        header.extend_from_slice(&packed.to_le_bytes());
        header.extend_from_slice(&size.to_le_bytes());
        header.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes());
        header.extend_from_slice(name_bytes);
        writer.write_all(&header).map_err(io)?;
        writer.write_all(body).map_err(io)?;
        offset += (header.len() + body.len()) as u64;

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&time.to_le_bytes());
        central.extend_from_slice(&date.to_le_bytes());
        central.extend_from_slice(&crc.sum().to_le_bytes());
        central.extend_from_slice(&packed.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0; 8]); // extra, comment, disk, internal attributes
        central.extend_from_slice(&0u32.to_le_bytes()); // external attributes
        central.extend_from_slice(&at.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let count = u16::try_from(entries.len()).map_err(|_| too_big())?;
    let central_at = u32::try_from(offset).map_err(|_| too_big())?;
    writer.write_all(&central).map_err(io)?;
    let mut end = Vec::with_capacity(22);
    end.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    end.extend_from_slice(&[0; 4]); // disk numbers
    end.extend_from_slice(&count.to_le_bytes());
    end.extend_from_slice(&count.to_le_bytes());
    end.extend_from_slice(&(central.len() as u32).to_le_bytes());
    end.extend_from_slice(&central_at.to_le_bytes());
    end.extend_from_slice(&0u16.to_le_bytes());
    writer.write_all(&end).map_err(io)?;
    writer.flush().map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_a_phone_and_windows_take() {
        assert_eq!(clean_name("Re:제로 03화 [Anissia 자막].ko.ass"), "Re 제로 03화 [Anissia 자막].ko.ass");
        assert_eq!(clean_name("  a/b?  c.  "), "a b c");
        let long = format!("{}.ko.ass", "가".repeat(200));
        let cut = clean_name(&long);
        assert_eq!(cut.chars().count(), 120);
        assert!(cut.ends_with(".ass"));
        assert_eq!(numbered("폰트.ttf", 2), "폰트 (2).ttf");
        assert_eq!(numbered("자막", 3), "자막 (3)");
    }

    #[test]
    fn episode_names() {
        assert_eq!(episode_name(&json!(3)), "03화");
        assert_eq!(episode_name(&json!(112)), "112화");
        assert_eq!(episode_name(&json!("7")), "07화");
        assert_eq!(episode_name(&json!(12.5)), "12.5화");
        assert_eq!(episode_name(&json!("OVA 1")), "OVA 1");
        assert_eq!(episode_name(&Value::Null), "");
    }

    #[test]
    fn vtt_as_srt() {
        let vtt = "WEBVTT\n\nNOTE made by the app\n\n1\n00:01.500 --> 00:03.000 align:start\n가 &lt;나&gt; &amp; 다\n둘째 줄\n\n00:00:04.000 --> 00:00:05.25\n끝\n\n00:00:06.000 --> 00:00:07.000\n";
        assert_eq!(vtt_to_srt(vtt), "1\n00:00:01,500 --> 00:00:03,000\n가 <나> & 다\n둘째 줄\n\n2\n00:00:04,000 --> 00:00:05,250\n끝\n");
    }

    #[test]
    fn unfinished_translation_is_not_saved() {
        assert!(is_partial(&json!({ "path": "/x/cache/ab12-partial-1700000000000.vtt" })));
        assert!(is_partial(&json!({ "path": "/x/a.vtt", "assPath": "/x/ab12-partial-1.ass" })));
        assert!(!is_partial(&json!({ "path": "/x/cache/ab12.vtt", "assPath": null })));
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lilac-subexport-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn picks_the_ass_the_original_or_srt_from_vtt() {
        let dir = test_dir("pick");
        let app = App::test_app(38931, dir.clone());
        let write = |name: &str, body: &str| {
            let p = dir.join(name);
            std::fs::write(&p, body).unwrap();
            p.to_string_lossy().into_owned()
        };
        let vtt = write("a.vtt", "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n하나\n");
        let ass = write("a.ass", "[Script Info]\n");
        let entry = json!({ "path": vtt, "assPath": ass, "label": "Anissia 자막" });
        let picked = pick(&app, "작품", "03화", &[entry]).unwrap();
        assert_eq!((picked.file.to_string_lossy().into_owned(), picked.name.as_str(), picked.made.is_none()), (ass.clone(), "작품 03화 [Anissia 자막].ko.ass", true));

        let vtt_b = write("b.vtt", "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n하나\n");
        let smi = write("b.smi", "<SAMI>");
        assert_eq!(pick(&app, "작품", "", &[json!({ "path": vtt_b, "label": "" })]).unwrap(), Picked { file: PathBuf::from(&smi), name: "작품.ko.smi".into(), made: None, fonts: vec![] });

        let made = write("c-partial-1.vtt", "WEBVTT\n");
        let done = write("c.vtt", "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n번역\n");
        let entries = [json!({ "path": made, "label": "Gemini 번역 (Jimaku)" }), json!({ "path": done, "label": "Gemini 번역 (Jimaku)" })];
        let picked = pick(&app, "작품", "01화", &entries).unwrap();
        assert_eq!((picked.name.as_str(), picked.made.as_deref()), ("작품 01화 [Gemini 번역 (Jimaku)].ko.srt", Some("1\n00:00:01,000 --> 00:00:02,000\n번역\n")));
        assert_eq!(pick(&app, "작품", "01화", &entries[..1]), Err(true));
        assert_eq!(pick(&app, "작품", "01화", &[]), Err(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fonts_once_each() {
        let dir = test_dir("fonts");
        let a = dir.join("a.ttf");
        let b = dir.join("b.ttf");
        std::fs::write(&a, b"1234").unwrap();
        std::fs::write(&b, b"12345").unwrap();
        let subtitle = |fonts: Vec<(PathBuf, String)>| Picked { file: dir.join("x.ass"), name: "x.ass".into(), made: None, fonts };
        let collected = Collected {
            subtitles: vec![subtitle(vec![(a.clone(), "Font.ttf".into())]), subtitle(vec![(a.clone(), "Font.ttf".into()), (b.clone(), "font.ttf".into())])],
            ..Default::default()
        };
        assert_eq!(collected.fonts(), vec![(a, "Font.ttf".to_string()), (b, "font (2).ttf".to_string())]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn works_list_kept_subtitles_by_work() {
        let dir = test_dir("works");
        let app = App::test_app(38933, dir.clone());
        let file = |name: &str| {
            let p = dir.join(name);
            std::fs::write(&p, "WEBVTT\n").unwrap();
            p.to_string_lossy().into_owned()
        };
        for (key, path, label) in [("a2", file("a2.vtt"), "Anissia 자막"), ("a1", file("a1.vtt"), "Kairan 자막"), ("b1", file("b1-partial-1.vtt"), "Gemini 번역 (Jimaku)"), ("z", file("z.vtt"), "사용자 자막")] {
            crate::ipc::subtitles::save(&app, key, Some(&json!({ "source": "anissia", "label": label, "path": path }))).unwrap();
        }
        note(&app, &json!({ "work": { "id": "11", "title": "작품 A", "image": "a.jpg" }, "episodes": [{ "key": "a1", "number": 1, "name": "1화" }, { "key": "a2", "number": 2, "name": "2화" }] })).unwrap();
        // From 시청 기록: fills in what the player did not note, and changes nothing it did.
        let notes = json!({ "notes": [{ "work": { "id": "22", "title": "작품 B", "image": "" }, "episodes": [{ "key": "b1", "number": 1 }] }, { "work": { "id": "99", "title": "다른 이름" }, "episodes": [{ "key": "a1", "number": 5 }] }] });
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let list = rt.block_on(works(&app, notes)).unwrap();
        let summary: Vec<(String, Vec<(String, bool)>)> = list.as_array().unwrap().iter().map(|w| (w["title"].as_str().unwrap().to_string(), w["episodes"].as_array().unwrap().iter().map(|e| (e["key"].as_str().unwrap().to_string(), e["partial"].as_bool().unwrap())).collect())).collect();
        assert_eq!(summary.len(), 3);
        assert!(summary.contains(&("작품 A".into(), vec![("a1".into(), false), ("a2".into(), false)])));
        assert!(summary.contains(&("작품 B".into(), vec![("b1".into(), true)])));
        assert_eq!(summary.last().unwrap(), &("".to_string(), vec![("z".to_string(), false)]), "no known work: last");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_saved_here_read_back() {
        assert_eq!(episode_in_name("작품 03화 [Anissia 자막].ko.ass"), Some(3.0));
        assert_eq!(episode_in_name("작품 2기 12.5화 [Gemini 번역 (Jimaku)].ko.srt"), Some(12.5));
        assert_eq!(episode_in_name("Show - 07 [SubsPlease].ass"), Some(7.0));
        assert_eq!(episode_in_name("작품.ko.ass"), None);
        assert_eq!(label_in_name("작품 03화 [Anissia 자막].ko.ass").as_deref(), Some("Anissia 자막"));
        assert_eq!(label_in_name("작품.ko.ass"), None);
    }

    /// A 작품 전체 ZIP made here, opened again: each episode gets its subtitle, the fonts go to the library, and the
    /// episode on screen gets its own back.
    #[test]
    fn series_zip_opens_again() {
        let dir = test_dir("import");
        let app = App::test_app(38932, dir.clone());
        let ass = "[Script Info]\nScriptType: v4.00+\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,하나\n";
        let font = std::fs::read("C:/Windows/Fonts/arial.ttf").or_else(|_| std::fs::read("/system/fonts/Roboto-Regular.ttf"));
        let mut entries = vec![
            ("작품 01화 [Anissia 자막].ko.ass".to_string(), ZipData::Bytes(ass.as_bytes().to_vec())),
            ("작품 02화 [Gemini 번역 (Jimaku)].ko.srt".to_string(), ZipData::Bytes(b"1\n00:00:01,000 --> 00:00:02,000\nhi\n".to_vec())),
        ];
        if let Ok(font) = &font {
            entries.push(("폰트/arial.ttf".into(), ZipData::Bytes(font.clone())));
        }
        let zip = dir.join("작품 자막.zip");
        write_zip(&zip, &entries, 0).unwrap();
        let request = json!({ "number": 2, "episodes": [{ "key": "ep1", "number": 1 }, { "key": "ep2", "number": "2" }, { "key": "ep3", "number": 3 }] });
        let out = import_archive(&app, &std::fs::read(&zip).unwrap(), &dir.join("open"), &request).unwrap().unwrap();
        assert_eq!((out["label"].as_str(), out["imported"].as_u64(), out["fontsKept"].as_u64()), (Some("Gemini 번역 (Jimaku)"), Some(2), Some(u64::from(font.is_ok()))));
        assert!(out["path"].as_str().unwrap().ends_with(".vtt"));
        let first = crate::ipc::subtitles::saved(&app, "ep1");
        assert_eq!((first.len(), first[0]["label"].as_str(), first[0]["assPath"].is_string()), (1, Some("Anissia 자막"), true));
        assert!(crate::ipc::subtitles::saved(&app, "ep3").is_empty());
        assert!(import_archive(&app, b"not a zip", &dir.join("x"), &request).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The entries of a ZIP by its central directory, each checked against its local header.
    fn read_zip(data: &[u8]) -> Vec<(String, Vec<u8>)> {
        use std::io::Read;
        let u16_at = |at: usize| u16::from_le_bytes(data[at..at + 2].try_into().unwrap()) as usize;
        let u32_at = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        let end = data.len() - 22;
        assert_eq!(u32_at(end), 0x0605_4b50);
        let (count, mut at) = (u16_at(end + 10), u32_at(end + 16));
        assert_eq!(at + u32_at(end + 12), end);
        let mut out = Vec::new();
        for _ in 0..count {
            assert_eq!(u32_at(at), 0x0201_4b50);
            assert_eq!(u16_at(at + 8) & 0x800, 0x800);
            let (method, crc, packed, size, name_len, local) = (u16_at(at + 10), u32_at(at + 16), u32_at(at + 20), u32_at(at + 24), u16_at(at + 28), u32_at(at + 42));
            let name = String::from_utf8(data[at + 46..at + 46 + name_len].to_vec()).unwrap();
            assert_eq!((u32_at(local), u32_at(local + 14), u16_at(local + 26)), (0x0403_4b50, crc, name_len));
            let start = local + 30 + name_len + u16_at(local + 28);
            let body = &data[start..start + packed];
            let raw = if method == 8 {
                let mut raw = Vec::new();
                flate2::read::DeflateDecoder::new(body).read_to_end(&mut raw).unwrap();
                raw
            } else {
                body.to_vec()
            };
            let mut check = flate2::Crc::new();
            check.update(&raw);
            assert_eq!((raw.len(), check.sum() as usize), (size, crc));
            out.push((name, raw));
            at += 46 + name_len + u16_at(at + 30) + u16_at(at + 32);
        }
        out
    }

    /// A ZIP another reader opens: the names (Korean, in a folder) and the bytes come back.
    #[test]
    fn zip_reads_back() {
        let dir = test_dir("zip");
        let font = dir.join("f.ttf");
        std::fs::write(&font, vec![7u8; 5000]).unwrap();
        let zip = dir.join("out.zip");
        write_zip(&zip, &[("작품 01화.ko.ass".into(), ZipData::Bytes("[Script Info]\n가나다".as_bytes().to_vec())), ("폰트/글꼴.ttf".into(), ZipData::File(font))], 540).unwrap();
        let data = std::fs::read(&zip).unwrap();
        let entries = read_zip(&data);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, "작품 01화.ko.ass");
        assert_eq!(entries[0].1, "[Script Info]\n가나다".as_bytes());
        assert_eq!(entries[1].0, "폰트/글꼴.ttf");
        assert_eq!(entries[1].1, vec![7u8; 5000]);
        assert!(data.len() < 1000, "the repeated font bytes were deflated");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
