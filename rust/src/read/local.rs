//! Files of the person's own: CBZ, CBR and CB7 comics, EPUB and TXT novels. A picked file is copied into
//! <user_data>/read-local/<work id>/ under a name of the app's own. A CBR or CB7 is written there as a CBZ (its pictures
//! as they are), so that turning to a page never unpacks the ones before it; nothing in an archive decides where
//! anything is written.

use super::{epub, sanitize};
use regex::Regex;
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

const PICTURE_LIMIT: u64 = 32 * 1024 * 1024;
const PAGE_LIMIT: usize = 10_000;
const TEXT_LIMIT: u64 = 64 * 1024 * 1024;
/// A TXT without chapter headings is cut about here.
const PART: usize = 30_000;

pub const EXTENSIONS: [&str; 7] = ["cbz", "zip", "cbr", "rar", "cb7", "epub", "txt"];

/// "2.jpg" before "10.jpg".
pub fn natural(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (mut x, mut y) = (a.as_str(), b.as_str());
    loop {
        let (Some(c), Some(d)) = (x.chars().next(), y.chars().next()) else { return x.len().cmp(&y.len()) };
        if c.is_ascii_digit() && d.is_ascii_digit() {
            let cut = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
            let ((n, left), (m, right)) = (x.split_at(cut(x)), y.split_at(cut(y)));
            let (p, q) = (n.trim_start_matches('0'), m.trim_start_matches('0'));
            let order = p.len().cmp(&q.len()).then_with(|| p.cmp(q)).then_with(|| n.len().cmp(&m.len()));
            if order != Ordering::Equal {
                return order;
            }
            (x, y) = (left, right);
        } else {
            if c != d {
                return c.cmp(&d);
            }
            (x, y) = (&x[c.len_utf8()..], &y[d.len_utf8()..]);
        }
    }
}

/// An archive entry's path with '/' between its parts; None when it leads out of the archive.
pub fn safe_name(name: &str) -> Option<String> {
    let name = name.replace('\\', "/");
    let bad = name.is_empty() || name.starts_with('/') || name.contains('\0') || name.as_bytes().get(1) == Some(&b':') || name.split('/').any(|p| p == "..");
    (!bad).then_some(name)
}

fn page_name(name: &str) -> Option<String> {
    let name = safe_name(name)?;
    let base = name.rsplit('/').next().unwrap_or("");
    let picture = base.rsplit_once('.').is_some_and(|(_, ext)| matches!(ext.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "webp" | "gif" | "avif" | "bmp"));
    (picture && !base.starts_with('.') && !name.split('/').any(|p| p == "__MACOSX")).then_some(name)
}

/// The pictures of a CBZ in reading order.
pub fn pages(file: &Path) -> Result<Vec<String>, String> {
    let zip = open(file)?;
    let mut names: Vec<String> = zip.file_names().filter_map(|n| n.ok()).filter(|n| page_name(n).is_some()).map(|n| n.into_owned()).collect();
    names.sort_by(|a, b| natural(a, b));
    names.truncate(PAGE_LIMIT);
    Ok(names)
}

fn open(file: &Path) -> Result<zip::ZipArchive<BufReader<File>>, String> {
    let source = File::open(file).map_err(|e| format!("파일을 열지 못했어요: {e}"))?;
    zip::ZipArchive::new(BufReader::new(source)).map_err(|e| format!("압축 파일을 읽지 못했어요: {e}"))
}

/// One file of an archive the app keeps.
pub fn entry(file: &Path, name: &str) -> Result<Vec<u8>, String> {
    safe_name(name).ok_or("올바르지 않은 경로예요.")?;
    let mut zip = open(file)?;
    let entry = zip.by_name(name).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    entry.take(PICTURE_LIMIT + 1).read_to_end(&mut out).map_err(|e| e.to_string())?;
    if out.len() as u64 > PICTURE_LIMIT {
        return Err("이미지가 너무 커요 (32MB까지).".into());
    }
    Ok(out)
}

/// Writes the pictures `each` hands over as a CBZ. Their order is kept by their names, as in the archive.
fn repack(target: &Path, each: impl FnOnce(&mut dyn FnMut(&str, &mut dyn Read) -> Result<(), String>) -> Result<(), String>) -> Result<(), String> {
    let file = File::create(target).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(file));
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut seen = std::collections::HashSet::new();
    each(&mut |name, body| {
        let Some(name) = page_name(name) else { return Ok(()) };
        if seen.len() >= PAGE_LIMIT || !seen.insert(name.clone()) {
            return Ok(());
        }
        let mut bytes = Vec::new();
        body.take(PICTURE_LIMIT + 1).read_to_end(&mut bytes).map_err(|e| format!("압축을 풀지 못했어요: {e}"))?;
        if bytes.len() as u64 > PICTURE_LIMIT {
            return Ok(());
        }
        zip.start_file(name, options).map_err(|e| e.to_string())?;
        zip.write_all(&bytes).map_err(|e| format!("저장하지 못했어요: {e}"))
    })?;
    zip.finish().map_err(|e| e.to_string())?.flush().map_err(|e| e.to_string())
}

fn repack_rar(source: &Path, target: &Path) -> Result<(), String> {
    let bad = |e: rar_rs::RarError| format!("CBR을 읽지 못했어요: {e}");
    let mut rar = rar_rs::ArchiveReader::open(source).map_err(bad)?;
    let entries: Vec<_> = rar.entries().filter(|e| !e.is_dir() && !e.is_encrypted() && e.size() <= PICTURE_LIMIT && page_name(e.name()).is_some()).map(|e| (e.id(), e.name().to_string())).collect();
    repack(target, |put| {
        for (id, name) in entries {
            put(&name, &mut rar.read_entry(id).map_err(bad)?.as_slice())?;
        }
        Ok(())
    })
}

fn repack_7z(source: &Path, target: &Path) -> Result<(), String> {
    let bad = |e: sevenz_rust2::Error| format!("CB7을 읽지 못했어요: {e}");
    let file = File::open(source).map_err(|e| e.to_string())?;
    let mut archive = sevenz_rust2::ArchiveReader::new(BufReader::new(file), sevenz_rust2::Password::empty()).map_err(bad)?;
    repack(target, |put| {
        let mut failed = None;
        archive
            .for_each_entries(|entry, read| {
                if entry.is_directory() {
                    return Ok(true);
                }
                let done = put(entry.name(), read);
                // What is left of an entry is read past, as the next one follows it in the same stream.
                std::io::copy(read, &mut std::io::sink())?;
                failed = done.err();
                Ok(failed.is_none())
            })
            .map_err(bad)?;
        failed.map_or(Ok(()), Err)
    })
}

/// A text file's text: UTF-8 or UTF-16 as marked, else the one of EUC-KR (CP949) and Shift_JIS it reads as.
pub fn decode(bytes: &[u8]) -> String {
    let marked = matches!(bytes, [0xff, 0xfe, ..] | [0xfe, 0xff, ..]);
    if marked || std::str::from_utf8(bytes).is_ok() {
        return crate::ipc::subfile::decode(bytes).0;
    }
    let sample = &bytes[..bytes.len().min(200_000)];
    let score = |encoding: &'static encoding_rs::Encoding| {
        let text = encoding.decode_without_bom_handling(sample).0;
        text.chars().fold(0i64, |sum, c| {
            sum + match c {
                '\u{fffd}' => -20,
                '\u{3041}'..='\u{30fe}' => 2,
                // Japanese read as Korean is full of syllables no one writes: those CP949 added to the common ones.
                '\u{ac00}'..='\u{d7a3}' => if encoding_rs::EUC_KR.encode(c.encode_utf8(&mut [0; 4])).0.iter().all(|b| *b >= 0xa1) { 2 } else { -2 },
                // Half-width kana are what Korean bytes look like in Shift_JIS.
                '\u{ff61}'..='\u{ff9f}' => -2,
                _ => 0,
            }
        })
    };
    let encoding = if score(encoding_rs::SHIFT_JIS) > score(encoding_rs::EUC_KR) { encoding_rs::SHIFT_JIS } else { encoding_rs::EUC_KR };
    encoding.decode_without_bom_handling(bytes).0.into_owned()
}

/// A text's chapters: [(name, its text)], by its headings or, without them, by length.
pub fn split_text(text: &str) -> Vec<(String, &str)> {
    static HEADING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?im)^[ \t　]*(?:[\[<〈《【#=\-*]+\s*)?((?:제\s*)?\d+\s*(?:화|장|편|회|막|권)(?:[\s.:：\-\]>〉》】].*)?|제\s*[일이삼사오육칠팔구십백]+\s*(?:화|장|편|회|막).*|(?:chapter|episode|ep\.?|part)\s*\d+.*|第\s*[0-9０-９一二三四五六七八九十百千]+\s*[話章回巻节節].*|(?:프롤로그|에필로그|외전|서장|종장|후기|プロローグ|エピローグ|prologue|epilogue)(?:[\s.:：\-\]>〉》】0-9].*)?)[ \t　\r]*$").unwrap()
    });
    let marks: Vec<(usize, String)> = HEADING.captures_iter(text).filter_map(|c| Some((c.get(0)?.start(), c.get(1)?.as_str().trim().trim_end_matches([']', '>', '〉', '》', '】']).trim().to_string()))).filter(|(_, name)| name.chars().count() <= 60).collect();
    let mut out = Vec::new();
    if marks.len() >= 2 {
        if !text[..marks[0].0].trim().is_empty() {
            out.push(("시작".to_string(), &text[..marks[0].0]));
        }
        for (i, (start, name)) in marks.iter().enumerate() {
            let end = marks.get(i + 1).map(|m| m.0).unwrap_or(text.len());
            out.push((name.clone(), &text[*start..end]));
        }
        // A list of contents at the top is headings with nothing under them.
        let full: Vec<_> = out.iter().filter(|(_, body)| body.lines().filter(|l| !l.trim().is_empty()).count() > 1).cloned().collect();
        if !full.is_empty() {
            return full;
        }
    }
    out.clear();
    let mut rest = text;
    while !rest.trim().is_empty() {
        let near = rest.char_indices().nth(PART).map(|(i, _)| i).unwrap_or(rest.len());
        let end = rest[near..].find('\n').map(|i| near + i + 1).unwrap_or(rest.len());
        out.push((String::new(), &rest[..end]));
        rest = &rest[end..];
    }
    let many = out.len() > 1;
    for (i, part) in out.iter_mut().enumerate() {
        part.0 = if many { format!("{}부분", i + 1) } else { "본문".into() };
    }
    out
}

pub fn work_dir(user_data: &Path, id: &str) -> PathBuf {
    user_data.join("read-local").join(crate::ext::file_name(id))
}

/// The one file kept for a work.
pub fn work_file(user_data: &Path, id: &str) -> Option<PathBuf> {
    ["book.cbz", "book.epub", "book.txt"].iter().map(|n| work_dir(user_data, id).join(n)).find(|f| f.is_file())
}

/// A picked file kept as a work of the library: {id, media, title, author, chapters}.
pub fn import(user_data: &Path, source: &Path) -> Result<Value, String> {
    let name = source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, extension) = name.rsplit_once('.').map(|(s, e)| (s.to_string(), e.to_ascii_lowercase())).unwrap_or((name.clone(), String::new()));
    let mut head = Vec::new();
    let size = std::fs::metadata(source).map_err(|e| format!("파일을 열지 못했어요: {e}"))?.len();
    File::open(source).map_err(|e| format!("파일을 열지 못했어요: {e}"))?.take(1 << 20).read_to_end(&mut head).map_err(|e| e.to_string())?;
    let id = format!("local-{}", &crate::ext::crypto::sha256_hex(&[format!("{size}\n").as_bytes(), &head].concat())[..20]);
    let dir = work_dir(user_data, &id);
    // The same file once more: what is kept stays, and stays if this copy fails.
    let _ = work_file(user_data, &id).map(std::fs::remove_file);
    std::fs::create_dir_all(&dir).map_err(|e| format!("저장 폴더를 만들지 못했어요: {e}"))?;
    let made = (|| {
        // By how it begins, as many a .cbr is a ZIP.
        let zip = head.starts_with(b"PK\x03\x04");
        if zip && (extension == "epub" || head.windows(20).take(100).any(|w| w == b"application/epub+zip")) {
            let book = epub::Book::open(BufReader::new(File::open(source).map_err(|e| e.to_string())?))?;
            std::fs::copy(source, dir.join("book.epub")).map_err(|e| format!("저장하지 못했어요: {e}"))?;
            return Ok(json!({ "media": "novel", "title": if book.title.is_empty() { stem.clone() } else { book.title.clone() }, "author": book.author, "description": book.description }));
        }
        let comic = dir.join("book.cbz");
        if zip {
            std::fs::copy(source, &comic).map_err(|e| format!("저장하지 못했어요: {e}"))?;
        } else if head.starts_with(b"Rar!\x1a\x07") {
            repack_rar(source, &comic)?;
        } else if head.starts_with(b"7z\xbc\xaf\x27\x1c") {
            repack_7z(source, &comic)?;
        } else if extension == "txt" {
            if size > TEXT_LIMIT {
                return Err("텍스트 파일이 너무 커요 (64MB까지).".into());
            }
            let text = decode(&std::fs::read(source).map_err(|e| e.to_string())?);
            if text.trim().is_empty() {
                return Err("빈 파일이에요.".into());
            }
            std::fs::write(dir.join("book.txt"), text).map_err(|e| format!("저장하지 못했어요: {e}"))?;
            return Ok(json!({ "media": "novel", "title": stem, "author": "", "description": "" }));
        } else {
            return Err("CBZ·CBR·CB7·EPUB·TXT 파일만 열 수 있어요.".into());
        }
        if pages(&comic)?.is_empty() {
            return Err("파일 안에 이미지가 없어요.".into());
        }
        Ok(json!({ "media": "manga", "title": stem, "author": "", "description": "" }))
    })();
    made.map(|mut work: Value| {
        work["id"] = json!(id);
        work
    })
    .inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&dir);
    })
}

/// A comic's chapters are its folders with pictures (one for most): [(folder, its pages)].
fn folders(file: &Path) -> Result<Vec<(String, Vec<String>)>, String> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for page in pages(file)? {
        let folder = page.rsplit_once('/').map(|(f, _)| f.to_string()).unwrap_or_default();
        match out.iter_mut().find(|(f, _)| *f == folder) {
            Some((_, list)) => list.push(page),
            None => out.push((folder, vec![page])),
        }
    }
    Ok(out)
}

/// The work's chapters, the first first: [(url, name)].
pub fn chapters(file: &Path) -> Result<Vec<(String, String)>, String> {
    Ok(match file.extension().and_then(|e| e.to_str()) {
        Some("cbz") => {
            let folders = folders(file)?;
            let one = folders.len() == 1;
            folders.into_iter().map(|(folder, _)| (format!("c:{folder}"), if one || folder.is_empty() { "본편".into() } else { folder.rsplit('/').next().unwrap_or("").to_string() })).collect()
        }
        Some("epub") => epub::Book::open(BufReader::new(File::open(file).map_err(|e| e.to_string())?))?.chapters.into_iter().enumerate().map(|(i, c)| (format!("e:{i}"), c.title)).collect(),
        _ => split_text(&std::fs::read_to_string(file).map_err(|e| e.to_string())?).into_iter().enumerate().map(|(i, (name, _))| (format!("t:{i}"), name)).collect(),
    })
}

/// The picture shown for a work: a comic's first page, a book's cover.
pub fn cover(file: &Path) -> Option<String> {
    match file.extension().and_then(|e| e.to_str()) {
        Some("cbz") => pages(file).ok()?.into_iter().next(),
        Some("epub") => epub::Book::open(BufReader::new(File::open(file).ok()?)).ok()?.cover,
        _ => None,
    }
}

pub fn chapter_pages(file: &Path, chapter: &str) -> Result<Vec<String>, String> {
    let folder = chapter.strip_prefix("c:").ok_or("그 회차가 없어요.")?;
    folders(file)?.into_iter().find(|(f, _)| f == folder).map(|(_, pages)| pages).ok_or("그 회차가 없어요.".into())
}

/// A novel's chapter; `picture` gives an address for a picture in the archive.
pub fn chapter_text(file: &Path, chapter: &str, picture: impl Fn(String) -> String + Send + Sync + 'static) -> Result<sanitize::Text, String> {
    let missing = "그 회차가 없어요.";
    if let Some(index) = chapter.strip_prefix("e:").and_then(|n| n.parse::<usize>().ok()) {
        let mut book = epub::Book::open(BufReader::new(File::open(file).map_err(|e| e.to_string())?))?;
        let html = book.html(index)?;
        let from = book.chapters[index].path.clone();
        return Ok(sanitize::clean(&svg_pictures(&html), std::sync::Arc::new(move |src| epub::resolve(&from, src).map(&picture))));
    }
    let index = chapter.strip_prefix("t:").and_then(|n| n.parse::<usize>().ok()).ok_or(missing)?;
    let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    split_text(&text).get(index).map(|(_, body)| sanitize::plain(body)).ok_or(missing.into())
}

/// Many books draw their full-page pictures as <svg><image xlink:href>: made <img>, as an SVG is not let through.
fn svg_pictures(html: &str) -> String {
    static IMAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?is)<svg\b[^>]*>.*?<image\b[^>]*?(?:xlink:)?href\s*=\s*["']([^"']+)["'].*?</svg\s*>"#).unwrap());
    IMAGE.replace_all(html, "<img src=\"$1\">").into_owned()
}

#[cfg(test)]
mod tests {
    use super::super::epub::tests::{archive, sample};
    use super::*;

    const JPG: &[u8] = b"\xff\xd8\xff\xe0jpg";

    fn dir(name: &str) -> crate::ext::testing::Dir {
        let dir = std::env::temp_dir().join(format!("lilac-local-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        crate::ext::testing::Dir(dir)
    }

    fn kept(dir: &Path, name: &str, body: &[u8]) -> Result<(Value, PathBuf), String> {
        std::fs::write(dir.join(name), body).unwrap();
        let work = import(dir, &dir.join(name))?;
        let file = work_file(dir, work["id"].as_str().unwrap()).unwrap();
        Ok((work, file))
    }

    #[test]
    fn pages_in_the_order_people_count() {
        let mut names = vec!["10.jpg", "2.jpg", "1.jpg", "p01b.png", "p1a.png", "P002.png", "가 11화/1.jpg", "가 9화/1.jpg"];
        names.sort_by(|a, b| natural(a, b));
        assert_eq!(names, ["1.jpg", "2.jpg", "10.jpg", "p1a.png", "p01b.png", "P002.png", "가 9화/1.jpg", "가 11화/1.jpg"]);
    }

    #[test]
    fn a_comic_and_what_does_not_belong_in_it() {
        let dir = dir("cbz");
        let body = archive(&[("10.jpg", JPG), ("2.jpg", JPG), ("../../evil.jpg", JPG), ("/etc/x.png", JPG), ("..\\b.png", JPG), ("C:/c.png", JPG), ("info.xml", b"x"), ("__MACOSX/._2.jpg", JPG), ("1.PNG", JPG)]);
        let (work, file) = kept(&dir.0, "내 만화.cbz", &body).unwrap();
        assert_eq!((work["title"].as_str(), work["media"].as_str()), (Some("내 만화"), Some("manga")));
        assert_eq!(chapters(&file).unwrap(), [("c:".to_string(), "본편".to_string())]);
        assert_eq!(chapter_pages(&file, "c:").unwrap(), ["1.PNG", "2.jpg", "10.jpg"]);
        assert_eq!((entry(&file, "2.jpg").unwrap().as_slice(), cover(&file).as_deref()), (JPG, Some("1.PNG")));
        assert!(entry(&file, "../../evil.jpg").is_err());
        // The same file again is the same work.
        assert_eq!(kept(&dir.0, "다른 이름.cbz", &body).unwrap().0["id"], work["id"]);
        assert!(kept(&dir.0, "빈.cbz", &archive(&[("a.txt", b"x")])).is_err());
        assert!(kept(&dir.0, "a.pdf", b"%PDF-1.4").is_err());
        assert_eq!(std::fs::read_dir(dir.0.join("read-local")).unwrap().count(), 1, "what could not be opened leaves nothing");
    }

    #[test]
    fn folders_are_chapters() {
        let dir = dir("folders");
        let (_, file) = kept(&dir.0, "a.zip", &archive(&[("책/10화/1.jpg", JPG), ("책/2화/2.jpg", JPG), ("책/2화/1.jpg", JPG)])).unwrap();
        assert_eq!(chapters(&file).unwrap(), [("c:책/2화".to_string(), "2화".to_string()), ("c:책/10화".to_string(), "10화".to_string())]);
        assert_eq!(chapter_pages(&file, "c:책/2화").unwrap(), ["책/2화/1.jpg", "책/2화/2.jpg"]);
    }

    #[test]
    fn a_7z_comic_becomes_a_cbz() {
        let dir = dir("cb7");
        // 2.jpg, readme.txt and 10.jpg, as bsdtar packs them.
        let body = crate::ext::crypto::decode_hex("377abcaf271c0003f04cff650f00000000000000c80000000000000025658c08ffd8ffe06a706778ffd8ffe06a706701040600030907010700070b03000101000101000101000c07010700080a01434e85548316dc8c434e85540000050311310032002e006a0070006700000072006500610064006d0065002e007400780074000000310030002e006a00700067000000141a01001157e2d0d891dd01c821ffd0d891dd01d3e8fdd0d891dd01121a01001157e2d0d891dd01c821ffd0d891dd017725fdd0d891dd01131a01001157e2d0d891dd01c821ffd0d891dd01d3e8fdd0d891dd01150e01002080b6812080b6812080b6810000").unwrap();
        let (_, file) = kept(&dir.0, "a.cb7", &body).unwrap();
        assert_eq!(pages(&file).unwrap(), ["2.jpg", "10.jpg"]);
        assert_eq!(entry(&file, "10.jpg").unwrap(), JPG);
    }

    #[test]
    fn a_book() {
        let dir = dir("epub");
        let (work, file) = kept(&dir.0, "book.epub", &sample(true)).unwrap();
        assert_eq!((work["title"].as_str(), work["author"].as_str()), (Some("시험 책"), Some("지은이")));
        assert_eq!(chapters(&file).unwrap()[0], ("e:0".to_string(), "첫 장".to_string()));
        let text = chapter_text(&file, "e:0", |path| format!("/m?{path}")).unwrap();
        assert_eq!(text.html, "<h1 data-pid=\"0\">1</h1><p data-pid=\"1\">본문</p><p class=\"novel-picture\"><img loading=\"lazy\" alt=\"\" src=\"/m?OEBPS/img/c.jpg\"></p>");
        assert!(chapter_text(&file, "e:9", |p| p).is_err() && chapter_text(&file, "x", |p| p).is_err());
        assert_eq!(svg_pictures("<svg viewBox='0 0 1 1'><image width='1' xlink:href=\"a.jpg\"/></svg>"), "<img src=\"a.jpg\">");
    }

    #[test]
    fn texts_in_their_encodings() {
        let korean = "제1화 시작\n그는 문을 열었다. 아무도 없었다.\n제2화 끝\n비가 왔다.\n";
        let japanese = "第一章　はじまり\n吾輩は猫である。名前はまだ無い。どこで生れたか頓と見当がつかぬ。\n";
        assert_eq!(decode(&encoding_rs::EUC_KR.encode(korean).0), korean);
        assert_eq!(decode(&encoding_rs::SHIFT_JIS.encode(japanese).0), japanese);
        let wide: Vec<u8> = [0xff, 0xfe].into_iter().chain(korean.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!((decode(korean.as_bytes()).as_str(), decode(&wide).as_str()), (korean, korean));

        let dir = dir("txt");
        let (_, file) = kept(&dir.0, "소설.txt", &encoding_rs::EUC_KR.encode(korean).0).unwrap();
        assert_eq!(chapters(&file).unwrap(), [("t:0".to_string(), "제1화 시작".to_string()), ("t:1".to_string(), "제2화 끝".to_string())]);
        assert_eq!(chapter_text(&file, "t:1", |p| p).unwrap().paragraphs, ["제2화 끝", "비가 왔다."]);
    }

    #[test]
    fn a_text_without_headings() {
        let long = "한 줄입니다.\n".repeat(10_000);
        let parts = split_text(&long);
        assert_eq!((parts.len(), parts[0].0.as_str()), (3, "1부분"));
        assert_eq!(parts.iter().map(|(_, b)| b.len()).sum::<usize>(), long.len());
        assert_eq!(split_text("짧다").iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), ["본문"]);
        // A list of contents first.
        let listed = split_text("1화 가\n2화 나\n1화 가\n글\n2화 나\n글\n");
        assert_eq!(listed.len(), 2);
    }
}
