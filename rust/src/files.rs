//! Local files to the page, with Range (android-boot.cjs' serveLocalFile), and the file:// ↔ /__lilac_fs/ addresses.

use axum::body::Body;
use axum::http::{HeaderMap, Response, StatusCode};
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde_json::Value;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

pub fn mime_for(path: &str) -> &'static str {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" | "cjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "wasm" => "application/wasm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "ts" => "video/mp2t",
        "m3u8" => "application/vnd.apple.mpegurl",
        "vtt" => "text/vtt; charset=utf-8",
        "srt" | "ass" | "ssa" | "smi" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn plain(status: StatusCode, text: &str) -> Response<Body> {
    Response::builder().status(status).body(Body::from(text.to_string())).unwrap()
}

/// Checks whether `path` resolves inside any of `roots` (symlinks and `..` resolved).
pub(crate) fn allowed_in(path: &str, roots: &[PathBuf]) -> bool {
    let Ok(file) = Path::new(path).canonicalize() else {
        return false;
    };
    roots.iter().filter_map(|r| r.canonicalize().ok()).any(|root| file.starts_with(root))
}

/// Local files readable via /__lilac_file and /__lilac_fs/: app directories, current download root, and shared storage.
pub fn allowed_file(app: &crate::server::App, path: &str) -> bool {
    let mut roots = vec![app.config.root.clone(), app.config.user_data.clone(), app.config.downloads.clone()];
    if let Some(temp) = &app.config.temp {
        roots.push(temp.clone());
        if let Some(cache_dir) = temp.parent() {
            roots.push(cache_dir.to_path_buf());
        }
    }
    if let Some(dl_root) = crate::ipc::downloads::current_root(app) {
        roots.push(PathBuf::from(dl_root));
    }
    roots.push(PathBuf::from("/storage"));
    roots.push(PathBuf::from("/sdcard"));
    // System fonts: the default ASS subtitle font (ipc::files::default_font) is read from these.
    roots.extend(["/system/fonts", "/product/fonts", "/vendor/fonts"].map(PathBuf::from));
    allowed_in(path, &roots)
}

/// `bytes=a-b` of a file `total` long: Some(Ok((start, end))), Some(Err(())) when it cannot be served (416), None when
/// the header is not one this reads (the whole file is sent, as Node did).
fn parse_range(range: &str, total: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = range.strip_prefix("bytes=")?;
    let (a, b) = spec.split_once('-')?;
    if !a.chars().all(|c| c.is_ascii_digit()) || !b.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let start = if a.is_empty() { 0 } else { a.parse::<u64>().ok()? };
    let end = if b.is_empty() { total.saturating_sub(1) } else { b.parse::<u64>().ok()?.min(total.saturating_sub(1)) };
    if start >= total || start > end {
        return Some(Err(()));
    }
    Some(Ok((start, end)))
}

/// A file's validator: its size and the time it was last written. The page's files are copied out of the APK again
/// when the app is updated (AssetExtractor), which gives them a new time, so the tag changes whenever they can have.
fn file_etag(meta: &std::fs::Metadata) -> Option<String> {
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(format!("\"{:x}-{:x}\"", meta.len(), modified.as_nanos()))
}

/// The version a page file is linked with (index.html's src="app.js?v=…"): its tag without the quotes, so it changes
/// whenever the file can have.
pub fn asset_version(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok().filter(|meta| meta.is_file())?;
    file_etag(&meta).map(|tag| tag.trim_matches('"').to_string())
}

/// For an address linked with its version: kept for a year without asking, as a new version is a new address.
pub const VERSIONED_CACHE: &str = "public, max-age=31536000, immutable";

/// Whether an If-None-Match header names this tag (a list of tags, weak ones included, or *).
fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if_none_match.split(',').map(str::trim).any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag)
}

pub async fn serve_file(headers: &HeaderMap, path: &str) -> Response<Body> {
    let meta = match tokio::fs::metadata(path).await {
        Ok(meta) => meta,
        Err(_) => return plain(StatusCode::NOT_FOUND, "Not found"),
    };
    if !meta.is_file() {
        return plain(StatusCode::NOT_FOUND, "Not a file");
    }
    let total = meta.len();
    let etag = file_etag(&meta);
    // The WebView keeps what it was sent (no-cache: kept, but asked about each time). A copy still current is answered
    // with 304 and no body, so the app's scripts and styles are not sent again on every start and their compiled code
    // cache stays valid. Ranges (video) go on as before.
    if let (Some(etag), Some(asked)) = (&etag, headers.get("if-none-match").and_then(|v| v.to_str().ok())) {
        if !headers.contains_key("range") && etag_matches(asked, etag) {
            return Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header("ETag", etag.as_str())
                .header("Cache-Control", "no-cache")
                .body(Body::empty())
                .unwrap();
        }
    }
    let mut file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(error) => return plain(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    };
    let mut builder = Response::builder()
        .header("Content-Type", mime_for(path))
        .header("Accept-Ranges", "bytes")
        .header("Cache-Control", "no-cache");
    if let Some(etag) = &etag {
        builder = builder.header("ETag", etag.as_str());
    }
    if let Some(range) = headers.get("range").and_then(|v| v.to_str().ok()) {
        match parse_range(range, total) {
            Some(Ok((start, end))) => {
                if let Err(error) = file.seek(SeekFrom::Start(start)).await {
                    return plain(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
                }
                let length = end - start + 1;
                return builder
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header("Content-Range", format!("bytes {start}-{end}/{total}"))
                    .header("Content-Length", length.to_string())
                    .body(Body::from_stream(ReaderStream::with_capacity(file.take(length), 256 * 1024)))
                    .unwrap();
            }
            Some(Err(())) => {
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header("Content-Range", format!("bytes */{total}"))
                    .body(Body::empty())
                    .unwrap();
            }
            None => {}
        }
    }
    builder
        .status(StatusCode::OK)
        .header("Content-Length", total.to_string())
        .body(Body::from_stream(ReaderStream::with_capacity(file, 256 * 1024)))
        .unwrap()
}

/// Characters encodeURIComponent leaves as they are.
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

pub fn encode_component(text: &str) -> String {
    utf8_percent_encode(text, URI_COMPONENT).to_string()
}

/// http://127.0.0.1:<port>/__lilac_fs/<each path segment encoded> (android-boot.cjs' toLocalFsUrl).
pub fn local_fs_url(path: &str, port: u16) -> String {
    let normalized = path.replace('\\', "/");
    let encoded: Vec<String> = normalized.split('/').map(encode_component).collect();
    format!("http://127.0.0.1:{port}/__lilac_fs/{}", encoded.join("/").trim_start_matches('/'))
}

/// The path of a /__lilac_fs/ address's rest.
pub fn local_fs_path(rest: &str) -> String {
    let path: Vec<String> = rest.split('/').map(|seg| percent_decode_str(seg).decode_utf8_lossy().into_owned()).collect();
    let path = path.join("/");
    if cfg!(windows) || path.starts_with('/') {
        path
    } else {
        format!("/{path}")
    }
}

/// file:///a/b%20c → /a/b c (None when it is not a file address).
pub fn file_url_path(value: &str) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    url.to_file_path().ok().map(|p| p.to_string_lossy().into_owned())
}

pub fn file_url(path: &str) -> String {
    url::Url::from_file_path(path).map(|u| u.to_string()).unwrap_or_else(|_| format!("file://{path}"))
}

/// Writes `bytes` to `<path>.tmp` in the same folder and renames it over `path` so a crash mid-write cannot leave a
/// truncated file behind. Creates missing parent directories first.
pub fn write_atomic(path: &Path, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".{}.{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let tmp = PathBuf::from(tmp);
    if let Err(err) = std::fs::write(&tmp, bytes.as_ref()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Every file:// string in an IPC answer, made a /__lilac_fs/ address the page can read (android-boot.cjs'
/// rewriteFileUrls).
pub fn rewrite_file_urls(value: &mut Value, port: u16) {
    match value {
        Value::String(text) if text.starts_with("file://") => {
            if let Some(path) = file_url_path(text) {
                *text = local_fs_url(&path, port);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| rewrite_file_urls(item, port)),
        Value::Object(map) => map.values_mut().for_each(|item| rewrite_file_urls(item, port)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 10), Some(Ok((0, 9))));
        assert_eq!(parse_range("bytes=2-4", 10), Some(Ok((2, 4))));
        assert_eq!(parse_range("bytes=5-100", 10), Some(Ok((5, 9))));
        assert_eq!(parse_range("bytes=10-", 10), Some(Err(())));
        assert_eq!(parse_range("bytes=-5", 10), Some(Ok((0, 5))));
        assert_eq!(parse_range("items=1-2", 10), None);
    }

    #[test]
    fn etag_lists() {
        assert!(etag_matches("\"a-1\"", "\"a-1\""));
        assert!(etag_matches("\"b-2\", W/\"a-1\"", "\"a-1\""));
        assert!(etag_matches("*", "\"a-1\""));
        assert!(!etag_matches("\"a-2\"", "\"a-1\""));
        assert!(!etag_matches("", "\"a-1\""));
    }

    #[tokio::test]
    async fn unchanged_file_answers_not_modified() {
        let dir = std::env::temp_dir().join(format!("lilac-etag-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("app.js");
        std::fs::write(&file, b"console.log(1)").unwrap();
        let path = file.to_string_lossy().to_string();

        let first = serve_file(&HeaderMap::new(), &path).await;
        assert_eq!(first.status(), StatusCode::OK);
        let etag = first.headers().get("etag").expect("etag").to_str().unwrap().to_string();

        let mut asked = HeaderMap::new();
        asked.insert("if-none-match", etag.parse().unwrap());
        let again = serve_file(&asked, &path).await;
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(again.headers().get("etag").unwrap().to_str().unwrap(), etag);

        // A range is always sent (the video element asks for its parts with the tag it has).
        asked.insert("range", "bytes=0-3".parse().unwrap());
        assert_eq!(serve_file(&asked, &path).await.status(), StatusCode::PARTIAL_CONTENT);

        // Written again (a longer file): a new tag, so the old one is sent in full.
        std::fs::write(&file, b"console.log(12)").unwrap();
        asked.remove("range");
        assert_eq!(serve_file(&asked, &path).await.status(), StatusCode::OK);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fs_urls() {
        assert_eq!(local_fs_url("/data/a b/자막.vtt", 38917), "http://127.0.0.1:38917/__lilac_fs/data/a%20b/%EC%9E%90%EB%A7%89.vtt");
        let rest = "data/a%20b/%EC%9E%90%EB%A7%89.vtt";
        let path = local_fs_path(rest);
        assert!(path.ends_with("data/a b/자막.vtt"));
    }

    #[test]
    fn file_path_restrictions() {
        let base = std::env::temp_dir().join(format!("lilac-files-test-{}", std::process::id()));
        let allowed_dir = base.join("allowed");
        let outside_dir = base.join("outside");
        let _ = std::fs::create_dir_all(&allowed_dir);
        let _ = std::fs::create_dir_all(&outside_dir);
        let good = allowed_dir.join("ep1.mp4");
        let bad = outside_dir.join("secret.json");
        let _ = std::fs::write(&good, b"ok");
        let _ = std::fs::write(&bad, b"no");

        let roots = vec![allowed_dir.clone()];
        assert!(allowed_in(&good.to_string_lossy(), &roots));
        assert!(!allowed_in(&bad.to_string_lossy(), &roots));
        let traversal = allowed_dir.join("..").join("outside").join("secret.json");
        assert!(!allowed_in(&traversal.to_string_lossy(), &roots));
        assert!(!allowed_in(&allowed_dir.join("missing.mp4").to_string_lossy(), &roots));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn write_atomic_replaces_whole_file() {
        let base = std::env::temp_dir().join(format!("lilac-atomic-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let target = base.join("nested").join("data.json");
        let tmp = base.join("nested").join("data.json.tmp");

        write_atomic(&target, b"{\"v\":1}").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"{\"v\":1}");
        assert!(!tmp.exists());

        write_atomic(&target, b"{\"v\":2,\"extra\":true}").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"{\"v\":2,\"extra\":true}");
        assert!(!tmp.exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}
