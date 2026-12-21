//! IPC channels for the in-app local DPI bypass proxy (`dpi:status`, `dpi:set`, `dpi:test`).

use super::{truthy, Answer};
use crate::dpi_proxy::{DpiMode, DpiSettings};
use crate::server::App;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DEFAULT_TEST_URL: &str = "https://cp.cloudflare.com/generate_204";

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    match channel {
        "dpi:status" => Some(status(app).await),
        "dpi:set" => Some(set(app, args.first()).await),
        "dpi:test" => Some(test_connection(app, args.first()).await),
        _ => None,
    }
}

async fn status(app: &Arc<App>) -> Answer {
    // Query Kotlin once if bridge is available and we haven't queried WebView support yet.
    if app.bridge.present() {
        let port = app.dpi.active_port();
        if let Some(resp) = app.bridge.call("/network/dpi-proxy/status", json!({})).await {
            let supported = resp.get("webViewSupported").and_then(Value::as_bool).unwrap_or(false);
            let applied = resp.get("webViewApplied").and_then(Value::as_bool).unwrap_or(false) && port > 0;
            app.dpi.set_webview_state(supported, applied);
        }
    }
    Ok(app.dpi.status_json())
}

async fn set(app: &Arc<App>, input: Option<&Value>) -> Answer {
    let mut next: DpiSettings = app.dpi.settings();
    if let Some(obj) = input.and_then(Value::as_object) {
        if let Some(v) = obj.get("enabled") {
            next.enabled = truthy(v);
        }
        if let Some(m) = obj.get("mode").and_then(Value::as_str).and_then(DpiMode::parse) {
            next.mode = m;
        }
        if let Some(sp) = obj.get("splitPos").and_then(Value::as_u64) {
            next.split_pos = sp as usize;
        }
        if let Some(v) = obj.get("doh") {
            next.doh = truthy(v);
        }
    }

    let port = app.dpi.update_settings(next.clone()).await?;
    // Clear cached ECH-first host decisions so streams immediately use the newly chosen path.
    app.streams.clear_ech_first();

    if app.bridge.present() {
        let resp = app
            .bridge
            .call("/network/dpi-proxy", json!({ "enabled": port > 0, "port": port }))
            .await;
        if let Some(resp) = resp {
            let supported = resp.get("webViewSupported").and_then(Value::as_bool).unwrap_or(false);
            let applied = resp.get("webViewApplied").and_then(Value::as_bool).unwrap_or(false);
            app.dpi.set_webview_state(supported, applied);
        } else {
            app.dpi.set_webview_state(false, false);
        }
    }

    Ok(app.dpi.status_json())
}

async fn test_connection(app: &Arc<App>, target_arg: Option<&Value>) -> Answer {
    let url_str = target_arg
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TEST_URL);
    let parsed = reqwest::Url::parse(url_str).map_err(|_| "올바른 테스트 주소가 아닙니다.".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || crate::dpi_proxy::should_bypass(&parsed) {
        return Err("외부 HTTP/HTTPS 주소만 테스트할 수 있습니다.".into());
    }

    let port = app.dpi.active_port();
    let via_proxy = port > 0;
    let started = Instant::now();
    // Build a fresh one-shot client so the test never reuses a cached pooled connection from before toggle.
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none());
    builder = if via_proxy {
        builder.proxy(crate::dpi_proxy::reqwest_proxy(app.dpi.clone()))
    } else {
        builder.no_proxy()
    };
    let client = builder.build().map_err(|e| e.to_string())?;

    match client.get(parsed).header("User-Agent", crate::ipc::downloads::transfer::USER_AGENT).send().await {
        Ok(resp) => Ok(json!({
            "ok": true,
            "status": resp.status().as_u16(),
            "elapsedMs": started.elapsed().as_millis() as u64,
            "viaProxy": via_proxy,
            "port": port,
            "mode": app.dpi.settings().mode.as_str(),
            "fallbackNotice": app.dpi.status_json().get("fallbackNotice").cloned().unwrap_or(Value::Null),
        })),
        Err(err) => {
            let mut detail = err.to_string();
            let mut src = std::error::Error::source(&err);
            while let Some(cause) = src {
                detail.push_str(": ");
                detail.push_str(&cause.to_string());
                src = cause.source();
            }
            Ok(json!({
                "ok": false,
                "elapsedMs": started.elapsed().as_millis() as u64,
                "viaProxy": via_proxy,
                "port": port,
                "mode": app.dpi.settings().mode.as_str(),
                "error": detail,
            }))
        }
    }
}
