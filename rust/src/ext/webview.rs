//! evaluateJavascriptViaWebview: a page opened in the app's hidden WebView and a source's scripts run in it, for sites
//! that build their pages themselves. The scripts answer through `flutter_inappwebview.callHandler('setResponse', …)`,
//! the name Mangayomi gives them. Also the check a site asks a person for (Cloudflare), in a window they see.

use super::http::Verified;
use crate::ipc::play::page::Page;
use crate::server::App;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    page.load(url.as_str(), &header("referer"), &agent, "");
    let scripts: Vec<String> = options.get("scripts").and_then(Value::as_array).map(|s| s.iter().map(crate::ipc::text).collect()).unwrap_or_default();
    let uses_handler = scripts.iter().any(|s| s.contains("callHandler") || s.contains("setResponse"));
    let ready = "document.readyState!=='loading'&&location.href!=='about:blank'";
    let mut started = false;
    let mut direct: Option<String> = None;
    while Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(250)).await;
        // A page that led itself into this phone or its network is not read.
        let here = page.eval_in("", "location.href").await.ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        if let Ok(here) = url::Url::parse(&here) {
            if matches!(here.scheme(), "http" | "https") {
                app.ipc.ext.net.allowed(&here)?;
            }
        }
        if !started {
            if page.eval_in("", ready).await.ok().as_ref().and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let _ = page.eval_in("", "window.flutter_inappwebview={callHandler:(name,value)=>{if(name==='setResponse')window.__lilacAnswer={value}}};0").await;
            for script in &scripts {
                if let Ok(val) = page.eval_in("", script).await {
                    if !val.is_null() {
                        let text = crate::ipc::js_string(Some(&val));
                        if !text.is_empty() {
                            direct = Some(text);
                        }
                    }
                }
            }
            started = true;
        }
        if let Ok(answer) = page.eval_in("", "window.__lilacAnswer?JSON.stringify(window.__lilacAnswer):null").await {
            if let Some(answer) = answer.as_str().and_then(|a| serde_json::from_str::<Value>(a).ok()) {
                return Ok(json!(crate::ipc::js_string(Some(answer.get("value").unwrap_or(&Value::Null)))));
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
