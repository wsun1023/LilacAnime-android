//! evaluateJavascriptViaWebview: a page opened in the app's hidden WebView and a source's scripts run in it, for sites
//! that build their pages themselves. The scripts answer through `flutter_inappwebview.callHandler('setResponse', …)`,
//! the name Mangayomi gives them. Also the check a site asks a person for (Cloudflare), in a window they see.

use super::http::Verified;
use crate::ipc::play::page::Page;
use crate::server::App;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn result_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub async fn evaluate(app: &Arc<App>, options: &Value) -> Result<Value, String> {
    let address = options.get("url").and_then(Value::as_str).unwrap_or("");
    let url = url::Url::parse(address).map_err(|_| "올바른 주소가 아니에요".to_string())?;
    app.ipc.ext.net.allowed(&url)?;
    if !app.bridge.present() {
        return Err("이 기능은 앱에서만 쓸 수 있어요.".into());
    }
    let seconds = options.get("time").and_then(Value::as_f64).unwrap_or(25.0).clamp(1.0, 25.0);
    let until = Instant::now() + Duration::from_secs_f64(seconds);
    let header = |name: &str| options.get("headers").and_then(Value::as_object).and_then(|h| h.iter().find(|(k, _)| k.eq_ignore_ascii_case(name))).map(|(_, v)| crate::ipc::text(v)).unwrap_or_default();
    let agent = Some(header("user-agent")).filter(|a| !a.is_empty()).unwrap_or_else(|| super::http::USER_AGENT.into());
    let page = Page::open(app, "persist:lilac-extension", 960, 640, &agent).await;
    page.load_with_headers(url.as_str(), &header("referer"), &agent, "", options.get("headers").unwrap_or(&Value::Null));
    let scripts: Vec<String> = options.get("scripts").and_then(Value::as_array).map(|s| s.iter().map(crate::ipc::text).collect()).unwrap_or_default();
    let uses_handler = scripts.iter().any(|s| s.contains("callHandler") || s.contains("setResponse"));
    let state_js = "({href:String(location.href||''),state:String(document.readyState||''),cf:Boolean(window._cf_chl_opt||document.getElementById('challenge-running')||document.querySelector('script[src*=\"/cdn-cgi/challenge-platform/\"]')||/^Just a moment/i.test(document.title||''))})";
    let handler_js = "window.flutter_inappwebview={callHandler:(name,...args)=>{if(name==='setResponse')window.__lilacAnswer={value:args.length?args[0]:''};return Promise.resolve(null)}}";
    let mut started = false;
    let mut interactive_since: Option<Instant> = None;
    let mut direct: Option<String> = None;
    while Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let state = page.eval_in("", state_js).await.unwrap_or(Value::Null);
        let here = state.get("href").and_then(Value::as_str).unwrap_or("");
        if let Ok(parsed) = url::Url::parse(here) {
            if matches!(parsed.scheme(), "http" | "https") {
                app.ipc.ext.net.allowed(&parsed)?;
            }
        }
        if !started {
            if here.is_empty() || here == "about:blank" {
                continue;
            }
            if state.get("cf").and_then(Value::as_bool) == Some(true) {
                return Err(format!("{}{}", super::http::CHALLENGE, here));
            }
            let ready_state = state.get("state").and_then(Value::as_str).unwrap_or("");
            if ready_state == "loading" || ready_state.is_empty() {
                continue;
            }
            if ready_state != "complete" {
                let since = *interactive_since.get_or_insert_with(Instant::now);
                if since.elapsed() < Duration::from_secs(4) {
                    continue;
                }
            }
            if let Err(e) = page.eval_in("", handler_js).await {
                log::warn!("[ext-webview] handler inject failed: {e}");
            }
            for script in &scripts {
                match page.eval_in("", script).await {
                    Ok(val) if matches!(val, Value::String(_) | Value::Object(_) | Value::Array(_)) => {
                        let text = result_text(&val);
                        if !text.is_empty() {
                            direct = Some(text);
                        }
                    }
                    Ok(_) => {}
                    Err(e) => log::warn!("[ext-webview] script eval failed: {e}"),
                }
            }
            started = true;
        }
        if let Ok(answer) = page.eval_in("", "window.__lilacAnswer?JSON.stringify(window.__lilacAnswer):null").await {
            if let Some(answer) = answer.as_str().and_then(|a| serde_json::from_str::<Value>(a).ok()) {
                return Ok(json!(result_text(answer.get("value").unwrap_or(&Value::Null))));
            }
        }
        if !uses_handler {
            if let Some(value) = direct.take() {
                return Ok(json!(value));
            }
        }
    }
    Ok(json!(direct.unwrap_or_default()))
}

/// ext:verify: the site opened in a window of its own for the person to pass its check; its cookies are then used, with
/// that window's user agent, for this site only.
pub async fn verify(app: &Arc<App>, address: &str) -> Result<Value, String> {
    let url = url::Url::parse(address).map_err(|_| "올바른 주소가 아니에요".to_string())?;
    app.ipc.ext.net.allowed(&url)?;
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let answer = app.bridge.post("/webview/verify", json!({ "url": url.as_str(), "userAgent": super::http::USER_AGENT }), Duration::from_secs(600)).await?;
    if let Some(error) = answer.get("error").and_then(Value::as_str) {
        return Err(error.to_string());
    }
    let cookie = answer.get("cookie").and_then(Value::as_str).unwrap_or("").to_string();
    let passed = cookie.contains("cf_clearance=");
    if !cookie.is_empty() {
        app.ipc.ext.net.verified.lock().insert(host, Verified { cookie, user_agent: super::http::USER_AGENT.into() });
    }
    Ok(json!({ "ok": passed }))
}
