//! Calls to the app's Kotlin side (NativeBridgeServer.kt): POST <bridge><endpoint> with a JSON body, a JSON answer.
//! As android-electron-shim.cjs' callNative: any failure is `None` (logged), never an error.

use serde_json::Value;
use std::time::Duration;

#[derive(Clone)]
pub struct Bridge {
    base: String,
    client: reqwest::Client,
    token: String,
}

impl Bridge {
    pub fn new(base: String, client: reqwest::Client, token: String) -> Self {
        Self { base: base.trim_end_matches('/').to_string(), client, token }
    }

    /// Whether there is a Kotlin side (none on a PC).
    pub fn present(&self) -> bool {
        !self.base.is_empty()
    }

    pub async fn call(&self, endpoint: &str, payload: Value) -> Option<Value> {
        if self.base.is_empty() {
            return None;
        }
        let started = std::time::Instant::now();
        let mut request = self
            .client
            .post(format!("{}{}", self.base, endpoint))
            .header("Content-Type", "application/json; charset=utf-8")
            .body(payload.to_string())
            .timeout(Duration::from_secs(65));
        if !self.token.is_empty() {
            request = request.header(crate::server::TOKEN_HEADER, &self.token);
        }
        match request.send().await {
            Ok(response) => match response.text().await {
                Ok(text) => {
                    log::debug!("[native-bridge] {endpoint} {} ms, {} B", started.elapsed().as_millis(), text.len());
                    if text.is_empty() { None } else { serde_json::from_str(&text).ok() }
                }
                Err(error) => {
                    log::warn!("[native-bridge] {endpoint} failed: {error}");
                    None
                }
            },
            Err(error) => {
                log::warn!("[native-bridge] {endpoint} failed: {error}");
                None
            }
        }
    }

    /// local-ai.cjs' androidBridge: the answer, or its errors as Node gave them (no bridge, an HTTP status, a fetch
    /// failure or timeout, a body that is not JSON).
    pub async fn post(&self, endpoint: &str, payload: Value, timeout: Duration) -> Result<Value, String> {
        if self.base.is_empty() {
            return Err("안드로이드 네이티브 브리지가 연결되지 않았습니다.".into());
        }
        let mut request = self.client.post(format!("{}{}", self.base, endpoint)).header("Content-Type", "application/json").body(payload.to_string());
        if !self.token.is_empty() {
            request = request.header(crate::server::TOKEN_HEADER, &self.token);
        }
        let response = tokio::time::timeout(timeout, request.send())
            .await
            .map_err(|_| "The operation was aborted due to timeout".to_string())?
            .map_err(|_| "fetch failed".to_string())?;
        if !response.status().is_success() {
            return Err(format!("Android bridge {endpoint} HTTP {}", response.status().as_u16()));
        }
        let text = response.text().await.map_err(|_| "fetch failed".to_string())?;
        serde_json::from_str(&text).map_err(|_| if text.is_empty() { "Unexpected end of JSON input".to_string() } else { format!("Unexpected token {} in JSON at position 0", text.chars().next().unwrap_or(' ')) })
    }

    /// Fire and forget, as the shim's `callNative(...).catch(() => {})`.
    pub fn send(&self, endpoint: &'static str, payload: Value) {
        let bridge = self.clone();
        tokio::spawn(async move {
            bridge.call(endpoint, payload).await;
        });
    }
}
