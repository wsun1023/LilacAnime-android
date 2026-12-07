//! Channels of main.cjs that keep nothing of Node's: 방영 시간표 (Anissia's weekly schedule), whether a stream still
//! answers, opening a page in the browser, 설정 > OP/ED 분석 기록 지우기, and the desktop-only ones Android answers
//! as the shim made them (mpv, 영상 저장).

use super::{js_string, text, Answer};
use crate::server::App;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const ANISSIA_API: &str = "https://api.anissia.net";
const REANIME_WEB: &str = "https://reanime.cz";
const OHLI24_WEB: &str = "https://a101.ohli24.com";

#[derive(Default)]
pub struct Caches {
    /// Anissia's answers by path, for a minute.
    anissia: Mutex<HashMap<String, (Instant, Value)>>,
    /// The schedule of each weekday, for five minutes.
    schedule: Mutex<HashMap<u8, (Instant, Value)>>,
}

/// 내 목록's cover: the address as it is (coverDataUrl).
pub fn cover_data(url: &Value) -> Answer {
    Ok(json!(text(url)))
}

/// mpv is a desktop program (mpv:status says it is not there).
pub fn mpv_play() -> Answer {
    Err("mpv를 찾지 못했습니다. 설정에서 경로를 확인하거나 mpv를 설치하세요.".into())
}

/// 영상 저장: Android's shim has no save dialog, so it is always cancelled.
pub fn media_download() -> Answer {
    Ok(Value::Null)
}

/// 설정 > OP/ED 분석 기록 지우기.
pub fn oped_clear(app: &App) -> Answer {
    let file = app.config.user_data.join("oped-fingerprint-cache.json");
    match std::fs::remove_file(&file) {
        Ok(()) => Ok(json!(true)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!(true)),
        Err(error) => Err(format!("{error}, unlink '{}'", file.display())),
    }
}

/// An address on a site's old domain, on the one it lives on now (reanimeLive, ohliLive).
fn live_url(url: &str) -> String {
    let swap = |url: &str, hosts: &dyn Fn(&str) -> bool, live: &str| -> String {
        let lower = url.to_ascii_lowercase();
        let Some(rest) = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://")) else { return url.to_string() };
        let scheme = url.len() - rest.len();
        let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        if hosts(&rest[..host_end]) {
            format!("{live}{}", &url[scheme + host_end..])
        } else {
            url.to_string()
        }
    };
    let reanime = |host: &str| matches!(host, "reanime.to" | "reanime.cz" | "www.reanime.to" | "www.reanime.cz");
    let ohli = |host: &str| {
        let Some(sub) = host.strip_suffix("ohli24.com") else { return false };
        match sub.strip_suffix('.') {
            None => sub.is_empty(),
            Some(name) => name == "ani" || name == "www" || (name.len() > 1 && name.starts_with('a') && name[1..].bytes().all(|b| b.is_ascii_digit())),
        }
    };
    swap(&swap(url, &reanime, REANIME_WEB), &ohli, OHLI24_WEB)
}

/// A link of the page (an https one only) in the system's browser.
pub async fn open_external(app: &App, url: Option<&Value>) -> Answer {
    let url = js_string(url);
    if url.len() >= 8 && url[..8].eq_ignore_ascii_case("https://") {
        app.bridge.call("/shell/open", json!({ "url": live_url(&url) })).await;
    }
    Ok(Value::Null)
}

/// Whether a stream found earlier still answers (its address may carry a token that runs out): its first bytes.
pub async fn stream_alive(app: &App, url: &Value, headers: Option<&Value>) -> Answer {
    let url = text(url);
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http:") || lower.starts_with("https:")) {
        return Ok(json!(false));
    }
    let mut request = app.local_auth(app.web.get(&url).timeout(Duration::from_secs(8)), &url);
    if let Some(map) = headers.and_then(Value::as_object) {
        for (name, value) in map {
            let Ok(name) = reqwest::header::HeaderName::from_bytes(name.as_bytes()) else { return Ok(json!(false)) };
            let Ok(value) = reqwest::header::HeaderValue::from_str(&js_string(Some(value))) else { return Ok(json!(false)) };
            request = request.header(name, value);
        }
    }
    // A playlist the local proxy holds stays held for the player (x-lilac-hold); the proxy checks its token.
    if is_flix(&url) {
        request = request.header("x-lilac-hold", "1");
    }
    let alive = match request.header("Range", "bytes=0-1023").send().await {
        Ok(response) => response.status().is_success(),
        Err(_) => false,
    };
    Ok(json!(alive))
}

/// http://127.0.0.1:<port>/__flix/ (the local FlixCloud proxy).
fn is_flix(url: &str) -> bool {
    let Some(rest) = url.get(..17).filter(|p| p.eq_ignore_ascii_case("http://127.0.0.1:")).map(|_| &url[17..]) else { return false };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && rest[digits..].to_ascii_lowercase().starts_with("/__flix/")
}

fn anissia_base() -> String {
    std::env::var("LILAC_ANISSIA_API").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| ANISSIA_API.to_string())
}

pub(crate) async fn anissia_fetch(app: &App, pathname: &str) -> Result<Value, String> {
    if let Some((at, data)) = app.ipc.misc.anissia.lock().unwrap().get(pathname) {
        if at.elapsed() < Duration::from_secs(60) {
            return Ok(data.clone());
        }
    }
    let response = app
        .web
        .get(format!("{}{pathname}", anissia_base()))
        .header("Accept", "application/json")
        .header("User-Agent", "LilacAnime/1.0")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| if e.is_timeout() { "The operation was aborted due to timeout".to_string() } else { "fetch failed".to_string() })?;
    if !response.status().is_success() {
        return Err(format!("Anissia HTTP {}", response.status().as_u16()));
    }
    let root: Value = response.json().await.map_err(|_| "Anissia 응답을 읽지 못했습니다.".to_string())?;
    if let Some(code) = root.get("code").filter(|c| super::truthy(c)) {
        if code != "ok" {
            return Err(format!("Anissia {}", js_string(Some(code))));
        }
    }
    let data = root.get("data").filter(|d| !d.is_null()).cloned().ok_or("Anissia 응답을 읽지 못했습니다.")?;
    let mut cache = app.ipc.misc.anissia.lock().unwrap();
    if cache.len() >= 256 {
        if let Some(oldest) = cache.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| k.clone()) {
            cache.remove(&oldest);
        }
    }
    cache.insert(pathname.to_string(), (Instant::now(), data.clone()));
    Ok(data)
}

/// 방영 시간표: a weekday's works on Anissia (Sunday 0 … Saturday 6), by time, then title.
pub async fn weekly_schedule(app: &App, day: Option<&Value>) -> Answer {
    let day = day.and_then(Value::as_f64).filter(|d| d.fract() == 0.0 && (0.0..=6.0).contains(d)).ok_or("올바른 방영 요일을 선택해 주세요.")? as u8;
    if let Some((at, items)) = app.ipc.misc.schedule.lock().unwrap().get(&day) {
        if at.elapsed() < Duration::from_secs(300) {
            return Ok(items.clone());
        }
    }
    let data = anissia_fetch(app, &format!("/anime/schedule/{day}")).await?;
    let items = schedule_items(&data).ok_or("방영 시간표를 읽지 못했습니다.")?;
    app.ipc.misc.schedule.lock().unwrap().insert(day, (Instant::now(), items.clone()));
    Ok(items)
}

/// Anissia's list as the page shows it: one entry per work, by time (none last), then title.
pub fn schedule_items(data: &Value) -> Option<Value> {
    let list = data.as_array()?;
    let mut items: Vec<Value> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for item in list {
        if !super::truthy(item) || !item.get("subject").is_some_and(super::truthy) || item.get("animeNo").is_none_or(Value::is_null) {
            continue;
        }
        let field = |name: &str| item.get(name).map(text).unwrap_or_default();
        let id = js_string(item.get("animeNo"));
        let time = field("time");
        let timed = time.len() == 5 && time.as_bytes()[2] == b':' && time.bytes().enumerate().all(|(i, b)| i == 2 || b.is_ascii_digit());
        let entry = json!({
            "id": id,
            "title": js_string(item.get("subject")),
            "originalTitle": field("originalSubject"),
            "time": if timed { item.get("time").cloned().unwrap_or(json!("")) } else { json!("") },
            "cancelled": item.get("status").and_then(Value::as_str) == Some("OFF"),
            "genres": field("genres").split(',').map(str::trim).filter(|g| !g.is_empty()).collect::<Vec<_>>(),
            "startDate": field("startDate"),
            "endDate": field("endDate"),
        });
        // A Map by id: a later entry replaces the earlier one in its place.
        match index.get(&id) {
            Some(&at) => items[at] = entry,
            None => {
                index.insert(id, items.len());
                items.push(entry);
            }
        }
    }
    // localeCompare without Intl (Node on Android is built without it): UTF-16 code unit order.
    let units = |value: &Value| value.as_str().unwrap_or("").encode_utf16().collect::<Vec<u16>>();
    let time = |item: &Value| {
        let time = item["time"].as_str().unwrap_or("");
        if time.is_empty() { "99:99".encode_utf16().collect() } else { time.encode_utf16().collect::<Vec<u16>>() }
    };
    items.sort_by(|a, b| time(a).cmp(&time(b)).then_with(|| units(&a["title"]).cmp(&units(&b["title"]))));
    Some(Value::Array(items))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_urls() {
        assert_eq!(live_url("https://reanime.to/anime/1"), "https://reanime.cz/anime/1");
        assert_eq!(live_url("HTTPS://WWW.Reanime.CZ?x"), "https://reanime.cz?x");
        assert_eq!(live_url("https://reanime.today/x"), "https://reanime.today/x");
        assert_eq!(live_url("https://a37.ohli24.com/e/1"), "https://a101.ohli24.com/e/1");
        assert_eq!(live_url("https://ohli24.com"), "https://a101.ohli24.com");
        assert_eq!(live_url("https://b1.ohli24.com/x"), "https://b1.ohli24.com/x");
        assert_eq!(live_url("https://example.com/"), "https://example.com/");
    }

    #[test]
    fn flix() {
        assert!(is_flix("http://127.0.0.1:5000/__flix/a/b"));
        assert!(!is_flix("http://127.0.0.1:/__flix/a"));
        assert!(!is_flix("https://127.0.0.1:5000/__flix/a"));
    }

    #[test]
    fn schedule() {
        let data = json!([
            { "animeNo": 2, "subject": "나중", "time": "23:30", "status": "ON", "genres": "판타지, 액션", "startDate": "2026-10-01" },
            { "animeNo": 1, "subject": "가", "time": "", "status": "OFF" },
            null,
            { "animeNo": 3, "subject": "" },
            { "animeNo": 2, "subject": "나중(재)", "time": "23:30", "originalSubject": "Later" },
            { "animeNo": 4, "subject": "Alpha", "time": "23:30" },
            { "animeNo": 5, "subject": "새벽", "time": "1:00" },
        ]);
        let items = schedule_items(&data).unwrap();
        let titles: Vec<&str> = items.as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap()).collect();
        assert_eq!(titles, ["Alpha", "나중(재)", "가", "새벽"]);
        assert_eq!(items[1]["originalTitle"], "Later");
        assert_eq!(items[2]["cancelled"], true);
        assert_eq!(schedule_items(&json!({})), None);
    }
}
