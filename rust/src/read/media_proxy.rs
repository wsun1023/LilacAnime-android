//! GET /__lilac_media?k=<key>: a picture of a manga or novel for the page's <img>. The page only knows the key; the
//! address, the headers it is asked with, or the file it is in, stay here. The last 2,000 keys are kept: one that is
//! gone answers 404 and the reader asks for its pages again.

use super::local;
use crate::server::App;
use axum::body::Body;
use axum::http::{header, HeaderMap, Response, StatusCode};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const KEPT: usize = 2000;

#[derive(Clone, PartialEq, Debug)]
pub enum Source {
    /// Of an extension's site ('' for a cover without one).
    Remote { ext: String, url: String, headers: Vec<(String, String)> },
    /// A page in an archive the app keeps (a CBZ or an EPUB).
    Packed { file: PathBuf, entry: String },
    /// A downloaded page.
    File(PathBuf),
}

#[derive(Default)]
pub struct Table(Mutex<(u64, HashMap<String, (Source, u64)>)>);

impl Table {
    /// The key a source is asked by: the same one for the same source.
    pub fn put(&self, source: Source) -> String {
        let name = match &source {
            Source::Remote { ext, url, headers } => format!("r\n{ext}\n{url}\n{headers:?}"),
            Source::Packed { file, entry } => format!("p\n{}\n{entry}", file.display()),
            Source::File(file) => format!("f\n{}", file.display()),
        };
        let key = crate::ext::crypto::sha256_hex(name.as_bytes())[..32].to_string();
        let mut table = self.0.lock();
        table.0 += 1;
        let now = table.0;
        table.1.insert(key.clone(), (source, now));
        if table.1.len() > KEPT {
            if let Some(oldest) = table.1.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| k.clone()) {
                table.1.remove(&oldest);
            }
        }
        key
    }

    pub fn address(&self, source: Source) -> String {
        format!("/__lilac_media?k={}", self.put(source))
    }

    pub fn get(&self, key: &str) -> Option<Source> {
        let mut table = self.0.lock();
        table.0 += 1;
        let now = table.0;
        table.1.get_mut(key).map(|(source, at)| {
            *at = now;
            source.clone()
        })
    }
}

/// What the bytes are, by how they begin; None for what is not a picture.
pub fn picture_kind(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'B', b'M', ..] => Some("image/bmp"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        [_, _, _, _, b'f', b't', b'y', b'p', a, b, c, d, ..] if matches!(&[*a, *b, *c, *d], b"avif" | b"avis" | b"mif1") => Some("image/avif"),
        _ => {
            let start = String::from_utf8_lossy(&bytes[..bytes.len().min(500)]).trim_start_matches('\u{feff}').trim_start().to_ascii_lowercase();
            (start.starts_with("<svg") || (start.starts_with("<?xml") && start.contains("<svg"))).then_some("image/svg+xml")
        }
    }
}

/// A picture's bytes, wherever it is; Err is the status told to the page.
pub async fn load(app: &Arc<App>, source: Source) -> Result<Vec<u8>, (u16, String)> {
    let joined = |e: tokio::task::JoinError| (500, e.to_string());
    match source {
        Source::Remote { ext, url, headers } => {
            let answer = crate::ext::picture(app, &ext, &url, headers).await.map_err(|e| (502, e))?;
            if !answer.ok() {
                return Err((if answer.status == 404 { 404 } else { 502 }, format!("{} {url}", answer.status)));
            }
            Ok(answer.body)
        }
        Source::Packed { file, entry } => tokio::task::spawn_blocking(move || local::entry(&file, &entry)).await.map_err(joined)?.map_err(|e| (404, e)),
        Source::File(file) => tokio::fs::read(&file).await.map_err(|e| (404, e.to_string())),
    }
}

pub async fn serve(app: &Arc<App>, headers: &HeaderMap, query: &str) -> Response<Body> {
    let key = url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == "k").map(|(_, v)| v.into_owned()).unwrap_or_default();
    let answer = |status: u16| Response::builder().status(status).header(header::CACHE_CONTROL, "no-store").body(Body::empty()).unwrap();
    let Some(source) = app.ipc.read.media.get(&key) else { return answer(404) };
    // The same key is always the same picture.
    let tag = format!("\"{key}\"");
    if headers.get(header::IF_NONE_MATCH).is_some_and(|t| t.as_bytes() == tag.as_bytes()) {
        return Response::builder().status(StatusCode::NOT_MODIFIED).header(header::ETAG, tag).body(Body::empty()).unwrap();
    }
    let bytes = match load(app, source).await {
        Ok(bytes) => bytes,
        Err((status, error)) => {
            log::warn!("[media] {}", error.chars().take(200).collect::<String>());
            return answer(status);
        }
    };
    // A site's error page, or anything else that is no picture, is not passed on from the app's own address.
    let Some(kind) = picture_kind(&bytes) else { return answer(415) };
    Response::builder()
        .header(header::CONTENT_TYPE, kind)
        .header(header::CONTENT_LENGTH, bytes.len())
        .header(header::CACHE_CONTROL, "private, max-age=86400")
        .header(header::ETAG, tag)
        .header("X-Content-Type-Options", "nosniff")
        .header(header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; sandbox")
        .body(Body::from(bytes))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext::testing;

    #[test]
    fn the_oldest_key_goes_first() {
        let table = Table::default();
        let file = |n: usize| Source::File(PathBuf::from(format!("{n}")));
        let first = table.put(file(0));
        assert_eq!(first, table.put(file(0)));
        let second = table.put(file(1));
        for n in 2..KEPT {
            table.put(file(n));
        }
        assert!(table.get(&first).is_some());
        table.put(file(KEPT));
        assert!(table.get(&first).is_some() && table.get(&second).is_none());
        assert_eq!(table.0.lock().1.len(), KEPT);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pictures_and_nothing_else() {
        let (app, _dir) = testing::app("media");
        let site = testing::site(&app, |path, asked| match path {
            "/a.png" if asked.headers.to_ascii_lowercase().contains("referer: https://own.example/") => testing::Reply::bytes("text/plain", b"\x89PNG\r\n\x1a\nxx"),
            "/page" => testing::Reply::html("<script>alert(1)</script>"),
            "/away" => testing::Reply::redirect("http://192.168.0.1/a.png"),
            _ => testing::Reply::status(404),
        })
        .await;
        let ask = |path: &str| {
            let key = app.ipc.read.media.put(Source::Remote { ext: String::new(), url: format!("{site}{path}"), headers: vec![("referer".into(), "https://own.example/".into())] });
            let app = app.clone();
            async move { serve(&app, &HeaderMap::new(), &format!("k={key}")).await }
        };
        let answer = ask("/a.png").await;
        assert_eq!((answer.status().as_u16(), answer.headers()["content-type"].to_str().unwrap()), (200, "image/png"));
        assert_eq!(ask("/page").await.status().as_u16(), 415);
        assert_eq!(ask("/none").await.status().as_u16(), 404);
        assert_eq!(ask("/away").await.status().as_u16(), 502);
        assert_eq!(serve(&app, &HeaderMap::new(), "k=unknown").await.status().as_u16(), 404);
    }
}
