//! 설정 > 커뮤니티 > AniList 계정 연동: the user's AniList access token (OAuth implicit grant through the
//! lilacanime://anilist-callback link, or pasted), kept in anilist-auth.json encrypted like the API keys
//! (App::seal_secret, Android Keystore), and 회차 시청 완료 시 AniList 자동 기록.
//!
//! A finished episode raises the work's progress on the user's AniList list, never lowers it: an entry already at or
//! past that episode, or already COMPLETED (a rewatch), is left as it is. The work is COMPLETED at its last episode,
//! CURRENT before (REPEATING stays so). When AniList cannot be reached the episode waits in anilist-pending-sync.json
//! and is sent with the next one, or when 설정 is opened.
//!
//! 작품 상세 > 리뷰 · 평점 > 내 AniList (anilist:entry, anilist:favourite, anilist:save-entry, anilist:delete-entry): the
//! signed-in user's favourite mark, list status and score (0-100, scoreRaw: whatever score format the account uses)
//! for the work, read and changed. anilist:set-favourite follows the app's 찜: favourite on 찜, off when it is taken
//! away; AniList only toggles, so the mark is read first and left alone when it already is so.
//!
//! 만화·소설 ask the same with {mediaType: "MANGA", mediaId} (light novels are MANGA to AniList too): chapters in place
//! of episodes. Their AniList id is the one the user picked (anilist:search-manga), as their sources' titles and
//! languages make a guess unsafe.

use super::{js_number, js_string, json_number, text, truthy, Answer};
use crate::ipc::meta::clients::now_ms;
use crate::server::App;
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

const AUTH_FILE: &str = "anilist-auth.json";
const PENDING_FILE: &str = "anilist-pending-sync.json";
const VIEWER_QUERY: &str = "query{Viewer{id name siteUrl avatar{medium}}}";
const ENTRY_QUERY: &str = "query($id:Int){Media(id:$id,type:ANIME){id episodes mediaListEntry{id progress status}}}";
const SAVE_MUTATION: &str = "mutation($id:Int,$progress:Int,$status:MediaListStatus){SaveMediaListEntry(mediaId:$id,progress:$progress,status:$status){id progress status}}";
const MAL_QUERY: &str = "query($mal:Int){Media(idMal:$mal,type:ANIME){id}}";
const MY_ENTRY_QUERY: &str = "query($id:Int){Media(id:$id,type:ANIME){id isFavourite episodes mediaListEntry{id status progress score(format:POINT_100)}}}";
const FAVOURITE_MUTATION: &str = "mutation($id:Int){ToggleFavourite(animeId:$id){anime{pageInfo{total}}}}";
const SAVE_ENTRY_MUTATION: &str = "mutation($id:Int,$status:MediaListStatus,$score:Int){SaveMediaListEntry(mediaId:$id,status:$status,scoreRaw:$score){id}}";
const DELETE_ENTRY_MUTATION: &str = "mutation($id:Int){DeleteMediaListEntry(id:$id){deleted}}";
const MANGA_SEARCH_QUERY: &str = "query($search:String){Page(perPage:12){media(search:$search,type:MANGA,sort:SEARCH_MATCH){id format status chapters startDate{year} title{romaji english native} coverImage{medium} siteUrl}}}";
const LIST_STATUSES: [&str; 6] = ["PLANNING", "CURRENT", "COMPLETED", "PAUSED", "DROPPED", "REPEATING"];
const MAX_PENDING: usize = 100;

/// One read-modify-write of the two files at a time.
static FILES: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));
static FLUSHING: AtomicBool = AtomicBool::new(false);

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let arg = args.first();
    Some(match channel {
        "anilist:status" => Ok(status(app).await),
        "anilist:connect" => connect(app, &arg.map(text).unwrap_or_default()).await,
        "anilist:disconnect" => {
            disconnect(app).await;
            Ok(status(app).await)
        }
        "anilist:settings" => {
            save_settings(app, arg).await;
            Ok(status(app).await)
        }
        "anilist:sync-episode" => sync_episode(app, arg).await,
        "anilist:search-manga" => search_manga(app, &arg.map(text).unwrap_or_default()).await,
        "anilist:entry" | "anilist:favourite" | "anilist:set-favourite" | "anilist:save-entry" | "anilist:delete-entry" => my_entry(app, channel, arg).await,
        _ => return None,
    })
}

/// Whether a request is about a manga or novel.
fn is_manga(request: &Map<String, Value>) -> bool {
    request.get("mediaType").and_then(Value::as_str) == Some("MANGA")
}

/// One of the queries above, asked of a manga when it is one.
fn typed(query: &str, manga: bool) -> String {
    if !manga {
        return query.to_string();
    }
    query.replace("type:ANIME", "type:MANGA").replace(" episodes ", " chapters ").replace("ToggleFavourite(animeId:$id){anime{", "ToggleFavourite(mangaId:$id){manga{")
}

/// anilist:search-manga: the works a title may be, for the user to pick the one a source's work is.
async fn search_manga(app: &Arc<App>, query: &str) -> Answer {
    let query = query.trim();
    if query.is_empty() {
        return Ok(json!([]));
    }
    let data = crate::ipc::meta::anilist(app, MANGA_SEARCH_QUERY, json!({ "search": query })).await.map_err(|e| e.message)?;
    let list = data.pointer("/Page/media").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(json!(list
        .iter()
        .map(|m| {
            let title = |name: &str| m.pointer(&format!("/title/{name}")).map(text).unwrap_or_default();
            let names = [title("romaji"), title("english"), title("native")];
            json!({
                "id": m["id"], "format": m["format"], "status": m["status"], "chapters": m["chapters"], "year": m.pointer("/startDate/year"),
                "title": names.iter().find(|n| !n.is_empty()), "native": names[2], "cover": m.pointer("/coverImage/medium"), "url": m["siteUrl"],
            })
        })
        .collect::<Vec<_>>()))
}

// ------------------------------------------------------------------------------------------------------------ files

fn read_json(app: &App, name: &str) -> Map<String, Value> {
    std::fs::read(app.config.user_data.join(name)).ok().and_then(|raw| serde_json::from_slice::<Value>(&raw).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

fn write_json(app: &App, name: &str, data: &Map<String, Value>) {
    let _ = crate::files::write_atomic(&app.config.user_data.join(name), Value::Object(data.clone()).to_string());
}

/// anilist-auth.json with its token decrypted (one kept in plain text is encrypted on this read).
fn read_auth(app: &App) -> Map<String, Value> {
    let mut auth = read_json(app, AUTH_FILE);
    let stored = auth.get("token").map(text).unwrap_or_default();
    let (token, migrate) = app.unseal_secret(&stored);
    auth.insert("token".into(), json!(token));
    if migrate {
        write_auth(app, &auth);
    }
    auth
}

fn write_auth(app: &App, auth: &Map<String, Value>) {
    let mut stored = auth.clone();
    let token = auth.get("token").map(text).unwrap_or_default();
    stored.insert("token".into(), json!(app.seal_secret(&token)));
    write_json(app, AUTH_FILE, &stored);
}

fn auto_sync(auth: &Map<String, Value>) -> bool {
    auth.get("autoSync").is_none_or(truthy)
}

/// 완료로 볼 시청 위치: 70, 80 (at first) or 90 percent.
fn threshold(auth: &Map<String, Value>) -> f64 {
    let value = js_number(auth.get("threshold"));
    if [70.0, 80.0, 90.0].contains(&value) { value } else { 80.0 }
}

// ----------------------------------------------------------------------------------------------------------- status

async fn status(app: &Arc<App>) -> Value {
    let (auth, pending) = {
        let _files = FILES.lock().await;
        (read_auth(app), pending_items(&read_json(app, PENDING_FILE)).len())
    };
    let connected = !auth.get("token").map(text).unwrap_or_default().is_empty();
    if connected && pending > 0 {
        spawn_flush(app);
    }
    json!({
        "connected": connected,
        "viewer": if connected { auth.get("viewer").cloned().unwrap_or(Value::Null) } else { Value::Null },
        "autoSync": auto_sync(&auth),
        "threshold": json_number(threshold(&auth)),
        "clientId": auth.get("clientId").map(text).unwrap_or_default(),
        "pending": pending,
    })
}

async fn save_settings(app: &App, change: Option<&Value>) {
    let Some(change) = change.and_then(Value::as_object) else { return };
    let _files = FILES.lock().await;
    let mut auth = read_auth(app);
    if let Some(value) = change.get("autoSync") {
        auth.insert("autoSync".into(), json!(truthy(value)));
    }
    if change.contains_key("threshold") {
        let mut probe = Map::new();
        probe.insert("threshold".into(), change["threshold"].clone());
        auth.insert("threshold".into(), json_number(threshold(&probe)));
    }
    if let Some(value) = change.get("clientId") {
        let id: String = text(value).chars().filter(char::is_ascii_digit).collect();
        auth.insert("clientId".into(), json!(id));
    }
    write_auth(app, &auth);
}

/// The access token in what was pasted or came back from AniList: the token itself ("Bearer " taken off), or the
/// redirect address with #access_token=… in it.
fn token_from(input: &str) -> Option<String> {
    let input = input.trim();
    let token = match input.find("access_token=") {
        Some(at) => input[at + "access_token=".len()..].split(['&', '#', ' ']).next().unwrap_or(""),
        None => input.strip_prefix("Bearer ").unwrap_or(input).trim(),
    };
    (token.len() >= 20 && token.chars().all(|c| c.is_ascii_alphanumeric() || "-_.~+/=".contains(c))).then(|| token.to_string())
}

/// anilist:connect: the token checked with AniList (whose account it is) and kept, encrypted.
async fn connect(app: &Arc<App>, input: &str) -> Answer {
    let token = token_from(input).ok_or_else(|| "AniList 액세스 토큰이 아닙니다. 토큰이나 #access_token=… 주소 전체를 붙여 넣어 주세요.".to_string())?;
    let data = gql(app, &token, VIEWER_QUERY, json!({})).await.map_err(|e| if e.status == 400 || e.status == 401 { "AniList가 이 토큰을 받지 않았습니다. 다시 로그인해 주세요.".to_string() } else { e.message })?;
    let viewer = data.get("Viewer").filter(|v| truthy(v)).ok_or_else(|| "AniList 계정을 확인하지 못했습니다.".to_string())?;
    let avatar = viewer.pointer("/avatar/medium").map(text).unwrap_or_default();
    {
        let _files = FILES.lock().await;
        let mut auth = read_auth(app);
        auth.insert("token".into(), json!(token));
        auth.insert(
            "viewer".into(),
            json!({
                "id": viewer.get("id").cloned().unwrap_or(Value::Null),
                "name": viewer.get("name").map(text).unwrap_or_default(),
                "avatar": if avatar.starts_with("https://") { avatar } else { String::new() },
                "url": viewer.get("siteUrl").map(text).unwrap_or_default(),
            }),
        );
        auth.insert("connectedAt".into(), json_number(now_ms()));
        write_auth(app, &auth);
    }
    Ok(status(app).await)
}

/// anilist:disconnect: the token and account forgotten, with the episodes still waiting to be sent.
async fn disconnect(app: &App) {
    let _files = FILES.lock().await;
    let mut auth = read_auth(app);
    auth.remove("token");
    auth.remove("viewer");
    auth.remove("connectedAt");
    write_auth(app, &auth);
    write_json(app, PENDING_FILE, &Map::new());
}

// --------------------------------------------------------------------------------------------------------- requests

#[derive(Debug)]
struct GqlError {
    status: u16,
    message: String,
}

impl GqlError {
    /// Worth trying again later: AniList unreachable, busy or down (not a refused token or a bad request).
    fn transient(&self) -> bool {
        self.status == 0 || self.status == 429 || self.status >= 500
    }
}

/// A query or mutation as the user (their token), not through the shared, cached AniList door.
async fn gql(app: &App, token: &str, query: &str, variables: Value) -> Result<Value, GqlError> {
    let response = app
        .web
        .post(crate::ipc::meta::clients::anilist_endpoint())
        .bearer_auth(token)
        .header("Accept", "application/json")
        .json(&json!({ "query": query, "variables": variables }))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| GqlError { status: 0, message: "AniList에 연결하지 못했습니다.".into() })?;
    let status = response.status().as_u16();
    let root: Value = response.json().await.unwrap_or(json!({}));
    let error = root.get("errors").and_then(Value::as_array).and_then(|e| e.first());
    if let Some(error) = error.filter(|_| !(200..300).contains(&status) || root.get("data").is_none_or(|d| !truthy(d))) {
        let code = js_number(error.get("status"));
        return Err(GqlError {
            status: if code.is_finite() && code > 0.0 { code as u16 } else { status },
            message: format!("AniList: {}", error.get("message").map(text).unwrap_or_else(|| format!("HTTP {status}"))),
        });
    }
    if !(200..300).contains(&status) {
        return Err(GqlError { status, message: format!("AniList HTTP {status}") });
    }
    Ok(root.get("data").cloned().unwrap_or(json!({})))
}

// ------------------------------------------------------------------------------------------------------------- sync

/// What a finished episode does to the list entry: Ok((progress, status)) to save, or Err(why it is left alone).
fn decide(progress: f64, status: &str, episode: f64, total: f64) -> Result<(f64, &'static str), &'static str> {
    let episode = if total > 0.0 { episode.min(total) } else { episode };
    if status == "COMPLETED" {
        return Err("completed");
    }
    if episode <= progress {
        return Err("behind");
    }
    let done = total > 0.0 && episode >= total;
    Ok((episode, if done { "COMPLETED" } else if status == "REPEATING" { "REPEATING" } else { "CURRENT" }))
}

// ---------------------------------------------------------------------------------------------------- 내 AniList

/// What anilist:save-entry changes: a list status AniList knows and/or a score 0-100 (0 takes the score off). Err when
/// neither is given right.
fn entry_change(request: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut change = Map::new();
    if let Some(status) = request.get("status").and_then(Value::as_str) {
        if !LIST_STATUSES.contains(&status) {
            return Err("알 수 없는 목록 상태입니다.".into());
        }
        change.insert("status".into(), json!(status));
    }
    if request.contains_key("score") {
        let score = js_number(request.get("score"));
        if !score.is_finite() {
            return Err("점수가 숫자가 아닙니다.".into());
        }
        change.insert("score".into(), json!(score.round().clamp(0.0, 100.0) as i64));
    }
    if change.is_empty() {
        return Err("바꿀 내용이 없습니다.".into());
    }
    Ok(change)
}

/// The user's side of the work: {connected, mediaId, isFavourite, episodes, entry: {id, status, progress, score} | null}.
async fn read_entry(app: &App, token: &str, id: f64, manga: bool) -> Result<Value, GqlError> {
    let data = gql(app, token, &typed(MY_ENTRY_QUERY, manga), json!({ "id": json_number(id) })).await?;
    let media = data.get("Media").cloned().unwrap_or(Value::Null);
    let entry = media.get("mediaListEntry").filter(|e| truthy(e)).map(|e| {
        json!({
            "id": e.get("id").cloned().unwrap_or(Value::Null),
            "status": e.get("status").map(text).unwrap_or_default(),
            "progress": json_number(js_number(e.get("progress")).max(0.0)),
            "score": json_number(js_number(e.get("score")).max(0.0)),
        })
    });
    Ok(json!({
        "connected": true,
        "mediaId": json_number(id),
        "isFavourite": media.get("isFavourite").is_some_and(truthy),
        "episodes": media.get(if manga { "chapters" } else { "episodes" }).cloned().unwrap_or(Value::Null),
        "entry": entry.unwrap_or(Value::Null),
    }))
}

fn user_error(error: GqlError) -> String {
    if error.status == 401 || error.status == 400 && error.message.to_lowercase().contains("unauthorized") {
        "AniList 로그인이 만료됐습니다. 설정 > 커뮤니티에서 다시 연결해 주세요.".into()
    } else {
        error.message
    }
}

/// anilist:entry / favourite / save-entry / delete-entry: {anime, mediaId, …} → the user's side of the work after the
/// change ({connected: false} when no account is connected).
async fn my_entry(app: &Arc<App>, channel: &str, request: Option<&Value>) -> Answer {
    let request = request.and_then(Value::as_object).cloned().unwrap_or_default();
    let token = {
        let _files = FILES.lock().await;
        read_auth(app).get("token").map(text).unwrap_or_default()
    };
    if token.is_empty() {
        return Ok(json!({ "connected": false }));
    }
    let given = js_number(request.get("mediaId"));
    let manga = is_manga(&request);
    let id = if given.is_finite() && given > 0.0 {
        given.floor()
    } else if manga {
        return Err("AniList 작품을 먼저 골라 주세요.".into());
    } else {
        let anime = request.get("anime").and_then(Value::as_object).cloned().unwrap_or_default();
        match media_id(app, &anime).await.map_err(user_error)? {
            Some(id) => id,
            None => return Err("AniList에서 이 작품을 찾지 못했습니다.".into()),
        }
    };
    match channel {
        "anilist:favourite" => {
            gql(app, &token, &typed(FAVOURITE_MUTATION, manga), json!({ "id": json_number(id) })).await.map_err(user_error)?;
        }
        "anilist:set-favourite" => {
            let current = read_entry(app, &token, id, manga).await.map_err(user_error)?;
            if current["isFavourite"] == json!(request.get("favourite").is_some_and(truthy)) {
                return Ok(json!({ "changed": false, "mine": current }));
            }
            gql(app, &token, &typed(FAVOURITE_MUTATION, manga), json!({ "id": json_number(id) })).await.map_err(user_error)?;
            return Ok(json!({ "changed": true, "mine": read_entry(app, &token, id, manga).await.map_err(user_error)? }));
        }
        "anilist:save-entry" => {
            let mut variables = entry_change(&request)?;
            variables.insert("id".into(), json_number(id));
            gql(app, &token, SAVE_ENTRY_MUTATION, Value::Object(variables)).await.map_err(user_error)?;
        }
        "anilist:delete-entry" => {
            let current = read_entry(app, &token, id, manga).await.map_err(user_error)?;
            let Some(entry_id) = current.pointer("/entry/id").filter(|v| truthy(v)).cloned() else { return Ok(current) };
            gql(app, &token, DELETE_ENTRY_MUTATION, json!({ "id": entry_id })).await.map_err(user_error)?;
        }
        _ => {}
    }
    read_entry(app, &token, id, manga).await.map_err(user_error)
}

/// The work's AniList id: given, else by its MAL id, else the looser lookup shared with the subtitle sites.
async fn media_id(app: &Arc<App>, anime: &Map<String, Value>) -> Result<Option<f64>, GqlError> {
    let given = js_number(anime.get("anilistId"));
    if given.is_finite() && given > 0.0 {
        return Ok(Some(given));
    }
    let transient = |message: String| GqlError { status: 0, message };
    let Some(variables) = crate::ipc::meta::anilist_variables(app, anime).await.map_err(transient)? else { return Ok(None) };
    if let Some(id) = variables.get("id").map(|v| js_number(Some(v))).filter(|n| n.is_finite() && *n > 0.0) {
        return Ok(Some(id));
    }
    let data = crate::ipc::meta::anilist(app, MAL_QUERY, variables).await.map_err(|e| transient(e.message))?;
    Ok(Some(js_number(data.pointer("/Media/id"))).filter(|n| n.is_finite() && *n > 0.0))
}

/// The episode on the user's list entry for the work (see decide).
async fn sync_media(app: &App, token: &str, id: f64, episode: f64, manga: bool) -> Result<Value, GqlError> {
    let data = gql(app, token, &typed(ENTRY_QUERY, manga), json!({ "id": json_number(id) })).await?;
    let media = data.get("Media").cloned().unwrap_or(Value::Null);
    let entry = media.get("mediaListEntry").filter(|e| truthy(e));
    let progress = entry.map_or(0.0, |e| js_number(e.get("progress")).max(0.0));
    let status = entry.and_then(|e| e.get("status")).map(text).unwrap_or_default();
    let total = js_number(media.get(if manga { "chapters" } else { "episodes" }));
    match decide(progress, &status, episode, if total.is_finite() { total } else { 0.0 }) {
        Err(reason) => Ok(json!({ "skipped": reason, "progress": json_number(progress), "status": status })),
        Ok((progress, status)) => {
            let saved = gql(app, token, SAVE_MUTATION, json!({ "id": json_number(id), "progress": json_number(progress), "status": status })).await?;
            let saved = saved.get("SaveMediaListEntry").cloned().unwrap_or(Value::Null);
            Ok(json!({ "ok": true, "progress": saved.get("progress").cloned().unwrap_or(json_number(progress)), "status": saved.get("status").cloned().unwrap_or(json!(status)), "mediaId": json_number(id) }))
        }
    }
}

/// anilist:sync-episode: {anime, episode} → {ok, progress, status} | {skipped} | {queued}.
async fn sync_episode(app: &Arc<App>, request: Option<&Value>) -> Answer {
    let request = request.and_then(Value::as_object).cloned().unwrap_or_default();
    let auth = {
        let _files = FILES.lock().await;
        read_auth(app)
    };
    let token = auth.get("token").map(text).unwrap_or_default();
    if token.is_empty() {
        return Ok(json!({ "skipped": "not-connected" }));
    }
    if !auto_sync(&auth) && !request.get("manual").is_some_and(truthy) {
        return Ok(json!({ "skipped": "off" }));
    }
    let episode = js_number(request.get("episode")).floor();
    if !episode.is_finite() || episode < 1.0 {
        return Ok(json!({ "skipped": "no-episode" }));
    }
    let anime = request.get("anime").and_then(Value::as_object).cloned().unwrap_or_default();
    let manga = is_manga(&request);
    let found = if manga { Ok(Some(js_number(request.get("mediaId"))).filter(|n| n.is_finite() && *n > 0.0)) } else { media_id(app, &anime).await };
    let result = match found {
        Ok(None) => return Ok(json!({ "skipped": "not-on-anilist" })),
        Ok(Some(id)) => sync_media(app, &token, id, episode, manga).await.map_err(|e| (e, Some(id))),
        Err(error) => Err((error, None)),
    };
    match result {
        Ok(answer) => {
            spawn_flush(app);
            Ok(answer)
        }
        Err((error, id)) if error.transient() => {
            let mut item = json!({ "mediaId": id.map_or(Value::Null, json_number), "anime": slim(&anime), "episode": json_number(episode), "time": json_number(now_ms()) });
            if manga {
                item["mediaType"] = json!("MANGA");
            }
            queue(app, item).await;
            Ok(json!({ "queued": true, "message": error.message }))
        }
        Err((error, _)) => Err(error.message),
    }
}

/// The fields of a work its AniList id can be found by again.
fn slim(anime: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for name in ["provider", "id", "mal_id", "title", "title_english", "title_japanese", "romaji", "type", "year", "anilistId", "malId"] {
        if let Some(value) = anime.get(name).filter(|v| !v.is_null()) {
            out.insert(name.into(), value.clone());
        }
    }
    Value::Object(out)
}

fn pending_items(pending: &Map<String, Value>) -> Vec<Value> {
    pending.get("items").and_then(Value::as_array).cloned().unwrap_or_default()
}

/// The work's waiting episode: one per work (by AniList id, else its source and id), the furthest kept.
fn merge_pending(items: &mut Vec<Value>, item: Value) {
    let key = |v: &Value| {
        let id = js_number(v.get("mediaId"));
        if id.is_finite() && id > 0.0 { format!("al:{id}") } else { format!("{}:{}", js_string(v.pointer("/anime/provider")), js_string(v.pointer("/anime/id").or(v.pointer("/anime/mal_id")))) }
    };
    let k = key(&item);
    match items.iter_mut().find(|other| key(other) == k) {
        Some(other) => {
            if js_number(item.get("episode")) > js_number(other.get("episode")) {
                *other = item;
            }
        }
        None => items.push(item),
    }
    if items.len() > MAX_PENDING {
        let extra = items.len() - MAX_PENDING;
        items.drain(..extra);
    }
}

async fn queue(app: &App, item: Value) {
    let _files = FILES.lock().await;
    let mut items = pending_items(&read_json(app, PENDING_FILE));
    merge_pending(&mut items, item);
    let mut pending = Map::new();
    pending.insert("items".into(), Value::Array(items));
    write_json(app, PENDING_FILE, &pending);
}

fn spawn_flush(app: &Arc<App>) {
    if FLUSHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        flush(&app).await;
        FLUSHING.store(false, Ordering::SeqCst);
    });
}

/// The waiting episodes sent; those AniList still cannot take for now stay (a refused one is dropped).
async fn flush(app: &Arc<App>) {
    let (token, items) = {
        let _files = FILES.lock().await;
        (read_auth(app).get("token").map(text).unwrap_or_default(), pending_items(&read_json(app, PENDING_FILE)))
    };
    if token.is_empty() || items.is_empty() {
        return;
    }
    let (original, mut left) = (items.clone(), Vec::new());
    for item in items {
        let anime = item.get("anime").and_then(Value::as_object).cloned().unwrap_or_default();
        let given = js_number(item.get("mediaId"));
        let id = if given.is_finite() && given > 0.0 { Ok(Some(given)) } else { media_id(app, &anime).await };
        let sent = match id {
            Ok(None) => Ok(()),
            Ok(Some(id)) => sync_media(app, &token, id, js_number(item.get("episode")), item.as_object().is_some_and(is_manga)).await.map(|_| ()),
            Err(error) => Err(error),
        };
        if let Err(error) = sent {
            if error.transient() {
                left.push(item);
            }
        }
    }
    // Episodes queued while these were being sent are kept with those left.
    let _files = FILES.lock().await;
    let mut items = left;
    for item in pending_items(&read_json(app, PENDING_FILE)).into_iter().filter(|i| !original.contains(i)) {
        merge_pending(&mut items, item);
    }
    let mut pending = Map::new();
    pending.insert("items".into(), Value::Array(items));
    write_json(app, PENDING_FILE, &pending);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_lowers_progress() {
        assert_eq!(decide(0.0, "", 1.0, 12.0), Ok((1.0, "CURRENT")));
        assert_eq!(decide(4.0, "CURRENT", 5.0, 12.0), Ok((5.0, "CURRENT")));
        assert_eq!(decide(5.0, "CURRENT", 5.0, 12.0), Err("behind"));
        assert_eq!(decide(8.0, "CURRENT", 3.0, 12.0), Err("behind"));
        assert_eq!(decide(11.0, "CURRENT", 12.0, 12.0), Ok((12.0, "COMPLETED")));
        assert_eq!(decide(12.0, "COMPLETED", 3.0, 12.0), Err("completed"));
        assert_eq!(decide(2.0, "REPEATING", 3.0, 12.0), Ok((3.0, "REPEATING")));
        assert_eq!(decide(0.0, "PLANNING", 1.0, 0.0), Ok((1.0, "CURRENT")));
        assert_eq!(decide(0.0, "PAUSED", 30.0, 24.0), Ok((24.0, "COMPLETED")));
    }

    #[test]
    fn queries_of_a_manga() {
        assert_eq!(typed(ENTRY_QUERY, false), ENTRY_QUERY);
        assert_eq!(typed(ENTRY_QUERY, true), "query($id:Int){Media(id:$id,type:MANGA){id chapters mediaListEntry{id progress status}}}");
        assert!(typed(MY_ENTRY_QUERY, true).contains("isFavourite chapters mediaListEntry"));
        assert_eq!(typed(FAVOURITE_MUTATION, true), "mutation($id:Int){ToggleFavourite(mangaId:$id){manga{pageInfo{total}}}}");
        assert!(is_manga(json!({ "mediaType": "MANGA" }).as_object().unwrap()) && !is_manga(json!({ "mediaType": "ANIME" }).as_object().unwrap()) && !is_manga(&Map::new()));
    }

    #[test]
    fn tokens() {
        let token = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.abc-DEF_123";
        assert_eq!(token_from(token).as_deref(), Some(token));
        assert_eq!(token_from(&format!("  Bearer {token} ")).as_deref(), Some(token));
        assert_eq!(token_from(&format!("lilacanime://anilist-callback#access_token={token}&token_type=Bearer&expires_in=31536000")).as_deref(), Some(token));
        assert_eq!(token_from("short"), None);
        assert_eq!(token_from("not a token with spaces in it at all"), None);
    }

    #[test]
    fn pending_keeps_furthest() {
        let mut items = Vec::new();
        merge_pending(&mut items, json!({ "mediaId": 5, "episode": 3, "time": 1 }));
        merge_pending(&mut items, json!({ "mediaId": 5, "episode": 2, "time": 2 }));
        merge_pending(&mut items, json!({ "mediaId": 5, "episode": 4, "time": 3 }));
        merge_pending(&mut items, json!({ "mediaId": null, "anime": { "provider": "ohli24", "id": "x" }, "episode": 1, "time": 4 }));
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["episode"], 4);
        for n in 0..120 {
            merge_pending(&mut items, json!({ "mediaId": 1000 + n, "episode": 1, "time": 5 }));
        }
        assert_eq!(items.len(), MAX_PENDING);
    }

    #[test]
    fn entry_changes() {
        let change = |v: Value| entry_change(v.as_object().unwrap());
        assert_eq!(change(json!({ "status": "COMPLETED" })).unwrap(), *json!({ "status": "COMPLETED" }).as_object().unwrap());
        assert_eq!(change(json!({ "score": 85.4 })).unwrap()["score"], 85);
        assert_eq!(change(json!({ "score": 140 })).unwrap()["score"], 100);
        assert_eq!(change(json!({ "score": 0, "status": "PLANNING" })).unwrap().len(), 2);
        assert!(change(json!({ "status": "WATCHING" })).is_err());
        assert!(change(json!({ "score": "x" })).is_err());
        assert!(change(json!({})).is_err());
        // A score given without a status sends no status (AniList keeps the entry's own).
        assert!(change(json!({ "score": 70 })).unwrap().get("status").is_none());
    }

    #[test]
    fn thresholds() {
        let at = |v: Value| threshold(json!({ "threshold": v }).as_object().unwrap());
        assert_eq!(at(json!(70)), 70.0);
        assert_eq!(at(json!(55)), 80.0);
        assert_eq!(threshold(&Map::new()), 80.0);
        assert!(auto_sync(&Map::new()));
        assert!(!auto_sync(json!({ "autoSync": false }).as_object().unwrap()));
    }
}
