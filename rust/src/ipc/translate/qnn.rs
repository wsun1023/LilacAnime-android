//! Snapdragon NPU runtime for LiteRT-LM (설정 > 로컬 AI > 로컬 AI 실행 환경): Qualcomm's QNN HTP libraries, which LiteRT's
//! Qualcomm dispatch (in the APK) drives. They are not in the APK (some 110 MB, under Qualcomm's own license): the user
//! downloads them here like a model, from Maven Central's com.qualcomm.qti:qnn-runtime AAR (resumed from `.part`,
//! checked against its SHA-256), and only this chip's files are unpacked from it into local-ai/qnn/<version>/.
//! LiteRtLmServer.kt links the dispatch in beside them and hands LiteRT that folder.

use super::local;
use crate::server::App;
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The id the download goes by (localai:install / cancel-install / remove, localai:progress).
pub const ID: &str = "qnn-runtime";
const VERSION: &str = "2.52.0";
const SIZE: f64 = 82_248_067.0;
const SHA256: &str = "02fb79bc70368e86a27c4d26f54cb030f51575f18ee1cc9bd5f2fdf195b30f6c";
/// Unpacked whatever the chip: the HTP backend, QNN's system library, and HtpPrepare (compiles a model for the NPU on
/// the phone: the published Gemma 4 NPU models for phones are uncompiled).
const COMMON: [&str; 3] = ["libQnnHtp.so", "libQnnSystem.so", "libQnnHtpPrepare.so"];
const ARCHS: [&str; 6] = ["V69", "V73", "V75", "V79", "V81", "V85"];

fn url() -> String {
    format!("https://repo1.maven.org/maven2/com/qualcomm/qti/qnn-runtime/{VERSION}/qnn-runtime-{VERSION}.aar")
}

pub fn dir(app: &App) -> PathBuf {
    app.config.user_data.join("local-ai").join("qnn").join(VERSION)
}

fn archive(app: &App) -> PathBuf {
    app.config.user_data.join("local-ai").join("qnn").join(format!("qnn-runtime-{VERSION}.aar"))
}

/// Unpacked completely (the marker is written last).
pub fn installed(app: &App) -> bool {
    dir(app).join(".complete").exists()
}

/// The Hexagon architecture of a Snapdragon (its HTP stub/skel pair); none for a chip not known here, which gets them
/// all.
fn arch_of(soc: &str) -> Option<&'static str> {
    let soc = soc.to_ascii_uppercase();
    Some(match soc.as_str() {
        "SM8450" | "SM8475" | "SM7450" | "SM7475" => "V69",
        "SM8550" | "SM8635" | "SM7675" | "SM7550" | "QCS8550" => "V73",
        "SM8650" => "V75",
        "SM8750" | "SM8735" | "SM7750" => "V79",
        "SM8850" | "SM8845" => "V81",
        _ => return None,
    })
}

/// The files to take from the AAR for this chip.
fn wanted(soc: &str) -> Vec<String> {
    let archs: Vec<&str> = arch_of(soc).map_or_else(|| ARCHS.to_vec(), |a| vec![a]);
    let mut list: Vec<String> = COMMON.iter().map(|s| s.to_string()).collect();
    for arch in archs {
        list.push(format!("libQnnHtp{arch}Stub.so"));
        list.push(format!("libQnnHtp{arch}Skel.so"));
    }
    list
}

/// What 설정 shows for it: only on a Snapdragon whose APK carries LiteRT's Qualcomm dispatch.
pub fn status(app: &App, hw: &Value) -> Value {
    let on = |key: &str| hw.get(key).is_some_and(crate::ipc::truthy);
    if !(on("snapdragon") && on("litert") && on("qualcommDispatch")) {
        return Value::Null;
    }
    let downloading = local::download_progress(app, ID);
    let partial = if downloading.is_none() { std::fs::metadata(local::part_of(&archive(app))).map_or(0, |m| m.len()) } else { 0 };
    json!({
        "id": ID,
        "label": "Snapdragon NPU 런타임 (LiteRT-LM)",
        "note": format!("Qualcomm QNN {VERSION} · 약 82MB 받기 · LiteRT-LM 모델을 Hexagon NPU로 실행"),
        "size": SIZE,
        "installed": installed(app),
        "downloading": downloading.map_or(Value::Null, |(done, total)| json!({ "done": crate::ipc::json_number(done), "total": crate::ipc::json_number(total) })),
        "partial": partial,
        "soc": hw.get("qualcommSoc").cloned().unwrap_or(Value::Null),
    })
}

/// Downloads the AAR (resumed), checks it, unpacks this chip's files, and drops the AAR.
pub async fn install(app: &App, soc: &str, progress: &(dyn Fn(f64, f64) + Sync)) -> Result<(), String> {
    let target = archive(app);
    local::fetch(app, ID, &url(), &target, SIZE, Some(SHA256), progress).await?;
    let (from, to, names) = (target.clone(), dir(app), wanted(soc));
    let result = tokio::task::spawn_blocking(move || unpack(&from, &to, &names)).await.map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&target);
    result
}

pub fn remove(app: &App) {
    let _ = std::fs::remove_dir_all(app.config.user_data.join("local-ai").join("qnn"));
}

/// Takes `jni/arm64-v8a/<name>` for each name out of the AAR (a ZIP: stored or deflated entries) into `to`.
fn unpack(aar: &Path, to: &Path, names: &[String]) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    let mut file = std::fs::File::open(aar).map_err(|e| e.to_string())?;
    let entries = zip_entries(&mut file).map_err(|e| format!("QNN 런타임 파일을 읽지 못했습니다: {e}"))?;
    for name in names {
        let path = format!("jni/arm64-v8a/{name}");
        let Some(entry) = entries.iter().find(|e| e.name == path) else {
            return Err(format!("QNN 런타임에 {name}이(가) 없습니다."));
        };
        let out = to.join(name);
        let tmp = to.join(format!("{name}.tmp"));
        extract(&mut file, entry, &tmp).map_err(|e| format!("{name}을(를) 풀지 못했습니다: {e}"))?;
        std::fs::rename(&tmp, &out).map_err(|e| e.to_string())?;
    }
    std::fs::write(to.join(".complete"), VERSION).map_err(|e| e.to_string())
}

struct Entry {
    name: String,
    method: u16,
    compressed: u64,
    size: u64,
    offset: u64,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// The central directory, found from the end-of-central-directory record.
fn zip_entries<R: Read + Seek>(file: &mut R) -> std::io::Result<Vec<Entry>> {
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string());
    let len = file.seek(SeekFrom::End(0))?;
    let tail_len = len.min(65_557) as usize;
    file.seek(SeekFrom::Start(len - tail_len as u64))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)?;
    let eocd = (0..tail_len.saturating_sub(21)).rev().find(|&i| u32_at(&tail, i) == 0x0605_4b50).ok_or_else(|| bad("no end of central directory"))?;
    let count = u16_at(&tail, eocd + 10) as usize;
    let dir_size = u32_at(&tail, eocd + 12) as usize;
    let dir_offset = u32_at(&tail, eocd + 16) as u64;
    file.seek(SeekFrom::Start(dir_offset))?;
    let mut dir = vec![0u8; dir_size];
    file.read_exact(&mut dir)?;
    let mut entries = Vec::with_capacity(count);
    let mut at = 0;
    for _ in 0..count {
        if at + 46 > dir.len() || u32_at(&dir, at) != 0x0201_4b50 {
            return Err(bad("bad central directory"));
        }
        let (name_len, extra_len, comment_len) = (u16_at(&dir, at + 28) as usize, u16_at(&dir, at + 30) as usize, u16_at(&dir, at + 32) as usize);
        let name = String::from_utf8_lossy(dir.get(at + 46..at + 46 + name_len).ok_or_else(|| bad("bad name"))?).to_string();
        entries.push(Entry { name, method: u16_at(&dir, at + 10), compressed: u32_at(&dir, at + 20) as u64, size: u32_at(&dir, at + 24) as u64, offset: u32_at(&dir, at + 42) as u64 });
        at += 46 + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

fn extract<R: Read + Seek>(file: &mut R, entry: &Entry, out: &Path) -> std::io::Result<()> {
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string());
    let mut head = [0u8; 30];
    file.seek(SeekFrom::Start(entry.offset))?;
    file.read_exact(&mut head)?;
    if u32_at(&head, 0) != 0x0403_4b50 {
        return Err(bad("bad local header"));
    }
    let skip = u16_at(&head, 26) as i64 + u16_at(&head, 28) as i64;
    file.seek(SeekFrom::Current(skip))?;
    let data = file.take(entry.compressed);
    let mut writer = std::io::BufWriter::new(std::fs::File::create(out)?);
    let written = match entry.method {
        0 => std::io::copy(&mut { data }, &mut writer)?,
        8 => std::io::copy(&mut flate2::read::DeflateDecoder::new(data), &mut writer)?,
        m => return Err(bad(&format!("compression method {m}"))),
    };
    std::io::Write::flush(&mut writer)?;
    if written != entry.size {
        return Err(bad("size mismatch"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_this_chips_files() {
        assert_eq!(wanted("SM8750"), ["libQnnHtp.so", "libQnnSystem.so", "libQnnHtpPrepare.so", "libQnnHtpV79Stub.so", "libQnnHtpV79Skel.so"]);
        assert_eq!(wanted("sm8550").len(), 5);
        assert_eq!(wanted("SM6375").len(), 3 + ARCHS.len() * 2);
    }

    #[test]
    fn reads_stored_and_deflated_entries() {
        use std::io::Write;
        // A ZIP with one stored and one deflated entry, built by hand.
        let mut deflated = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        deflated.write_all(b"hello hello hello hello").unwrap();
        let deflated = deflated.finish().unwrap();
        let files: [(&str, u16, &[u8], u32); 2] = [("jni/arm64-v8a/a.so", 0, b"plain", 5), ("jni/arm64-v8a/b.so", 8, &deflated, 23)];
        let (mut zip, mut central) = (Vec::new(), Vec::new());
        for (name, method, data, size) in files {
            let offset = zip.len() as u32;
            zip.extend(0x0403_4b50u32.to_le_bytes());
            zip.extend([20, 0, 0, 0]);
            zip.extend(method.to_le_bytes());
            zip.extend([0u8; 8]);
            zip.extend((data.len() as u32).to_le_bytes());
            zip.extend(size.to_le_bytes());
            zip.extend((name.len() as u16).to_le_bytes());
            zip.extend([0, 0]);
            zip.extend(name.as_bytes());
            zip.extend(data);
            central.extend(0x0201_4b50u32.to_le_bytes());
            central.extend([20, 0, 20, 0, 0, 0]);
            central.extend(method.to_le_bytes());
            central.extend([0u8; 8]);
            central.extend((data.len() as u32).to_le_bytes());
            central.extend(size.to_le_bytes());
            central.extend((name.len() as u16).to_le_bytes());
            central.extend([0u8; 12]);
            central.extend(offset.to_le_bytes());
            central.extend(name.as_bytes());
        }
        let dir_offset = zip.len() as u32;
        zip.extend(&central);
        zip.extend(0x0605_4b50u32.to_le_bytes());
        zip.extend([0u8; 4]);
        zip.extend(2u16.to_le_bytes());
        zip.extend(2u16.to_le_bytes());
        zip.extend((central.len() as u32).to_le_bytes());
        zip.extend(dir_offset.to_le_bytes());
        zip.extend([0, 0]);
        let dir = std::env::temp_dir().join(format!("lilac-qnn-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let aar = dir.join("t.aar");
        std::fs::write(&aar, &zip).unwrap();
        let out = dir.join("out");
        unpack(&aar, &out, &["a.so".into(), "b.so".into()]).unwrap();
        assert_eq!(std::fs::read(out.join("a.so")).unwrap(), b"plain");
        assert_eq!(std::fs::read(out.join("b.so")).unwrap(), b"hello hello hello hello");
        assert!(out.join(".complete").exists());
        assert!(unpack(&aar, &out, &["missing.so".into()]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
