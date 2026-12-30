//! Files the page picks (a video, a font), the default subtitle font, and screenshots.

use super::{text, Answer};
use crate::files::{file_url, local_fs_url};
use crate::server::App;
use base64::Engine;
use serde_json::{json, Value};
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

/// The system file picker (the shim's dialog.showOpenDialog): the picked file's path (copied into the app's cache by
/// the Kotlin side), or None.
pub(crate) async fn pick(app: &App, title: &str, filter: &str, extensions: &[&str]) -> Option<String> {
    let answer = app
        .bridge
        .call("/dialog/open", json!({ "title": title, "directory": false, "filters": [{ "name": filter, "extensions": extensions }] }))
        .await?;
    if answer.get("canceled").and_then(Value::as_bool).unwrap_or(true) {
        return None;
    }
    answer.get("filePaths")?.as_array()?.first()?.as_str().map(str::to_string)
}

pub async fn pick_video(app: &App) -> Answer {
    Ok(match pick(app, "재생할 영상 선택", "Video", &["mp4", "webm", "mkv", "m4v", "mov"]).await {
        Some(path) => json!({ "url": file_url(&path), "path": path }),
        None => Value::Null,
    })
}

pub async fn pick_font(app: &App) -> Answer {
    Ok(pick(app, "기본 자막 폰트 선택", "Font", &["ttf", "otf", "ttc"]).await.map(Value::String).unwrap_or(Value::Null))
}

/// file:subtitle: copied into subtitles/user/<ts>/ (with sibling fonts beside an ASS file), then subtitleResult. A ZIP
/// (one 자막 내보내기 made, or any) is opened by subexport::import_archive, with request {episodes, number}.
pub async fn pick_subtitle(app: &App, request: &Value) -> Answer {
    let Some(source) = pick(app, "자막 선택", "Subtitle", &["vtt", "srt", "ass", "ssa", "smi", "sami", "zip", "7z", "rar"]).await else {
        return Ok(Value::Null);
    };
    let source_path = Path::new(&source);
    let stamp = crate::ipc::js_number_format(crate::ipc::sites::now_ms());
    let dir = app.config.user_data.join("subtitles").join("user").join(stamp);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let lower_name = source.to_ascii_lowercase();
    if [".zip", ".7z", ".rar"].iter().any(|ext| lower_name.ends_with(ext)) {
        let data = std::fs::read(source_path).map_err(|e| e.to_string())?;
        return match crate::ipc::subexport::import_archive(app, &data, &dir, request)? {
            Some(out) => Ok(out),
            None => Err("압축 파일을 읽지 못했어요.".into()),
        };
    }
    let name = source_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "subtitle.vtt".into());
    let copy = dir.join(&name);
    std::fs::copy(source_path, &copy).map_err(|e| e.to_string())?;
    let lower = source.to_ascii_lowercase();
    if lower.ends_with(".ass") || lower.ends_with(".ssa") {
        if let Some(parent) = source_path.parent() {
            if let Ok(entries) = std::fs::read_dir(parent) {
                let mut copied = 0usize;
                for entry in entries.flatten() {
                    if copied >= 60 {
                        break;
                    }
                    let fname = entry.file_name().to_string_lossy().into_owned();
                    let fl = fname.to_ascii_lowercase();
                    if fl.ends_with(".ttf") || fl.ends_with(".otf") || fl.ends_with(".ttc") || fl.ends_with(".woff") || fl.ends_with(".woff2") {
                        let _ = std::fs::copy(entry.path(), dir.join(&fname));
                        copied += 1;
                    }
                }
            }
        }
    }
    Ok(Value::Object(crate::ipc::subfile::result(app, &copy)))
}

const FONT_DIRS: [&str; 3] = ["/system/fonts", "/product/fonts", "/vendor/fonts"];

pub(super) fn android_fonts(names: &[&str]) -> Vec<String> {
    names.iter().flat_map(|name| FONT_DIRS.iter().map(move |dir| format!("{dir}/{name}"))).collect()
}

pub(super) fn bundled_font(app: &App, file: &str) -> Option<String> {
    let path = app.config.root.join("fonts").join(file);
    path.is_file().then(|| path.to_string_lossy().into_owned())
}

/// The default ASS font: the user's file, the chosen preset (설정 > 기본 자막 폰트) or a Korean system font, since
/// libass' own fallback font has no Hangul. libass picks its fallback by family name, which is read from the file.
pub fn default_font(app: &App, choice: &Value, custom: &Value) -> Answer {
    let choice = if choice.is_null() { "기본체".to_string() } else { text(choice) };
    let bundled_gothic = bundled_font(app, "NanumGothic.ttf");
    let bundled_round = bundled_font(app, "NanumSquareRoundEB.ttf");
    let preset = match choice.as_str() {
        "기본체" => android_fonts(&["NotoSansCJK-Regular.ttc", "NotoSansKR-Regular.otf", "NotoSansKR-Regular.ttf", "SamsungKorean-Regular.ttf", "NanumGothic.ttf"]),
        "나눔고딕" => bundled_gothic.iter().cloned().chain(android_fonts(&["NanumGothic.ttf", "NotoSansCJK-Regular.ttc", "SamsungKorean-Regular.ttf"])).collect(),
        "나눔스퀘어라운드" => bundled_round.iter().cloned().chain(android_fonts(&["NanumSquareRoundEB.ttf", "NanumGothic.ttf", "NotoSansCJK-Regular.ttc", "SamsungKorean-Regular.ttf"])).collect(),
        _ => Vec::new(),
    };
    let fallback: Vec<String> = android_fonts(&["NotoSansCJK-Regular.ttc", "NotoSerifCJK-Regular.ttc", "SamsungKorean-Regular.ttf", "NanumGothic.ttf"])
        .into_iter()
        .chain(bundled_gothic)
        .chain(bundled_round)
        .collect();
    let candidates = std::iter::once(text(custom)).chain(preset).chain(fallback).filter(|f| !f.is_empty());
    for file in candidates {
        let lower = file.to_ascii_lowercase();
        if !(lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc")) || !Path::new(&file).is_file() {
            continue;
        }
        let Ok(data) = std::fs::read(&file) else { continue };
        if let Some(family) = font_family_name(&data).filter(|f| !f.is_empty()) {
            let name = Path::new(&file).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            // The file itself is read by the page from the local server (not sent in the answer).
            return Ok(json!({ "name": name, "family": family, "url": local_fs_url(&file, app.port) }));
        }
    }
    Ok(Value::Null)
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// The font's family name (name ID 1): the Windows English one, else the first (main.cjs' fontFamilyName).
pub fn font_family_name(data: &[u8]) -> Option<String> {
    let offset = if data.get(..4) == Some(b"ttcf") { u32_at(data, 12)? as usize } else { 0 };
    let tables = u16_at(data, offset + 4)? as usize;
    let mut name_table = None;
    for i in 0..tables {
        let record = offset + 12 + i * 16;
        if data.get(record..record + 4)? == b"name" {
            name_table = Some(u32_at(data, record + 8)? as usize);
            break;
        }
    }
    let Some(table) = name_table else { return Some(String::new()) };
    let count = u16_at(data, table + 2)? as usize;
    let strings = table + u16_at(data, table + 4)? as usize;
    let mut fallback = String::new();
    for i in 0..count {
        let record = table + 6 + i * 12;
        let platform = u16_at(data, record)?;
        let language = u16_at(data, record + 4)?;
        let name_id = u16_at(data, record + 6)?;
        let length = u16_at(data, record + 8)? as usize;
        let start = strings + u16_at(data, record + 10)? as usize;
        if name_id != 1 {
            continue;
        }
        let raw = data.get(start..(start + length).min(data.len())).unwrap_or(&[]);
        let text = if platform == 3 || platform == 0 {
            let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|pair| u16::from_be_bytes([pair[0], pair[1]])).collect();
            String::from_utf16_lossy(&units)
        } else {
            raw.iter().map(|&b| b as char).collect()
        };
        let text = text.trim().to_string();
        if platform == 3 && language == 0x409 {
            return Some(text);
        }
        if fallback.is_empty() {
            fallback = text;
        }
    }
    Some(fallback)
}

/// 스크린샷: the frame the page hands over (a PNG data URL) saved in Pictures/LilacAnime. A phone has no window to
/// take it from instead (capturePage), so without one there is nothing to save.
pub fn screenshot(app: &App, request: &Value) -> Answer {
    let data = request.get("data").map(text).unwrap_or_default();
    const PREFIX: &str = "data:image/png;base64,";
    let png = if data.starts_with(PREFIX) {
        base64::engine::general_purpose::STANDARD.decode(data[data.find(',').unwrap() + 1..].trim()).unwrap_or_default()
    } else {
        Vec::new()
    };
    if png.is_empty() {
        return Err("화면을 찍지 못했습니다.".into());
    }
    let dir = app.config.downloads.join("Pictures").join("LilacAnime");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let name = request.get("name").map(text).unwrap_or_default();
    let base = screenshot_name(if name.is_empty() { "LilacAnime" } else { &name });
    let mut file = dir.join(format!("{base}.png"));
    let mut n = 2;
    while file.exists() {
        file = dir.join(format!("{base} ({n}).png"));
        n += 1;
    }
    std::fs::write(&file, png).map_err(|e| e.to_string())?;
    Ok(json!({ "path": file.to_string_lossy(), "folder": dir.to_string_lossy() }))
}

/// A file name from the episode's title: NFKC, no characters a file name cannot have, no dots or spaces at the end, at
/// most 150 UTF-16 units (as JavaScript's slice).
fn screenshot_name(name: &str) -> String {
    let cleaned: String = name
        .nfkc()
        .map(|c| if "<>:\"/\\|?*".contains(c) || (c as u32) < 0x20 { '_' } else { c })
        .collect();
    let trimmed = cleaned.trim_end_matches(['.', ' ']).trim();
    let mut out = String::new();
    let mut units = 0;
    for c in trimmed.chars() {
        units += c.len_utf16();
        if units > 150 {
            break;
        }
        out.push(c);
    }
    if out.is_empty() {
        "LilacAnime".into()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(screenshot_name("진격의 거인 3화: 반격?"), "진격의 거인 3화_ 반격_");
        assert_eq!(screenshot_name("abc. . "), "abc");
        assert_eq!(screenshot_name(" ... "), "LilacAnime");
        assert_eq!(screenshot_name("ｆｕｌｌ"), "full");
    }

    #[test]
    fn family_name() {
        // A font file with one table, `name`, holding name ID 1 for Windows English: "Test".
        let mut font = vec![0u8; 12 + 16];
        font[4..6].copy_from_slice(&1u16.to_be_bytes());
        font[12..16].copy_from_slice(b"name");
        let table = font.len() as u32;
        font[20..24].copy_from_slice(&table.to_be_bytes());
        let mut name = Vec::new();
        name.extend_from_slice(&0u16.to_be_bytes()); // format
        name.extend_from_slice(&1u16.to_be_bytes()); // count
        name.extend_from_slice(&18u16.to_be_bytes()); // strings at 6 + 12
        for v in [3u16, 1, 0x409, 1, 8, 0] {
            name.extend_from_slice(&v.to_be_bytes());
        }
        for c in "Test".encode_utf16() {
            name.extend_from_slice(&c.to_be_bytes());
        }
        font.extend_from_slice(&name);
        assert_eq!(font_family_name(&font).as_deref(), Some("Test"));
    }

    #[test]
    fn bundled_fonts_have_family_names() {
        let fonts_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("app/src/main/assets/nodejs-project/fonts");
        for file in ["NanumGothic.ttf", "NanumSquareRoundEB.ttf"] {
            let data = std::fs::read(fonts_dir.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
            let family = font_family_name(&data).unwrap_or_default();
            assert!(!family.is_empty(), "{file} should have a non-empty family name");
        }
    }
}
