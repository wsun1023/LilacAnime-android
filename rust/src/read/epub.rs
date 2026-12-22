//! An EPUB's chapters: container.xml → the package (OPF) → its spine in order, named by the table of contents (EPUB 3
//! nav or EPUB 2 NCX). Only what the reader needs: a title, an author, a cover, the chapters' HTML and their pictures.

use std::collections::HashMap;
use std::io::{Read, Seek};

const TEXT_LIMIT: u64 = 16 * 1024 * 1024;
const PICTURE_LIMIT: u64 = 32 * 1024 * 1024;

pub struct Chapter {
    pub title: String,
    /// Its file in the archive.
    pub path: String,
}

pub struct Book<R: Read + Seek> {
    zip: zip::ZipArchive<R>,
    pub title: String,
    pub author: String,
    pub description: String,
    pub cover: Option<String>,
    pub chapters: Vec<Chapter>,
}

/// `href` as seen from the file `from`, inside the archive; None when it leads out of it.
pub fn resolve(from: &str, href: &str) -> Option<String> {
    let href = href.split(['#', '?']).next().unwrap_or("");
    let href = percent_encoding::percent_decode_str(href).decode_utf8_lossy().replace('\\', "/");
    if href.is_empty() || href.contains(':') {
        return None;
    }
    let mut parts: Vec<&str> = if href.starts_with('/') { Vec::new() } else { from.split('/').collect() };
    if !href.starts_with('/') {
        parts.pop();
    }
    for part in href.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

fn entry<R: Read + Seek>(zip: &mut zip::ZipArchive<R>, path: &str, limit: u64) -> Result<Vec<u8>, String> {
    let file = zip.by_name(path).map_err(|_| format!("EPUB에 {path} 파일이 없어요."))?;
    let mut out = Vec::new();
    file.take(limit + 1).read_to_end(&mut out).map_err(|e| format!("EPUB을 읽지 못했어요: {e}"))?;
    if out.len() as u64 > limit {
        return Err("EPUB 안의 파일이 너무 커요.".into());
    }
    Ok(out)
}

fn decode(bytes: &[u8]) -> String {
    crate::ipc::subfile::decode(bytes).0
}

/// The XML of a file; a DOCTYPE is taken out, as entities it declares are never expanded.
fn without_doctype(xml: &str) -> String {
    match xml.find("<!DOCTYPE") {
        Some(start) => {
            let rest = &xml[start..];
            let end = match (rest.find('['), rest.find('>')) {
                (Some(open), Some(close)) if open < close => rest.find("]>").map(|e| e + 2),
                (_, close) => close.map(|e| e + 1),
            };
            format!("{}{}", &xml[..start], end.map(|e| &rest[e..]).unwrap_or(""))
        }
        None => xml.to_string(),
    }
}

fn collected(node: roxmltree::Node) -> String {
    node.descendants().filter(|n| n.is_text()).filter_map(|n| n.text()).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

impl<R: Read + Seek> Book<R> {
    pub fn open(source: R) -> Result<Self, String> {
        let bad = |e: roxmltree::Error| format!("EPUB 구조를 읽지 못했어요: {e}");
        let mut zip = zip::ZipArchive::new(source).map_err(|_| "EPUB 파일이 아니에요.".to_string())?;
        let container = without_doctype(&decode(&entry(&mut zip, "META-INF/container.xml", TEXT_LIMIT)?));
        let container = roxmltree::Document::parse(&container).map_err(bad)?;
        let package = container.descendants().find(|n| n.tag_name().name() == "rootfile").and_then(|n| n.attribute("full-path")).ok_or("EPUB 목차를 찾지 못했어요.")?.to_string();
        let opf_text = without_doctype(&decode(&entry(&mut zip, &package, TEXT_LIMIT)?));
        let opf = roxmltree::Document::parse(&opf_text).map_err(bad)?;
        let first = |name: &str| opf.descendants().find(|n| n.tag_name().name() == name).map(collected).unwrap_or_default();

        struct Item {
            path: String,
            kind: String,
            properties: String,
        }
        let mut items: HashMap<&str, Item> = HashMap::new();
        for node in opf.descendants().filter(|n| n.tag_name().name() == "item") {
            let (Some(id), Some(path)) = (node.attribute("id"), node.attribute("href").and_then(|h| resolve(&package, h))) else { continue };
            items.insert(id, Item { path, kind: node.attribute("media-type").unwrap_or("").into(), properties: node.attribute("properties").unwrap_or("").into() });
        }
        let spine = opf.descendants().find(|n| n.tag_name().name() == "spine");
        let order: Vec<String> = spine
            .into_iter()
            .flat_map(|s| s.children())
            .filter(|n| n.tag_name().name() == "itemref" && n.attribute("linear") != Some("no"))
            .filter_map(|n| items.get(n.attribute("idref")?))
            .filter(|i| i.kind.contains("html") || i.kind.is_empty())
            .filter(|i| !i.properties.split_whitespace().any(|p| p == "nav"))
            .map(|i| i.path.clone())
            .collect();
        if order.is_empty() {
            return Err("EPUB에 읽을 본문이 없어요.".into());
        }

        let nav = items.values().find(|i| i.properties.split_whitespace().any(|p| p == "nav")).map(|i| i.path.clone());
        let ncx = spine.and_then(|s| s.attribute("toc")).and_then(|id| items.get(id)).or_else(|| items.values().find(|i| i.kind.contains("ncx"))).map(|i| i.path.clone());
        let mut names: HashMap<String, String> = HashMap::new();
        if let Some(raw) = nav.as_ref().and_then(|p| entry(&mut zip, p, TEXT_LIMIT).ok()) {
            let page = scraper::Html::parse_document(&decode(&raw));
            let links = scraper::Selector::parse("nav a[href], a[href]").expect("a fixed selector");
            for link in page.select(&links) {
                let name = link.text().collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ");
                if let Some(path) = resolve(nav.as_deref().unwrap_or(""), link.value().attr("href").unwrap_or("")).filter(|_| !name.is_empty()) {
                    names.entry(path).or_insert(name);
                }
            }
        }
        if let Some(raw) = ncx.as_ref().filter(|_| names.is_empty()).and_then(|p| entry(&mut zip, p, TEXT_LIMIT).ok()) {
            let text = without_doctype(&decode(&raw));
            if let Ok(toc) = roxmltree::Document::parse(&text) {
                for point in toc.descendants().filter(|n| n.tag_name().name() == "navPoint") {
                    let name = point.children().find(|n| n.tag_name().name() == "navLabel").map(collected).unwrap_or_default();
                    let src = point.children().find(|n| n.tag_name().name() == "content").and_then(|n| n.attribute("src")).unwrap_or("");
                    if let Some(path) = resolve(ncx.as_deref().unwrap_or(""), src).filter(|_| !name.is_empty()) {
                        names.entry(path).or_insert(name);
                    }
                }
            }
        }

        let cover = items.values().find(|i| i.properties.split_whitespace().any(|p| p == "cover-image")).map(|i| i.path.clone()).or_else(|| {
            let id = opf.descendants().find(|n| n.tag_name().name() == "meta" && n.attribute("name") == Some("cover"))?.attribute("content")?;
            items.get(id).filter(|i| i.kind.starts_with("image/")).map(|i| i.path.clone())
        });
        let chapters = order.into_iter().enumerate().map(|(i, path)| Chapter { title: names.get(&path).cloned().unwrap_or_else(|| format!("{}장", i + 1)), path }).collect();
        let (title, author, description) = (first("title"), first("creator"), first("description"));
        Ok(Self { title, author, description, cover, chapters, zip })
    }

    /// A chapter's HTML as it is in the archive.
    pub fn html(&mut self, index: usize) -> Result<String, String> {
        let path = self.chapters.get(index).ok_or("그 장이 없어요.")?.path.clone();
        Ok(decode(&entry(&mut self.zip, &path, TEXT_LIMIT)?))
    }

    pub fn picture(&mut self, path: &str) -> Result<Vec<u8>, String> {
        entry(&mut self.zip, path, PICTURE_LIMIT)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    pub fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, body) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(body).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    pub fn sample(toc: bool) -> Vec<u8> {
        let nav = if toc { r#"<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>"# } else { "" };
        let opf = format!(
            r#"<?xml version="1.0"?><!DOCTYPE package [<!ENTITY x "boom">]><package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/"><metadata><dc:title>시험 책</dc:title><dc:creator>지은이</dc:creator><meta name="cover" content="c"/></metadata>
            <manifest>{nav}<item id="b" href="text/two%20b.xhtml" media-type="application/xhtml+xml"/><item id="a" href="text/one.xhtml" media-type="application/xhtml+xml"/><item id="c" href="img/c.jpg" media-type="image/jpeg"/><item id="n" href="toc.ncx" media-type="application/x-dtbncx+xml"/></manifest>
            <spine toc="n"><itemref idref="a"/><itemref idref="b"/></spine></package>"#
        );
        archive(&[
            ("mimetype", b"application/epub+zip"),
            ("META-INF/container.xml", br#"<container><rootfiles><rootfile full-path="OEBPS/book.opf"/></rootfiles></container>"#),
            ("OEBPS/book.opf", opf.as_bytes()),
            ("OEBPS/nav.xhtml", "<html><body><nav><ol><li><a href='text/one.xhtml#x'>첫 장</a></li></ol></nav></body></html>".as_bytes()),
            ("OEBPS/toc.ncx", "<ncx><navMap><navPoint><navLabel><text>하나</text></navLabel><content src='text/one.xhtml'/><navPoint><navLabel><text>둘</text></navLabel><content src='text/two%20b.xhtml'/></navPoint></navPoint></navMap></ncx>".as_bytes()),
            ("OEBPS/text/one.xhtml", "<html><body><h1>1</h1><p>본문<img src='../img/c.jpg'/></p></body></html>".as_bytes()),
            ("OEBPS/text/two b.xhtml", "<html><body><p>둘째 본문</p></body></html>".as_bytes()),
            ("OEBPS/img/c.jpg", b"\xff\xd8\xff\xe0jpg"),
        ])
    }

    #[test]
    fn a_book_in_its_spine_order() {
        let mut book = Book::open(Cursor::new(sample(true))).unwrap();
        assert_eq!((book.title.as_str(), book.author.as_str(), book.cover.as_deref()), ("시험 책", "지은이", Some("OEBPS/img/c.jpg")));
        assert_eq!(book.chapters.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["첫 장", "2장"]);
        assert!(book.html(1).unwrap().contains("둘째 본문") && book.html(2).is_err());
        assert_eq!(book.picture("OEBPS/img/c.jpg").unwrap().len(), 7);
        let old = Book::open(Cursor::new(sample(false))).unwrap();
        assert_eq!(old.chapters.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["하나", "둘"]);
    }

    #[test]
    fn paths_stay_inside() {
        assert_eq!(resolve("a/b/c.xhtml", "../i/x%20y.png#f").as_deref(), Some("a/i/x y.png"));
        assert_eq!(resolve("c.xhtml", "../x"), None);
        assert_eq!(resolve("a/c.xhtml", "https://x.example/a.png"), None);
        assert!(Book::open(Cursor::new(b"nothing".to_vec())).is_err());
    }
}
