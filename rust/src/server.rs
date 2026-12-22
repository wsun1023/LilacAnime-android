//! The app server the page is loaded from (android-boot.cjs' server, in Rust): http://127.0.0.1:38917, or one of the
//! next ports when it is taken (the page's localStorage belongs to its port, so the port stays the same).

use crate::bridge::Bridge;
use crate::files::{self, serve_file};
use crate::stream::StreamProxy;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{Method, Response, StatusCode};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::path::{Component, Path, PathBuf};
use parking_lot::Mutex;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::broadcast;

const APP_PORTS: [u16; 6] = [38917, 38918, 38919, 38920, 38921, 0];
/// The largest request body read (a screenshot's PNG as a data URL is the largest the page sends).
const BODY_LIMIT: usize = 64 * 1024 * 1024;
pub const TOKEN_HEADER: &str = "x-lilac-token";
pub const TOKEN_COOKIE: &str = "lilac_auth";

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    /// The extracted frontend folder: src/ (the page & vendor libs), preload-android.js, android-*.css/js.
    pub root: PathBuf,
    pub user_data: PathBuf,
    pub downloads: PathBuf,
    #[serde(default)]
    pub temp: Option<PathBuf>,
    /// The Kotlin NativeBridgeServer, http://127.0.0.1:<port> ('' when there is none, as on a PC).
    #[serde(default)]
    pub bridge: String,
    #[serde(default)]
    pub version: String,
    /// The ports tried, in order (APP_PORTS when not given).
    #[serde(default)]
    pub ports: Option<Vec<u16>>,
    /// Tell the Kotlin side to load the page once the server listens (false on a PC).
    #[serde(default = "yes")]
    pub announce: bool,
    /// Per-process authentication token shared with Kotlin; empty disables auth (PC testing).
    #[serde(default)]
    pub token: String,
    /// Base64-encoded 256-bit key unwrapped from Android Keystore for API key encryption at rest.
    #[serde(default)]
    pub secret_key: String,
    /// Debug builds: log every IPC call (channel, time, outcome) to logcat as LilacRust.
    #[serde(default)]
    pub debug_log: bool,
}

fn yes() -> bool {
    true
}

pub struct App {
    pub config: Config,
    pub port: u16,
    pub bridge: Bridge,
    pub events: broadcast::Sender<String>,
    pub streams: StreamProxy,
    /// In-app local DPI bypass proxy (Option A: toggled by user, no VPN).
    pub dpi: Arc<crate::dpi_proxy::DpiProxy>,
    /// For the sites and services the ported channels ask (routes through DPI proxy when enabled; reqwest keeps its connections for reuse).
    pub web: reqwest::Client,
    soc: tokio::sync::OnceCell<Value>,
    storage_lock: Mutex<()>,
    secret: Option<[u8; 32]>,
    pub ipc: crate::ipc::State,
}

impl App {
    pub fn seal_secret(&self, plaintext: &str) -> String {
        crate::secret::seal(self.secret.as_ref(), plaintext)
    }

    pub fn unseal_secret(&self, stored: &str) -> (String, bool) {
        crate::secret::unseal(self.secret.as_ref(), stored)
    }
    /// An event to the page (main.cjs' webContents.send).
    pub fn send(&self, channel: &str, value: &Value) {
        // file:// addresses become /__lilac_fs/ ones, as in IPC answers: the page (http origin) cannot load file://.
        let mut value = value.clone();
        files::rewrite_file_urls(&mut value, self.port);
        let _ = self.events.send(event_frame(channel, &value));
    }

    /// Attaches the local auth token when `url` targets this server on loopback.
    pub fn local_auth(&self, req: reqwest::RequestBuilder, url: &str) -> reqwest::RequestBuilder {
        self.local_token().apply(req, url)
    }

    /// The token and port, for code that has no App at hand (downloads).
    pub fn local_token(&self) -> LocalToken {
        LocalToken { port: self.port, token: self.config.token.clone() }
    }

    #[cfg(test)]
    pub(crate) fn test_app(port: u16, dir: PathBuf) -> Arc<Self> {
        let local = local_client();
        let dpi = crate::dpi_proxy::DpiProxy::load(&dir);
        let web = web_client_with_dpi(dpi.clone());
        let bridge = Bridge::new(String::new(), local.clone(), String::new());
        Arc::new(Self {
            config: Config { root: dir.clone(), user_data: dir.clone(), downloads: dir, temp: None, bridge: String::new(), version: "0.0.8".into(), ports: None, announce: false, token: String::new(), secret_key: String::new(), debug_log: false },
            port,
            bridge: bridge.clone(),
            events: broadcast::channel(16).0,
            streams: StreamProxy::new(crate::stream::client_with_dpi(dpi.clone())),
            dpi,
            web,
            soc: tokio::sync::OnceCell::new(),
            storage_lock: Mutex::new(()),
            secret: None,
            ipc: crate::ipc::State::default(),
        })
    }
}

/// The app server's token for internal requests: sent only to this server on loopback, never to another host.
#[derive(Clone, Default)]
pub struct LocalToken {
    port: u16,
    token: String,
}

impl LocalToken {
    pub fn apply(&self, req: reqwest::RequestBuilder, url: &str) -> reqwest::RequestBuilder {
        if !self.token.is_empty() && targets_app(self.port, url) {
            req.header(TOKEN_HEADER, &self.token)
        } else {
            req
        }
    }
}

/// Whether `url` is this app server (127.0.0.1 or localhost on its port).
fn targets_app(port: u16, url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| matches!(parsed.host_str(), Some("127.0.0.1" | "localhost")) && parsed.port_or_known_default() == Some(port))
}

pub struct Started {
    pub port: u16,
}

static STARTED: OnceLock<Result<u16, String>> = OnceLock::new();

fn bind(ports: &[u16]) -> Result<std::net::TcpListener, String> {
    let mut last = String::from("no port");
    for port in ports {
        match std::net::TcpListener::bind(("127.0.0.1", *port)) {
            Ok(listener) => return Ok(listener),
            Err(error) => last = error.to_string(),
        }
    }
    Err(format!("서버 시작 실패: {last}"))
}

pub fn local_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().expect("http client")
}

pub fn web_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .expect("http client")
}

pub fn web_client_with_dpi(dpi: Arc<crate::dpi_proxy::DpiProxy>) -> reqwest::Client {
    reqwest::Client::builder()
        .proxy(crate::dpi_proxy::reqwest_proxy(dpi))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .expect("http client")
}

/// Starts the server on a thread of its own (once per process).
pub fn start(config: Config) -> Result<Started, String> {
    if config.debug_log {
        log::set_max_level(log::LevelFilter::Debug);
        log::debug!("debug logging on (version {}, root {})", config.version, config.root.display());
    }
    let result = STARTED.get_or_init(|| {
        let ports = config.ports.clone().unwrap_or_else(|| APP_PORTS.to_vec());
        let listener = bind(&ports)?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        std::thread::Builder::new()
            .name("LilacRustServer".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .thread_name("lilac-rust")
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                runtime.block_on(serve(config, listener, port));
            })
            .map_err(|e| e.to_string())?;
        Ok(port)
    });
    result.clone().map(|port| Started { port })
}

async fn serve(config: Config, listener: std::net::TcpListener, port: u16) {
    for dir in [&config.user_data, &config.downloads] {
        let _ = std::fs::create_dir_all(dir);
    }
    let local = local_client();
    let dpi = crate::dpi_proxy::DpiProxy::load(&config.user_data);
    crate::dpi_proxy::register_global(dpi.clone());
    let dpi_port = match dpi.sync_listener().await {
        Ok(p) => p,
        Err(err) => {
            log::warn!("[dpi] failed to start on boot: {err}");
            0
        }
    };
    let web = web_client_with_dpi(dpi.clone());
    let bridge = Bridge::new(config.bridge.clone(), local.clone(), config.token.clone());
    let secret = crate::secret::decode_key(&config.secret_key);
    let app = Arc::new(App {
        port,
        bridge: bridge.clone(),
        events: broadcast::channel(1024).0,
        streams: StreamProxy::new(crate::stream::client_with_dpi(dpi.clone())),
        dpi,
        web,
        soc: tokio::sync::OnceCell::new(),
        storage_lock: Mutex::new(()),
        secret,
        ipc: crate::ipc::State::default(),
        config,
    });
    {
        let weak = Arc::downgrade(&app);
        app.dpi.set_change_listener(Arc::new(move |status| {
            if let Some(app) = weak.upgrade() {
                app.send("dpi:changed", &status);
            }
        }));
    }
    let listener = match tokio::net::TcpListener::from_std(listener) {
        Ok(listener) => listener,
        Err(error) => {
            log::error!("App server failed: {error}");
            bridge.call("/error", serde_json::json!({ "message": format!("서버 시작 실패: {error}") })).await;
            return;
        }
    };
    log::info!("App HTTP server listening on http://127.0.0.1:{port}");
    if app.config.announce {
        bridge.send("/ready", serde_json::json!({ "port": port, "url": format!("http://127.0.0.1:{port}/index.html"), "dpiProxyPort": dpi_port }));
    }
    crate::ipc::subtitles::clean_later(app.clone());
    crate::ipc::downloads::start(&app);
    crate::read::start(&app);
    crate::ipc::update::start(&app);
    let router = axum::Router::new().fallback(handle).with_state(app);
    if let Err(error) = axum::serve(listener, router).await {
        log::error!("App server stopped: {error}");
    }
}

fn cors_json(status: StatusCode, body: String) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("Content-Type", "application/json; charset=utf-8")
        .body(Body::from(body))
        .unwrap()
}

/// Who sent a request the server refused, for the log (no token or cookie value is printed).
fn request_source(headers: &axum::http::HeaderMap) -> String {
    let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("-");
    format!(
        "origin={} site={} mode={} dest={} cookie={} ua={}",
        get("origin"),
        get("sec-fetch-site"),
        get("sec-fetch-mode"),
        get("sec-fetch-dest"),
        headers.contains_key(axum::http::header::COOKIE),
        get("user-agent").chars().take(80).collect::<String>()
    )
}

fn needs_auth(path: &str) -> bool {
    if path.starts_with("/__flix/") {
        return true;
    }
    path.starts_with("/__lilac_")
        && !matches!(
            path,
            "/__lilac_preload.js"
                | "/__lilac_android.css"
                | "/__lilac_snapdragon.js"
                | "/__lilac_gestures.js"
                | "/__lilac_native_player.js"
        )
}

pub(crate) fn authorized(token: &str, headers: &axum::http::HeaderMap) -> bool {
    if token.is_empty() {
        return true;
    }
    if header_authorized(token, headers) {
        return true;
    }
    let prefix = format!("{TOKEN_COOKIE}=");
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|raw| raw.split(';'))
        .filter_map(|part| part.trim().strip_prefix(prefix.as_str()))
        .any(|val| ct_eq(val.as_bytes(), token.as_bytes()))
}

/// Whether two byte strings are equal, in a time that depends only on their lengths (not on where they differ).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

/// The token in the x-lilac-token header: only the app's own code (Rust, Kotlin) sends it. A page on another origin
/// cannot (a custom header needs a CORS preflight, which this server never allows), so it is valid whatever the
/// request's Origin says (internal requests may carry a site's Origin for the stream they read).
fn header_authorized(token: &str, headers: &axum::http::HeaderMap) -> bool {
    !token.is_empty()
        && headers
            .get(TOKEN_HEADER)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|val| ct_eq(val.as_bytes(), token.as_bytes()))
}

fn cross_site(port: u16, headers: &axum::http::HeaderMap) -> bool {
    if let Some(origin) = headers.get(axum::http::header::ORIGIN) {
        let expected = format!("http://127.0.0.1:{port}");
        if origin.to_str().ok() != Some(expected.as_str()) {
            return true;
        }
    }
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if sfs.eq_ignore_ascii_case("cross-site") {
            return true;
        }
    }
    false
}

pub(crate) fn ech_allowed(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else { return false };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) else { return false };
    let host = host.trim_end_matches('.');
    ["ohli24.com", "linkani.tv", "reanime.cz"]
        .iter()
        .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
}

fn status_only(status: StatusCode) -> Response<Body> {
    Response::builder().status(status).body(Body::empty()).unwrap()
}

/// `rel` under `base`, or None when it would leave it.
fn inside(base: &Path, rel: &str) -> Option<PathBuf> {
    let rel = Path::new(rel);
    if rel.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir)) {
        return None;
    }
    Some(base.join(rel))
}

async fn handle(State(app): State<Arc<App>>, request: Request) -> Response<Body> {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let headers = request.headers().clone();
    let path = percent_encoding::percent_decode_str(uri.path()).decode_utf8_lossy().into_owned();
    let raw_path = uri.path().to_string();
    let query = uri.query().unwrap_or("").to_string();
    let root = app.config.root.clone();

    if method == Method::OPTIONS {
        return status_only(StatusCode::NO_CONTENT);
    }

    if needs_auth(&path) && !header_authorized(&app.config.token, &headers) {
        if cross_site(app.port, &headers) {
            log::warn!("[auth] denied {method} {path} (cross-site; {})", request_source(&headers));
            return status_only(StatusCode::FORBIDDEN);
        }
        if !authorized(&app.config.token, &headers) {
            log::warn!("[auth] denied {method} {path} (no token; {})", request_source(&headers));
            return status_only(StatusCode::UNAUTHORIZED);
        }
    }

    let body = || async { axum::body::to_bytes(request.into_body(), BODY_LIMIT).await.unwrap_or_default() };

    match path.as_str() {
        "/__lilac_preload.js" => return serve_file(&headers, &root.join("preload-android.js").to_string_lossy()).await,
        "/__lilac_android.css" => return serve_file(&headers, &root.join("android-mobile.css").to_string_lossy()).await,
        "/__lilac_snapdragon.js" => return serve_file(&headers, &root.join("android-snapdragon-video.js").to_string_lossy()).await,
        "/__lilac_gestures.js" => return serve_file(&headers, &root.join("android-player-gestures.js").to_string_lossy()).await,
        "/__lilac_native_player.js" => return serve_file(&headers, &root.join("android-native-player.js").to_string_lossy()).await,
        "/__lilac_storage.js" => {
            return Response::builder()
                .header("Content-Type", "text/javascript; charset=utf-8")
                .header("Cache-Control", "no-store")
                .body(Body::from(storage_script(&app)))
                .unwrap();
        }
        "/__lilac_storage" if method == Method::POST => {
            let raw = body().await;
            return match write_storage_copy(&app, &raw) {
                Ok(()) => status_only(StatusCode::NO_CONTENT),
                Err(error) => {
                    log::warn!("storage copy: {error}");
                    status_only(StatusCode::BAD_REQUEST)
                }
            };
        }
        "/__lilac_device" if method == Method::POST => return device(&app, &body().await).await,
        "/__lilac_events" => return events(&app),
        "/__lilac_wv_event" if method == Method::POST => {
            // Hidden WebView events (Kotlin → the page resolver and Miruro), in the order they come.
            let raw = body().await;
            if !crate::ipc::play::page::webview_event(&app, &raw) {
                crate::ipc::sites::miruro::webview_event(&app, &raw);
            }
            return cors_json(StatusCode::OK, "{\"ok\":true}".into());
        }
        "/__lilac_cast_event" if method == Method::POST => {
            crate::cast_gateway::native_event(&app, &body().await);
            return status_only(StatusCode::NO_CONTENT);
        }
        "/__lilac_file" => {
            let file = url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == "path").map(|(_, v)| v.into_owned()).unwrap_or_default();
            if !std::path::Path::new(&file).is_file() {
                return status_only(StatusCode::NOT_FOUND);
            }
            if !files::allowed_file(&app, &file) {
                log::warn!("[auth] denied {method} {path} (file)");
                return status_only(StatusCode::FORBIDDEN);
            }
            return serve_file(&headers, &file).await;
        }
        "/__lilac_media" => return crate::read::media_proxy::serve(&app, &headers, &query).await,
        "/__lilac_stream" => return app.streams.handle(&method, &headers, &query, app.port).await,
        "/__lilac_ech" => return ech_proxy(&app, &headers, &query).await,
        "/" | "/index.html" => return index_html(&app).await,
        _ => {}
    }

    if raw_path.starts_with("/__flix/") {
        return crate::ipc::play::flix::handle(&app, &method, &headers, &raw_path, &query).await;
    }
    if let Some(rest) = raw_path.strip_prefix("/__lilac_fs/") {
        let file = files::local_fs_path(rest);
        if !std::path::Path::new(&file).is_file() {
            return status_only(StatusCode::NOT_FOUND);
        }
        if !files::allowed_file(&app, &file) {
            log::warn!("[auth] denied {method} {path} (fs)");
            return status_only(StatusCode::FORBIDDEN);
        }
        return serve_file(&headers, &file).await;
    }
    if let Some(channel) = path.strip_prefix("/__lilac_ipc/") {
        if method == Method::POST {
            let channel = channel.to_string();
            if !app.config.debug_log {
                return ipc(&app, &channel, body().await).await;
            }
            let started = std::time::Instant::now();
            let raw = body().await;
            let size = raw.len();
            let response = ipc(&app, &channel, raw).await;
            log::debug!("[ipc] {channel} ({size} B in) {} ms", started.elapsed().as_millis());
            return response;
        }
    }
    match inside(&root.join("src"), path.trim_start_matches('/')) {
        Some(file) => {
            let mut response = serve_file(&headers, &file.to_string_lossy()).await;
            // Linked by index.html with the version it has now (version_assets): kept without asking again. Any other
            // address of it (a stale version, none) keeps the default, asked about each time.
            let asked = url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == "v").map(|(_, v)| v.into_owned());
            if response.status().is_success() && asked.is_some() && asked == files::asset_version(&file) {
                response.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static(files::VERSIONED_CACHE));
            }
            response
        }
        None => Response::builder().status(StatusCode::NOT_FOUND).body(Body::from("Not found")).unwrap(),
    }
}

// --- IPC ---------------------------------------------------------------------------------------------------------

/// The channels whose answers carry a stream the player plays: its address is made one through the stream proxy.
const STREAM_CHANNELS: [&str; 3] = ["provider:resolve", "linkkf:resolve", "provider:prepare"];

async fn ipc(app: &Arc<App>, channel: &str, raw: Bytes) -> Response<Body> {
    let args: Vec<Value> = if raw.is_empty() {
        Vec::new()
    } else {
        match serde_json::from_slice::<Value>(&raw) {
            Ok(Value::Array(items)) => items,
            Ok(_) => Vec::new(),
            Err(error) => return cors_json(StatusCode::OK, serde_json::json!({ "ok": false, "error": error.to_string() }).to_string()),
        }
    };

    // The player's headers are those of the episode it plays: set again as it resolves.
    if channel == "provider:resolve" || channel == "linkkf:resolve" {
        app.streams.headers.lock().set_player(None);
    }
    let call_result = futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(crate::ipc::call(app, channel, &args))).await;
    let answer = match call_result {
        Ok(Some(answer)) => answer,
        Ok(None) => {
            // Every channel the page uses is answered above (the Node backend is gone).
            return cors_json(StatusCode::OK, serde_json::json!({ "ok": false, "error": format!("지원하지 않는 기능입니다 ({channel}).") }).to_string());
        }
        Err(payload) => {
            let reason = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic");
            log::error!("[panic] IPC {channel}: {reason}");
            return cors_json(StatusCode::OK, serde_json::json!({ "ok": false, "error": format!("내부 오류가 발생했습니다 ({channel}).") }).to_string());
        }
    };
    match answer {
        Ok(mut result) => {
            if STREAM_CHANNELS.contains(&channel) {
                stream_answer(app, channel, &args, &mut result);
            }
            files::rewrite_file_urls(&mut result, app.port);
            cors_json(StatusCode::OK, serde_json::json!({ "ok": true, "result": result }).to_string())
        }
        Err(error) => {
            if app.config.debug_log {
                log::warn!("[ipc] {channel} failed: {error}");
            }
            cors_json(StatusCode::OK, serde_json::json!({ "ok": false, "error": error }).to_string())
        }
    }
}

fn player_provider(episode: Option<&Value>) -> bool {
    matches!(episode.and_then(|e| e.get("provider")).and_then(Value::as_str), Some("miruro") | Some("ohli24"))
}

/// A resolved stream: the player's headers noted (provider:resolve), and its address wrapped with its headers and
/// Referer (android-boot.cjs, step 7).
fn stream_answer(app: &App, channel: &str, args: &[Value], result: &mut Value) {
    if channel == "provider:resolve" && player_provider(args.first()) {
        let headers = result.get("headers").and_then(Value::as_object).cloned();
        app.streams.headers.lock().set_player(headers);
    }
    let Some(object) = result.as_object_mut() else { return };
    let Some(url) = object.get("url").and_then(Value::as_str).filter(|u| !u.is_empty()).map(str::to_string) else { return };
    log::debug!("[play] {channel} -> {url}");
    let mut headers: Map<String, Value> = object.get("headers").and_then(Value::as_object).cloned().unwrap_or_default();
    if let Some(referer) = object.get("referer").and_then(Value::as_str).filter(|r| !r.is_empty()) {
        if !headers.contains_key("Referer") && !headers.contains_key("referer") {
            headers.insert("Referer".into(), Value::String(referer.to_string()));
        }
    }
    let wrapped = app.streams.wrap_url(&url, headers, app.port);
    object.insert("originalUrl".into(), Value::String(url));
    object.insert("url".into(), Value::String(wrapped));
}

// --- The page ----------------------------------------------------------------------------------------------------

async fn device_soc(app: &App) -> Value {
    app.soc
        .get_or_init(|| async {
            match app.bridge.call("/device/soc", serde_json::json!({})).await {
                Some(value) if value.get("error").is_none() => value,
                _ => Value::Null,
            }
        })
        .await
        .clone()
}

fn script_json(value: &Value) -> String {
    value.to_string().replace('<', "\\u003c")
}

/// Patches `src/index.html` with Android scripts/styles and returns `(html, missing_markers)`.
pub(crate) fn patch_index_html(mut html: String, soc: &str) -> (String, Vec<&'static str>) {
    let mut missing = Vec::new();
    // The Content-Security-Policy, to allow the local server, blobs, media and the inline preload.
    if let Some(start) = html.to_ascii_lowercase().find("<meta http-equiv=\"content-security-policy\"") {
        if let Some(len) = html[start..].find('>') {
            html.replace_range(start..start + len + 1, "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'self' http://127.0.0.1:*; img-src 'self' https: http: data: blob:; media-src 'self' https: http: file: blob:; connect-src 'self' https: http: file: blob: data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval' blob:; worker-src 'self' blob:; font-src 'self' http://127.0.0.1:* file: data: blob:\">");
        } else {
            missing.push("content-security-policy-close");
        }
    } else {
        missing.push("content-security-policy");
    }
    let mut replace_once = |html: &mut String, from: &'static str, to: &str| {
        if let Some(at) = html.find(from) {
            html.replace_range(at..at + from.len(), to);
        } else {
            log::warn!("[index_html] injection marker not found: {from}");
            missing.push(from);
        }
    };
    replace_once(
        &mut html,
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\" />",
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0, maximum-scale=1.0, user-scalable=no, viewport-fit=cover\" />\n  <script src=\"/__lilac_storage.js\"></script>\n  <script src=\"/__lilac_preload.js\"></script>",
    );
    replace_once(&mut html, "</head>", "  <link rel=\"stylesheet\" href=\"/__lilac_android.css\" />\n</head>");
    // The phone's chip, for the Snapdragon picture path (after anime4k.js, before player.js).
    replace_once(
        &mut html,
        "<script src=\"anime4k.js\"></script>",
        &format!("<script src=\"anime4k.js\"></script>\n  <script>window.__lilacSoc={soc};</script>\n  <script src=\"/__lilac_snapdragon.js\"></script>"),
    );
    replace_once(&mut html, "</body>", "  <script src=\"/__lilac_gestures.js\"></script>\n  <script src=\"/__lilac_native_player.js\"></script>\n</body>");
    (html, missing)
}

/// The page's own files linked from index.html (src="app.js", href="styles.css") get their version in the address
/// (app.js?v=…). The WebView then keeps them from one start to the next without asking the server about each of the
/// ~35 files (the src/ route sends a long cache time for a current version); an updated file has a new address. Only
/// plain relative paths to files that exist are touched: not /__lilac_… addresses, other sites, data: or #ids.
fn version_assets(html: &str, src_dir: &Path) -> String {
    static LINK: OnceLock<regex::Regex> = OnceLock::new();
    let link = LINK.get_or_init(|| regex::Regex::new(r#"\b(src|href)="([A-Za-z0-9_][A-Za-z0-9_./-]*)""#).unwrap());
    link.replace_all(html, |caps: &regex::Captures| {
        let (attr, rel) = (&caps[1], &caps[2]);
        match inside(src_dir, rel).and_then(|file| files::asset_version(&file)) {
            Some(version) => format!("{attr}=\"{rel}?v={version}\""),
            None => caps[0].to_string(),
        }
    })
    .into_owned()
}

/// src/index.html with the Android parts put in (android-boot.cjs, step 8).
async fn index_html(app: &App) -> Response<Body> {
    let html = match tokio::fs::read_to_string(app.config.root.join("src").join("index.html")).await {
        Ok(html) => html,
        Err(error) => return Response::builder().status(StatusCode::INTERNAL_SERVER_ERROR).body(Body::from(error.to_string())).unwrap(),
    };
    let soc = script_json(&device_soc(app).await);
    let (html, missing) = patch_index_html(html, &soc);
    let html = version_assets(&html, &app.config.root.join("src"));
    if !missing.is_empty() {
        log::warn!("[index_html] missing markers: {:?}", missing);
    }
    Response::builder()
        .header("Content-Type", "text/html; charset=utf-8")
        .header("Cache-Control", "no-cache")
        .body(Body::from(html))
        .unwrap()
}

/// Local ECH proxy for MainActivity's WebView shouldInterceptRequest (blocked site images/assets).
async fn ech_proxy(app: &App, req_headers: &axum::http::HeaderMap, query: &str) -> Response<Body> {
    let target = url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == "url").map(|(_, v)| v.into_owned()).unwrap_or_default();
    if !(target.starts_with("http://") || target.starts_with("https://")) {
        return status_only(StatusCode::BAD_REQUEST);
    }
    if !ech_allowed(&target) {
        log::warn!("[auth] denied ECH {target}");
        return status_only(StatusCode::FORBIDDEN);
    }
    let mut hdrs: Vec<(String, String)> = Vec::new();
    for (k, v) in req_headers {
        let name = k.as_str();
        if name.eq_ignore_ascii_case("host") || name.eq_ignore_ascii_case("accept-encoding") || name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("connection") {
            continue;
        }
        if let Ok(val) = v.to_str() {
            if !val.is_empty() {
                hdrs.push((name.to_string(), val.to_string()));
            }
        }
    }
    let hdr_refs: Vec<(&str, String)> = hdrs.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    if let Some(resp) = crate::ech::fetch(&app.web, "GET", &target, &hdr_refs, None).await {
        let ct = resp.headers.get("content-type").cloned().unwrap_or_else(|| "application/octet-stream".into());
        return Response::builder()
            .status(StatusCode::from_u16(resp.status).unwrap_or(StatusCode::OK))
            .header("Content-Type", ct)
            .body(Body::from(resp.body))
            .unwrap();
    }
    let mut req = app.web.get(&target);
    for (k, v) in &hdrs {
        req = req.header(k.as_str(), v.as_str());
    }
    match tokio::time::timeout(Duration::from_secs(20), req.send()).await {
        Ok(Ok(resp)) => {
            let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::OK);
            let ct = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("application/octet-stream").to_string();
            let body = resp.bytes().await.unwrap_or_default();
            Response::builder()
                .status(status)
                .header("Content-Type", ct)
                .body(Body::from(body))
                .unwrap()
        }
        _ => status_only(StatusCode::BAD_GATEWAY),
    }
}

async fn device(app: &App, raw: &[u8]) -> Response<Body> {
    let body: Value = if raw.is_empty() { Value::Object(Map::new()) } else { serde_json::from_slice(raw).unwrap_or(Value::Null) };
    let endpoint = match body.get("action").and_then(Value::as_str).unwrap_or("") {
        "brightness" => "/window/brightness",
        "volume" => "/window/volume",
        "keep-screen-on" => "/window/keep-screen-on",
        "reader" => "/window/reader",
        _ => {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .header("Content-Type", "application/json")
                .body(Body::from("{\"ok\":false,\"error\":\"Invalid action\"}"))
                .unwrap();
        }
    };
    let payload = body.get("payload").cloned().filter(|p| !p.is_null()).unwrap_or_else(|| Value::Object(Map::new()));
    let answer = app.bridge.call(endpoint, payload).await.filter(|v| !v.is_null()).unwrap_or_else(|| serde_json::json!({ "ok": true }));
    Response::builder()
        .header("Content-Type", "application/json; charset=utf-8")
        .body(Body::from(answer.to_string()))
        .unwrap()
}

/// The page's event stream.
fn events(app: &App) -> Response<Body> {
    let rx = app.events.subscribe();
    let first = futures_util::stream::once(async { Ok::<Bytes, std::io::Error>(Bytes::from_static(b": connected\n\n")) });
    let rest = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match tokio::time::timeout(Duration::from_secs(25), rx.recv()).await {
                Ok(Ok(frame)) => return Some((Ok::<Bytes, std::io::Error>(Bytes::from(frame)), rx)),
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => return None,
                // A comment now and then keeps the connection open.
                Err(_) => return Some((Ok(Bytes::from_static(b": ping\n\n")), rx)),
            }
        }
    });
    use futures_util::StreamExt;
    Response::builder()
        .header("Content-Type", "text/event-stream; charset=utf-8")
        .header("Cache-Control", "no-cache")
        .header("Connection", "keep-alive")
        .body(Body::from_stream(first.chain(rest)))
        .unwrap()
}

// --- The page's localStorage, kept on disk too (android-boot.cjs) ------------------------------------------------
// localStorage belongs to the page's origin, http://127.0.0.1:<port>: a different port is a different, empty storage.
// The page copies its storage here after each change; a page that opens with an older storage than this copy (another
// port, cleared WebView data) takes the copy back first.

fn storage_file(app: &App) -> PathBuf {
    app.config.user_data.join("webview-storage.json")
}

fn valid_storage(value: &Value) -> bool {
    value.get("rev").and_then(Value::as_f64).is_some_and(f64::is_finite) && value.get("items").is_some_and(Value::is_object)
}

fn read_storage_copy(app: &App) -> Value {
    std::fs::read(storage_file(app))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .filter(valid_storage)
        .unwrap_or(Value::Null)
}

fn write_storage_copy(app: &App, raw: &[u8]) -> Result<(), String> {
    let saved: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    if !valid_storage(&saved) {
        return Err("bad storage copy".into());
    }
    let _guard = app.storage_lock.lock();
    let current = read_storage_copy(app);
    let rev = |v: &Value| v.get("rev").and_then(Value::as_f64).unwrap_or(f64::MIN);
    if !current.is_null() && rev(&current) > rev(&saved) {
        return Ok(()); // a late write from before
    }
    let file = storage_file(app);
    let out = serde_json::json!({ "rev": saved["rev"], "items": saved["items"] });
    crate::files::write_atomic(&file, out.to_string()).map_err(|e| e.to_string())
}

/// Runs first in the page, before anything reads localStorage.
fn storage_script(app: &App) -> String {
    let saved = script_json(&read_storage_copy(app));
    STORAGE_SCRIPT.replace("__SAVED__", &saved)
}

const STORAGE_SCRIPT: &str = r#"(() => {
  const MARK = '__lilacStorageRev', saved = __SAVED__, store = window.localStorage;
  const own = { setItem: Storage.prototype.setItem, removeItem: Storage.prototype.removeItem, clear: Storage.prototype.clear };
  try {
    const here = Number(store.getItem(MARK)) || 0;
    if (saved && saved.rev > here) {
      own.clear.call(store);
      for (const [key, value] of Object.entries(saved.items)) own.setItem.call(store, key, String(value));
      own.setItem.call(store, MARK, String(saved.rev));
    }
  } catch (error) { console.warn('storage restore', error); }
  let timer = null;
  const save = () => {
    clearTimeout(timer); timer = null;
    try {
      const rev = Math.max(Date.now(), (Number(store.getItem(MARK)) || 0) + 1), items = {};
      own.setItem.call(store, MARK, String(rev));
      for (let i = 0; i < store.length; i++) { const key = store.key(i); if (key !== MARK) items[key] = store.getItem(key); }
      const body = JSON.stringify({ rev, items });
      if (!(body.length < 60000 && navigator.sendBeacon && navigator.sendBeacon('/__lilac_storage', new Blob([body], { type: 'text/plain' }))))
        fetch('/__lilac_storage', { method: 'POST', body }).catch(() => {});
    } catch (error) { console.warn('storage save', error); }
  };
  const changed = function () { if (this === store && !timer) timer = setTimeout(save, 2000); };
  for (const name of Object.keys(own)) Storage.prototype[name] = function (...args) { const out = own[name].apply(this, args); changed.call(this); return out; };
  const flush = () => { if (timer) save(); };
  document.addEventListener('visibilitychange', () => { if (document.hidden) flush(); });
  window.addEventListener('pagehide', flush);
})();"#;

/// An event for the page, as main.cjs' webContents.send(channel, value).
pub fn event_frame(channel: &str, value: &Value) -> String {
    format!("data: {}\n\n", serde_json::json!({ "channel": channel, "value": value }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ct_eq_compares_whole_strings() {
        assert!(ct_eq(b"abc123", b"abc123"));
        assert!(ct_eq(b"", b""));
        assert!(!ct_eq(b"abc123", b"abc124"));
        assert!(!ct_eq(b"abc123", b"xbc123"));
        assert!(!ct_eq(b"abc", b"abc123"));
    }

    #[test]
    fn token_in_a_later_cookie_header() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(axum::http::header::COOKIE, format!("a=1; {TOKEN_COOKIE}=wrong").parse().unwrap());
        assert!(!authorized("secret", &headers));
        headers.append(axum::http::header::COOKIE, format!("b=2; {TOKEN_COOKIE}=secret").parse().unwrap());
        assert!(authorized("secret", &headers));
    }
    use axum::http::{HeaderMap, HeaderValue};

    #[test]
    fn auth_token_and_cookie() {
        let mut h = HeaderMap::new();
        assert!(!authorized("secret", &h));
        assert!(authorized("", &h));

        h.insert(TOKEN_HEADER, HeaderValue::from_static("secret"));
        assert!(authorized("secret", &h));

        h.insert(TOKEN_HEADER, HeaderValue::from_static("wrong"));
        assert!(!authorized("secret", &h));

        let mut h_cookie = HeaderMap::new();
        h_cookie.insert("cookie", HeaderValue::from_static("a=b; lilac_auth=secret"));
        assert!(authorized("secret", &h_cookie));

        h_cookie.insert("cookie", HeaderValue::from_static("a=b; lilac_auth=wrong"));
        assert!(!authorized("secret", &h_cookie));
    }

    #[test]
    fn auth_required_paths() {
        assert!(needs_auth("/__lilac_ipc/x"));
        assert!(needs_auth("/__lilac_storage.js"));
        assert!(needs_auth("/__lilac_fs/a"));
        assert!(!needs_auth("/__lilac_preload.js"));
        assert!(needs_auth("/__lilac_stream"));
        assert!(!needs_auth("/index.html"));
        assert!(needs_auth("/__flix/a"));
    }

    #[test]
    fn local_token_stays_local() {
        let local = LocalToken { port: 38917, token: "secret".into() };
        let sent = |url: &str| local.apply(reqwest::Client::new().get(url), url).build().unwrap().headers().get(TOKEN_HEADER).is_some();
        assert!(sent("http://127.0.0.1:38917/__flix/a/b"));
        assert!(sent("http://localhost:38917/__lilac_stream?url=x"));
        assert!(!sent("http://127.0.0.1:38918/__flix/a/b"));
        assert!(!sent("https://cdn.example/__flix/a/b"));
        assert!(!sent("http://127.0.0.1.evil.example:38917/x"));
        assert!(!LocalToken::default().apply(reqwest::Client::new().get("http://127.0.0.1:0/x"), "http://127.0.0.1:0/x").build().unwrap().headers().contains_key(TOKEN_HEADER));
    }

    #[test]
    fn token_header_passes_with_site_origin() {
        let mut internal = HeaderMap::new();
        internal.insert(TOKEN_HEADER, HeaderValue::from_static("secret"));
        internal.insert("origin", HeaderValue::from_static("https://vidtube.site"));
        assert!(header_authorized("secret", &internal));
        assert!(!header_authorized("", &internal));
        let mut wrong = internal.clone();
        wrong.insert(TOKEN_HEADER, HeaderValue::from_static("guess"));
        assert!(!header_authorized("secret", &wrong));
        // A cookie alone from another site stays refused by cross_site().
        let mut page = HeaderMap::new();
        page.insert("origin", HeaderValue::from_static("https://evil.example"));
        page.insert("cookie", HeaderValue::from_static("lilac_auth=secret"));
        assert!(!header_authorized("secret", &page) && cross_site(38917, &page));
    }

    #[test]
    fn cross_site_check() {
        let h_empty = HeaderMap::new();
        assert!(!cross_site(38917, &h_empty));

        let mut h_same = HeaderMap::new();
        h_same.insert("origin", HeaderValue::from_static("http://127.0.0.1:38917"));
        h_same.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        assert!(!cross_site(38917, &h_same));

        let mut h_other = HeaderMap::new();
        h_other.insert("origin", HeaderValue::from_static("https://evil.com"));
        assert!(cross_site(38917, &h_other));

        let mut h_null = HeaderMap::new();
        h_null.insert("origin", HeaderValue::from_static("null"));
        assert!(cross_site(38917, &h_null));

        let mut h_sfs = HeaderMap::new();
        h_sfs.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(cross_site(38917, &h_sfs));
    }

    #[test]
    fn ech_host_allowlist() {
        assert!(ech_allowed("https://img.ohli24.com/a.jpg"));
        assert!(ech_allowed("https://ohli24.com/a.jpg"));
        assert!(ech_allowed("https://linkani.tv/x"));
        assert!(ech_allowed("https://cdn.reanime.cz/p.png"));
        assert!(!ech_allowed("https://evil.com"));
        assert!(!ech_allowed("https://ohli24.com.evil.com"));
        assert!(!ech_allowed("file:///x"));
    }

    #[test]
    fn index_html_markers_present() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("app/src/main/assets/nodejs-project/src/index.html");
        let raw = std::fs::read_to_string(&path).expect("read index.html");
        let (patched, missing) = patch_index_html(raw, "null");
        assert!(missing.is_empty(), "missing index.html markers: {missing:?}");
        assert!(patched.contains("/__lilac_storage.js"));
        assert!(patched.contains("/__lilac_preload.js"));
        assert!(patched.contains("/__lilac_snapdragon.js"));
        assert!(patched.contains("/__lilac_gestures.js"));
        assert!(patched.contains("/__lilac_native_player.js"));
    }

    #[test]
    fn page_files_linked_with_their_version() {
        let dir = std::env::temp_dir().join(format!("lilac-version-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("vendor"));
        std::fs::write(dir.join("app.js"), b"1").unwrap();
        std::fs::write(dir.join("vendor/hls.min.js"), b"2").unwrap();
        let html = r##"<link rel="stylesheet" href="missing.css" /><script src="app.js"></script><script src="vendor/hls.min.js"></script><script src="/__lilac_preload.js"></script><a href="https://example.com/app.js"></a><a href="#app.js"></a><img src="data:image/png;base64,AA">"##;
        let out = version_assets(html, &dir);
        let app = files::asset_version(&dir.join("app.js")).unwrap();
        assert!(out.contains(&format!("src=\"app.js?v={app}\"")), "{out}");
        assert!(out.contains("src=\"vendor/hls.min.js?v="), "{out}");
        for kept in ["href=\"missing.css\"", "src=\"/__lilac_preload.js\"", "href=\"https://example.com/app.js\"", "href=\"#app.js\"", "src=\"data:image/png;base64,AA\""] {
            assert!(out.contains(kept), "{kept} changed: {out}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_index_links_every_script_and_style_with_a_version() {
        let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("app/src/main/assets/nodejs-project/src");
        let (patched, _) = patch_index_html(std::fs::read_to_string(src.join("index.html")).unwrap(), "null");
        let out = version_assets(&patched, &src);
        let tags = regex::Regex::new(r#"<script[^>]*\ssrc="([^"]+)"|<link rel="stylesheet" href="([^"]+)""#).unwrap();
        for caps in tags.captures_iter(&out) {
            let link = caps.get(1).or(caps.get(2)).unwrap().as_str();
            assert!(link.starts_with("/__lilac_") || link.contains("?v="), "{link} has no version");
        }
    }
}
