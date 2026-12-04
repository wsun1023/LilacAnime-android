//! The one door to AniList's GraphQL API and to TMDB for the whole app (anilist-client.cjs, tmdb-client.cjs): Node's
//! own lookups (the catalog's Korean titles, the subtitle sites) come here too (anilist:request, tmdb:request), so
//! the spacing and the servers' cooldowns count every request.
//! - AniList: requests spaced by 150 ms, held back while the server says none are left or after a 429; one that would
//!   wait longer than `maxWait` fails at once ('rate-limit'). TMDB: screen requests first, spaced by 40 ms; background
//!   ones (the catalog index) only when no screen request waits, spaced by 150 ms; a cooldown over 30 s fails them.
//! - The same question asked again while it runs shares that request; an answer is kept (AniList 10 min, TMDB 6 h).
//! - A failure carries its code ('rate-limit' | 'timeout' | 'network' | 'response' | 'http', AniList 'graphql', TMDB
//!   'auth'), status and retryAfterMs, as Node's errors do.

use futures_util::future::{BoxFuture, FutureExt, Shared};
use indexmap::IndexMap;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::oneshot;

pub fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0)
}

async fn sleep_ms(ms: f64) {
    if ms > 0.0 {
        tokio::time::sleep(Duration::from_millis(ms.ceil() as u64)).await;
    }
}

#[derive(Clone, Debug)]
pub struct ApiError {
    pub code: &'static str,
    pub status: u16,
    pub retry_after_ms: f64,
    pub message: String,
}

impl ApiError {
    /// As Node's error object, for Node's callers: {message, code, status, retryAfterMs}.
    pub fn to_json(&self) -> Value {
        json!({ "message": self.message, "code": self.code, "status": self.status, "retryAfterMs": super::super::json_number(self.retry_after_ms) })
    }
}

fn anilist_error(code: &'static str, status: u16, retry_after_ms: f64) -> ApiError {
    let message = match code {
        "rate-limit" => "AniList 요청이 많아 잠시 기다려야 합니다.".to_string(),
        "timeout" => "AniList 응답 시간이 초과됐습니다.".to_string(),
        "network" => "AniList에 연결하지 못했습니다.".to_string(),
        "response" => "AniList 응답을 읽지 못했습니다.".to_string(),
        "graphql" => "AniList가 요청을 처리하지 못했습니다.".to_string(),
        _ => format!("AniList HTTP {status}"),
    };
    ApiError { code, status, retry_after_ms, message }
}

fn tmdb_error(code: &'static str, status: u16, retry_after_ms: f64) -> ApiError {
    let message = match code {
        "auth" => "TMDB API 키가 올바르지 않거나 사용할 권한이 없습니다.".to_string(),
        "rate-limit" => "TMDB 요청이 많아 잠시 기다려야 합니다.".to_string(),
        "timeout" => "TMDB 응답 시간이 초과됐습니다.".to_string(),
        "network" => "TMDB에 연결하지 못했습니다.".to_string(),
        "response" => "TMDB 응답을 읽지 못했습니다.".to_string(),
        _ => format!("TMDB HTTP {status}"),
    };
    ApiError { code, status, retry_after_ms, message }
}

/// Retry-After as milliseconds: seconds, or an HTTP date.
fn retry_after(response: &reqwest::Response) -> f64 {
    let Some(header) = response.headers().get("retry-after").and_then(|v| v.to_str().ok()) else { return 0.0 };
    let seconds = !header.is_empty() && header.split_once('.').map_or(header, |(a, _)| a).bytes().all(|b| b.is_ascii_digit()) && header.parse::<f64>().is_ok();
    if seconds {
        return (header.parse::<f64>().unwrap() * 1000.0).max(0.0);
    }
    let date = httpdate(header).map(|t| t - now_ms()).unwrap_or(-now_ms());
    date.max(0.0)
}

/// An HTTP date (IMF-fixdate, "Sun, 06 Nov 1994 08:49:37 GMT") as epoch milliseconds.
fn httpdate(text: &str) -> Option<f64> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }
    let day: i64 = parts[1].parse().ok()?;
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|m| m.eq_ignore_ascii_case(parts[2]))? as i64 + 1;
    let year: i64 = parts[3].parse().ok()?;
    let hms: Vec<i64> = parts[4].split(':').map(|p| p.parse().ok()).collect::<Option<Vec<_>>>()?;
    if hms.len() != 3 {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm).
    let (y, m) = if month <= 2 { (year - 1, month + 9) } else { (year, month - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86400 + hms[0] * 3600 + hms[1] * 60 + hms[2]) * 1000) as f64)
}

type Pending = Shared<BoxFuture<'static, Result<Value, ApiError>>>;

fn shared(task: tokio::task::JoinHandle<Result<Value, ApiError>>, failed: fn() -> ApiError) -> Pending {
    async move { task.await.unwrap_or_else(|_| Err(failed())) }.boxed().shared()
}

/// A cache kept in insertion order, the oldest dropped past its size (as a JavaScript Map).
fn keep(cache: &mut IndexMap<String, (f64, Value)>, id: String, value: Value, size: usize) {
    cache.insert(id, (now_ms(), value));
    if cache.len() > size {
        cache.shift_remove_index(0);
    }
}

// ---------------------------------------------------------------------------------------------------------- AniList

#[derive(Default)]
struct AniListState {
    last_start: Option<f64>,
    blocked_until: f64,
    cache: IndexMap<String, (f64, Value)>,
    inflight: HashMap<String, Pending>,
}

#[derive(Default)]
pub struct AniList {
    /// Turns are taken one after another.
    turn: Arc<tokio::sync::Mutex<()>>,
    state: Arc<Mutex<AniListState>>,
}

const ANILIST_INTERVAL: f64 = 150.0;
const ANILIST_TTL: f64 = 10.0 * 60.0 * 1000.0;

fn anilist_endpoint() -> String {
    std::env::var("LILAC_ANILIST_API").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "https://graphql.anilist.co".into())
}

impl AniList {
    /// The answer's data (never null: {} when AniList has no such entry). `cache`: whether the answer is kept;
    /// `max_wait`: how long a turn may be waited for.
    pub async fn request(&self, web: &reqwest::Client, user_agent: &str, query: &str, variables: Value, cache: bool, max_wait: f64) -> Result<Value, ApiError> {
        let body = serde_json::to_string(&json!({ "query": query, "variables": variables })).unwrap_or_default();
        let pending = {
            let mut state = self.state.lock().unwrap();
            if let Some((time, value)) = state.cache.get(&body) {
                if now_ms() - time < ANILIST_TTL {
                    return Ok(value.clone());
                }
                state.cache.shift_remove(&body);
            }
            if let Some(running) = state.inflight.get(&body) {
                running.clone()
            } else {
                let (turn, shared_state, web, agent, key) = (self.turn.clone(), self.state.clone(), web.clone(), user_agent.to_string(), body.clone());
                let task = tokio::spawn(async move {
                    let result = anilist_send(&turn, &shared_state, &web, &agent, key.clone(), max_wait).await;
                    let mut state = shared_state.lock().unwrap();
                    if let (Ok(value), true) = (&result, cache) {
                        keep(&mut state.cache, key.clone(), value.clone(), 400);
                    }
                    state.inflight.remove(&key);
                    result
                });
                let running = shared(task, || anilist_error("network", 0, 0.0));
                state.inflight.insert(body, running.clone());
                running
            }
        };
        pending.await
    }
}

async fn anilist_turn(turn: &tokio::sync::Mutex<()>, state: &Mutex<AniListState>, limit: f64) -> Result<(), ApiError> {
    let _turn = turn.lock().await;
    let delay = {
        let state = state.lock().unwrap();
        state.last_start.map_or(f64::NEG_INFINITY, |t| t + ANILIST_INTERVAL).max(state.blocked_until) - now_ms()
    };
    if delay > limit {
        return Err(anilist_error("rate-limit", 429, delay));
    }
    sleep_ms(delay).await;
    state.lock().unwrap().last_start = Some(now_ms());
    Ok(())
}

async fn anilist_send(turn: &tokio::sync::Mutex<()>, state: &Mutex<AniListState>, web: &reqwest::Client, agent: &str, body: String, limit: f64) -> Result<Value, ApiError> {
    for attempt in 0.. {
        anilist_turn(turn, state, limit).await?;
        let sent = web
            .post(anilist_endpoint())
            .timeout(Duration::from_secs(20))
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("User-Agent", agent)
            .body(body.clone())
            .send()
            .await;
        let failure = match sent {
            Err(error) => anilist_error(if error.is_timeout() { "timeout" } else { "network" }, 0, 0.0),
            Ok(response) => {
                // None left in this minute: wait for the reset the server names (a unix time in seconds).
                let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
                if let Some(remaining) = header("x-ratelimit-remaining") {
                    let remaining = super::super::js_number(Some(&Value::String(remaining)));
                    let reset = header("x-ratelimit-reset").map_or(f64::NAN, |r| super::super::js_number(Some(&Value::String(r))));
                    if remaining.is_finite() && remaining <= 0.0 && reset > 0.0 {
                        let mut s = state.lock().unwrap();
                        s.blocked_until = s.blocked_until.max(reset * 1000.0 + 250.0);
                    }
                }
                let status = response.status().as_u16();
                if response.status().is_success() {
                    match response.json::<Value>().await {
                        Err(_) => anilist_error("response", 0, 0.0),
                        Ok(root) => {
                            // "Not Found" is an answer (no such entry): the data's null says so.
                            if let Some(data) = root.get("data").filter(|d| d.is_object()) {
                                return Ok(data.clone());
                            }
                            let not_found = root.get("errors").and_then(Value::as_array).is_some_and(|errors| {
                                errors.iter().any(|e| super::super::js_number(e.get("status")) == 404.0)
                            });
                            if not_found {
                                return Ok(json!({}));
                            }
                            if root.is_null() {
                                anilist_error("response", 0, 0.0)
                            } else {
                                anilist_error("graphql", 0, 0.0)
                            }
                        }
                    }
                } else {
                    let wait = retry_after(&response);
                    if status == 404 {
                        return Ok(json!({}));
                    }
                    anilist_error(if status == 429 { "rate-limit" } else { "http" }, status, wait)
                }
            }
        };
        if failure.status == 429 {
            let mut s = state.lock().unwrap();
            s.blocked_until = s.blocked_until.max(now_ms() + failure.retry_after_ms.max(5000.0));
        }
        let transient = failure.status == 429 || failure.status >= 500 || failure.code == "network";
        if !transient || attempt >= 2 {
            return Err(failure);
        }
        if failure.status != 429 {
            sleep_ms(600.0 * f64::from(attempt + 1)).await;
        }
    }
    unreachable!()
}

// ------------------------------------------------------------------------------------------------------------- TMDB

struct Ticket {
    background: Arc<AtomicBool>,
    ready: oneshot::Sender<Result<(), ApiError>>,
}

#[derive(Default)]
struct TmdbState {
    front: VecDeque<Ticket>,
    back: VecDeque<Ticket>,
    last_start: Option<f64>,
    blocked_until: f64,
    pumping: bool,
    cache: IndexMap<String, (f64, Value)>,
    inflight: HashMap<String, (Arc<AtomicBool>, Pending)>,
}

#[derive(Default)]
pub struct Tmdb {
    state: Arc<Mutex<TmdbState>>,
}

const TMDB_INTERVAL: f64 = 40.0;
const TMDB_BACKGROUND_INTERVAL: f64 = 150.0;
const TMDB_TTL: f64 = 6.0 * 60.0 * 60.0 * 1000.0;

fn tmdb_base() -> String {
    std::env::var("LILAC_TMDB_API").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "https://api.themoviedb.org/3".into())
}

fn start_pump(state: &Arc<Mutex<TmdbState>>) {
    {
        let mut s = state.lock().unwrap();
        if s.pumping {
            return;
        }
        s.pumping = true;
    }
    let state = state.clone();
    tokio::spawn(async move {
        loop {
            let wait = {
                let mut s = state.lock().unwrap();
                if s.front.is_empty() && s.back.is_empty() {
                    s.pumping = false;
                    return;
                }
                // Long server cooldowns are handed back to the callers, not held open here.
                let now = now_ms();
                if s.blocked_until - now > 30000.0 {
                    let left = s.blocked_until - now;
                    let mut tickets: Vec<Ticket> = s.front.drain(..).collect();
                    tickets.extend(s.back.drain(..));
                    for ticket in tickets {
                        let _ = ticket.ready.send(Err(tmdb_error("rate-limit", 429, left)));
                    }
                    s.pumping = false;
                    return;
                }
                let back = s.front.is_empty();
                let ready = s.last_start.map_or(f64::NEG_INFINITY, |t| t + if back { TMDB_BACKGROUND_INTERVAL } else { TMDB_INTERVAL }).max(s.blocked_until);
                if ready > now {
                    Some(ready - now)
                } else {
                    s.last_start = Some(now);
                    let ticket = if back { s.back.pop_front() } else { s.front.pop_front() };
                    if let Some(ticket) = ticket {
                        let _ = ticket.ready.send(Ok(()));
                    }
                    None
                }
            };
            // A screen request that comes in meanwhile is looked at again after this wait.
            if let Some(ms) = wait {
                sleep_ms(ms).await;
            }
        }
    });
}

async fn tmdb_turn(state: &Arc<Mutex<TmdbState>>, background: &Arc<AtomicBool>) -> Result<(), ApiError> {
    let (ready, wait) = oneshot::channel();
    {
        let mut s = state.lock().unwrap();
        let ticket = Ticket { background: background.clone(), ready };
        if background.load(Ordering::SeqCst) {
            s.back.push_back(ticket);
        } else {
            s.front.push_back(ticket);
        }
    }
    start_pump(state);
    wait.await.unwrap_or_else(|_| Err(tmdb_error("network", 0, 0.0)))
}

/// A background request still waiting moves to the screen lane when the screen asks for the same thing.
fn promote(state: &Arc<Mutex<TmdbState>>, background: &Arc<AtomicBool>) {
    if !background.swap(false, Ordering::SeqCst) {
        return;
    }
    {
        let mut s = state.lock().unwrap();
        if let Some(index) = s.back.iter().position(|t| Arc::ptr_eq(&t.background, background)) {
            let ticket = s.back.remove(index).unwrap();
            s.front.push_back(ticket);
        }
    }
    start_pump(state);
}

async fn tmdb_send(state: &Arc<Mutex<TmdbState>>, web: &reqwest::Client, url: String, key: String, bearer: bool, background: Arc<AtomicBool>) -> Result<Value, ApiError> {
    for attempt in 0..i32::MAX {
        tmdb_turn(state, &background).await?;
        let mut request = web.get(&url).timeout(Duration::from_secs(20)).header("Accept", "application/json");
        if bearer {
            request = request.header("Authorization", format!("Bearer {key}"));
        }
        let failure = match request.send().await {
            Err(error) => tmdb_error(if error.is_timeout() { "timeout" } else { "network" }, 0, 0.0),
            Ok(response) => {
                let status = response.status().as_u16();
                if response.status().is_success() {
                    match response.json::<Value>().await {
                        Ok(value) => return Ok(value),
                        Err(_) => tmdb_error("response", 0, 0.0),
                    }
                } else {
                    let wait = retry_after(&response);
                    let code = match status {
                        401 | 403 => "auth",
                        429 => "rate-limit",
                        _ => "http",
                    };
                    tmdb_error(code, status, wait)
                }
            }
        };
        let delay = failure.retry_after_ms.max(1000.0 * 2f64.powi(attempt));
        if failure.status == 429 {
            let mut s = state.lock().unwrap();
            s.blocked_until = s.blocked_until.max(now_ms() + delay);
        }
        let transient = failure.status == 0 || failure.status == 408 || failure.status == 429 || failure.status >= 500;
        if !transient || attempt >= 2 || delay > 30000.0 {
            return Err(failure);
        }
        if failure.status != 429 {
            sleep_ms(delay).await;
        }
    }
    unreachable!()
}

impl Tmdb {
    /// TMDB's answer for `pathname` with `params`, by the user's key (a v4 token when it has a dot, else a v3 key).
    pub async fn request(&self, web: &reqwest::Client, pathname: &str, params: &[(String, String)], key: &str, background: bool) -> Result<Value, ApiError> {
        if key.is_empty() {
            return Err(tmdb_error("auth", 0, 0.0));
        }
        let bearer = key.contains('.');
        let mut url = url::Url::parse(&format!("{}{pathname}", tmdb_base())).map_err(|_| tmdb_error("network", 0, 0.0))?;
        {
            // URLSearchParams.set: a name given twice keeps its first place with the last value.
            let mut pairs: Vec<(String, String)> = url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
            let mut set = |name: &str, value: &str| match pairs.iter().position(|(k, _)| k == name) {
                Some(at) => {
                    pairs[at].1 = value.to_string();
                    let mut seen = false;
                    pairs.retain(|(k, _)| k != name || !std::mem::replace(&mut seen, true));
                }
                None => pairs.push((name.to_string(), value.to_string())),
            };
            for (name, value) in params {
                set(name, value);
            }
            if !bearer {
                set("api_key", key);
            }
            if pairs.is_empty() {
                url.set_query(None);
            } else {
                url.query_pairs_mut().clear().extend_pairs(pairs);
            }
        }
        let url = url.to_string();
        let id = format!("{} {url}", if bearer { key } else { "" });
        let pending = {
            let mut s = self.state.lock().unwrap();
            if let Some((time, value)) = s.cache.get(&id) {
                if now_ms() - time < TMDB_TTL {
                    return Ok(value.clone());
                }
                s.cache.shift_remove(&id);
            }
            if let Some((flag, running)) = s.inflight.get(&id) {
                let (flag, running) = (flag.clone(), running.clone());
                drop(s);
                if !background {
                    promote(&self.state, &flag);
                }
                running
            } else {
                let flag = Arc::new(AtomicBool::new(background));
                let (state, web, key_owned, id_owned, flag_task) = (self.state.clone(), web.clone(), key.to_string(), id.clone(), flag.clone());
                let task = tokio::spawn(async move {
                    let result = tmdb_send(&state, &web, url, key_owned, bearer, flag_task.clone()).await;
                    let mut s = state.lock().unwrap();
                    if let (Ok(value), false) = (&result, flag_task.load(Ordering::SeqCst)) {
                        keep(&mut s.cache, id_owned.clone(), value.clone(), 500);
                    }
                    s.inflight.remove(&id_owned);
                    result
                });
                let running = shared(task, || tmdb_error("network", 0, 0.0));
                s.inflight.insert(id, (flag, running.clone()));
                running
            }
        };
        pending.await
    }
}

/// Params as given by Node ({name: value}), each value as String() writes it.
pub fn params_of(value: Option<&Value>) -> Vec<(String, String)> {
    value.and_then(Value::as_object).map(|map: &Map<String, Value>| map.iter().map(|(k, v)| (k.clone(), super::super::js_string(Some(v)))).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(httpdate("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784111777000.0));
    }
}
