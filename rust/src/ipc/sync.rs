//! 기기 동기화 (device-sync.cjs): the connection to the owner's LilacAnime server (lilacanimeserver on Vercel). Kept
//! here, not in the page: the token stays out of the page, and the requests are not cross-origin ones. The page decides
//! what to sync (src/device-sync.js) and asks through request(). Never through the WireGuard tunnel (a server of the
//! user's own); on Android there is no tunnel for the app's own requests anyway.

use super::{js_string, truthy, Answer};
use crate::server::App;
use serde_json::{json, Map, Value};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(20);

/// An error, with the server's HTTP status when it gave one.
struct Failure {
    message: String,
    status: Option<u16>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self { message, status: None }
    }
}

fn fail<T>(message: &str) -> Result<T, Failure> {
    Err(Failure { message: message.into(), status: None })
}

/// "my-server.vercel.app", "https://my-server.vercel.app/" → https://my-server.vercel.app (http only for this device).
pub fn server_address(value: &str) -> Result<String, String> {
    let mut text = value.trim().to_string();
    if text.is_empty() {
        return Err("서버 주소를 입력하세요.".into());
    }
    let lower = text.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        let local = ["localhost", "127.0.0.1"].iter().any(|host| {
            lower.strip_prefix(host).is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
        });
        text = format!("{}://{text}", if local { "http" } else { "https" });
    }
    let url = url::Url::parse(&text).map_err(|_| "서버 주소가 올바르지 않습니다.".to_string())?;
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if url.scheme() == "http" && host != "localhost" && host != "127.0.0.1" {
        return Err("서버 주소는 https://로 시작해야 합니다.".into());
    }
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("서버 주소가 올바르지 않습니다.".into());
    }
    Ok(url.origin().ascii_serialization())
}

/// What went wrong, said so the owner can act on it. The LilacAnime server answers {error: "..."}; Vercel itself (no
/// such function, a function that crashed) answers {error: {code, message}}.
pub fn server_error(data: &Value, status: u16) -> String {
    if let Some(error) = data.get("error").and_then(Value::as_str) {
        return error.to_string();
    }
    let error = data.get("error").unwrap_or(&Value::Null);
    let text = |v: Option<&Value>| v.filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
    // Vercel's Deployment Protection: a deployment's own address (…-<hash>-<team>.vercel.app) asks for a Vercel login.
    let said = format!("{} {}", text(data.get("message")), text(error.get("message"))).to_ascii_lowercase();
    if data.get("protection").is_some_and(truthy) || said.contains("protected by vercel") || said.contains("protected deployment") {
        return "Vercel 보호 기능이 이 주소를 막고 있습니다. Vercel 프로젝트의 Domains에 있는 고정 주소(Production)를 넣거나, Settings > Deployment Protection에서 Vercel Authentication을 끄세요.".into();
    }
    let code = text(error.get("code"));
    if code == "NOT_FOUND" || status == 404 {
        return "이 주소에 LilacAnime 서버가 없습니다. Vercel에 배포한 주소가 맞는지, 배포가 끝났는지 확인하세요.".into();
    }
    if ["FUNCTION_INVOCATION", "INTERNAL", "DEPLOYMENT"].iter().any(|word| code.contains(word)) || status >= 500 {
        let what = if code.is_empty() { format!("HTTP {status}") } else { code };
        return format!("서버가 요청을 처리하지 못했습니다 ({what}). Vercel 프로젝트의 Logs에서 오류를 확인하세요.");
    }
    let message = text(error.get("message"));
    if message.is_empty() {
        format!("서버 오류 (HTTP {status})")
    } else {
        format!("서버 오류: {message}")
    }
}

fn file(app: &App) -> std::path::PathBuf {
    app.config.user_data.join("device-sync.json")
}

fn load(app: &App) -> Map<String, Value> {
    std::fs::read(file(app))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// Saved as device-sync.cjs did (JSON indented by one space).
fn save(app: &App, config: &Map<String, Value>) -> Result<(), String> {
    let path = file(app);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut out = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(b" "));
    serde::Serialize::serialize(&Value::Object(config.clone()), &mut serializer).map_err(|e| e.to_string())?;
    std::fs::write(path, out).map_err(|e| e.to_string())
}

fn status_of(config: &Map<String, Value>) -> Value {
    let server = config.get("server").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
    let connected = !server.is_empty() && config.get("token").is_some_and(truthy);
    json!({ "server": server, "connected": connected })
}

pub fn status(app: &App) -> Answer {
    let _guard = app.ipc.sync.lock().unwrap();
    Ok(status_of(&load(app)))
}

async fn call(app: &App, server: &str, pathname: &str, method: &str, body: Option<&Value>, token: Option<&str>) -> Result<Value, Failure> {
    let method = if method == "POST" { reqwest::Method::POST } else { reqwest::Method::GET };
    let mut request = app.web.request(method, format!("{server}{pathname}")).timeout(TIMEOUT).header("Accept", "application/json");
    if let Some(body) = body {
        request = request.header("Content-Type", "application/json").body(body.to_string());
    }
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) if error.is_timeout() => return fail("서버가 응답하지 않습니다."),
        Err(_) => return fail("서버에 연결하지 못했습니다. 주소와 인터넷 연결을 확인하세요."),
    };
    let status = response.status().as_u16();
    let ok = response.status().is_success();
    let data: Value = match response.bytes().await {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or(Value::Null), // not JSON: not a LilacAnime server
        Err(error) if error.is_timeout() => return fail("서버가 응답하지 않습니다."),
        Err(_) => Value::Null,
    };
    if !ok {
        return Err(Failure { message: server_error(&data, status), status: Some(status) });
    }
    if !truthy(&data) {
        return fail("LilacAnime 서버가 아닌 것 같습니다. 주소를 확인하세요.");
    }
    Ok(data)
}

/// Checks that the address is a LilacAnime server set up to work, signs in and keeps the token.
pub async fn connect(app: &App, address: Option<&Value>, password: Option<&Value>) -> Answer {
    let address = address.filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
    let server = server_address(&address)?;
    let state = call(app, &server, "/api/status", "GET", None, None).await.map_err(|f| f.message)?;
    if state.get("app").and_then(Value::as_str) != Some("lilacanime-server") {
        return Err("LilacAnime 서버가 아닌 것 같습니다. 주소를 확인하세요.".into());
    }
    if !state.get("ready").is_some_and(truthy) {
        let problems = state.get("problems").and_then(Value::as_array).map(|list| list.iter().map(|p| js_string(Some(p))).collect::<Vec<_>>().join(" ")).unwrap_or_default();
        return Err(format!("서버 설정이 끝나지 않았습니다. {problems}"));
    }
    let password = password.filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
    if password.is_empty() {
        return Err("비밀번호를 입력하세요.".into());
    }
    let login = call(app, &server, "/api/login", "POST", Some(&json!({ "password": password })), None).await.map_err(|f| f.message)?;
    // Another server: what was synced with the old one says nothing about this one (the page starts over).
    let mut config = Map::new();
    config.insert("server".into(), Value::String(server));
    if let Some(token) = login.get("token").filter(|t| !t.is_null()) {
        config.insert("token".into(), token.clone());
    }
    let _guard = app.ipc.sync.lock().unwrap();
    save(app, &config)?;
    Ok(status_of(&config))
}

fn disconnect_locked(app: &App) -> Result<Value, String> {
    let server = load(app).get("server").filter(|v| truthy(v)).cloned().unwrap_or(Value::String(String::new()));
    let mut config = Map::new();
    config.insert("server".into(), server);
    save(app, &config)?;
    Ok(status_of(&config))
}

pub fn disconnect(app: &App) -> Answer {
    let _guard = app.ipc.sync.lock().unwrap();
    disconnect_locked(app)
}

fn sync_path(pathname: &str) -> bool {
    match pathname.strip_prefix("/api/sync") {
        Some("") => true,
        Some(rest) => rest.strip_prefix("?since=").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    }
}

/// The page's sync requests. A token the server no longer takes (the password was changed) signs this device out.
pub async fn request(app: &App, method: Option<&Value>, pathname: Option<&Value>, body: Option<&Value>) -> Answer {
    let method = method.filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
    let pathname = pathname.filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
    if !["GET", "POST"].contains(&method.as_str()) || !sync_path(&pathname) {
        return Err("지원하지 않는 요청입니다.".into());
    }
    let config = {
        let _guard = app.ipc.sync.lock().unwrap();
        load(app)
    };
    let server = config.get("server").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let token = config.get("token").filter(|t| truthy(t)).map(|t| js_string(Some(t)));
    let (Some(server), Some(token)) = (server, token) else {
        return Err("기기 동기화가 연결되어 있지 않습니다.".into());
    };
    let body = body.filter(|b| truthy(b));
    match call(app, &server, &pathname, &method, body, Some(&token)).await {
        Ok(data) => Ok(data),
        Err(failure) => {
            if failure.status == Some(401) {
                let _guard = app.ipc.sync.lock().unwrap();
                let _ = disconnect_locked(app);
            }
            Err(failure.message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(server_address("my-server.vercel.app").unwrap(), "https://my-server.vercel.app");
        assert_eq!(server_address(" https://my-server.vercel.app/api/x ").unwrap(), "https://my-server.vercel.app");
        assert_eq!(server_address("localhost:3000").unwrap(), "http://localhost:3000");
        assert_eq!(server_address("127.0.0.1").unwrap(), "http://127.0.0.1");
        assert_eq!(server_address("http://example.com").unwrap_err(), "서버 주소는 https://로 시작해야 합니다.");
        assert_eq!(server_address("").unwrap_err(), "서버 주소를 입력하세요.");
        assert_eq!(server_address("https://").unwrap_err(), "서버 주소가 올바르지 않습니다.");
    }

    #[test]
    fn errors() {
        assert_eq!(server_error(&json!({ "error": "비밀번호가 틀렸습니다." }), 401), "비밀번호가 틀렸습니다.");
        assert!(server_error(&json!({ "error": { "code": "NOT_FOUND" } }), 404).starts_with("이 주소에 LilacAnime 서버가 없습니다"));
        assert!(server_error(&Value::Null, 404).starts_with("이 주소에 LilacAnime 서버가 없습니다"));
        assert!(server_error(&json!({ "error": { "code": "FUNCTION_INVOCATION_FAILED" } }), 500).contains("(FUNCTION_INVOCATION_FAILED)"));
        assert!(server_error(&Value::Null, 502).contains("(HTTP 502)"));
        assert!(server_error(&json!({ "message": "This page is Protected by Vercel" }), 401).starts_with("Vercel 보호 기능"));
        assert_eq!(server_error(&json!({ "error": { "message": "bad" } }), 400), "서버 오류: bad");
        assert_eq!(server_error(&Value::Null, 400), "서버 오류 (HTTP 400)");
    }

    #[test]
    fn sync_paths() {
        assert!(sync_path("/api/sync"));
        assert!(sync_path("/api/sync?since=123"));
        assert!(!sync_path("/api/sync?since="));
        assert!(!sync_path("/api/sync?since=1&x=2"));
        assert!(!sync_path("/api/login"));
    }
}
