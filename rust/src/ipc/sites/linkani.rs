//! 링크애니 (linkani.tv): Linkkf's web site (a MacCMS "ewave" template), its titles in Korean. Lists are pages of 30
//! cards: /list/2/ (newest update first), /label/topday/ (today's most watched), /list/2/year/Y/,
//! /list/2/class/<weekday>/ and the search /view/?wd=. A series page lists its episodes per tab (자막-sub, 더빙…).
//! Its pages come through net.fetch (the site cuts plain connections off at the handshake). Playing stays Node's.

use super::catalog::{self, base_facets, format_name, genre_name, highest, option, select_filter, unique, Filters};
use super::{absolute_url, dom, enc, episode_label_info, korean_fetch, number_or, number_or_null, number_titled_in, or, schedule_entry, search_ignoring_spaces, test_target, DOT, UA};
use crate::ipc::meta::titles::{has_hangul, js_space, js_trim};
use crate::ipc::{js_number, js_number_format, json_number, text, truthy, Answer};
use crate::server::App;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

pub const WEB: &str = "https://linkani.tv";
const AUTH_FILE: &str = "linkani-auth.json";
const DAYS: [&str; 7] = ["일", "월", "화", "수", "목", "금", "토"];

static AUTH_LOCK: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let arg = args.first();
    Some(match channel {
        "linkani:status" => Ok(auth_status(app, arg.and_then(|v| v.get("verify")).is_some_and(truthy)).await),
        "linkani:login" => auth_submit(app, "login", arg).await,
        "linkani:register" => auth_submit(app, "register", arg).await,
        "linkani:logout" => Ok(auth_logout(app).await),
        _ => return None,
    })
}

fn read_auth_raw(app: &App) -> (BTreeMap<String, String>, String, String, String) {
    let data = std::fs::read(app.config.user_data.join(AUTH_FILE))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let stored = data.get("cookies").map(text).unwrap_or_default();
    let (plain, migrate) = app.unseal_secret(&stored);
    let cookies: BTreeMap<String, String> = serde_json::from_str(&plain).unwrap_or_default();
    let username = data.get("username").map(text).unwrap_or_default();
    let display_name = data.get("displayName").map(text).unwrap_or_default();
    let user_id = data.get("userId").map(text).unwrap_or_default();
    if migrate && !cookies.is_empty() {
        write_auth_raw(app, &cookies, &username, &display_name, &user_id);
    }
    (cookies, username, display_name, user_id)
}

fn write_auth_raw(app: &App, cookies: &BTreeMap<String, String>, username: &str, display_name: &str, user_id: &str) {
    let path = app.config.user_data.join(AUTH_FILE);
    if cookies.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    let plain = serde_json::to_string(cookies).unwrap_or_default();
    let obj = json!({
        "cookies": app.seal_secret(&plain),
        "username": username,
        "displayName": display_name,
        "userId": user_id,
    });
    let _ = crate::files::write_atomic(&path, obj.to_string());
}

/// Cookie header value (`name=value; ...`) for native LinkAni requests, or `None` when not signed in.
pub(crate) fn cookie_header(app: &App) -> Option<String> {
    let (cookies, _, _, _) = read_auth_raw(app);
    format_cookie_header(&cookies)
}

fn format_cookie_header(cookies: &BTreeMap<String, String>) -> Option<String> {
    if cookies.is_empty() {
        return None;
    }
    let joined = cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
    (!joined.is_empty()).then_some(joined)
}

fn apply_set_cookies(jar: &mut BTreeMap<String, String>, headers: &[String]) {
    for raw in headers {
        let mut parts = raw.split(';');
        let Some(first) = parts.next().map(str::trim) else { continue };
        let Some((name, val)) = first.split_once('=') else { continue };
        let name = name.trim();
        let val = val.trim();
        if name.is_empty() {
            continue;
        }
        let expired = val.is_empty()
            || val.eq_ignore_ascii_case("deleted")
            || parts.any(|attr| {
                let a = attr.trim();
                let Some((k, v)) = a.split_once('=') else { return false };
                let k = k.trim();
                let v = v.trim();
                (k.eq_ignore_ascii_case("max-age") && v.parse::<i64>().is_ok_and(|n| n <= 0))
                    || (k.eq_ignore_ascii_case("expires") && v.contains("1970"))
            });
        if expired {
            jar.remove(name);
        } else {
            jar.insert(name.to_string(), val.to_string());
        }
    }
}

fn decode_cookie_value(raw: &str) -> String {
    percent_encoding::percent_decode_str(raw).decode_utf8().map(|v| v.into_owned()).unwrap_or_else(|_| raw.to_string())
}

fn clear_linkani_caches(app: &App) {
    app.ipc.sites.detail.clear_matching("linkani");
    app.ipc.sites.home.clear_matching("linkani");
    app.ipc.sites.updates.clear_matching("linkani");
}

async fn send_auth_request(
    app: &App,
    method: &str,
    url: &str,
    cookie: Option<&str>,
    json_body: Option<&str>,
) -> Result<(u16, Vec<String>, Vec<u8>), String> {
    let target = test_target(url);
    let mut headers = vec![
        ("User-Agent", UA.to_string()),
        ("Accept", "application/json".to_string()),
        ("Accept-Language", "ko-KR,ko;q=0.9".to_string()),
        ("Origin", WEB.to_string()),
        ("Referer", format!("{WEB}/")),
    ];
    if json_body.is_some() {
        headers.push(("Content-Type", "application/json".to_string()));
    }
    if let Some(ck) = cookie.filter(|s| !s.is_empty()) {
        headers.push(("Cookie", ck.to_string()));
    }
    let work = async {
        if target.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")) {
            if let Some(resp) = crate::ech::fetch(&app.web, method, &target, &headers, json_body).await {
                return Ok((resp.status, resp.set_cookies, resp.body));
            }
        }
        let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
        let mut req = app.web.request(m, target.as_str());
        for (k, v) in &headers {
            req = req.header(*k, v.as_str());
        }
        if let Some(body) = json_body {
            req = req.body(body.to_string());
        }
        let resp = req.send().await.map_err(|_| "링크애니 서버에 연결하지 못했습니다.".to_string())?;
        let status = resp.status().as_u16();
        let set_cookies = resp
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok().map(str::to_string))
            .collect::<Vec<_>>();
        let body = resp.bytes().await.map_err(|_| "응답을 읽지 못했습니다.".to_string())?.to_vec();
        Ok((status, set_cookies, body))
    };
    tokio::time::timeout(Duration::from_secs(20), work)
        .await
        .unwrap_or_else(|_| Err("링크애니 서버 응답 시간이 초과되었습니다.".into()))
}

fn status_json(logged_in: bool, username: &str, display_name: &str, user_id: &str) -> Value {
    json!({
        "loggedIn": logged_in,
        "username": if logged_in { username } else { "" },
        "displayName": if logged_in { display_name } else { "" },
        "userId": if logged_in { user_id } else { "" },
    })
}

async fn auth_status(app: &Arc<App>, verify: bool) -> Value {
    let _guard = AUTH_LOCK.lock().await;
    let (mut cookies, username, mut display_name, mut user_id) = read_auth_raw(app);
    if cookies.is_empty() {
        return status_json(false, "", "", "");
    }
    if verify {
        let header = format_cookie_header(&cookies);
        if let Ok((status, set_cookies, body)) = send_auth_request(app, "GET", &format!("{WEB}/index.php/user/sync/"), header.as_deref(), None).await {
            if (200..300).contains(&status) {
                if let Ok(parsed) = serde_json::from_slice::<Value>(&body) {
                    if parsed.get("code").and_then(Value::as_i64) == Some(0) {
                        cookies.clear();
                        write_auth_raw(app, &cookies, "", "", "");
                        clear_linkani_caches(app);
                        return status_json(false, "", "", "");
                    }
                    if parsed.get("code").and_then(Value::as_i64) == Some(1) {
                        apply_set_cookies(&mut cookies, &set_cookies);
                        if let Some(u) = cookies.get("user_name").map(|v| decode_cookie_value(v)).filter(|v| !v.is_empty()) {
                            display_name = u;
                        }
                        if let Some(id) = cookies.get("user_id").map(|v| decode_cookie_value(v)).filter(|v| !v.is_empty()) {
                            user_id = id;
                        }
                        write_auth_raw(app, &cookies, &username, &display_name, &user_id);
                    }
                }
            }
        }
    }
    status_json(true, &username, &display_name, &user_id)
}

async fn auth_submit(app: &Arc<App>, mode: &str, arg: Option<&Value>) -> Answer {
    let obj = arg.and_then(Value::as_object).ok_or_else(|| "로그인 정보가 필요합니다.".to_string())?;
    let username = obj.get("username").map(text).unwrap_or_default().trim().to_string();
    let password = obj.get("password").map(text).unwrap_or_default();
    let display_input = obj.get("displayName").map(text).unwrap_or_default().trim().to_string();
    if username.chars().count() < 4 || username.chars().count() > 20 {
        return Err("아이디는 4~20자로 입력해 주세요.".into());
    }
    if password.chars().count() < 6 || password.chars().count() > 72 {
        return Err("비밀번호는 6~72자로 입력해 주세요.".into());
    }
    let mut payload = json!({ "username": username, "password": password });
    if mode == "register" {
        let len = display_input.chars().count();
        if !(2..=12).contains(&len) {
            return Err("닉네임은 2~12자로 입력해 주세요.".into());
        }
        payload["displayName"] = json!(display_input);
    }

    let _guard = AUTH_LOCK.lock().await;
    let body_str = payload.to_string();
    let (status, set_cookies, body) = send_auth_request(app, "POST", &format!("{WEB}/api/auth/{mode}"), None, Some(&body_str)).await?;
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let ok = (200..300).contains(&status) && parsed.get("ok").and_then(Value::as_bool) == Some(true);
    if !ok {
        let msg = parsed
            .get("error")
            .or_else(|| parsed.get("msg"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{}에 실패했습니다. (HTTP {status})", if mode == "register" { "회원가입" } else { "로그인" }));
        return Err(msg);
    }

    let mut cookies = BTreeMap::new();
    apply_set_cookies(&mut cookies, &set_cookies);
    if cookies.is_empty() {
        return Err("로그인 세션을 받지 못했습니다.".into());
    }

    // Sync MacCMS user_* cookies (same step linkani.tv runs right after /api/auth/{mode}).
    let header = format_cookie_header(&cookies);
    if let Ok((sync_status, sync_cookies, _)) = send_auth_request(app, "GET", &format!("{WEB}/index.php/user/sync/"), header.as_deref(), None).await {
        if (200..300).contains(&sync_status) {
            apply_set_cookies(&mut cookies, &sync_cookies);
        }
    }

    let user_id = cookies
        .get("user_id")
        .map(|v| decode_cookie_value(v))
        .filter(|v| !v.is_empty())
        .or_else(|| parsed.pointer("/user/id").map(text).filter(|v| !v.is_empty()))
        .unwrap_or_default();
    let display_name = cookies
        .get("user_name")
        .map(|v| decode_cookie_value(v))
        .filter(|v| !v.is_empty())
        .or_else(|| parsed.pointer("/user/displayName").map(text).filter(|v| !v.is_empty()))
        .or_else(|| (!display_input.is_empty()).then_some(display_input))
        .unwrap_or_else(|| username.clone());

    write_auth_raw(app, &cookies, &username, &display_name, &user_id);
    clear_linkani_caches(app);
    Ok(status_json(true, &username, &display_name, &user_id))
}

async fn auth_logout(app: &Arc<App>) -> Value {
    let _guard = AUTH_LOCK.lock().await;
    let (mut cookies, _, _, _) = read_auth_raw(app);
    if let Some(header) = format_cookie_header(&cookies) {
        let _ = send_auth_request(app, "POST", &format!("{WEB}/index.php/user/logout"), Some(&header), Some("")).await;
    }
    cookies.clear();
    write_auth_raw(app, &cookies, "", "", "");
    clear_linkani_caches(app);
    status_json(false, "", "", "")
}

pub(crate) async fn fetch(app: &App, url: &str) -> Result<String, String> {
    korean_fetch(app, url, &format!("{WEB}/"), "링크애니").await
}

/// .replace(/\s+/g,' ') (JavaScript's spaces).
fn spaced(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut space = false;
    for c in value.chars() {
        if js_space(c) {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

fn squashed(value: &str) -> String {
    js_trim(&spaced(value)).to_string()
}

/// linkaniItems: a list page's cards.
pub fn items(html: &str) -> Vec<Value> {
    static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/ani/([0-9]+)").unwrap());
    static BACKDROP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)url\([\s\u{feff}]*['"]?([^'")]+)"#).unwrap());
    static COUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([0-9]+)[\s\u{feff}]*/[\s\u{feff}]*([0-9]+)").unwrap());
    static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\b)(?:19|20)[0-9]{2}(?-u:\b)").unwrap());
    static MOVIE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)Movie(?-u:\b)|극장판").unwrap());
    let doc = dom::load(html);
    let mut found: indexmap::IndexMap<String, Value> = indexmap::IndexMap::new();
    for el in dom::all(&doc, ".vod-item") {
        let href = dom::attr_of(dom::find_first(el, r#"a[href*="/ani/"]"#), "href").unwrap_or("");
        let Some(id) = ID.captures(href).map(|c| c[1].to_string()) else { continue };
        let title = squashed(&dom::text_of(dom::find_first(el, ".vod-item-title")));
        if title.is_empty() || found.contains_key(&id) {
            continue;
        }
        let picture = dom::attr_of(dom::find_first(el, "[data-original]"), "data-original").filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| {
            let style = dom::attr_of(dom::find_first(el, r#"[style*="background-image"]"#), "style").unwrap_or("");
            BACKDROP.captures(style).map(|c| c[1].to_string()).unwrap_or_default()
        });
        let desc = squashed(&dom::text_of(dom::find_first(el, ".vod-item-desc")));
        let count = COUNT.captures(&desc);
        let year = YEAR.find(&desc).map(|m| m.as_str().to_string()).unwrap_or_default();
        let score = number_or_null(Some(&json!(js_trim(&dom::text_of(dom::find_first(el, ".vod-item-score"))))));
        let (available, total, episodes) = match &count {
            Some(c) => {
                let (a, b) = (js_number(Some(&json!(&c[1]))), js_number(Some(&json!(&c[2]))));
                (json_number(a), number_or_null(Some(&json!(b))), number_or_null(Some(&json!(a))))
            }
            None => (Value::Null, Value::Null, Value::Null),
        };
        found.insert(id.clone(), json!({
            "provider": "linkani", "id": id, "mal_id": format!("linkani:{id}"), "title": title, "title_english": "",
            "images": { "webp": { "large_image_url": if picture.is_empty() { String::new() } else { absolute_url(&picture, Some(WEB)) } } },
            "score": score, "year": year, "type": if MOVIE.is_match(&format!("{desc} {title}")) { "Movie" } else { "TV" },
            "availableEpisodes": available, "totalEpisodes": total, "episodes": episodes, "status": "", "synopsis": "", "genres": [], "studios": [],
            "url": format!("{WEB}/ani/{id}/"),
        }));
    }
    found.into_values().collect()
}

struct Field {
    text: String,
    links: Vec<String>,
}

/// linkaniDetail: the series page, its episodes per tab, and the AniList entry of its original title.
pub async fn detail(app: &Arc<App>, anime: Map<String, Value>) -> Answer {
    static LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[:：\s\u{feff}]").unwrap());
    static LEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"^{DOT}*?다시보기\.[\s\u{{feff}}]*")).unwrap());
    static OWN: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"^{DOT}*(?:Linkkf 애니 TV에서|다시보기 하세요){DOT}*$")).unwrap());
    static FROM_URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/k([0-9]+)/?$").unwrap());
    static SUB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)sub|자막").unwrap());
    static DUB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)더빙|dub").unwrap());
    static NATIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"원제[\s\u{{feff}}]*[:：][\s\u{{feff}}]*({DOT}+?)$")).unwrap());
    static AIRED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"방영 정보[\s\u{feff}]*[:：][\s\u{feff}]*([0-9]{4})").unwrap());
    static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]{4}").unwrap());
    static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+").unwrap());
    static POSTER_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"anilist-([0-9]+)\.").unwrap());
    let url = anime.get("url").map(super::js_text).unwrap_or_else(|| "undefined".into());
    let html = fetch(app, &url).await?;
    // Everything read off the page first (the parsed page is not kept across the AniList wait).
    let (field, title, poster, synopsis, mut episodes, native, air_year, star) = {
        let doc = dom::load(&html);
        let mut field: std::collections::HashMap<String, Field> = std::collections::HashMap::new();
        for li in dom::all(&doc, ".detail-info-desc li") {
            let name = LABEL.replace_all(&dom::text_of(dom::find_first(li, "span")), "").to_string();
            if !name.is_empty() {
                let links = dom::find(li, "a").into_iter().map(|a| js_trim(&dom::text(a)).to_string()).filter(|t| !t.is_empty()).collect();
                field.insert(name, Field { text: squashed(&dom::text_without_children(li, "span,i")), links });
            }
        }
        let title = squashed(&dom::text_of(dom::first(&doc, ".detail-info-title")));
        let img = dom::first(&doc, ".detail-img img");
        let poster = [dom::attr_of(img, "data-original"), dom::attr_of(img, "src"), dom::attr_of(dom::first(&doc, r#"meta[property="og:image"]"#), "content")]
            .into_iter()
            .flatten()
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        let description = dom::attr_of(dom::first(&doc, r#"meta[name="description"]"#), "content").unwrap_or("");
        let synopsis = OWN.replace(js_trim(&LEAD.replace(description, "")), "").to_string();
        let tabs: Vec<(String, String)> = dom::all(&doc, ".playlist-tab-box .tab-item").into_iter().map(|t| (js_trim(&dom::text(t)).to_string(), dom::attr(t, "data-target").unwrap_or("").to_string())).collect();
        let mut episodes: Vec<Map<String, Value>> = Vec::new();
        for (index, list) in dom::all(&doc, ".ewave-playlist-content").into_iter().enumerate() {
            let id = dom::attr(list, "id").unwrap_or("");
            let tab = tabs.iter().find(|(_, target)| *target == format!("#{id}")).or(tabs.get(index)).map(|(n, _)| n.as_str()).unwrap_or("");
            let dub = (index > 0 && !SUB.is_match(tab)) || DUB.is_match(tab);
            for a in dom::find(list, r#"a[href*="/watch/"]"#) {
                let href = absolute_url(dom::attr(a, "href").unwrap_or(""), Some(WEB));
                let mut info = episode_label_info(Some(&json!(js_trim(&dom::text(a)))));
                if !info.get("number").is_some_and(truthy) && !info.get("special").is_some_and(truthy) {
                    let from_url = FROM_URL.captures(&href).map(|c| js_number(Some(&json!(&c[1])))).filter(|n| *n != 0.0 && !n.is_nan());
                    if let Some(n) = from_url {
                        info.insert("name".into(), json!(js_number_format(n)));
                        info.insert("number".into(), json_number(n));
                    }
                }
                if !episodes.iter().any(|e| e.get("url").and_then(Value::as_str) == Some(href.as_str())) {
                    info.insert("url".into(), json!(href));
                    info.insert("dub".into(), json!(dub));
                    info.insert("provider".into(), json!("linkani"));
                    episodes.push(info);
                }
            }
        }
        let info_text = spaced(&dom::text_of(dom::first(&doc, ".box.tv")));
        let native = NATIVE.captures(&info_text).map(|c| js_trim(&c[1]).to_string()).unwrap_or_default();
        let year_text = field.get("년").map(|f| f.text.clone()).unwrap_or_default();
        let air_year = AIRED.captures(&info_text).map(|c| c[1].to_string()).or_else(|| YEAR.find(&year_text).map(|m| m.as_str().to_string())).unwrap_or_default();
        let star = dom::attr_of(dom::first(&doc, ".ewave-star"), "score").map(str::to_string);
        (field, title, poster, synopsis, episodes, native, air_year, star)
    };
    for dub in [false, true] {
        let order: Vec<usize> = (0..episodes.len()).filter(|&i| episodes[i].get("dub") == Some(&json!(dub))).collect();
        number_titled_in(&mut episodes, &order);
    }
    let flag = |e: &Map<String, Value>, key: &str| if e.get(key).is_some_and(truthy) { 1.0 } else { 0.0 };
    episodes.sort_by(|a, b| super::by(flag(a, "dub") - flag(b, "dub")).then_with(|| super::by(flag(a, "special") - flag(b, "special"))).then_with(|| super::by(number_or(a.get("number"), 0.0) - number_or(b.get("number"), 0.0))));
    let poster_id = POSTER_ID.captures(&poster).map(|c| js_number(Some(&json!(&c[1])))).filter(|n| *n != 0.0 && !n.is_nan());
    let ids = match poster_id {
        Some(id) => Some(json!({ "anilistId": json_number(id), "malId": null })),
        None if !native.is_empty() && !has_hangul(&native) => super::ohli24::anilist_ids(app.clone(), native.clone(), Some(air_year.clone())).await,
        None => None,
    };
    let ids = ids.and_then(|v| v.as_object().cloned());
    if let Some(ids) = &ids {
        for episode in episodes.iter_mut().filter(|e| !e.get("special").is_some_and(truthy)) {
            for (k, v) in ids {
                episode.insert(k.clone(), v.clone());
            }
        }
    }
    let year_text = field.get("년").map(|f| f.text.as_str()).unwrap_or("");
    let total = DIGITS.find(field.get("총화수").map(|f| f.text.as_str()).unwrap_or("")).map(|m| js_number(Some(&json!(m.as_str())))).filter(|n| *n != 0.0 && !n.is_nan());
    let names = |key: &str| json!(field.get(key).map(|f| f.links.iter().map(|n| json!({ "name": n })).collect::<Vec<_>>()).unwrap_or_default());
    let mut data = anime.clone();
    for (k, v) in ids.iter().flatten() {
        data.insert(k.clone(), v.clone());
    }
    let image = or(&[anime.get("images").and_then(|i| i.get("webp")).and_then(|w| w.get("large_image_url"))]).cloned().unwrap_or(json!(""));
    data.insert("title_japanese".into(), if native.is_empty() { or(&[anime.get("title_japanese")]).cloned().unwrap_or(json!("")) } else { json!(native) });
    match (title.is_empty(), anime.get("title")) {
        (false, _) => {
            data.insert("title".into(), json!(title));
        }
        (true, Some(t)) => {
            data.insert("title".into(), t.clone());
        }
        (true, None) => {}
    }
    data.insert("images".into(), json!({ "webp": { "large_image_url": if poster.is_empty() { image } else { json!(absolute_url(&poster, Some(WEB))) } } }));
    data.insert("synopsis".into(), if synopsis.is_empty() { or(&[anime.get("synopsis")]).cloned().unwrap_or(json!("")) } else { json!(synopsis) });
    let score = star.map(|s| js_number(Some(&json!(s)))).filter(|n| *n != 0.0 && !n.is_nan());
    data.insert("score".into(), score.map(json_number).or_else(|| or(&[anime.get("score")]).cloned()).unwrap_or(Value::Null));
    data.insert("genres".into(), names("장르"));
    data.insert("studios".into(), names("제작사"));
    data.insert("year".into(), YEAR.find(year_text).map(|m| json!(m.as_str())).or_else(|| or(&[anime.get("year")]).cloned()).unwrap_or(json!("")));
    let kind = field.get("분류").map(|f| f.text.clone()).filter(|t| !t.is_empty());
    data.insert("type".into(), kind.map(Value::from).or_else(|| or(&[anime.get("type")]).cloned()).unwrap_or(json!("TV")));
    let integer = |e: &Map<String, Value>| e.get("number").and_then(Value::as_f64).filter(|n| n.fract() == 0.0).unwrap_or(0.0);
    data.insert("availableEpisodes".into(), json_number(highest(episodes.iter().map(integer))));
    data.insert("totalEpisodes".into(), total.map(json_number).or_else(|| or(&[anime.get("totalEpisodes")]).cloned()).unwrap_or(Value::Null));
    let subbed = episodes.iter().filter(|e| e.get("dub") != Some(&json!(true))).count();
    data.insert("episodes".into(), total.map(json_number).unwrap_or(if subbed > 0 { json!(subbed) } else { Value::Null }));
    let unavailable = episodes.is_empty();
    Ok(json!({ "data": data, "episodes": episodes, "unavailable": unavailable }))
}

/// Today's weekday in Korea (0 Sunday).
fn weekday_now() -> usize {
    let days = ((super::now_ms() + super::LOCAL_OFFSET_MS) / 86_400_000.0).floor() as i64;
    (days + 4).rem_euclid(7) as usize
}

/// Home rails: this year's shows, newest update first (two pages); 방영 중: today's weekday.
pub async fn home(app: &App, season: bool) -> Answer {
    let (year, _) = catalog::season_now();
    if season {
        let pages = futures_util::future::join_all([1, 2].map(|n| {
            let url = format!("{WEB}/list/2/year/{year}/{}", if n > 1 { format!("page/{n}/") } else { String::new() });
            async move { fetch(app, &url).await }
        }))
        .await;
        let pages: Vec<String> = pages.into_iter().collect::<Result<_, _>>()?;
        let mut data: Vec<Value> = Vec::new();
        for html in pages {
            for item in items(&html) {
                if !data.iter().any(|known| known["mal_id"] == item["mal_id"]) {
                    data.push(item);
                }
            }
        }
        return Ok(json!({ "data": data, "label": format!("{year}년") }));
    }
    let data = items(&fetch(app, &format!("{WEB}/list/2/class/{}/", enc(DAYS[weekday_now()]))).await?);
    Ok(json!({ "data": data, "label": "" }))
}

fn search_url(text: &str, at: f64) -> String {
    format!("{WEB}/view/{}?wd={}", if at > 1.0 { format!("page/{}/", js_number_format(at)) } else { String::new() }, enc(text))
}

pub async fn catalog(app: &App, query: Option<&str>, offset: &Value) -> Answer {
    let page = number_or(Some(offset), 1.0).max(1.0);
    let url = match query {
        Some(q) => search_url(q, page),
        None => format!("{WEB}/list/2/{}", if page > 1.0 { format!("page/{}/", js_number_format(page)) } else { String::new() }),
    };
    let data = items(&fetch(app, &url).await?);
    if let Some(q) = query.filter(|_| page == 1.0 && data.is_empty()) {
        let spaced = search_ignoring_spaces(q, |text| async move { Ok(items(&fetch(app, &search_url(&text, 1.0)).await?)) }, |item| vec![item.get("title").map(text).unwrap_or_default()]).await;
        return Ok(json!({ "data": spaced, "offset": 1, "nextOffset": null, "done": true }));
    }
    let done = data.is_empty() || (query.is_some() && data.len() < 30);
    Ok(json!({ "data": data, "offset": json_number(page), "nextOffset": json_number(page + 1.0), "done": done }))
}

/// 인기순: today's most watched.
pub async fn popular(app: &App, offset: &Value) -> Answer {
    let page = number_or(Some(offset), 1.0).max(1.0);
    let data = items(&fetch(app, &format!("{WEB}/label/topday/{}", if page > 1.0 { format!("page/{}/", js_number_format(page)) } else { String::new() })).await?);
    let done = data.is_empty();
    Ok(json!({ "data": data, "offset": json_number(page), "nextOffset": json_number(page + 1.0), "done": done }))
}

pub async fn updates_page(app: &App, number: f64) -> Result<Vec<Value>, String> {
    Ok(items(&fetch(app, &format!("{WEB}/list/2/{}", if number > 1.0 { format!("page/{}/", js_number_format(number)) } else { String::new() })).await?))
}

fn weekdays() -> Vec<Value> {
    DAYS.iter().map(|d| option(d, &format!("{d}요일"))).collect()
}

pub async fn facets(app: &App) -> Answer {
    static ROUTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/list/2/(class|year|lang)/([^/]+)/?$").unwrap());
    let html = fetch(app, &format!("{WEB}/list/2/")).await?;
    let doc = dom::load(&html);
    let base = url::Url::parse(WEB).ok();
    let (mut classes, mut years, mut langs) = (Vec::new(), Vec::new(), Vec::new());
    for a in dom::all(&doc, "a[href]") {
        let Some(path) = base.as_ref().and_then(|b| b.join(dom::attr(a, "href").unwrap_or("")).ok()).map(|u| u.path().to_string()) else { continue };
        let Some(c) = ROUTE.captures(&path) else { continue };
        // decodeURIComponent: a % not followed by two hex digits, or bytes that are not UTF-8, throw (skipped).
        let raw = c[2].replace('+', " ");
        let bytes = raw.as_bytes();
        if bytes.iter().enumerate().any(|(i, b)| *b == b'%' && !(bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit) && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit))) {
            continue;
        }
        let Ok(value) = percent_encoding::percent_decode_str(&raw).decode_utf8().map(|v| v.into_owned()) else { continue };
        match &c[1] {
            "class" if DAYS.contains(&value.as_str()) => {}
            "class" => classes.push(option(&value, &genre_name(&value))),
            "lang" => langs.push(option(&value, &format_name(&value))),
            _ => years.push(option(&value, &format!("{value}년"))),
        }
    }
    let (genres, formats) = (unique(classes), unique(langs));
    let mut year_options = unique(years);
    year_options.sort_by(|a, b| super::by(js_number(b.get("value")) - js_number(a.get("value"))));
    if genres.is_empty() && formats.is_empty() && year_options.is_empty() {
        return Err("링크애니 분류를 불러오지 못했습니다.".into());
    }
    let mut out = base_facets();
    out.insert("genres".into(), json!(genres));
    out.insert("formats".into(), json!(formats));
    out.insert("year".into(), json!(!year_options.is_empty()));
    out.insert("yearOptions".into(), json!(year_options));
    out.insert("extraFilters".into(), json!([select_filter("weekday", "방영 요일", weekdays())]));
    out.insert("sorts".into(), json!(["default", "updated"]));
    out.insert("note".into(), json!("장르·형태·연도·요일은 링크애니의 분류를 따릅니다. 분기 정보는 제공하지 않습니다."));
    Ok(Value::Object(out))
}

pub async fn browse(app: &App, f: Filters) -> Answer {
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:https?://|/)").unwrap());
    let page = f.offset.max(1.0);
    let weekday = f.extra("weekday").unwrap_or("");
    if !f.genre.is_empty() && !weekday.is_empty() {
        return Err("링크애니의 장르와 요일은 각각 선택해 주세요.".into());
    }
    let category = if f.genre.is_empty() { weekday } else { f.genre.as_str() };
    let mut route = String::new();
    if !category.is_empty() {
        route.push_str(&format!("class/{}/", enc(category)));
    }
    if !f.year.is_empty() {
        route.push_str(&format!("year/{}/", f.year));
    }
    if !f.format.is_empty() {
        route.push_str(&format!("lang/{}/", enc(&f.format)));
    }
    if page > 1.0 {
        route.push_str(&format!("page/{}/", js_number_format(page)));
    }
    let html = fetch(app, &format!("{WEB}/list/2/{route}")).await?;
    let raw = items(&html);
    let next = {
        let doc = dom::load(&html);
        dom::all(&doc, "a[href]").into_iter().find(|a| js_trim(&dom::text(*a)) == "→").and_then(|a| dom::attr(a, "href")).map(str::to_string)
    };
    let done = raw.is_empty() || next.is_some_and(|n| !LINK.is_match(&n));
    let data: Vec<Value> = raw
        .into_iter()
        .map(|mut item| {
            if !f.format.is_empty() {
                item["type"] = json!(f.format);
            }
            item
        })
        .collect();
    Ok(json!({ "data": data, "nextOffset": json_number(page + 1.0), "done": done }))
}

/// 방영표: the weekday's list, every page of it (30 at most).
pub async fn schedule_items(app: &App, day: i64) -> Result<Vec<Value>, String> {
    let base = format!("{WEB}/list/2/class/{}/", enc(DAYS[day as usize]));
    let mut result: indexmap::IndexMap<String, Value> = indexmap::IndexMap::new();
    let mut url = base.clone();
    for page in 1..=30 {
        let html = fetch(app, &url).await?;
        let next = format!("{base}page/{}/", page + 1);
        let more = {
            let doc = dom::load(&html);
            if dom::first(&doc, ".vod-list, .vod-item, .page-container").is_none() {
                return Err("링크애니 요일 목록을 읽지 못했습니다.".into());
            }
            let here = url::Url::parse(&url).ok();
            dom::all(&doc, "a[href]").into_iter().any(|a| here.as_ref().and_then(|h| h.join(dom::attr(a, "href").unwrap_or("")).ok()).is_some_and(|u| u.as_str() == next))
        };
        for anime in items(&html) {
            result.insert(super::js_text(&anime["mal_id"]), schedule_entry(anime));
        }
        if !more {
            return Ok(result.into_values().collect());
        }
        url = next;
    }
    Err("링크애니 방영표 페이지가 너무 많습니다.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards() {
        let html = r#"<div class="vod-item"><a href="/ani/123/"><div data-original="/p.jpg"></div></a><div class="vod-item-title"> 귀멸의
            칼날 </div><div class="vod-item-desc">12 / 24 2024 극장판</div><span class="vod-item-score">8.5</span></div>
            <div class="vod-item"><a href="/ani/123/"><div class="vod-item-title">dup</div></a></div>"#;
        let list = items(html);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["title"], json!("귀멸의 칼날"));
        assert_eq!(list[0]["availableEpisodes"], json!(12));
        assert_eq!(list[0]["totalEpisodes"], json!(24));
        assert_eq!(list[0]["year"], json!("2024"));
        assert_eq!(list[0]["type"], json!("Movie"));
        assert_eq!(list[0]["score"], json!(8.5));
        assert_eq!(list[0]["images"]["webp"]["large_image_url"], json!(format!("{WEB}/p.jpg")));
    }

    #[test]
    fn html_fixture_resilience() {
        assert!(items("").is_empty());
        assert!(items("<html><body><div>no cards here</div></body></html>").is_empty());
        let fixture = r#"
            <div class="vod-list">
                <div class="vod-item">
                    <a href="/ani/501/"><img src="https://cdn.example/a.webp" /></a>
                    <div class="vod-item-title">장송의 프리렌</div>
                    <div class="vod-item-desc">28화 2023</div>
                </div>
                <div class="vod-item">
                    <a href="/not-ani/999/"></a>
                    <div class="vod-item-title">무시됨</div>
                </div>
                <div class="vod-item">
                    <a href="/ani/502/"><div data-original="/b.jpg"></div></a>
                    <div class="vod-item-title">던전밥</div>
                    <div class="vod-item-desc">24 / 24 2024</div>
                    <span class="vod-item-score">N/A</span>
                </div>
            </div>
        "#;
        let parsed = items(fixture);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0]["title"], json!("장송의 프리렌"));
        assert_eq!(parsed[0]["year"], json!("2023"));
        assert_eq!(parsed[1]["title"], json!("던전밥"));
        assert_eq!(parsed[1]["availableEpisodes"], json!(24));
    }

    #[test]
    fn set_cookie_parsing_and_expiry() {
        let mut jar = BTreeMap::new();
        apply_set_cookies(
            &mut jar,
            &[
                "anilife_session=abc123; Path=/; HttpOnly; Secure; SameSite=Lax".into(),
                "user_id=42; Path=/; Secure".into(),
                "user_name=%EB%9D%BC%EC%9D%BC%EB%9D%BD; Path=/".into(),
            ],
        );
        assert_eq!(jar.get("anilife_session").map(String::as_str), Some("abc123"));
        assert_eq!(decode_cookie_value(jar.get("user_name").unwrap()), "라일락");
        assert_eq!(
            format_cookie_header(&jar).as_deref(),
            Some("anilife_session=abc123; user_id=42; user_name=%EB%9D%BC%EC%9D%BC%EB%9D%BD")
        );

        apply_set_cookies(
            &mut jar,
            &[
                "anilife_session=deleted; expires=Thu, 01 Jan 1970 00:00:01 GMT; Max-Age=0; path=/".into(),
                "user_id=; Max-Age=0; path=/".into(),
            ],
        );
        assert!(!jar.contains_key("anilife_session"));
        assert!(!jar.contains_key("user_id"));
        assert!(jar.contains_key("user_name"));
    }
}
