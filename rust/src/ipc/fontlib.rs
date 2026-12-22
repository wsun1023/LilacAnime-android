//! 공용 폰트 보관함: fonts shipped with any ASS subtitle are kept in <userData>/fonts, so a later subtitle naming one
//! without shipping it still gets it. Windows fonts no ZIP ships (맑은 고딕, 바탕…) are drawn with the phone's own
//! gothic or myeongjo font instead of the 기본 자막 폰트.

use super::{text, Answer};
use crate::files::{allowed_file, file_url, file_url_path, local_fs_path};
use crate::server::App;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

const SANS: &[&str] = &[
    "맑은 고딕", "malgun gothic", "굴림", "gulim", "굴림체", "gulimche", "새굴림", "new gulim", "돋움", "dotum", "돋움체", "dotumche",
    "나눔고딕", "nanumgothic", "nanum gothic", "나눔바른고딕", "nanumbarungothic", "arial", "tahoma", "verdana", "segoe ui", "calibri",
    "trebuchet ms",
];
const SERIF: &[&str] = &[
    "바탕", "batang", "바탕체", "batangche", "궁서", "gungsuh", "궁서체", "gungsuhche", "나눔명조", "nanummyeongjo", "nanum myeongjo",
    "times new roman", "georgia",
];

fn be16(data: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn be32(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// Every name a subtitle may call the font by (family, full and typographic family, any language, every face of a
/// collection), lowercased: the Korean name ("a연애소설") as well as the English one ("KoreanYASSR").
pub fn font_names(data: &[u8]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (_, name) in name_records(data) {
        let name = name.to_lowercase();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// The name a person knows the font by: its Korean family name when it has one ("a연애소설"), else its family name.
fn font_label(data: &[u8]) -> String {
    let records = name_records(data);
    let family = || records.iter().filter(|(id, _)| *id == 1);
    family()
        .find(|(_, n)| !n.is_ascii())
        .or_else(|| family().next())
        .or(records.first())
        .map(|(_, n)| n.clone())
        .unwrap_or_default()
}

/// (name ID, name) of the family, full and typographic family names of every face, as written.
fn name_records(data: &[u8]) -> Vec<(usize, String)> {
    let faces: Vec<usize> = if data.get(..4) == Some(b"ttcf") {
        let count = be32(data, 8).unwrap_or(0).min(64);
        (0..count).filter_map(|i| be32(data, 12 + 4 * i)).collect()
    } else {
        vec![0]
    };
    let mut names: Vec<(usize, String)> = Vec::new();
    for face in faces {
        let Some(tables) = be16(data, face + 4) else { continue };
        let Some(table) = (0..tables).find_map(|i| {
            let record = face + 12 + i * 16;
            (data.get(record..record + 4)? == b"name").then(|| be32(data, record + 8)).flatten()
        }) else {
            continue;
        };
        let (Some(count), Some(strings)) = (be16(data, table + 2), be16(data, table + 4)) else { continue };
        for i in 0..count {
            let record = table + 6 + i * 12;
            let (Some(platform), Some(encoding), Some(name_id), Some(length), Some(offset)) =
                (be16(data, record), be16(data, record + 2), be16(data, record + 6), be16(data, record + 8), be16(data, record + 10))
            else {
                break;
            };
            if !matches!(name_id, 1 | 4 | 16) {
                continue;
            }
            let start = table + strings + offset;
            let Some(raw) = data.get(start..start + length) else { continue };
            let name = match platform {
                0 | 3 => String::from_utf16_lossy(&raw.as_chunks::<2>().0.iter().map(|p| u16::from_be_bytes([p[0], p[1]])).collect::<Vec<_>>()),
                1 if encoding == 0 => raw.iter().map(|&b| b as char).collect(),
                _ => continue,
            };
            let name = name.trim().to_string();
            if !name.is_empty() && !names.iter().any(|(_, n)| *n == name) {
                names.push((name_id, name));
            }
        }
    }
    names
}

/// The fonts an ASS file asks for (its styles' Fontname and every \fn), lowercased, without the vertical '@'.
pub fn ass_font_names(ass: &str) -> BTreeSet<String> {
    static FN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\fn([^\\}]*)").unwrap());
    let clean = |v: &str| v.trim().trim_start_matches('@').trim().to_lowercase();
    let mut names = BTreeSet::new();
    let mut in_styles = false;
    let mut column = 1;
    for line in ass.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_styles = line.to_ascii_lowercase().contains("styles");
            column = 1;
            continue;
        }
        if in_styles {
            if let Some(format) = line.strip_prefix("Format:") {
                column = format.split(',').position(|f| f.trim().eq_ignore_ascii_case("fontname")).unwrap_or(1);
            } else if let Some(style) = line.strip_prefix("Style:") {
                if let Some(font) = style.split(',').nth(column) {
                    names.insert(clean(font));
                }
            }
        }
        for c in FN.captures_iter(line) {
            names.insert(clean(&c[1]));
        }
    }
    names.remove("");
    names
}

/// The font files to keep beside an ASS that is saved out (자막 내보내기): those it came with (`fonts`, as the subtitle
/// entry has them), then the library's for the names it uses that none of those has. (file, the name to give it)
pub(crate) fn export_fonts(app: &App, ass: &Path, fonts: &Value) -> Vec<(PathBuf, String)> {
    let wanted = ass_font_names(&super::subfile::ass_text(app, ass));
    let mut out: Vec<(PathBuf, String)> = Vec::new();
    let mut provided: BTreeSet<String> = BTreeSet::new();
    for font in fonts.as_array().into_iter().flatten() {
        let Some(path) = font_path(&text(font)) else { continue };
        let file = PathBuf::from(&path);
        if !allowed_file(app, &path) || !file.is_file() || out.iter().any(|(f, _)| *f == file) {
            continue;
        }
        let Ok(data) = std::fs::read(&file) else { continue };
        let names = font_names(&data);
        if names.is_empty() {
            continue;
        }
        provided.extend(names);
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        out.push((file, name));
    }
    let lib = Library::open(app);
    let mut by_name: BTreeMap<String, String> = BTreeMap::new();
    for id in lib.files.keys() {
        for name in lib.names(id) {
            by_name.entry(name).or_insert_with(|| id.clone());
        }
    }
    for name in &wanted {
        if provided.contains(name) {
            continue;
        }
        let Some(id) = by_name.get(name) else { continue };
        let file = lib.dir.join(id);
        if !file.is_file() {
            continue;
        }
        let label = lib.labels.get(id).and_then(Value::as_str).filter(|l| !l.is_empty()).map(str::to_string).unwrap_or_else(|| name.clone());
        out.push((file, format!("{label}.{}", font_ext(id))));
        provided.extend(lib.names(id));
    }
    out
}

/// Fonts a ZIP the person opened brought (내보낸 자막 다시 열기), kept in the library: how many were fonts.
pub(crate) fn keep_fonts(app: &App, files: &[PathBuf]) -> usize {
    let mut lib = Library::open(app);
    let kept = files.iter().filter(|file| std::fs::read(file).ok().is_some_and(|data| lib.store(&data, &font_ext(&file.to_string_lossy())).is_some())).count();
    lib.save();
    kept
}

/// The kind of phone font a Windows font is drawn with, if it is one.
fn windows_kind(name: &str) -> Option<&'static str> {
    if SERIF.contains(&name) {
        Some("serif")
    } else if SANS.contains(&name) {
        Some("sans")
    } else {
        None
    }
}

/// The phone's gothic or myeongjo font: (family, path). Read once, as system fonts do not change while the app runs.
fn system_font(kind: &str) -> Option<(String, String)> {
    static SANS_FONT: OnceLock<Option<(String, String)>> = OnceLock::new();
    static SERIF_FONT: OnceLock<Option<(String, String)>> = OnceLock::new();
    let find = |files: &[&str]| {
        super::files::android_fonts(files).into_iter().find_map(|file| {
            let data = std::fs::read(&file).ok()?;
            let family = super::files::font_family_name(&data).filter(|f| !f.is_empty())?;
            Some((family, file))
        })
    };
    let sans = || find(&["NotoSansCJK-Regular.ttc", "NotoSansKR-Regular.otf", "NotoSansKR-Regular.ttf", "SamsungKorean-Regular.ttf", "NanumGothic.ttf"]);
    match kind {
        "serif" => SERIF_FONT.get_or_init(|| find(&["NotoSerifCJK-Regular.ttc", "NanumMyeongjo.ttf"]).or_else(sans)).clone(),
        _ => SANS_FONT.get_or_init(sans).clone(),
    }
}

/// A font address the page holds (file://, /__lilac_fs/ or a path) as a path.
pub(crate) fn font_path(value: &str) -> Option<String> {
    if value.starts_with("file://") {
        return file_url_path(value);
    }
    if let Some(at) = value.find("/__lilac_fs/") {
        return Some(local_fs_path(value[at + "/__lilac_fs/".len()..].split(['?', '#']).next().unwrap_or("")));
    }
    (!value.is_empty() && !value.contains("://")).then(|| value.to_string())
}

fn fnv(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

/// <userData>/fonts and its index.json: {files: {lib: [names]}, labels: {lib: label}, sources: {"path|size": lib}}.
/// A font taken out in 설정 comes back when a subtitle brings it again.
struct Library {
    dir: PathBuf,
    files: Map<String, Value>,
    labels: Map<String, Value>,
    sources: Map<String, Value>,
    changed: bool,
}

impl Library {
    fn open(app: &App) -> Library {
        let dir = app.config.user_data.join("fonts");
        let _ = std::fs::create_dir_all(&dir);
        let index: Value = std::fs::read(dir.join("index.json")).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or(Value::Null);
        let map = |key: &str| index.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
        Library { files: map("files"), labels: map("labels"), sources: map("sources"), dir, changed: false }
    }

    fn names(&self, lib: &str) -> Vec<String> {
        self.files.get(lib).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
    }

    /// Keeps a font file: its library name, or None when it is no font.
    fn store(&mut self, data: &[u8], ext: &str) -> Option<String> {
        let names = font_names(data);
        if names.is_empty() {
            return None;
        }
        let lib = format!("{:016x}.{ext}", fnv(data));
        let target = self.dir.join(&lib);
        if !target.is_file() && std::fs::write(&target, data).is_err() {
            return None;
        }
        self.files.insert(lib.clone(), json!(names));
        self.labels.insert(lib.clone(), json!(font_label(data)));
        self.changed = true;
        Some(lib)
    }

    fn remove(&mut self, lib: &str) {
        let _ = std::fs::remove_file(self.dir.join(lib));
        self.files.remove(lib);
        self.labels.remove(lib);
        self.sources.retain(|_, v| v.as_str() != Some(lib));
        self.changed = true;
    }

    fn save(&self) {
        if self.changed {
            let index = json!({ "files": self.files, "labels": self.labels, "sources": self.sources });
            let _ = crate::files::write_atomic(&self.dir.join("index.json"), serde_json::to_vec(&index).unwrap_or_default());
        }
    }

    /// [{id, name, names, size}] by name, for 설정 > 자막.
    fn list(&self) -> Value {
        let mut fonts: Vec<Value> = self
            .files
            .keys()
            .filter_map(|lib| {
                let size = std::fs::metadata(self.dir.join(lib)).ok()?.len();
                let names = self.names(lib);
                let label = self.labels.get(lib).and_then(Value::as_str).filter(|l| !l.is_empty()).map(str::to_string);
                let name = label.or_else(|| names.first().cloned()).unwrap_or_else(|| lib.clone());
                Some(json!({ "id": lib, "name": name, "names": names, "size": size, "url": file_url(&self.dir.join(lib).to_string_lossy()) }))
            })
            .collect();
        fonts.sort_by_key(|f| f["name"].as_str().unwrap_or("").to_lowercase());
        Value::Array(fonts)
    }
}

fn font_ext(path: &str) -> String {
    Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_else(|| "ttf".into())
}

/// font:library: the fonts kept so far.
pub fn library(app: &App) -> Answer {
    Ok(Library::open(app).list())
}

/// font:library-add: a font file the person picks, kept in the library; the list after it.
pub async fn library_add(app: &App) -> Answer {
    let Some(path) = super::files::pick(app, "공용 폰트 추가", "Font", &["ttf", "otf", "ttc"]).await else { return Ok(Value::Null) };
    let data = std::fs::read(&path).map_err(|e| e.to_string())?;
    let mut lib = Library::open(app);
    if lib.store(&data, &font_ext(&path)).is_none() {
        return Err("폰트 파일을 읽지 못했습니다.".into());
    }
    lib.save();
    Ok(lib.list())
}

/// font:library-remove: one font taken out of the library; the list after it.
pub fn library_remove(app: &App, id: &Value) -> Answer {
    let id = text(id);
    let mut lib = Library::open(app);
    if lib.files.contains_key(&id) && !id.contains(['/', '\\']) {
        lib.remove(&id);
        lib.save();
    }
    Ok(lib.list())
}

/// font:resolve: keeps the subtitle's own fonts in the library, then answers {fonts, aliases}: library fonts for the
/// names the subtitle asks for but does not ship, and {name: {family, url}} for the Windows fonts among the rest.
pub fn resolve(app: &App, ass_path: &Value, fonts: &Value) -> Answer {
    let ass = text(ass_path);
    if ass.is_empty() || !Path::new(&ass).is_file() {
        return Ok(json!({ "fonts": [], "aliases": {} }));
    }
    let wanted = ass_font_names(&super::subfile::ass_text(app, Path::new(&ass)));
    let mut lib = Library::open(app);

    let mut provided: BTreeSet<String> = BTreeSet::new();
    for font in fonts.as_array().into_iter().flatten() {
        let Some(path) = font_path(&text(font)) else { continue };
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        let key = format!("{path}|{}", meta.len());
        if let Some(known) = lib.sources.get(&key).and_then(Value::as_str).map(str::to_string) {
            if lib.dir.join(&known).is_file() {
                provided.extend(lib.names(&known));
                continue;
            }
        }
        if !allowed_file(app, &path) {
            continue;
        }
        let Ok(data) = std::fs::read(&path) else { continue };
        provided.extend(font_names(&data));
        if let Some(stored) = lib.store(&data, &font_ext(&path)) {
            lib.sources.insert(key, json!(stored));
        }
    }
    lib.save();

    let mut by_name: BTreeMap<String, String> = BTreeMap::new();
    for id in lib.files.keys() {
        for name in lib.names(id) {
            by_name.entry(name).or_insert_with(|| id.clone());
        }
    }
    let mut extra: Vec<Value> = Vec::new();
    let mut aliases = Map::new();
    for name in &wanted {
        if provided.contains(name) {
            continue;
        }
        if let Some(id) = by_name.get(name) {
            let file: PathBuf = lib.dir.join(id);
            if file.is_file() {
                let url = json!(file_url(&file.to_string_lossy()));
                if !extra.contains(&url) {
                    extra.push(url);
                }
                provided.extend(lib.names(id));
                continue;
            }
        }
        if let Some((family, file)) = windows_kind(name).and_then(system_font) {
            aliases.insert(name.clone(), json!({ "family": family, "url": file_url(&file) }));
        }
    }
    Ok(json!({ "fonts": extra, "aliases": aliases }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ass_fonts_from_styles_and_tags() {
        let ass = "[V4+ Styles]\nFormat: Name, Fontname, Fontsize\nStyle: Default,맑은 고딕,60\nStyle: Sign,@a연애소설,40\n\n[Events]\nFormat: Layer, Start, End, Style, Text\nDialogue: 0,0:00:01.00,0:00:02.00,Default,{\\fnA하늘땅별땅\\b1}안녕{\\fn}";
        let names: Vec<String> = ass_font_names(ass).into_iter().collect();
        assert_eq!(names, vec!["a연애소설", "a하늘땅별땅", "맑은 고딕"]);
    }

    #[test]
    fn names_in_every_language() {
        // One face with a `name` table: Windows English "KoreanYASSR" and Windows Korean "a연애소설" (name ID 1).
        let records: [(u16, &str); 2] = [(0x409, "KoreanYASSR"), (0x412, "a연애소설")];
        let encoded: Vec<Vec<u8>> = records.iter().map(|(_, s)| s.encode_utf16().flat_map(u16::to_be_bytes).collect()).collect();
        let mut font = vec![0u8; 12 + 16];
        font[4..6].copy_from_slice(&1u16.to_be_bytes());
        font[12..16].copy_from_slice(b"name");
        let table = font.len() as u32;
        font[20..24].copy_from_slice(&table.to_be_bytes());
        let strings = 6 + 12 * records.len();
        font.extend_from_slice(&[0, 0]);
        font.extend_from_slice(&(records.len() as u16).to_be_bytes());
        font.extend_from_slice(&(strings as u16).to_be_bytes());
        let mut offset = 0u16;
        for ((language, _), bytes) in records.iter().zip(&encoded) {
            for v in [3u16, 1, *language, 1, bytes.len() as u16, offset] {
                font.extend_from_slice(&v.to_be_bytes());
            }
            offset += bytes.len() as u16;
        }
        encoded.iter().for_each(|b| font.extend_from_slice(b));
        assert_eq!(font_names(&font), vec!["koreanyassr", "a연애소설"]);
        assert_eq!(font_label(&font), "a연애소설");
    }

    #[test]
    fn windows_fonts() {
        assert_eq!(windows_kind("맑은 고딕"), Some("sans"));
        assert_eq!(windows_kind("궁서체"), Some("serif"));
        assert_eq!(windows_kind("a연애소설"), None);
        assert!(font_path("http://127.0.0.1:1/__lilac_fs/data/x/a%20b.ttf").is_some_and(|p| p.ends_with("data/x/a b.ttf")));
        assert_eq!(font_path("https://example.com/a.ttf"), None);
    }
}
