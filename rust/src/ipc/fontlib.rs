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
    let faces: Vec<usize> = if data.get(..4) == Some(b"ttcf") {
        let count = be32(data, 8).unwrap_or(0).min(64);
        (0..count).filter_map(|i| be32(data, 12 + 4 * i)).collect()
    } else {
        vec![0]
    };
    let mut names: Vec<String> = Vec::new();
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
                0 | 3 => String::from_utf16_lossy(&raw.chunks_exact(2).map(|p| u16::from_be_bytes([p[0], p[1]])).collect::<Vec<_>>()),
                1 if encoding == 0 => raw.iter().map(|&b| b as char).collect(),
                _ => continue,
            };
            let name = name.trim().to_lowercase();
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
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
fn font_path(value: &str) -> Option<String> {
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

fn index_of(value: &Value, key: &str) -> Map<String, Value> {
    value.get(key).and_then(Value::as_object).cloned().unwrap_or_default()
}

/// font:resolve: keeps the subtitle's own fonts in the library, then answers {fonts, aliases}: library fonts for the
/// names the subtitle asks for but does not ship, and {name: {family, url}} for the Windows fonts among the rest.
pub fn resolve(app: &App, ass_path: &Value, fonts: &Value) -> Answer {
    let ass = text(ass_path);
    if ass.is_empty() || !Path::new(&ass).is_file() {
        return Ok(json!({ "fonts": [], "aliases": {} }));
    }
    let wanted = ass_font_names(&super::subfile::ass_text(app, Path::new(&ass)));
    let dir = app.config.user_data.join("fonts");
    let _ = std::fs::create_dir_all(&dir);
    let index_file = dir.join("index.json");
    let index: Value = std::fs::read(&index_file).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or(Value::Null);
    let (mut files, mut sources) = (index_of(&index, "files"), index_of(&index, "sources"));
    let names_of = |files: &Map<String, Value>, lib: &str| -> Vec<String> {
        files.get(lib).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
    };

    let mut provided: BTreeSet<String> = BTreeSet::new();
    let mut changed = false;
    for font in fonts.as_array().into_iter().flatten() {
        let Some(path) = font_path(&text(font)) else { continue };
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        let key = format!("{path}|{}", meta.len());
        if let Some(lib) = sources.get(&key).and_then(Value::as_str) {
            if dir.join(lib).is_file() {
                provided.extend(names_of(&files, lib));
                continue;
            }
        }
        if !allowed_file(app, &path) {
            continue;
        }
        let Ok(data) = std::fs::read(&path) else { continue };
        let names = font_names(&data);
        if names.is_empty() {
            continue;
        }
        provided.extend(names.iter().cloned());
        let ext = Path::new(&path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_else(|| "ttf".into());
        let lib = format!("{:016x}.{ext}", fnv(&data));
        let target = dir.join(&lib);
        if !target.is_file() && std::fs::write(&target, &data).is_err() {
            continue;
        }
        files.insert(lib.clone(), json!(names));
        sources.insert(key, json!(lib));
        changed = true;
    }
    if changed {
        let _ = std::fs::write(&index_file, serde_json::to_vec(&json!({ "files": files, "sources": sources })).unwrap_or_default());
    }

    let mut by_name: BTreeMap<String, String> = BTreeMap::new();
    for lib in files.keys() {
        for name in names_of(&files, lib) {
            by_name.entry(name).or_insert_with(|| lib.clone());
        }
    }
    let mut extra: Vec<Value> = Vec::new();
    let mut aliases = Map::new();
    for name in &wanted {
        if provided.contains(name) {
            continue;
        }
        if let Some(lib) = by_name.get(name) {
            let file: PathBuf = dir.join(lib);
            if file.is_file() {
                let url = json!(file_url(&file.to_string_lossy()));
                if !extra.contains(&url) {
                    extra.push(url);
                }
                provided.extend(names_of(&files, lib));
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
