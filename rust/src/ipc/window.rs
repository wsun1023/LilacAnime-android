//! The window: its bar colours, fullscreen, the tray setting (desktop-state.cjs; no tray on a phone) and the headers
//! the player's requests get.

use super::{truthy, Answer};
use crate::server::App;
use serde_json::{json, Value};

/// main.cjs' windowButtons: the theme and what is under the window buttons (page, player, hidden).
pub struct WindowButtons {
    light: bool,
    mode: &'static str,
}

impl Default for WindowButtons {
    fn default() -> Self {
        Self { light: false, mode: "page" }
    }
}

/// paintWindowButtons through the shim's setTitleBarOverlay: the bars are light only for a light page.
fn paint(app: &App, state: &WindowButtons) {
    let light = state.mode == "page" && state.light;
    app.bridge.send("/window/theme", json!({ "light": light }));
}

pub fn theme(app: &App, light: bool) -> Answer {
    let mut state = app.ipc.window.lock().unwrap();
    state.light = light;
    paint(app, &state);
    Ok(Value::Null)
}

pub fn buttons(app: &App, mode: &str) -> Answer {
    let mut state = app.ipc.window.lock().unwrap();
    state.mode = match mode {
        "player" => "player",
        "hidden" => "hidden",
        _ => "page",
    };
    paint(app, &state);
    Ok(Value::Null)
}

pub fn fullscreen(app: &App, enabled: bool) -> Answer {
    app.bridge.send("/window/fullscreen", json!({ "enabled": enabled }));
    Ok(Value::Bool(enabled))
}

/// 다음 화 미리 준비: the prepared stream is played, so its headers become the player's (Miruro and 애니24 only).
pub fn stream_use(app: &App, episode: &Value, stream: &Value) -> Answer {
    let player = matches!(episode.get("provider").and_then(Value::as_str), Some("miruro") | Some("ohli24"));
    let headers = if player { stream.get("headers").and_then(Value::as_object).cloned() } else { None };
    app.streams.headers.lock().unwrap().set_player(headers);
    Ok(Value::Bool(true))
}

fn desktop_file(app: &App) -> std::path::PathBuf {
    app.config.user_data.join("desktop-state.json")
}

fn read_desktop(app: &App) -> serde_json::Map<String, Value> {
    std::fs::read(desktop_file(app))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

pub fn desktop_settings(app: &App) -> Answer {
    let _guard = app.ipc.desktop.lock().unwrap();
    let state = read_desktop(app);
    Ok(json!({ "trayEnabled": state.get("trayEnabled").is_some_and(truthy) }))
}

pub fn desktop_tray(app: &App, enabled: bool) -> Answer {
    let _guard = app.ipc.desktop.lock().unwrap();
    let mut state = read_desktop(app);
    state.insert("trayEnabled".into(), Value::Bool(enabled));
    let file = desktop_file(app);
    let tmp = file.with_extension("json.tmp");
    let save = || -> std::io::Result<()> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&tmp, Value::Object(state.clone()).to_string())?;
        std::fs::rename(&tmp, &file)
    };
    save().map_err(|e| e.to_string())?;
    Ok(json!({ "trayEnabled": enabled }))
}
