//! The IPC channels the page uses (main.cjs' ipcMain.handle, ported to Rust).
//!
//! Ported so far: the window and device ones (window.rs), the files the page picks or is given (files.rs), 기기 동기화
//! (sync.rs), the Jikan lists with the TMDB key (jikan.rs), the saved subtitles with 설정 > 자막 캐시 (subtitles.rs),
//! 내 목록 > 다운로드 (downloads/), a work's detail page from TMDB / AniList / Kitsu (meta/), the sites
//! (sites/: Linkkf so far), and the channels that keep nothing of Node's (misc.rs: 방영 시간표, ...).

pub mod anilist_auth;
pub mod downloads;
pub mod dpi;
pub(crate) mod files;
mod fontlib;
mod jikan;
pub mod meta;
pub mod oped;
pub mod play;
pub(crate) mod misc;
pub mod subexport;
pub mod subfile;
pub mod subfind;
pub mod sites;
pub mod subtitles;
pub mod subsync;
pub mod translate;
pub mod update;
pub mod whisper;
mod sync;
mod window;

use crate::server::App;
use serde_json::Value;
use parking_lot::Mutex;
use std::sync::Arc;

/// What the ported channels keep between calls.
#[derive(Default)]
pub struct State {
    pub window: Mutex<window::WindowButtons>,
    pub desktop: Mutex<()>,
    pub sync: Mutex<()>,
    /// The saved subtitles (subtitle-store.json), read on first use.
    pub subtitles: Mutex<Option<serde_json::Map<String, Value>>>,
    /// 내 목록 > 다운로드, started with the server.
    pub downloads: std::sync::OnceLock<downloads::Manager>,
    pub misc: misc::Caches,
    /// The detail page's TMDB / AniList / Kitsu lookups, with the AniList and TMDB doors.
    pub meta: meta::Meta,
    /// The anime sites' kept lists and pages.
    pub sites: sites::Sites,
    /// Playing: the FlixCloud proxy, the hidden player pages, Miruro's track headers.
    pub play: play::State,
    /// Offline OP/ED audio fingerprint cache and analysis lock.
    pub oped: oped::State,
    /// 자막 자동 싱크: the one sync running and those waiting.
    pub subsync: subsync::State,
    pub translate: translate::State,
    /// Whisper AI 자막: the models and the one run.
    pub whisper: whisper::State,
    /// 업데이트: the release found and the APK downloaded.
    pub update: update::State,
    /// Subtitle discovery: cross-site/Korean-site tracks, Jimaku, Kairan/Csora/Anissia.
    pub subfind: subfind::State,
    /// Chromecast 전송: the LAN gateway while casting.
    pub cast: crate::cast_gateway::CastState,
    /// 만화·소설 확장: their engines, cookies and settings.
    pub ext: crate::ext::State,
    /// 만화·소설: what is read, its pictures, downloads and translations.
    pub read: crate::read::State,
}

pub type Answer = Result<Value, String>;

/// The channel's answer, or None when there is no such channel.
pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    // `arg` as JSON null when missing, `opt` as JavaScript's undefined (None).
    let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
    let opt = |i: usize| args.get(i);
    if matches!(channel, "provider:resolve" | "provider:prepare" | "linkkf:resolve" | "stream:warm" | "subtitle:remote" | "oped:get") {
        return play::call(app, channel, args).await;
    }
    if matches!(
        channel,
        "provider:subtitle-tracks"
            | "provider:cross-site-tracks"
            | "provider:korean-site-tracks"
            | "jimaku:list"
            | "jimaku:download"
            | "anissia:makers"
            | "subtitle:find"
            | "subfind:download-subtitle"
    ) || channel.starts_with("subtitle-blogs:")
    {
        return subfind::call(app, channel, args).await;
    }
    if channel.starts_with("subtitle-sync:") || channel == "subtitle:prepare-sync" {
        return subsync::call(app, channel, args).await;
    }
    if channel.starts_with("localai:") || matches!(channel, "gemini:get" | "gemini:set" | "translation:default-rules" | "subtitle:translate" | "subtitle:prepare" | "subtitle:cancel" | "subtitle:jump") {
        return translate::call(app, channel, args).await;
    }
    if channel.starts_with("read:") {
        return crate::read::call(app, channel, args).await;
    }
    if channel.starts_with("ext:") {
        return crate::ext::call(app, channel, args).await;
    }
    if channel.starts_with("update:") {
        return update::call(app, channel, args).await;
    }
    if channel.starts_with("whisper:") {
        return whisper::call(app, channel, args).await;
    }
    if channel.starts_with("downloads:") {
        return downloads::call(app, channel, args).await;
    }
    if channel.starts_with("dpi:") {
        return dpi::call(app, channel, args).await;
    }
    if channel.starts_with("linkkf:") || channel.starts_with("linkani:") || channel.starts_with("provider:") || channel.starts_with("catalog:") || matches!(channel, "catalog-index:state" | "library:refresh") {
        return sites::call(app, channel, args).await;
    }
    if channel.starts_with("anilist:") {
        return anilist_auth::call(app, channel, args).await;
    }
    if matches!(channel, "anime:overview" | "anime:artwork" | "anime:extras" | "anime:for-you" | "anime:reviews" | "anime:summarize-reviews" | "anime:translate-review" | "episode:thumbnails") {
        return meta::call(app, channel, args).await;
    }
    Some(match channel {
        "desktop:settings" => window::desktop_settings(app),
        "desktop:tray" => window::desktop_tray(app, truthy(arg(0))),
        "window:theme" => window::theme(app, truthy(arg(0))),
        "window:buttons" => window::buttons(app, arg(0).as_str().unwrap_or("")),
        "player:fullscreen" => window::fullscreen(app, truthy(arg(0))),
        "mpv:status" => Ok(serde_json::json!({ "available": false, "path": null })),
        "stream:use" => window::stream_use(app, arg(0), arg(1)),
        "cast:load" => crate::cast_gateway::load(app, opt(0)).await,
        "cast:state" => crate::cast_gateway::native(app, "/cast/state", None).await,
        "cast:choose" => crate::cast_gateway::native(app, "/cast/choose", None).await,
        "cast:control" => crate::cast_gateway::native(app, "/cast/control", opt(0)).await,
        "cast:stop" => crate::cast_gateway::stop(app),
        "cast:stats" => crate::cast_gateway::stats(app),
        "file:video" => files::pick_video(app).await,
        "file:subtitle" => files::pick_subtitle(app, arg(0)).await,
        "file:font" => files::pick_font(app).await,
        "font:default" => files::default_font(app, arg(0), arg(1)),
        "font:resolve" => fontlib::resolve(app, arg(0), arg(1)),
        "font:library" => fontlib::library(app),
        "font:library-add" => fontlib::library_add(app).await,
        "font:library-remove" => fontlib::library_remove(app, arg(0)),
        "player:screenshot" => files::screenshot(app, arg(0)),
        "device-sync:status" => sync::status(app),
        "device-sync:connect" => sync::connect(app, opt(0), opt(1)).await,
        "device-sync:disconnect" => sync::disconnect(app),
        "device-sync:request" => sync::request(app, opt(0), opt(1), opt(2)).await,
        "anime:season" => jikan::season(app).await,
        "anime:top" => jikan::top(app).await,
        "anime:search" => jikan::search(app, opt(0)).await,
        "anime:detail" => jikan::detail(app, opt(0)).await,
        "tmdb:get" => jikan::tmdb_key(app),
        "tmdb:set" => meta::display::set_tmdb_key(app, opt(0)).await,
        "titles:resolve" => Ok(meta::display::resolve_list(app, opt(0)).await),
        "titles:reset-all" => Ok(serde_json::json!(meta::display::reset_all(app))),
        "titles:reset" => {
            let anime = arg(0).as_object().cloned().unwrap_or_default();
            Ok(meta::display::reset(app, &anime).await)
        }
        "titles:variants" => {
            let query = opt(0).filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
            Ok(serde_json::json!(meta::display::variants(app, &query).await.unwrap_or_default()))
        }
        "anime:weekly-schedule" => misc::weekly_schedule(app, opt(0)).await,
        "cover:data" => misc::cover_data(arg(0)),
        "stream:alive" => misc::stream_alive(app, arg(0), opt(1)).await,
        "open:external" => misc::open_external(app, opt(0)).await,
        "oped:clear" => oped::clear(app, opt(0).and_then(Value::as_str)),
        "mpv:play" => misc::mpv_play(),
        "media:download" => misc::media_download(),
        "subtitle-store:list" => subtitles::list(app, &text(arg(0))),
        "subtitle-store:save" => subtitles::save(app, &text(arg(0)), opt(1)),
        "subtitle-store:remove" => subtitles::remove(app, &text(arg(0)), &text(arg(1))),
        "subtitle-store:data" => subtitles::data(app),
        "subtitle-export:run" => subexport::run(app, arg(0).clone()).await,
        "subtitle-export:note" => subexport::note(app, arg(0)),
        "subtitle-export:works" => subexport::works(app, arg(0).clone()).await,
        "subtitle-cache:usage" => subtitles::usage(app),
        "subtitle-cache:clean" => subtitles::clean(app),
        "subtitle-cache:clear-all" => subtitles::clear_all(app),
        _ => return None,
    })
}

/// JavaScript's Boolean(value).
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// JavaScript's String(value || '').
pub fn text(value: &Value) -> String {
    if !truthy(value) {
        return String::new();
    }
    js_string(Some(value))
}

/// A number as JavaScript writes it (5, 1.5, NaN).
pub fn js_number_format(n: f64) -> String {
    if n.is_nan() {
        "NaN".into()
    } else if n.is_infinite() {
        if n > 0.0 { "Infinity".into() } else { "-Infinity".into() }
    } else if n == n.trunc() && n.abs() < 1e21 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// JavaScript's String(value), None being undefined.
pub fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => js_number_format(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => {
            items.iter().map(|item| if item.is_null() { String::new() } else { js_string(Some(item)) }).collect::<Vec<_>>().join(",")
        }
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// JavaScript's Number(value).
pub fn js_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let t = s.trim();
            match t {
                "" => 0.0,
                "Infinity" | "+Infinity" => f64::INFINITY,
                "-Infinity" => f64::NEG_INFINITY,
                // Rust would also read "inf" and "nan", which JavaScript does not.
                _ if t.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) => t.parse::<f64>().unwrap_or(f64::NAN),
                _ => f64::NAN,
            }
        }
        Some(Value::Array(items)) if items.is_empty() => 0.0,
        Some(Value::Array(items)) if items.len() == 1 => js_number(Some(&Value::String(js_string(items.first())))),
        Some(_) => f64::NAN,
    }
}

/// JavaScript's Number(value), written as JavaScript would (`${Number(id)}`).
pub fn js_number_text(value: Option<&Value>) -> String {
    js_number_format(js_number(value))
}

/// A number as JSON.stringify keeps it: whole numbers without a fraction, NaN and Infinity as null.
pub fn json_number(n: f64) -> Value {
    if !n.is_finite() {
        Value::Null
    } else if n == n.trunc() && n.abs() < 9.007_199_254_740_992e15 {
        Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n).map(Value::Number).unwrap_or(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn js_values() {
        assert_eq!(js_string(None), "undefined");
        assert_eq!(js_string(Some(&json!(null))), "null");
        assert_eq!(js_string(Some(&json!(5))), "5");
        assert_eq!(js_string(Some(&json!(1.5))), "1.5");
        assert_eq!(js_string(Some(&json!("귀멸"))), "귀멸");
        assert_eq!(js_number_text(Some(&json!("21"))), "21");
        assert_eq!(js_number_text(Some(&json!(21))), "21");
        assert_eq!(js_number_text(Some(&json!("x"))), "NaN");
        assert_eq!(js_number_text(None), "NaN");
        assert_eq!(js_number_text(Some(&json!(null))), "0");
        assert_eq!(js_number_text(Some(&json!(" 7 "))), "7");
    }
}
