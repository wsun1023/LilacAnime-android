//! GET /__lilac_media?k=<key>: a picture of a manga or novel for the page's <img>. The page only knows the key; the
//! address, the headers it is asked with, or the file it is in, stay here. The last 2,000 keys are kept: one that is
//! gone answers 404 and the reader asks for its pages again. Recently served or prefetched pictures are kept in a
//! bounded in-memory LRU cache (48 MB) with in-flight deduplication and lookahead prefetching so manga pages appear
//! without waiting on the browser's per-origin connection cap.

use super::local;
use crate::server::App;
use axum::body::{Body, Bytes};
use axum::http::{header, HeaderMap, Response, StatusCode};
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{watch, Semaphore};

const KEPT: usize = 2000;
const CACHE_BYTES: usize = 48 * 1024 * 1024;
const MAX_CACHED_ITEM: usize = 12 * 1024 * 1024;
const PREFETCH_INITIAL: usize = 6;
const PREFETCH_AHEAD: usize = 6;
const PREFETCH_PARALLEL: usize = 6;
const MAX_SEQUENCES: usize = 4;

type FetchResult = Result<(Bytes, &'static str), (u16, String)>;

#[derive(Clone, PartialEq, Debug)]
pub enum Source {
    /// Of an extension's site ('' for a cover without one).
    Remote { ext: String, url: String, headers: Vec<(String, String)> },
    /// A page in an archive the app keeps (a CBZ or an EPUB).
    Packed { file: PathBuf, entry: String },
    /// A downloaded page.
    File(PathBuf),
}

struct Cached {
    bytes: Bytes,
    kind: &'static str,
    at: u64,
}

#[derive(Default)]
struct Cache {
    tick: u64,
    total_bytes: usize,
    entries: HashMap<String, Cached>,
}

impl Cache {
    fn get(&mut self, key: &str) -> Option<(Bytes, &'static str)> {
        self.tick += 1;
        let now = self.tick;
        self.entries.get_mut(key).map(|entry| {
            entry.at = now;
            (entry.bytes.clone(), entry.kind)
        })
    }

    fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    fn put(&mut self, key: String, bytes: Bytes, kind: &'static str) {
        let len = bytes.len();
        if len == 0 || len > MAX_CACHED_ITEM {
            return;
        }
        self.tick += 1;
        let now = self.tick;
        if let Some(old) = self.entries.insert(key, Cached { bytes, kind, at: now }) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes.len());
        }
        self.total_bytes += len;
        while self.total_bytes > CACHE_BYTES && self.entries.len() > 1 {
            let Some(oldest) = self.entries.iter().min_by_key(|(_, e)| e.at).map(|(k, _)| k.clone()) else { break };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes.len());
            }
        }
    }
}

pub struct Table {
    sources: Mutex<(u64, HashMap<String, (Source, u64)>)>,
    cache: Mutex<Cache>,
    inflight: Mutex<HashMap<String, watch::Receiver<Option<FetchResult>>>>,
    sequences: Mutex<VecDeque<Vec<String>>>,
    prefetch_gate: Arc<Semaphore>,
}

impl Default for Table {
    fn default() -> Self {
        Self {
            sources: Mutex::default(),
            cache: Mutex::default(),
            inflight: Mutex::default(),
            sequences: Mutex::default(),
            prefetch_gate: Arc::new(Semaphore::new(PREFETCH_PARALLEL)),
        }
    }
}

impl Table {
    /// The key a source is asked by: the same one for the same source.
    pub fn put(&self, source: Source) -> String {
        let name = match &source {
            Source::Remote { ext, url, headers } => format!("r\n{ext}\n{url}\n{headers:?}"),
            Source::Packed { file, entry } => format!("p\n{}\n{entry}", file.display()),
            Source::File(file) => format!("f\n{}", file.display()),
        };
        let key = crate::ext::crypto::sha256_hex(name.as_bytes())[..32].to_string();
        let mut table = self.sources.lock();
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
        let mut table = self.sources.lock();
        table.0 += 1;
        let now = table.0;
        table.1.get_mut(key).map(|(source, at)| {
            *at = now;
            source.clone()
        })
    }

    /// Registers a chapter's ordered page keys for lookahead prefetching and warms up the first few pages.
    pub fn register_sequence(&self, app: &Arc<App>, keys: Vec<String>) {
        if keys.is_empty() {
            return;
        }
        let initial: Vec<String> = keys.iter().take(PREFETCH_INITIAL).cloned().collect();
        {
            let mut seqs = self.sequences.lock();
            seqs.retain(|s| s != &keys);
            seqs.push_back(keys);
            while seqs.len() > MAX_SEQUENCES {
                seqs.pop_front();
            }
        }
        self.prefetch_keys(app, &initial);
    }

    fn next_keys(&self, key: &str, count: usize) -> Vec<String> {
        let seqs = self.sequences.lock();
        for seq in seqs.iter().rev() {
            if let Some(pos) = seq.iter().position(|k| k == key) {
                let end = (pos + 1 + count).min(seq.len());
                return seq[pos + 1..end].to_vec();
            }
        }
        Vec::new()
    }

    /// Non-blocking background prefetch: fills available prefetch permits without queuing a backlog.
    fn prefetch_keys(&self, app: &Arc<App>, keys: &[String]) {
        for key in keys {
            if self.cache.lock().contains(key) {
                continue;
            }
            let Some(source) = self.get(key) else { continue };
            // Local downloaded files already read in ~1ms; keep background bandwidth for remote/packed sources.
            if matches!(source, Source::File(_)) {
                continue;
            }
            let Ok(permit) = self.prefetch_gate.clone().try_acquire_owned() else { break };
            let mut inflight = self.inflight.lock();
            if inflight.contains_key(key) {
                continue;
            }
            let (tx, rx) = watch::channel(None);
            inflight.insert(key.clone(), rx);
            drop(inflight);
            let (app2, key2) = (app.clone(), key.clone());
            tokio::spawn(async move {
                let _permit = permit;
                run_fetch(&app2, key2, source, tx).await;
            });
        }
    }
}

async fn run_fetch(app: &Arc<App>, key: String, source: Source, tx: watch::Sender<Option<FetchResult>>) {
    let result = match load(app, source).await {
        Ok(raw) => match picture_kind(&raw) {
            Some(kind) => {
                let bytes = Bytes::from(raw);
                app.ipc.read.media.cache.lock().put(key.clone(), bytes.clone(), kind);
                Ok((bytes, kind))
            }
            None => Err((415, "not a picture".into())),
        },
        Err(err) => Err(err),
    };
    app.ipc.read.media.inflight.lock().remove(&key);
    let _ = tx.send(Some(result));
}

async fn fetch_or_join(app: &Arc<App>, key: &str, source: Source) -> FetchResult {
    let table = &app.ipc.read.media;
    if let Some(hit) = table.cache.lock().get(key) {
        return Ok(hit);
    }
    let mut rx = {
        let mut inflight = table.inflight.lock();
        if let Some(existing) = inflight.get(key) {
            existing.clone()
        } else {
            let (tx, rx) = watch::channel(None);
            inflight.insert(key.to_string(), rx.clone());
            let (app2, key2) = (app.clone(), key.to_string());
            tokio::spawn(async move {
                run_fetch(&app2, key2, source, tx).await;
            });
            rx
        }
    };
    loop {
        if let Some(result) = rx.borrow().clone() {
            return result;
        }
        if rx.changed().await.is_err() {
            return Err((502, "fetch cancelled".into()));
        }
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
    // Kick off lookahead prefetch for the following pages in this chapter right away.
    let ahead = app.ipc.read.media.next_keys(&key, PREFETCH_AHEAD);
    if !ahead.is_empty() {
        app.ipc.read.media.prefetch_keys(app, &ahead);
    }
    // The same key is always the same picture.
    let tag = format!("\"{key}\"");
    if headers.get(header::IF_NONE_MATCH).is_some_and(|t| t.as_bytes() == tag.as_bytes()) {
        return Response::builder().status(StatusCode::NOT_MODIFIED).header(header::ETAG, tag).body(Body::empty()).unwrap();
    }
    let (bytes, kind) = match fetch_or_join(app, &key, source).await {
        Ok(hit) => hit,
        Err((status, error)) => {
            if status != 415 {
                log::warn!("[media] {}", error.chars().take(200).collect::<String>());
            }
            return answer(status);
        }
    };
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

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
        assert_eq!(table.sources.lock().1.len(), KEPT);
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

    #[tokio::test(flavor = "multi_thread")]
    async fn cached_deduped_and_prefetched() {
        let (app, _dir) = testing::app("media-cache");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits2 = hits.clone();
        let site = testing::site(&app, move |path, _| {
            hits2.fetch_add(1, Ordering::Relaxed);
            match path {
                "/1.png" | "/2.png" | "/3.png" => testing::Reply::bytes("image/png", b"\x89PNG\r\n\x1a\nbody").after(80),
                _ => testing::Reply::status(404),
            }
        })
        .await;
        let keys: Vec<String> = (1..=3).map(|i| app.ipc.read.media.put(Source::Remote { ext: String::new(), url: format!("{site}/{i}.png"), headers: Vec::new() })).collect();
        let headers = HeaderMap::new();
        let q0 = format!("k={}", keys[0]);
        // Concurrent requests for the same key only fetch once, and a later call serves from RAM cache.
        let (a, b) = tokio::join!(serve(&app, &headers, &q0), serve(&app, &headers, &q0));
        assert_eq!((a.status().as_u16(), b.status().as_u16()), (200, 200));
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        assert_eq!(serve(&app, &headers, &q0).await.status().as_u16(), 200);
        assert_eq!(hits.load(Ordering::Relaxed), 1);

        // Registering a chapter sequence warms up the remaining pages in the background.
        app.ipc.read.media.register_sequence(&app, keys.clone());
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(app.ipc.read.media.cache.lock().contains(&keys[1]));
        assert!(app.ipc.read.media.cache.lock().contains(&keys[2]));
        assert_eq!(hits.load(Ordering::Relaxed), 3);
    }
}
