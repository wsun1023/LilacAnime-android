//! Jikan (MyAnimeList) lists: this season, the most popular, search and a work's page (main.cjs' api()), and the TMDB
//! key the user set (설정 > 연결; it is set in Node still, which rebuilds its title caches when it changes).

use super::{js_number_text, js_string, Answer};
use crate::files::encode_component;
use crate::server::App;
use serde_json::{json, Value};
use std::time::Duration;

const API: &str = "https://api.jikan.moe/v4";

/// Jikan can stop answering without closing the connection: given up after 15 s instead of waited for without end.
pub(super) async fn api(app: &App, pathname: &str) -> Answer {
    let request = app
        .web
        .get(format!("{}{pathname}", std::env::var("LILAC_JIKAN_API").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| API.to_string())))
        .timeout(Duration::from_secs(15))
        .header("User-Agent", format!("LilacAnime-Desktop/{}", app.config.version));
    let response = request.send().await.map_err(|e| if e.is_timeout() { "The operation was aborted due to timeout".to_string() } else { "fetch failed".to_string() })?;
    if !response.status().is_success() {
        return Err(format!("API 요청 실패 ({})", response.status().as_u16()));
    }
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

pub async fn season(app: &App) -> Answer {
    api(app, "/seasons/now?limit=20&sfw=true").await
}

pub async fn top(app: &App) -> Answer {
    api(app, "/top/anime?filter=bypopularity&limit=20&sfw=true").await
}

pub async fn search(app: &App, query: Option<&Value>) -> Answer {
    api(app, &format!("/anime?q={}&limit=24&sfw=true&order_by=popularity", encode_component(&js_string(query)))).await
}

pub async fn detail(app: &App, id: Option<&Value>) -> Answer {
    api(app, &format!("/anime/{}/full", js_number_text(id))).await
}

/// tmdb.json's key ('' when there is none), read each time as main.cjs' tmdbKey() does.
pub fn tmdb_key(app: &App) -> Answer {
    Ok(json!({ "key": tmdb_key_text(app) }))
}

/// main.cjs' tmdbKey(): the key, trimmed ('' when there is none).
pub fn tmdb_key_text(app: &App) -> String {
    let path = app.config.user_data.join("tmdb.json");
    let raw = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|v| v.get("key").filter(|k| super::truthy(k)).map(|k| js_string(Some(k))))
        .unwrap_or_default();
    let (plain, needs_migration) = app.unseal_secret(&raw);
    if needs_migration && !plain.is_empty() {
        let sealed = app.seal_secret(&plain);
        let _ = crate::files::write_atomic(&path, json!({ "key": sealed }).to_string());
    }
    plain
}
