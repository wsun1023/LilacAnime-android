//! main.cjs' subtitle:prepare: the next episode's subtitle translated ahead (and synced with its site track) while this
//! one plays, by the side its own translation will use, so it opens with it. subtitle-source.js picks what to translate:
//! the site's Japanese track, Jimaku's Japanese file, another site's Japanese track, then the English ones.

use super::run;
use crate::ipc::subfile::is_korean;
use crate::ipc::{js_number, js_string, text, truthy, Answer};
use crate::server::App;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};

#[derive(Default)]
pub struct State {
    /// `${provider}:${id}:${episode}:${side}:${jimaku}` of the episodes asked for once already.
    prepared: Mutex<HashSet<String>>,
    /// One at a time, in the order asked (Node's `preparing` chain).
    turn: tokio::sync::Mutex<()>,
}

type Boxed<'a> = Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>>;

/// Another door's answer (as Node's rustInvoke: an error, or a door Rust does not have, is an error).
fn door<'a>(app: &'a Arc<App>, channel: &'static str, args: Vec<Value>) -> Boxed<'a> {
    Box::pin(async move {
        let answer = match channel {
            "provider:resolve" | "subtitle:remote" => crate::ipc::play::call(app, channel, &args).await,
            "subtitle:prepare-sync" => crate::ipc::subsync::call(app, channel, &args).await,
            _ => crate::ipc::subfind::call(app, channel, &args).await,
        };
        answer.unwrap_or_else(|| Err(format!("{channel} is not Rust's")))
    })
}

fn tracks_of(value: &Value) -> Vec<Value> {
    value.get("tracks").and_then(Value::as_array).cloned().unwrap_or_default()
}

/// siteTracks(): Re:Anime's tracks are on its player page; Miruro's come with the stream.
async fn site_tracks(app: &Arc<App>, item: &Value) -> (Vec<Value>, String) {
    let provider = item.get("provider").and_then(Value::as_str).unwrap_or("");
    let found = match provider {
        "reanime" => door(app, "provider:subtitle-tracks", vec![item.clone()]).await.map(|r| (tracks_of(&r), text(r.get("referer").unwrap_or(&Value::Null)))),
        "miruro" => door(app, "provider:resolve", vec![item.clone()]).await.map(|s| (s.get("subtitleTracks").and_then(Value::as_array).cloned().unwrap_or_default(), text(s.get("referer").unwrap_or(&Value::Null)))),
        _ => Ok((Vec::new(), String::new())),
    };
    found.unwrap_or_default()
}

/// episodeTracks(): the site's own tracks and the other sites' (all of them when the site has none, else a Korean one
/// beside them).
async fn episode_tracks(app: &Arc<App>, item: &Value, anime: &Value, other_sites: bool) -> (Vec<Value>, String) {
    let (own, referer) = site_tracks(app, item).await;
    if !other_sites || own.iter().any(is_korean) {
        return (own, referer);
    }
    let or_empty = |v: &Value| if v.is_null() { json!({}) } else { v.clone() };
    let mut other = door(app, "provider:cross-site-tracks", vec![or_empty(item), or_empty(anime)]).await.map(|r| tracks_of(&r)).unwrap_or_default();
    if !own.iter().chain(&other).any(is_korean) {
        let korean = door(app, "provider:korean-site-tracks", vec![or_empty(item), or_empty(anime)]).await.ok().and_then(|r| r.as_array().cloned()).unwrap_or_default();
        other.extend(korean);
    }
    let tracks = if own.is_empty() { other } else { own.into_iter().chain(other.into_iter().filter(is_korean)).collect() };
    (tracks, referer)
}

/// subtitle-source.js' track(): the best track of a language.
fn best_track(tracks: &[(usize, &Value)], language: &str) -> Option<usize> {
    static SIGNS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)signs|songs|forced").unwrap());
    static JA_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:ja|jpn)(?:[-_]|$)").unwrap());
    static EN_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:en|eng)(?:[-_]|$)").unwrap());
    static JA_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)japanese|日本|일본").unwrap());
    static EN_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)english|영어").unwrap());
    static AI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)dubtitle|\(ai\)|\bai\b").unwrap());
    static FULL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)dialogue|full").unwrap());
    let (code, name) = if language == "ja" { (&*JA_CODE, &*JA_NAME) } else { (&*EN_CODE, &*EN_NAME) };
    let field = |t: &Value, k: &str| text(t.get(k).unwrap_or(&Value::Null));
    let mut found: Vec<(i32, usize)> = tracks
        .iter()
        .filter(|(_, t)| !SIGNS.is_match(&field(t, "label")) && (code.is_match(&field(t, "language")) || name.is_match(&format!("{} {}", field(t, "label"), field(t, "language")))))
        .map(|(i, t)| {
            let label = field(t, "label");
            (if t.get("crossSite").is_some_and(truthy) { 10 } else { 0 } + if AI.is_match(&label) { 2 } else if FULL.is_match(&label) { 0 } else { 1 }, *i)
        })
        .collect();
    found.sort_by_key(|x| x.0);
    found.first().map(|x| x.1)
}

struct Picked {
    jimaku: bool,
    /// The track or Jimaku file it was read from.
    value: Value,
    file: Value,
}

/// subtitle-source.js' resolve() (no tracks still loading here).
async fn resolve(app: &Arc<App>, tracks: &[Value], referer: &str, anime: &Value, episode: f64, jimaku: &str) -> Option<Picked> {
    let mut tried: HashSet<String> = HashSet::new();
    let read_track = |index: usize| {
        let track = &tracks[index];
        let referer = track.get("referer").filter(|r| truthy(r)).map(|r| js_string(Some(r))).unwrap_or_else(|| referer.to_string());
        door(app, "subtitle:remote", vec![track.get("url").cloned().unwrap_or(Value::Null), json!(referer)])
    };
    let own: Vec<(usize, &Value)> = tracks.iter().enumerate().filter(|(_, t)| !t.get("crossSite").is_some_and(truthy)).collect();
    let other: Vec<(usize, &Value)> = tracks.iter().enumerate().filter(|(_, t)| t.get("crossSite").is_some_and(truthy)).collect();
    if let Some(index) = best_track(&own, "ja") {
        tried.insert(format!("t{index}"));
        if let Ok(file) = read_track(index).await.filter_ok() {
            return Some(Picked { jimaku: false, value: tracks[index].clone(), file });
        }
    }
    let files = door(app, "jimaku:list", vec![anime.clone(), json!(episode), json!(jimaku)]).await.ok().and_then(|v| v.as_array().cloned()).unwrap_or_default();
    static ENGLISH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[. _-])(?:en|eng|english)(?:[. _-]|$)").unwrap());
    for (index, file) in files.iter().enumerate() {
        if ENGLISH.is_match(&text(file.get("name").unwrap_or(&Value::Null))) || !truthy(file) || !tried.insert(format!("j{index}")) {
            continue;
        }
        if let Ok(read) = door(app, "jimaku:download", vec![file.clone(), anime.clone(), json!(episode)]).await.filter_ok() {
            return Some(Picked { jimaku: true, value: file.clone(), file: read });
        }
    }
    for index in [best_track(&own, "ja"), best_track(&other, "ja"), best_track(&own, "en"), best_track(&other, "en")].into_iter().flatten() {
        if !tried.insert(format!("t{index}")) {
            continue;
        }
        if let Ok(file) = read_track(index).await.filter_ok() {
            return Some(Picked { jimaku: false, value: tracks[index].clone(), file });
        }
    }
    None
}

trait FilterOk {
    fn filter_ok(self) -> Result<Value, String>;
}

impl FilterOk for Result<Value, String> {
    /// A read that gave nothing counts as not found.
    fn filter_ok(self) -> Result<Value, String> {
        self.and_then(|v| if truthy(&v) { Ok(v) } else { Err(String::new()) })
    }
}

async fn prepare_episode(app: &Arc<App>, request: &Value, provider: &str, epoch: u64, key: &str) {
    let stale = || run::player_epoch(app) != epoch;
    let drop_key = || {
        app.ipc.translate.prepare.prepared.lock().remove(key);
    };
    if stale() {
        drop_key();
        return;
    }
    let get = |name: &str| request.get(name).unwrap_or(&Value::Null);
    let anime = get("anime").clone();
    let item = get("item").clone();
    let title = text(get("title"));
    let other_sites = get("otherSites") != &json!(false);
    let episode = request.get("episode").cloned().unwrap_or(json!(1));
    let number = { let n = js_number(Some(&episode)); if n == 0.0 || n.is_nan() { 1.0 } else { n } };
    if !run::ready(app, provider) {
        return;
    }
    let (tracks, referer) = episode_tracks(app, &item, &anime, other_sites).await;
    if stale() {
        drop_key();
        return;
    }
    // A Korean track is what the episode opens with: nothing to translate ahead.
    if tracks.iter().any(is_korean) {
        return;
    }
    let korean_job = json!({ "anime": anime, "title": title, "episodeNumber": episode, "episode": if truthy(&item) { item.clone() } else { json!({}) }, "otherSiteTracks": other_sites });
    if let Ok(korean) = door(app, "subfind:download-subtitle", vec![korean_job, Value::Null]).await {
        let source = korean.get("source").and_then(Value::as_str).unwrap_or("");
        if truthy(&korean) && (korean.get("korean").is_some_and(truthy) || ["kairan", "csora", "anissia", "aniall", "blog", "user", "gemini", "linkkf"].contains(&source)) {
            return;
        }
    }
    if stale() {
        drop_key();
        return;
    }
    let jimaku = text(get("jimaku"));
    let Some(picked) = resolve(app, &tracks, &referer, &anime, number, &jimaku).await else { return };
    if stale() {
        drop_key();
        return;
    }
    let from = text(picked.file.get("path").unwrap_or(&Value::Null));
    let context = run::translation_context(app, &anime, &title).await;
    if stale() {
        drop_key();
        return;
    }
    let mut options = run::Options::new(std::path::PathBuf::from(&from), title, provider.to_string(), context);
    options.any_side = true;
    let Ok(result) = run::translate_with_kind(app, options, None, None, run::ListenerKind::Prepare).await else {
        if stale() {
            drop_key();
        }
        return;
    };
    if truthy(get("sync")) && result.get("path").is_some_and(truthy) && !result.get("failed").is_some_and(truthy) {
        let name = if picked.jimaku { "Jimaku".to_string() } else { picked.value.get("label").filter(|l| truthy(l)).map(|l| js_string(Some(l))).unwrap_or_else(|| "자막".into()) };
        let engine = text(result.get("engine").unwrap_or(&Value::Null));
        let request = json!({ "item": item, "file": result.get("path"), "from": from, "name": name, "label": format!("{} 번역", if engine.is_empty() { "AI" } else { &engine }), "source": "gemini", "tracks": tracks, "referer": referer });
        let _ = door(app, "subtitle:prepare-sync", vec![request]).await;
    }
}

/// subtitle:prepare: true when the episode is made ready now, false when it is not to be (or already was).
pub fn prepare(app: &Arc<App>, request: &Value) -> Answer {
    let get = |name: &str| request.get(name).unwrap_or(&Value::Null);
    let settings = super::settings(app);
    let jimaku_translate = js_string(settings.get("jimakuTranslate"));
    let cloud_ready = settings.get("cloudReady").is_some_and(truthy);
    let asked = request.get("provider").map(text).unwrap_or_default();
    let on = jimaku_translate == "cloud" || jimaku_translate == "local";
    let local = if !asked.is_empty() {
        asked == "local" && run::ready(app, "local")
    } else if jimaku_translate == "local" {
        run::ready(app, "local")
    } else {
        jimaku_translate == "cloud" && !cloud_ready
    };
    let cloud = (if !asked.is_empty() { asked == "cloud" } else { jimaku_translate == "cloud" }) && cloud_ready && settings.get("prepareNextCloud").is_some_and(truthy);
    let provider = if !on { "" } else if local { "local" } else if cloud { "cloud" } else { "" };
    let anime = get("anime");
    let episode = { let n = js_number(request.get("episode").or(Some(&json!(1)))); if n == 0.0 || n.is_nan() { 1.0 } else { n } };
    let key = format!(
        "{}:{}:{}:{provider}:{}",
        text(anime.get("provider").unwrap_or(&Value::Null)),
        text(anime.get("id").unwrap_or(&Value::Null)),
        crate::ipc::js_number_format(episode),
        request.get("jimaku").map(|j| js_string(Some(j))).unwrap_or_default()
    );
    if !anime.get("id").is_some_and(truthy) || provider.is_empty() {
        return Ok(json!(false));
    }
    if !app.ipc.translate.prepare.prepared.lock().insert(key.clone()) {
        return Ok(json!(false));
    }
    let epoch = run::player_epoch(app);
    let (app, request, provider) = (app.clone(), request.clone(), provider.to_string());
    tokio::spawn(async move {
        let _turn = app.ipc.translate.prepare.turn.lock().await;
        prepare_episode(&app, &request, &provider, epoch, &key).await;
    });
    Ok(json!(true))
}
