//! HTTP for the reading extensions, their repositories and the pictures they point at. Only http(s) to public addresses:
//! redirects are followed here, one at a time, and every hop is looked at again (`allowed`); names are checked as they
//! resolve (stream::PublicResolver, or the DPI proxy's own check when it is on). An https request that cannot connect is
//! tried once more over ECH (ech.rs). The app's own token and cookies are never part of these requests.

use crate::server::App;
use crate::stream::{blocked_host, PublicResolver};
use futures_util::StreamExt;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;

/// How long a host whose direct connection failed (while Rust ECH reached it) goes to ECH first.
const ECH_FIRST_FOR: Duration = Duration::from_secs(10 * 60);

pub const TEXT_LIMIT: usize = 16 * 1024 * 1024;
pub const IMAGE_LIMIT: usize = 32 * 1024 * 1024;
pub const MAX_REDIRECTS: usize = 10;
pub const USER_AGENT: &str = crate::ipc::subfile::ANDROID_WEBVIEW_UA;

/// The answer's marker for a Cloudflare challenge: the page offers "브라우저에서 인증" for the address after it.
pub const CHALLENGE: &str = "CLOUDFLARE_CHALLENGE ";

#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    pub max_redirects: usize,
    pub follow: bool,
    pub limit: usize,
}

impl Request {
    pub fn get(url: &str) -> Self {
        Self { method: "GET".into(), url: url.into(), headers: Vec::new(), body: None, max_redirects: MAX_REDIRECTS, follow: true, limit: TEXT_LIMIT }
    }
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub redirected: bool,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Cloudflare asks for a person: nothing here tries to get past it.
    pub fn challenged(&self) -> bool {
        if !matches!(self.status, 403 | 503) {
            return false;
        }
        if self.header("cf-mitigated").is_some_and(|v| v.eq_ignore_ascii_case("challenge")) {
            return true;
        }
        let is_cf = self.header("server").is_some_and(|v| v.to_ascii_lowercase().contains("cloudflare")) || self.header("cf-ray").is_some();
        if !is_cf {
            return false;
        }
        let head = String::from_utf8_lossy(&self.body[..self.body.len().min(16_384)]);
        head.contains("cdn-cgi/challenge-platform")
            || head.contains("_cf_chl_opt")
            || head.contains("cf-browser-verification")
            || head.contains("<title>Just a moment...</title>")
    }

    /// The body as text, in the encoding its header or its <meta> names (UTF-8 otherwise).
    pub fn text(&self) -> String {
        let label = self.header("content-type").and_then(charset).or_else(|| {
            let head = String::from_utf8_lossy(&self.body[..self.body.len().min(2048)]).into_owned();
            if head.trim_start().starts_with('<') { charset(&head) } else { None }
        });
        let encoding = label.and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes())).unwrap_or(encoding_rs::UTF_8);
        encoding.decode(&self.body).0.into_owned()
    }
}

fn charset(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let rest = &lower[lower.find("charset=")? + 8..];
    let label: String = rest.trim_start_matches(['"', '\'']).chars().take_while(|c| c.is_ascii_alphanumeric() || "-_".contains(*c)).collect();
    (!label.is_empty()).then_some(label)
}

/// One extension's cookies, by the domain they are for. Kept in memory only.
#[derive(Default)]
pub struct Jar(Mutex<HashMap<String, Vec<(String, String)>>>);

impl Jar {
    fn store(&self, host: &str, raw: &str) {
        let mut parts = raw.split(';');
        let Some((name, value)) = parts.next().and_then(|p| p.split_once('=')) else { return };
        let (mut domain, mut gone) = (host.to_string(), value.trim().is_empty());
        for part in parts {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            match key.trim().to_ascii_lowercase().as_str() {
                "domain" => {
                    let wanted = value.trim().trim_start_matches('.').to_ascii_lowercase();
                    if wanted.contains('.') && (host == wanted || host.ends_with(&format!(".{wanted}"))) {
                        domain = wanted;
                    }
                }
                "max-age" => gone |= value.trim().parse::<i64>().is_ok_and(|n| n <= 0),
                _ => {}
            }
        }
        let mut all = self.0.lock();
        if all.len() > 200 {
            all.clear();
        }
        let list = all.entry(domain).or_default();
        list.retain(|(n, _)| n != name.trim());
        if !gone && list.len() < 60 {
            list.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    fn header(&self, host: &str) -> Vec<(String, String)> {
        let all = self.0.lock();
        all.iter().filter(|(domain, _)| host == domain.as_str() || host.ends_with(&format!(".{domain}"))).flat_map(|(_, list)| list.clone()).collect()
    }
}

/// What a site gave after the person passed its check in the browser window: sent with that browser's own user agent, as
/// the cookie is tied to it.
#[derive(Clone, Default)]
pub struct Verified {
    pub cookie: String,
    pub user_agent: String,
}

#[derive(Default)]
pub struct Net {
    client: std::sync::OnceLock<reqwest::Client>,
    pub verified: Mutex<HashMap<String, Verified>>,
    ech_first: Mutex<HashMap<String, Instant>>,
    /// Tests only: the one local port their mock site listens on.
    #[cfg(test)]
    pub test_port: std::sync::atomic::AtomicU16,
}

impl Net {
    fn ech_wanted(&self, host: &str) -> bool {
        let now = Instant::now();
        let mut map = self.ech_first.lock();
        match map.get(host) {
            Some(until) if *until > now => true,
            Some(_) => {
                map.remove(host);
                false
            }
            None => false,
        }
    }

    fn remember_ech(&self, host: &str) {
        let now = Instant::now();
        let mut map = self.ech_first.lock();
        map.retain(|_, until| *until > now);
        map.insert(host.to_string(), now + ECH_FIRST_FOR);
    }

    fn forget_ech(&self, host: &str) {
        self.ech_first.lock().remove(host);
    }

    fn client(&self, app: &App) -> reqwest::Client {
        self.client
            .get_or_init(|| {
                reqwest::Client::builder()
                    .proxy(crate::dpi_proxy::reqwest_proxy(app.dpi.clone()))
                    .connect_timeout(Duration::from_secs(10))
                    .read_timeout(Duration::from_secs(20))
                    .pool_max_idle_per_host(12)
                    .tcp_nodelay(true)
                    .redirect(reqwest::redirect::Policy::none())
                    .dns_resolver(Arc::new(PublicResolver))
                    .build()
                    .expect("http client")
            })
            .clone()
    }

    /// Whether a request may go to `url`: http(s), and not this phone or its network.
    pub fn allowed(&self, url: &Url) -> Result<(), String> {
        #[cfg(test)]
        if url.host_str() == Some("127.0.0.1") && url.port() == Some(self.test_port.load(std::sync::atomic::Ordering::Relaxed)) {
            return Ok(());
        }
        if !matches!(url.scheme(), "http" | "https") {
            return Err(format!("허용되지 않는 주소예요: {}", url.scheme()));
        }
        if blocked_host(url) {
            log::warn!("[ext] blocked {}", url.host_str().unwrap_or(""));
            return Err("기기 내부나 사설 네트워크 주소에는 연결할 수 없어요.".into());
        }
        Ok(())
    }
}

/// Headers the extension does not decide: what the connection itself sets, and anything of the app's own.
fn refused_header(name: &str) -> bool {
    matches!(name, "host" | "content-length" | "connection" | "accept-encoding" | "transfer-encoding" | "te" | "upgrade" | "proxy-authorization")
        || name.starts_with("x-lilac")
        || name.starts_with("proxy-")
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.origin() == b.origin()
}

pub async fn fetch(app: &App, jar: Option<&Jar>, request: Request) -> Result<Response, String> {
    let net = &app.ipc.ext.net;
    let client = net.client(app);
    let mut url = Url::parse(request.url.trim()).map_err(|_| format!("올바른 주소가 아니에요: {}", request.url))?;
    let first = url.clone();
    let mut method = request.method.to_ascii_uppercase();
    let mut body = request.body.clone();
    let headers: Vec<(String, String)> = request
        .headers
        .iter()
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.clone()))
        .filter(|(k, _)| !k.is_empty() && !refused_header(k))
        .collect();
    let hops = if request.follow { request.max_redirects.min(MAX_REDIRECTS) } else { 0 };
    for hop in 0..=hops {
        net.allowed(&url)?;
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        let mut sent: Vec<(String, String)> = headers
            .iter()
            // A redirect to another site does not get what was meant for the first one.
            .filter(|(k, _)| same_origin(&first, &url) || !matches!(k.as_str(), "authorization" | "cookie"))
            .filter(|(k, _)| body.is_some() || k != "content-type")
            .cloned()
            .collect();
        let verified = net.verified.lock().get(&host).cloned();
        let mut cookies: Vec<(String, String)> = Vec::new();
        let mut add = |raw: &str| {
            for (name, value) in raw.split(';').filter_map(|p| p.trim().split_once('=')) {
                cookies.retain(|(n, _)| n != name);
                cookies.push((name.to_string(), value.to_string()));
            }
        };
        if let Some(verified) = &verified {
            add(&verified.cookie);
        }
        for (name, value) in jar.map(|j| j.header(&host)).unwrap_or_default() {
            add(&format!("{name}={value}"));
        }
        if let Some((_, given)) = sent.iter().find(|(k, _)| k == "cookie") {
            add(given);
        }
        sent.retain(|(k, _)| k != "cookie");
        if !cookies.is_empty() {
            sent.push(("cookie".into(), cookies.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ")));
        }
        if let Some(agent) = verified.map(|v| v.user_agent).filter(|a| !a.is_empty()) {
            sent.retain(|(k, _)| k != "user-agent");
            sent.push(("user-agent".into(), agent));
        } else if !sent.iter().any(|(k, _)| k == "user-agent") {
            sent.push(("user-agent".into(), USER_AGENT.into()));
        }

        let ech_ok = |res: crate::ech::EchResponse, limit: usize, url_str: &str, hop: usize, jar: Option<&Jar>| -> Option<Response> {
            if res.body.len() > limit {
                return None;
            }
            let moved = res.url != url_str;
            let headers: Vec<(String, String)> = res.headers.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
            if let Some(jar) = jar {
                let target_host = Url::parse(&res.url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase)).unwrap_or_else(|| host.clone());
                for (_, value) in headers.iter().filter(|(k, _)| k == "set-cookie") {
                    jar.store(&target_host, value);
                }
            }
            Some(Response { status: res.status, url: res.url, headers, body: res.body, redirected: moved || hop > 0 })
        };

        let mut tried_ech = false;
        if url.scheme() == "https" && request.follow && net.ech_wanted(&host) {
            tried_ech = true;
            let refs: Vec<(&str, String)> = sent.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
            if let Some(res) = crate::ech::fetch(&client, &method, url.as_str(), &refs, body.as_deref()).await.and_then(|r| ech_ok(r, request.limit, url.as_str(), hop, jar)) {
                return Ok(res);
            }
            net.forget_ech(&host);
        }

        let answer = send(&client, &method, &url, &sent, body.as_deref(), request.limit).await;
        let answer = match answer {
            Ok(answer) => answer,
            Err(Failed::Connect(error)) if url.scheme() == "https" && !tried_ech => {
                let refs: Vec<(&str, String)> = sent.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
                match crate::ech::fetch(&client, &method, url.as_str(), &refs, body.as_deref()).await.and_then(|r| ech_ok(r, request.limit, url.as_str(), hop, jar)) {
                    Some(res) => {
                        net.remember_ech(&host);
                        return Ok(res);
                    }
                    None => return Err(format!("연결하지 못했어요 ({host}): {error}")),
                }
            }
            Err(Failed::Connect(error) | Failed::Other(error)) => return Err(format!("연결하지 못했어요 ({host}): {error}")),
        };
        if let Some(jar) = jar {
            for (_, value) in answer.headers.iter().filter(|(k, _)| k == "set-cookie") {
                jar.store(&host, value);
            }
        }
        let location = matches!(answer.status, 301 | 302 | 303 | 307 | 308).then(|| answer.header("location").map(str::to_string)).flatten();
        let Some(next) = location.filter(|_| request.follow).and_then(|l| url.join(&l).ok()) else {
            return Ok(Response { url: url.to_string(), redirected: hop > 0, ..answer });
        };
        if answer.status == 303 || (matches!(answer.status, 301 | 302) && method == "POST") {
            method = if method == "HEAD" { "HEAD".into() } else { "GET".into() };
            body = None;
        }
        url = next;
    }
    Err("리디렉션이 너무 많아요.".into())
}

enum Failed {
    Connect(String),
    Other(String),
}

fn reason(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        return "응답이 없어요".into();
    }
    // The innermost cause: reqwest's own text repeats the whole address.
    let mut source: &dyn std::error::Error = error;
    while let Some(next) = source.source() {
        source = next;
    }
    source.to_string()
}

async fn send(client: &reqwest::Client, method: &str, url: &Url, headers: &[(String, String)], body: Option<&str>, limit: usize) -> Result<Response, Failed> {
    let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| Failed::Other(e.to_string()))?;
    let mut request = client.request(method, url.clone());
    for (name, value) in headers {
        let Ok(name) = reqwest::header::HeaderName::from_bytes(name.as_bytes()) else { continue };
        let Ok(value) = reqwest::header::HeaderValue::from_bytes(value.as_bytes()) else { continue };
        request = request.header(name, value);
    }
    if let Some(body) = body {
        request = request.body(body.to_string());
    }
    let response = request.send().await.map_err(|e| if e.is_connect() || e.is_timeout() { Failed::Connect(reason(&e)) } else { Failed::Other(reason(&e)) })?;
    let status = response.status().as_u16();
    let headers: Vec<(String, String)> = response.headers().iter().map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned())).collect();
    let too_large = || Failed::Other(format!("응답이 너무 커요 ({}MB 초과)", limit / 1024 / 1024));
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| Failed::Other(reason(&e)))?;
        if bytes.len() + chunk.len() > limit {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Response { status, url: url.to_string(), headers, body: bytes, redirected: false })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext::testing;

    #[tokio::test]
    async fn local_addresses_are_refused() {
        let (app, _dir) = testing::app("http-local");
        for url in [
            "http://127.0.0.1:38917/__lilac_ipc/x", "http://10.0.0.1/", "http://192.168.0.1/", "http://169.254.169.254/latest/meta-data", "http://[::1]/", "http://[::ffff:127.0.0.1]/",
            "http://localhost/", "http://a.localhost/", "http://2130706433/", "file:///etc/passwd", "ftp://example.com/",
        ] {
            assert!(fetch(&app, None, Request::get(url)).await.is_err(), "{url}");
        }
    }

    #[tokio::test]
    async fn redirects_are_checked_at_every_hop() {
        let (app, _dir) = testing::app("http-redirect");
        let site = testing::site(&app, |path, _| match path {
            "/in" => testing::Reply::redirect("http://127.0.0.1:1/secret"),
            "/ok" => testing::Reply::redirect("/end"),
            "/loop" => testing::Reply::redirect("/loop"),
            "/end" => testing::Reply::html("끝"),
            _ => testing::Reply::status(404),
        })
        .await;
        assert!(fetch(&app, None, Request::get(&format!("{site}/in"))).await.unwrap_err().contains("사설 네트워크"));
        let end = fetch(&app, None, Request::get(&format!("{site}/ok"))).await.unwrap();
        assert_eq!((end.status, end.redirected, end.text().as_str()), (200, true, "끝"));
        assert!(end.url.ends_with("/end"));
        assert!(fetch(&app, None, Request::get(&format!("{site}/loop"))).await.unwrap_err().contains("리디렉션"));
        let stay = fetch(&app, None, Request { follow: false, ..Request::get(&format!("{site}/ok")) }).await.unwrap();
        assert_eq!(stay.status, 302);
    }

    #[tokio::test]
    async fn the_apps_own_headers_never_leave_and_cookies_come_back() {
        let (app, _dir) = testing::app("http-headers");
        let site = testing::site(&app, |path, request| match path {
            "/set" => testing::Reply::html("").with("set-cookie", "sid=1; Path=/; HttpOnly"),
            _ => testing::Reply::html(&request.headers),
        })
        .await;
        let jar = Jar::default();
        fetch(&app, Some(&jar), Request::get(&format!("{site}/set"))).await.unwrap();
        let mut request = Request::get(&format!("{site}/see"));
        request.headers = vec![("X-Lilac-Token".into(), "secret".into()), ("Referer".into(), "https://a.example/".into()), ("Cookie".into(), "own=2".into())];
        let seen = fetch(&app, Some(&jar), request).await.unwrap().text().to_ascii_lowercase();
        assert!(!seen.contains("x-lilac"), "{seen}");
        assert!(seen.contains("referer: https://a.example/") && seen.contains("sid=1") && seen.contains("own=2"), "{seen}");
    }

    #[tokio::test]
    async fn an_answer_over_the_limit_is_refused() {
        let (app, _dir) = testing::app("http-limit");
        let site = testing::site(&app, |_, _| testing::Reply::html(&"x".repeat(5000))).await;
        let request = Request { limit: 1000, ..Request::get(&site) };
        assert!(fetch(&app, None, request).await.unwrap_err().contains("너무 커요"));
    }

    #[test]
    fn text_follows_the_named_encoding() {
        let response = |kind: &str, body: Vec<u8>| Response { status: 200, url: String::new(), headers: vec![("content-type".into(), kind.into())], body, redirected: false };
        let korean = encoding_rs::EUC_KR.encode("한글").0.into_owned();
        assert_eq!(response("text/html; charset=EUC-KR", korean.clone()).text(), "한글");
        let mut page = b"<meta charset=\"euc-kr\">".to_vec();
        page.extend(korean);
        assert!(response("text/html", page).text().ends_with("한글"));
        assert_eq!(response("application/json", "한글".into()).text(), "한글");
    }

    #[test]
    fn ech_first_is_remembered_and_forgotten() {
        let net = Net::default();
        assert!(!net.ech_wanted("cdn.example"));
        net.remember_ech("cdn.example");
        assert!(net.ech_wanted("cdn.example"));
        net.forget_ech("cdn.example");
        assert!(!net.ech_wanted("cdn.example"));
    }
}
