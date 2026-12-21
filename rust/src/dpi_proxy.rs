//! In-app local HTTP/CONNECT DPI bypass proxy (Option A — no Android VpnService).
//!
//! When enabled by the user toggle, listens on `127.0.0.1:0` (ephemeral loopback port) and applies:
//! - TLS Record-layer ClientHello splitting (`tlsrec`, default) or TCP chunk splitting (`split`) with `TCP_NODELAY`,
//!   cutting across the SNI hostname so naive SNI-inspecting ISP DPI boxes cannot match blocked domains.
//! - Plain HTTP `Host:` header splitting for cleartext requests.
//! - DoH DNS resolution (reusing `ech::resolve_ips_doh`) to bypass ISP DNS poisoning, with strict
//!   `stream::public_ip` egress filtering so the proxy cannot be abused for SSRF into loopback/LAN.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_TLS_RECORD_LEN: usize = 16 * 1024;
const MAX_CONCURRENT_TUNNELS: usize = 256;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
const CLIENT_HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const CLIENT_HELLO_CONT_TIMEOUT: Duration = Duration::from_secs(3);
const TLSREC_FIRST_RESP_TIMEOUT: Duration = Duration::from_secs(4);
const CONNECT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(8);
const CONNECT_TOTAL_TIMEOUT: Duration = Duration::from_secs(12);

pub const AUTO_FALLBACK_NOTICE: &str =
    "TLS 레코드 분할 연결 오류(VPN·보안 앱 충돌 등)로 인해 TCP 청크 분할 방식으로 자동 변경되었습니다.";

/// Hosts that must never be routed into the local DPI proxy (DoH endpoints + loopback).
const BYPASS_HOSTS: [&str; 6] = ["localhost", "1.1.1.1", "1.0.0.1", "dns.google", "8.8.8.8", "8.8.4.4"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DpiMode {
    TlsRec,
    Split,
}

impl DpiMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tlsrec" | "tls_rec" | "tls-rec" => Some(Self::TlsRec),
            "split" | "tcp" => Some(Self::Split),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TlsRec => "tlsrec",
            Self::Split => "split",
        }
    }
}

fn default_mode() -> DpiMode {
    DpiMode::TlsRec
}

fn default_split_pos() -> usize {
    2
}

fn default_doh() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DpiSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_mode")]
    pub mode: DpiMode,
    #[serde(default = "default_split_pos")]
    pub split_pos: usize,
    #[serde(default = "default_doh")]
    pub doh: bool,
}

impl Default for DpiSettings {
    fn default() -> Self {
        Self { enabled: false, mode: default_mode(), split_pos: default_split_pos(), doh: default_doh() }
    }
}

impl DpiSettings {
    pub fn normalized(mut self) -> Self {
        self.split_pos = self.split_pos.clamp(1, 64);
        self
    }
}

#[derive(Default)]
pub struct DpiStats {
    pub connections: AtomicU64,
    pub tls_split: AtomicU64,
    pub http_split: AtomicU64,
    pub auto_fallbacks: AtomicU64,
    pub errors: AtomicU64,
}

impl DpiStats {
    pub fn snapshot(&self) -> Value {
        json!({
            "connections": self.connections.load(Ordering::Relaxed),
            "tlsSplit": self.tls_split.load(Ordering::Relaxed),
            "httpSplit": self.http_split.load(Ordering::Relaxed),
            "autoFallbacks": self.auto_fallbacks.load(Ordering::Relaxed),
            "errors": self.errors.load(Ordering::Relaxed),
        })
    }
}

type ChangeListener = Arc<dyn Fn(Value) + Send + Sync>;

struct Inner {
    settings: DpiSettings,
    shutdown: Option<watch::Sender<bool>>,
    web_view_supported: bool,
    web_view_applied: bool,
    fallback_notice: Option<String>,
    on_change: Option<ChangeListener>,
}

pub struct DpiProxy {
    settings_path: PathBuf,
    active_port: AtomicU16,
    inner: Mutex<Inner>,
    stats: Arc<DpiStats>,
    semaphore: Arc<Semaphore>,
    #[cfg(test)]
    allow_loopback_upstream: std::sync::atomic::AtomicBool,
}

static GLOBAL_DPI: OnceLock<Arc<DpiProxy>> = OnceLock::new();

/// Registers the process-wide `DpiProxy` instance (used by static HTTP clients like `translate::cloud::client`).
pub fn register_global(dpi: Arc<DpiProxy>) {
    let _ = GLOBAL_DPI.set(dpi);
}

/// Returns the proxy URL for `url` using the registered global `DpiProxy`, if any and enabled.
pub fn global_proxy_for_url(url: &reqwest::Url) -> Option<String> {
    GLOBAL_DPI.get().and_then(|dpi| dpi.proxy_for_url(url))
}

/// Builds a `reqwest::Proxy` closure backed by the given `DpiProxy` instance.
pub fn reqwest_proxy(dpi: Arc<DpiProxy>) -> reqwest::Proxy {
    reqwest::Proxy::custom(move |url| dpi.proxy_for_url(url))
}

/// Builds a `reqwest::Proxy` closure backed by the process-wide registered `DpiProxy`.
pub fn global_reqwest_proxy() -> reqwest::Proxy {
    reqwest::Proxy::custom(global_proxy_for_url)
}

/// Whether `url` must bypass the local DPI proxy (loopback, LAN/private IP literals, DoH servers).
pub fn should_bypass(url: &reqwest::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => {
            let addr = IpAddr::V4(ip);
            !crate::stream::public_ip(&addr) || BYPASS_HOSTS.contains(&ip.to_string().as_str())
        }
        Some(url::Host::Ipv6(ip)) => !crate::stream::public_ip(&IpAddr::V6(ip)),
        Some(url::Host::Domain(name)) => {
            let lower = name.trim_end_matches('.').to_ascii_lowercase();
            lower == "localhost"
                || lower.ends_with(".localhost")
                || BYPASS_HOSTS.iter().any(|h| *h == lower)
        }
        None => true,
    }
}

fn is_forbidden_host_name(host: &str) -> bool {
    let clean = host.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.');
    if clean.is_empty() {
        return true;
    }
    let lower = clean.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = clean.parse::<IpAddr>() {
        return !crate::stream::public_ip(&ip);
    }
    false
}

impl DpiProxy {
    pub fn load(user_data: &Path) -> Arc<Self> {
        let settings_path = user_data.join("dpi-proxy.json");
        let settings = std::fs::read(&settings_path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<DpiSettings>(&raw).ok())
            .map(DpiSettings::normalized)
            .unwrap_or_default();
        Arc::new(Self {
            settings_path,
            active_port: AtomicU16::new(0),
            inner: Mutex::new(Inner {
                settings,
                shutdown: None,
                web_view_supported: false,
                web_view_applied: false,
                fallback_notice: None,
                on_change: None,
            }),
            stats: Arc::new(DpiStats::default()),
            semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_TUNNELS)),
            #[cfg(test)]
            allow_loopback_upstream: std::sync::atomic::AtomicBool::new(false),
        })
    }

    pub fn active_port(&self) -> u16 {
        self.active_port.load(Ordering::Acquire)
    }

    pub fn settings(&self) -> DpiSettings {
        self.inner.lock().settings.clone()
    }

    pub fn set_webview_state(&self, supported: bool, applied: bool) {
        let mut inner = self.inner.lock();
        inner.web_view_supported = supported;
        inner.web_view_applied = applied;
    }

    pub fn set_change_listener(&self, listener: ChangeListener) {
        self.inner.lock().on_change = Some(listener);
    }

    pub fn status_json(&self) -> Value {
        let inner = self.inner.lock();
        let port = self.active_port();
        json!({
            "enabled": inner.settings.enabled,
            "mode": inner.settings.mode.as_str(),
            "splitPos": inner.settings.split_pos,
            "doh": inner.settings.doh,
            "port": port,
            "active": port > 0,
            "webViewSupported": inner.web_view_supported,
            "webViewApplied": inner.web_view_applied,
            "fallbackNotice": inner.fallback_notice,
            "stats": self.stats.snapshot(),
        })
    }

    fn record_auto_fallback_to_split(&self, host: &str) {
        let (switched, listener, saved_settings) = {
            let mut inner = self.inner.lock();
            if inner.settings.mode != DpiMode::TlsRec {
                (false, None, None)
            } else {
                inner.settings.mode = DpiMode::Split;
                inner.fallback_notice = Some(AUTO_FALLBACK_NOTICE.to_string());
                (true, inner.on_change.clone(), Some(inner.settings.clone()))
            }
        };
        if switched {
            self.stats.auto_fallbacks.fetch_add(1, Ordering::Relaxed);
            if let Some(settings) = saved_settings {
                if let Err(err) = self.save_settings(&settings) {
                    log::warn!("[dpi] failed to persist auto-fallback mode: {err}");
                }
            }
            log::warn!("[dpi] {host}: tlsrec rejected by peer/VPN; auto-switched to TCP chunk split");
            if let Some(cb) = listener {
                cb(self.status_json());
            }
        }
    }

    /// Evaluates whether `url` should be routed through this local DPI proxy.
    pub fn proxy_for_url(&self, url: &reqwest::Url) -> Option<String> {
        let port = self.active_port();
        if port == 0 {
            return None;
        }
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        #[cfg(test)]
        if self.allow_loopback_upstream.load(Ordering::Acquire) {
            return Some(format!("http://127.0.0.1:{port}"));
        }
        if should_bypass(url) {
            return None;
        }
        Some(format!("http://127.0.0.1:{port}"))
    }

    pub fn save_settings(&self, settings: &DpiSettings) -> Result<(), String> {
        let raw = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
        crate::files::write_atomic(&self.settings_path, raw).map_err(|e| e.to_string())
    }

    /// Starts (or restarts) the local proxy listener on `127.0.0.1:0` if `settings.enabled` is true;
    /// otherwise ensures the listener is stopped.
    pub async fn sync_listener(self: &Arc<Self>) -> Result<u16, String> {
        let settings = self.settings();
        if !settings.enabled {
            self.stop();
            return Ok(0);
        }
        self.start().await
    }

    pub async fn start(self: &Arc<Self>) -> Result<u16, String> {
        // Shut down any existing listener before binding a fresh ephemeral port.
        self.stop();

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| format!("DPI 프록시 포트 바인드 실패: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("DPI 프록시 포트 확인 실패: {e}"))?
            .port();

        let (tx, mut rx) = watch::channel(false);
        {
            let mut inner = self.inner.lock();
            inner.shutdown = Some(tx);
        }
        self.active_port.store(port, Ordering::Release);
        log::info!("[dpi] local proxy listening on 127.0.0.1:{port} (mode={}, doh={})", self.settings().mode.as_str(), self.settings().doh);

        let dpi = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = rx.changed() => {
                        if changed.is_err() || *rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let dpi_conn = Arc::clone(&dpi);
                                let conn_rx = rx.clone();
                                tokio::spawn(async move {
                                    let Ok(_permit) = dpi_conn.semaphore.clone().acquire_owned().await else {
                                        return;
                                    };
                                    dpi_conn.handle_client(stream, conn_rx).await;
                                });
                            }
                            Err(err) => {
                                log::warn!("[dpi] accept error: {err}");
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        }
                    }
                }
            }
            log::info!("[dpi] local proxy on 127.0.0.1:{port} stopped");
        });

        Ok(port)
    }

    pub fn stop(&self) {
        self.active_port.store(0, Ordering::Release);
        let prev = self.inner.lock().shutdown.take();
        if let Some(tx) = prev {
            let _ = tx.send(true);
        }
    }

    pub async fn update_settings(self: &Arc<Self>, next: DpiSettings) -> Result<u16, String> {
        let next = next.normalized();
        self.save_settings(&next)?;
        let prev = {
            let mut inner = self.inner.lock();
            let old = inner.settings.clone();
            inner.settings = next.clone();
            // Clear any previous auto-fallback notice when the user manually changes mode or turns DPI off.
            if !next.enabled || next.mode != old.mode {
                inner.fallback_notice = None;
            }
            old
        };
        if !next.enabled {
            self.stop();
            return Ok(0);
        }
        let current_port = self.active_port();
        if !prev.enabled || current_port == 0 {
            self.start().await
        } else {
            // Mode / splitPos / doh are read dynamically per connection, so the existing port can stay live.
            Ok(current_port)
        }
    }

    fn allow_upstream_ip(&self, ip: &IpAddr) -> bool {
        #[cfg(test)]
        if self.allow_loopback_upstream.load(Ordering::Acquire) && ip.is_loopback() {
            return true;
        }
        crate::stream::public_ip(ip)
    }

    async fn resolve_target(&self, host: &str, use_doh: bool) -> Result<Vec<IpAddr>, StatusError> {
        let clean = host.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.');
        if clean.is_empty() {
            return Err(StatusError::BadRequest);
        }
        if let Ok(ip) = clean.parse::<IpAddr>() {
            if self.allow_upstream_ip(&ip) {
                return Ok(vec![ip]);
            }
            log::warn!("[dpi] blocked non-public IP literal: {clean}");
            return Err(StatusError::Forbidden);
        }
        #[cfg(test)]
        if self.allow_loopback_upstream.load(Ordering::Acquire) && clean.eq_ignore_ascii_case("localhost") {
            return Ok(vec![IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)]);
        }
        if is_forbidden_host_name(clean) {
            log::warn!("[dpi] blocked forbidden host: {clean}");
            return Err(StatusError::Forbidden);
        }

        let mut ips = if use_doh {
            crate::ech::resolve_ips_doh(clean).await
        } else {
            Vec::new()
        };

        if ips.is_empty() {
            if let Ok(Ok(addrs)) = tokio::time::timeout(Duration::from_secs(6), tokio::net::lookup_host((clean, 0))).await {
                for addr in addrs {
                    let ip = addr.ip();
                    if self.allow_upstream_ip(&ip) && !ips.contains(&ip) {
                        ips.push(ip);
                    }
                }
            }
        }

        ips.retain(|ip| self.allow_upstream_ip(ip));
        if ips.is_empty() {
            log::warn!("[dpi] no allowed public IP for {clean}");
            return Err(StatusError::Forbidden);
        }
        // Prefer IPv4 first for consistent mobile/Wi-Fi reachability, keeping IPv6 as fallback.
        ips.sort_by_key(|ip| if ip.is_ipv4() { 0u8 } else { 1u8 });
        Ok(ips)
    }

    async fn connect_ips(&self, ips: &[IpAddr], port: u16) -> Result<TcpStream, StatusError> {
        let connect_all = async {
            for &ip in ips.iter().take(4) {
                let addr = SocketAddr::new(ip, port);
                if let Ok(Ok(stream)) = tokio::time::timeout(CONNECT_ATTEMPT_TIMEOUT, TcpStream::connect(addr)).await {
                    let _ = stream.set_nodelay(true);
                    return Ok(stream);
                }
            }
            Err(StatusError::BadGateway)
        };
        tokio::time::timeout(CONNECT_TOTAL_TIMEOUT, connect_all)
            .await
            .unwrap_or(Err(StatusError::BadGateway))
    }

    async fn connect_upstream(&self, host: &str, port: u16, use_doh: bool) -> Result<(TcpStream, Vec<IpAddr>), StatusError> {
        let ips = self.resolve_target(host, use_doh).await?;
        let stream = self.connect_ips(&ips, port).await?;
        Ok((stream, ips))
    }

    async fn handle_client(&self, mut client: TcpStream, mut shutdown: watch::Receiver<bool>) {
        let _ = client.set_nodelay(true);
        self.stats.connections.fetch_add(1, Ordering::Relaxed);

        let (head, leftover) = match read_http_head(&mut client).await {
            Ok(v) => v,
            Err(_) => {
                self.stats.errors.fetch_add(1, Ordering::Relaxed);
                return;
            }
        };

        let head_str = String::from_utf8_lossy(&head);
        let Some(first_line) = head_str.lines().next() else {
            let _ = write_error(&mut client, StatusError::BadRequest).await;
            self.stats.errors.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let mut parts = first_line.split_whitespace();
        let (Some(method), Some(target), Some(_version)) = (parts.next(), parts.next(), parts.next()) else {
            let _ = write_error(&mut client, StatusError::BadRequest).await;
            self.stats.errors.fetch_add(1, Ordering::Relaxed);
            return;
        };

        let settings = self.settings();
        let outcome = if method.eq_ignore_ascii_case("CONNECT") {
            self.handle_connect(&mut client, target, &leftover, &settings, &mut shutdown).await
        } else {
            self.handle_plain_http(&mut client, method, target, &head_str, &leftover, &settings, &mut shutdown).await
        };

        if let Err(err) = outcome {
            self.stats.errors.fetch_add(1, Ordering::Relaxed);
            let _ = write_error(&mut client, err).await;
        }
    }

    async fn handle_connect(
        &self,
        client: &mut TcpStream,
        authority: &str,
        leftover: &[u8],
        settings: &DpiSettings,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<(), StatusError> {
        let (host, port) = parse_authority(authority, 443).ok_or(StatusError::BadRequest)?;
        let (mut upstream, ips) = self.connect_upstream(&host, port, settings.doh).await?;

        if client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.is_err()
            || client.flush().await.is_err()
        {
            return Ok(());
        }

        // Read first client payload (typically TLS ClientHello) and apply DPI fragmentation.
        let mut buf = leftover.to_vec();
        if buf.is_empty() {
            let mut tmp = [0u8; 4096];
            match tokio::time::timeout(CLIENT_HELLO_TIMEOUT, client.read(&mut tmp)).await {
                Ok(Ok(0)) | Err(_) => return Ok(()),
                Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
                Ok(Err(_)) => return Ok(()),
            }
        }

        // Ensure we have at least the 5-byte TLS record header before deciding.
        if buf.len() < 5 && buf.first() == Some(&0x16) {
            let deadline = tokio::time::Instant::now() + CLIENT_HELLO_CONT_TIMEOUT;
            while buf.len() < 5 {
                let Some(rem) = deadline.checked_duration_since(tokio::time::Instant::now()) else { break };
                let mut tmp = [0u8; 64];
                match tokio::time::timeout(rem, client.read(&mut tmp)).await {
                    Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                    Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
                }
            }
        }

        let mut sent = false;
        if buf.len() >= 5 && buf[0] == 0x16 {
            let rec_len = u16::from_be_bytes([buf[3], buf[4]]) as usize;
            if settings.mode == DpiMode::TlsRec && (6..=MAX_TLS_RECORD_LEN).contains(&rec_len) {
                let needed = 5 + rec_len;
                let deadline = tokio::time::Instant::now() + CLIENT_HELLO_CONT_TIMEOUT;
                while buf.len() < needed {
                    let Some(rem) = deadline.checked_duration_since(tokio::time::Instant::now()) else { break };
                    let mut tmp = [0u8; 4096];
                    match tokio::time::timeout(rem, client.read(&mut tmp)).await {
                        Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                        Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
                    }
                }
                if buf.len() >= needed && buf[5] == 0x01 {
                    let hdr = [buf[0], buf[1], buf[2], buf[3], buf[4]];
                    if let Some((rec1, rec2)) = split_tls_record(hdr, &buf[5..needed], settings.split_pos) {
                        let tlsrec_ok = if send_split_chunks(&mut upstream, &rec1, &rec2, &buf[needed..], false).await.is_ok() {
                            // Verify the peer/VPN accepted the split TLS record before committing; local VPNs
                            // (e.g. Unicorn Pro) reject fragmented ClientHello records via EOF, RST, or TLS Alert (0x15).
                            let mut first = [0u8; 4096];
                            match tokio::time::timeout(TLSREC_FIRST_RESP_TIMEOUT, upstream.read(&mut first)).await {
                                Ok(Ok(n)) if n > 0 && first[0] != 0x15 => {
                                    if client.write_all(&first[..n]).await.is_err() || client.flush().await.is_err() {
                                        return Ok(());
                                    }
                                    true
                                }
                                _ => false,
                            }
                        } else {
                            false
                        };

                        if tlsrec_ok {
                            self.stats.tls_split.fetch_add(1, Ordering::Relaxed);
                            sent = true;
                        } else {
                            // Transparent auto-fallback: reconnect and retry the intact TLS record using TCP chunk split.
                            drop(upstream);
                            let Ok(mut retry_up) = self.connect_ips(&ips, port).await else {
                                return Ok(());
                            };
                            let payload = &buf[5..];
                            let cut_in_payload = find_sni_split_offset(payload)
                                .unwrap_or_else(|| settings.split_pos.clamp(1, payload.len().saturating_sub(1).max(1)));
                            let cut = (5 + cut_in_payload).min(buf.len() - 1).max(1);
                            if send_split_chunks(&mut retry_up, &buf[..cut], &buf[cut..], &[], true).await.is_err() {
                                return Ok(());
                            }
                            let mut first = [0u8; 4096];
                            match tokio::time::timeout(TLSREC_FIRST_RESP_TIMEOUT, retry_up.read(&mut first)).await {
                                Ok(Ok(n)) if n > 0 && first[0] != 0x15 => {
                                    if client.write_all(&first[..n]).await.is_err() || client.flush().await.is_err() {
                                        return Ok(());
                                    }
                                    self.stats.tls_split.fetch_add(1, Ordering::Relaxed);
                                    self.record_auto_fallback_to_split(&host);
                                    upstream = retry_up;
                                    sent = true;
                                }
                                _ => return Ok(()),
                            }
                        }
                    }
                }
            }

            if !sent && buf.len() >= 6 && buf[5] == 0x01 {
                // TCP chunk split (either explicitly selected `split` mode, or fallback for oversized/partial ClientHello).
                let payload = &buf[5..];
                let cut_in_payload = find_sni_split_offset(payload)
                    .unwrap_or_else(|| settings.split_pos.clamp(1, payload.len().saturating_sub(1).max(1)));
                let cut = (5 + cut_in_payload).min(buf.len() - 1).max(1);
                if send_split_chunks(&mut upstream, &buf[..cut], &buf[cut..], &[], true).await.is_ok() {
                    self.stats.tls_split.fetch_add(1, Ordering::Relaxed);
                    sent = true;
                } else {
                    return Ok(());
                }
            }
        }

        if !sent && (upstream.write_all(&buf).await.is_err() || upstream.flush().await.is_err()) {
            return Ok(());
        }

        relay_bidirectional(client, &mut upstream, shutdown).await;
        Ok(())
    }

    async fn handle_plain_http(
        &self,
        client: &mut TcpStream,
        method: &str,
        target: &str,
        head_str: &str,
        leftover: &[u8],
        settings: &DpiSettings,
        shutdown: &mut watch::Receiver<bool>,
    ) -> Result<(), StatusError> {
        let parsed = url::Url::parse(target).map_err(|_| StatusError::BadRequest)?;
        if parsed.scheme() != "http" {
            return Err(StatusError::BadRequest);
        }
        let host = parsed.host_str().ok_or(StatusError::BadRequest)?.to_string();
        let port = parsed.port().unwrap_or(80);
        let (mut upstream, _ips) = self.connect_upstream(&host, port, settings.doh).await?;

        let origin_path = match parsed.query() {
            Some(q) => format!("{}?{q}", parsed.path()),
            None => parsed.path().to_string(),
        };
        let rewritten = rewrite_plain_http_head(method, &origin_path, &host, port, head_str);
        let bytes = rewritten.as_bytes();
        let cut = find_http_host_split_offset(bytes).unwrap_or_else(|| (bytes.len() / 2).max(1));

        if send_split_chunks(&mut upstream, &bytes[..cut], &bytes[cut..], leftover, true).await.is_ok() {
            self.stats.http_split.fetch_add(1, Ordering::Relaxed);
        } else {
            return Ok(());
        }

        relay_bidirectional(client, &mut upstream, shutdown).await;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusError {
    BadRequest,
    Forbidden,
    BadGateway,
}

async fn write_error(client: &mut TcpStream, err: StatusError) -> std::io::Result<()> {
    let resp = match err {
        StatusError::BadRequest => b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".as_slice(),
        StatusError::Forbidden => b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".as_slice(),
        StatusError::BadGateway => b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".as_slice(),
    };
    client.write_all(resp).await?;
    client.flush().await
}

async fn send_split_chunks(
    upstream: &mut TcpStream,
    part1: &[u8],
    part2: &[u8],
    trailing: &[u8],
    delay_between: bool,
) -> std::io::Result<()> {
    upstream.write_all(part1).await?;
    upstream.flush().await?;
    tokio::task::yield_now().await;
    if delay_between {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    upstream.write_all(part2).await?;
    if !trailing.is_empty() {
        upstream.write_all(trailing).await?;
    }
    upstream.flush().await
}

async fn relay_bidirectional(client: &mut TcpStream, upstream: &mut TcpStream, shutdown: &mut watch::Receiver<bool>) {
    tokio::select! {
        _ = tokio::io::copy_bidirectional(client, upstream) => {}
        _ = shutdown.changed() => {}
    }
}

async fn read_http_head(stream: &mut TcpStream) -> Result<(Vec<u8>, Vec<u8>), ()> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + HEADER_READ_TIMEOUT;
    loop {
        if let Some(end) = find_header_end(&buf) {
            let leftover = buf.split_off(end);
            return Ok((buf, leftover));
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(());
        }
        let Some(rem) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            return Err(());
        };
        let n = match tokio::time::timeout(rem, stream.read(&mut tmp)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return Err(()),
            Ok(Ok(n)) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

fn parse_authority(authority: &str, default_port: u16) -> Option<(String, u16)> {
    let authority = authority.trim();
    if authority.is_empty() {
        return None;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let after = &rest[end + 1..];
        let port = if after.is_empty() {
            default_port
        } else {
            after.strip_prefix(':')?.parse::<u16>().ok()?
        };
        if port == 0 {
            return None;
        }
        return Some((host.to_string(), port));
    }
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if host.is_empty() || host.contains(':') {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        if port == 0 {
            return None;
        }
        Some((host.to_string(), port))
    } else {
        Some((authority.to_string(), default_port))
    }
}

fn rewrite_plain_http_head(method: &str, origin_path: &str, host: &str, port: u16, raw_head: &str) -> String {
    let mut out = String::with_capacity(raw_head.len() + 32);
    out.push_str(method);
    out.push(' ');
    out.push_str(origin_path);
    out.push_str(" HTTP/1.1\r\n");

    let mut has_host = false;
    for line in raw_head.split("\r\n").skip(1) {
        if line.is_empty() {
            break;
        }
        let Some((name, _val)) = line.split_once(':') else { continue };
        let lower = name.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "proxy-connection" | "proxy-authorization") {
            continue;
        }
        if lower == "host" {
            has_host = true;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    if !has_host {
        if port == 80 {
            out.push_str(&format!("Host: {host}\r\n"));
        } else {
            out.push_str(&format!("Host: {host}:{port}\r\n"));
        }
    }
    out.push_str("\r\n");
    out
}

/// Finds a split offset inside the `Host:` header value so plain HTTP DPI cannot match the hostname in one segment.
pub(crate) fn find_http_host_split_offset(req: &[u8]) -> Option<usize> {
    let text = std::str::from_utf8(req).ok()?;
    let lower = text.to_ascii_lowercase();
    let idx = lower.find("\r\nhost:")?;
    let val_start = idx + 7;
    let line_end = text[val_start..].find("\r\n").map(|i| val_start + i)?;
    let trimmed_start = val_start + text[val_start..line_end].bytes().take_while(|b| *b == b' ' || *b == b'\t').count();
    let val_len = line_end.saturating_sub(trimmed_start);
    if val_len < 2 {
        return None;
    }
    let cut = trimmed_start + (val_len / 2).max(1);
    (cut > 0 && cut < req.len()).then_some(cut)
}

/// Parses a TLS ClientHello handshake payload (without the 5-byte TLS record header) and returns an offset
/// right in the middle of the SNI hostname bytes, or `None` if no valid SNI extension is found.
pub(crate) fn find_sni_split_offset(payload: &[u8]) -> Option<usize> {
    // Handshake header (4) + legacy_version (2) + random (32) + session_id_len (1) = 39 minimum
    if payload.len() < 42 || payload[0] != 0x01 {
        return None;
    }
    let hs_len = ((payload[1] as usize) << 16) | ((payload[2] as usize) << 8) | (payload[3] as usize);
    let hs_end = (4 + hs_len).min(payload.len());

    let mut pos = 38;
    if pos >= hs_end {
        return None;
    }
    let session_id_len = payload[pos] as usize;
    pos += 1 + session_id_len;

    if pos + 2 > hs_end {
        return None;
    }
    let cipher_suites_len = u16::from_be_bytes([payload[pos], payload[pos + 1]]) as usize;
    pos += 2 + cipher_suites_len;

    if pos + 1 > hs_end {
        return None;
    }
    let comp_len = payload[pos] as usize;
    pos += 1 + comp_len;

    if pos + 2 > hs_end {
        return None;
    }
    let ext_total = u16::from_be_bytes([payload[pos], payload[pos + 1]]) as usize;
    pos += 2;
    let ext_end = (pos + ext_total).min(hs_end);

    while pos + 4 <= ext_end {
        let ext_type = u16::from_be_bytes([payload[pos], payload[pos + 1]]);
        let ext_len = u16::from_be_bytes([payload[pos + 2], payload[pos + 3]]) as usize;
        pos += 4;
        if pos + ext_len > ext_end {
            return None;
        }
        if ext_type == 0x0000 {
            // server_name extension: list_len (2), name_type (1), name_len (2), host_name (name_len)
            if ext_len < 5 {
                return None;
            }
            let list_len = u16::from_be_bytes([payload[pos], payload[pos + 1]]) as usize;
            let list_end = (pos + 2 + list_len).min(pos + ext_len);
            let mut sni_pos = pos + 2;
            while sni_pos + 3 <= list_end {
                let name_type = payload[sni_pos];
                let name_len = u16::from_be_bytes([payload[sni_pos + 1], payload[sni_pos + 2]]) as usize;
                let name_start = sni_pos + 3;
                if name_start + name_len > list_end {
                    return None;
                }
                if name_type == 0x00 && name_len >= 2 {
                    let cut = name_start + (name_len / 2).max(1);
                    if cut > 0 && cut < payload.len() {
                        return Some(cut);
                    }
                }
                sni_pos = name_start + name_len;
            }
            return None;
        }
        pos += ext_len;
    }
    None
}

/// Splits a single TLS Handshake ClientHello record into two valid TLS Handshake records.
pub(crate) fn split_tls_record(record_header: [u8; 5], payload: &[u8], fallback_pos: usize) -> Option<(Vec<u8>, Vec<u8>)> {
    if record_header[0] != 0x16 || payload.len() < 6 || payload[0] != 0x01 {
        return None;
    }
    let cut = find_sni_split_offset(payload)
        .unwrap_or_else(|| fallback_pos.clamp(1, payload.len() - 1))
        .clamp(1, payload.len() - 1);
    let part1 = &payload[..cut];
    let part2 = &payload[cut..];

    let mut rec1 = Vec::with_capacity(5 + part1.len());
    rec1.extend_from_slice(&[0x16, record_header[1], record_header[2]]);
    rec1.extend_from_slice(&(part1.len() as u16).to_be_bytes());
    rec1.extend_from_slice(part1);

    let mut rec2 = Vec::with_capacity(5 + part2.len());
    rec2.extend_from_slice(&[0x16, record_header[1], record_header[2]]);
    rec2.extend_from_slice(&(part2.len() as u16).to_be_bytes());
    rec2.extend_from_slice(part2);

    Some((rec1, rec2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering as AtomicOrd;

    /// Builds a synthetic TLS 1.3-style ClientHello record containing the given SNI hostname and optional padding
    /// (to simulate large >1.5 KB Post-Quantum X25519MLKEM768 ClientHello messages).
    fn build_fake_client_hello(sni: &str, extra_pad: usize) -> Vec<u8> {
        let mut sni_ext = Vec::new();
        let name = sni.as_bytes();
        let list_len = (1 + 2 + name.len()) as u16;
        sni_ext.extend_from_slice(&0x0000u16.to_be_bytes());
        sni_ext.extend_from_slice(&((2 + list_len) as u16).to_be_bytes());
        sni_ext.extend_from_slice(&list_len.to_be_bytes());
        sni_ext.push(0x00);
        sni_ext.extend_from_slice(&(name.len() as u16).to_be_bytes());
        sni_ext.extend_from_slice(name);

        let mut exts = Vec::new();
        exts.extend_from_slice(&sni_ext);
        if extra_pad > 0 {
            exts.extend_from_slice(&0x0015u16.to_be_bytes()); // padding extension
            exts.extend_from_slice(&(extra_pad as u16).to_be_bytes());
            exts.resize(exts.len() + extra_pad, 0x00);
        }

        let mut body = Vec::new();
        body.extend_from_slice(&[0x03, 0x03]); // legacy_version TLS 1.2
        body.extend_from_slice(&[0xab; 32]); // random
        body.push(0x20); // session_id_len = 32
        body.extend_from_slice(&[0xcd; 32]);
        body.extend_from_slice(&4u16.to_be_bytes()); // cipher_suites_len
        body.extend_from_slice(&[0x13, 0x01, 0x13, 0x02]);
        body.push(1); // compression_methods_len
        body.push(0);
        body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        body.extend_from_slice(&exts);

        let mut payload = Vec::new();
        payload.push(0x01); // ClientHello
        let hs_len = body.len();
        payload.push(((hs_len >> 16) & 0xff) as u8);
        payload.push(((hs_len >> 8) & 0xff) as u8);
        payload.push((hs_len & 0xff) as u8);
        payload.extend_from_slice(&body);

        let mut record = Vec::with_capacity(5 + payload.len());
        record.extend_from_slice(&[0x16, 0x03, 0x01]);
        record.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        record.extend_from_slice(&payload);
        record
    }

    #[test]
    fn sni_split_finds_middle_of_hostname_and_preserves_bytes() {
        for pad in [0usize, 1800usize] {
            let record = build_fake_client_hello("a101.ohli24.com", pad);
            let hdr: [u8; 5] = record[..5].try_into().unwrap();
            let payload = &record[5..];

            let offset = find_sni_split_offset(payload).expect("sni offset");
            let sni_pos = payload.windows(b"a101.ohli24.com".len()).position(|w| w == b"a101.ohli24.com").unwrap();
            assert!(offset > sni_pos && offset < sni_pos + b"a101.ohli24.com".len(), "offset {offset} should cut inside SNI");

            let (r1, r2) = split_tls_record(hdr, payload, 2).expect("split");
            assert_eq!(r1[0], 0x16);
            assert_eq!(r2[0], 0x16);
            assert_eq!(&r1[1..3], &[0x03, 0x01]);
            assert_eq!(&r2[1..3], &[0x03, 0x01]);
            assert_eq!(u16::from_be_bytes([r1[3], r1[4]]) as usize, r1.len() - 5);
            assert_eq!(u16::from_be_bytes([r2[3], r2[4]]) as usize, r2.len() - 5);

            // Reassembling the payloads of both TLS records must match the original ClientHello byte-for-byte.
            let mut reassembled = Vec::new();
            reassembled.extend_from_slice(&r1[5..]);
            reassembled.extend_from_slice(&r2[5..]);
            assert_eq!(reassembled, payload);

            // Neither record alone should contain the full SNI string.
            assert!(!r1.windows(b"a101.ohli24.com".len()).any(|w| w == b"a101.ohli24.com"));
            assert!(!r2.windows(b"a101.ohli24.com".len()).any(|w| w == b"a101.ohli24.com"));
        }
    }

    #[test]
    fn bypass_rules_protect_local_lan_and_doh() {
        let bypass = |u: &str| should_bypass(&reqwest::Url::parse(u).unwrap());
        for u in [
            "http://127.0.0.1:38917/index.html",
            "http://localhost:38917/__lilac_ipc/x",
            "http://[::1]:38917/",
            "http://192.168.0.10:8096/v.m3u8",
            "http://10.0.0.5:8080/sync",
            "http://172.16.1.2/test",
            "https://1.1.1.1/dns-query?name=example.com",
            "https://dns.google/resolve?name=example.com",
            "https://8.8.8.8/dns-query",
        ] {
            assert!(bypass(u), "expected bypass for {u}");
        }
        for u in ["https://a101.ohli24.com/", "https://reanime.cz/", "https://cdn.example/video.m3u8", "http://example.com/"] {
            assert!(!bypass(u), "expected proxy for {u}");
        }
    }

    #[tokio::test]
    async fn proxy_blocks_ssrf_targets_with_403() {
        let dir = std::env::temp_dir().join(format!("lilac-dpi-ssrf-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let dpi = DpiProxy::load(&dir);
        let port = dpi.start().await.expect("start proxy");

        for target in ["127.0.0.1:38917", "192.168.0.1:443", "10.0.0.1:443", "localhost:443", "[::1]:443"] {
            let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
            s.write_all(req.as_bytes()).await.unwrap();
            let mut resp = [0u8; 256];
            let n = s.read(&mut resp).await.unwrap();
            let text = String::from_utf8_lossy(&resp[..n]);
            assert!(text.starts_with("HTTP/1.1 403"), "expected 403 for {target}, got: {text}");
        }

        dpi.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn proxy_splits_large_client_hello_and_toggles_cleanly() {
        let dir = std::env::temp_dir().join(format!("lilac-dpi-e2e-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let dpi = DpiProxy::load(&dir);
        dpi.allow_loopback_upstream.store(true, AtomicOrd::Release);

        // Mock upstream TCP server that records received bytes and replies "OK".
        let upstream_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let upstream_port = upstream_listener.local_addr().unwrap().port();
        let server_task = tokio::spawn(async move {
            let (mut sock, _) = upstream_listener.accept().await.unwrap();
            let mut received = Vec::new();
            let mut buf = [0u8; 4096];
            // Read until we have both split TLS records covering the whole ClientHello.
            loop {
                let n = tokio::time::timeout(Duration::from_secs(3), sock.read(&mut buf)).await.unwrap().unwrap();
                if n == 0 {
                    break;
                }
                received.extend_from_slice(&buf[..n]);
                if received.len() >= 10 {
                    let l1 = u16::from_be_bytes([received[3], received[4]]) as usize;
                    if received.len() >= 5 + l1 + 5 {
                        let l2 = u16::from_be_bytes([received[5 + l1 + 3], received[5 + l1 + 4]]) as usize;
                        if received.len() >= 5 + l1 + 5 + l2 {
                            break;
                        }
                    }
                }
            }
            sock.write_all(b"HELLO_OK").await.unwrap();
            received
        });

        // Start proxy -> port active.
        let proxy_port = dpi.start().await.expect("start proxy");
        assert_eq!(dpi.active_port(), proxy_port);

        let mut client = TcpStream::connect(("127.0.0.1", proxy_port)).await.unwrap();
        let req = format!("CONNECT 127.0.0.1:{upstream_port} HTTP/1.1\r\nHost: 127.0.0.1:{upstream_port}\r\n\r\n");
        client.write_all(req.as_bytes()).await.unwrap();

        let mut resp = [0u8; 128];
        let n = client.read(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp[..n]).starts_with("HTTP/1.1 200"));

        // Send a large 2KB PQ-like ClientHello split across two writes on the client side!
        let hello = build_fake_client_hello("blocked.example.com", 1800);
        client.write_all(&hello[..400]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        client.write_all(&hello[400..]).await.unwrap();

        let mut reply = [0u8; 32];
        let n = client.read(&mut reply).await.unwrap();
        assert_eq!(&reply[..n], b"HELLO_OK");

        let received = server_task.await.unwrap();
        // Verify upstream received two valid TLS records whose payloads equal the original ClientHello payload.
        assert_eq!(received[0], 0x16);
        let l1 = u16::from_be_bytes([received[3], received[4]]) as usize;
        assert_eq!(received[5 + l1], 0x16);
        let l2 = u16::from_be_bytes([received[5 + l1 + 3], received[5 + l1 + 4]]) as usize;
        assert_eq!(received.len(), 5 + l1 + 5 + l2);
        let mut combined = Vec::new();
        combined.extend_from_slice(&received[5..5 + l1]);
        combined.extend_from_slice(&received[5 + l1 + 5..]);
        assert_eq!(combined, &hello[5..]);
        assert_eq!(dpi.stats.tls_split.load(AtomicOrd::Relaxed), 1);

        // Stop proxy -> port becomes 0 and listener shuts down.
        dpi.stop();
        assert_eq!(dpi.active_port(), 0);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(TcpStream::connect(("127.0.0.1", proxy_port)).await.is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn plain_http_proxy_splits_host_and_forwards_response() {
        let dir = std::env::temp_dir().join(format!("lilac-dpi-http-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let dpi = DpiProxy::load(&dir);
        dpi.allow_loopback_upstream.store(true, AtomicOrd::Release);

        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let uport = upstream.local_addr().unwrap().port();
        let server_task = tokio::spawn(async move {
            let (mut s, _) = upstream.accept().await.unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
            }
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong").await.unwrap();
            String::from_utf8_lossy(&req).into_owned()
        });

        let _proxy_port = dpi.start().await.expect("start proxy");
        let client = reqwest::Client::builder()
            .proxy(reqwest_proxy(dpi.clone()))
            .build()
            .unwrap();
        let body = client.get(format!("http://127.0.0.1:{uport}/ping?ok=1")).send().await.unwrap().text().await.unwrap();
        assert_eq!(body, "pong");

        let seen = server_task.await.unwrap();
        assert!(seen.starts_with("GET /ping?ok=1 HTTP/1.1\r\n"), "got: {seen}");
        assert!(!seen.to_ascii_lowercase().contains("proxy-connection"));
        assert_eq!(dpi.stats.http_split.load(AtomicOrd::Relaxed), 1);

        dpi.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tlsrec_auto_falls_back_to_split_when_peer_rejects_fragmented_record() {
        let dir = std::env::temp_dir().join(format!("lilac-dpi-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let dpi = DpiProxy::load(&dir);
        dpi.allow_loopback_upstream.store(true, AtomicOrd::Release);

        // Mock upstream simulating Unicorn Pro / local VPN: rejects fragmented TLS ClientHello
        // (record_len < 4 + handshake_len) by closing immediately, and accepts an intact TLS record.
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let uport = upstream.local_addr().unwrap().port();
        let server_task = tokio::spawn(async move {
            // Connection #1: tlsrec fragmented ClientHello -> reject immediately (EOF)
            let (mut s1, _) = upstream.accept().await.unwrap();
            let mut b1 = [0u8; 4096];
            let n1 = tokio::time::timeout(Duration::from_secs(3), s1.read(&mut b1)).await.unwrap().unwrap();
            assert!(n1 >= 9 && b1[0] == 0x16 && b1[5] == 0x01);
            let rec_len1 = u16::from_be_bytes([b1[3], b1[4]]) as usize;
            let hs_len1 = ((b1[6] as usize) << 16) | ((b1[7] as usize) << 8) | (b1[8] as usize);
            assert!(rec_len1 < 4 + hs_len1, "first attempt must be fragmented TLS record");
            drop(s1);

            // Connection #2: TCP chunk split intact TLS record -> reply with TLS ServerHello
            let (mut s2, _) = upstream.accept().await.unwrap();
            let mut got = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = tokio::time::timeout(Duration::from_secs(3), s2.read(&mut tmp)).await.unwrap().unwrap();
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&tmp[..n]);
                if got.len() >= 5 {
                    let rec_len2 = u16::from_be_bytes([got[3], got[4]]) as usize;
                    if got.len() >= 5 + rec_len2 {
                        break;
                    }
                }
            }
            let rec_len2 = u16::from_be_bytes([got[3], got[4]]) as usize;
            let hs_len2 = ((got[6] as usize) << 16) | ((got[7] as usize) << 8) | (got[8] as usize);
            assert_eq!(rec_len2, 4 + hs_len2, "retry must send intact TLS record");
            // Synthetic TLS ServerHello record (0x16)
            s2.write_all(&[0x16, 0x03, 0x03, 0x00, 0x04, 0x02, 0x00, 0x00, 0x00]).await.unwrap();
            s2.flush().await.unwrap();
        });

        let notified = Arc::new(Mutex::new(Vec::<Value>::new()));
        let notified_clone = notified.clone();
        dpi.set_change_listener(Arc::new(move |val| {
            notified_clone.lock().push(val);
        }));

        let proxy_port = dpi.update_settings(DpiSettings { enabled: true, mode: DpiMode::TlsRec, split_pos: 2, doh: false }).await.unwrap();

        let mut client = TcpStream::connect(("127.0.0.1", proxy_port)).await.unwrap();
        let req = format!("CONNECT 127.0.0.1:{uport} HTTP/1.1\r\nHost: 127.0.0.1:{uport}\r\n\r\n");
        client.write_all(req.as_bytes()).await.unwrap();
        let mut resp = [0u8; 128];
        let n = client.read(&mut resp).await.unwrap();
        assert!(String::from_utf8_lossy(&resp[..n]).starts_with("HTTP/1.1 200"));

        let hello = build_fake_client_hello("cp.cloudflare.com", 0);
        client.write_all(&hello).await.unwrap();

        let mut server_hello = [0u8; 32];
        let n = tokio::time::timeout(Duration::from_secs(4), client.read(&mut server_hello)).await.unwrap().unwrap();
        assert_eq!(&server_hello[..n], &[0x16, 0x03, 0x03, 0x00, 0x04, 0x02, 0x00, 0x00, 0x00]);
        server_task.await.unwrap();

        // Mode auto-switched to Split, persisted, notice set, and listener notified.
        assert_eq!(dpi.settings().mode, DpiMode::Split);
        assert_eq!(dpi.stats.auto_fallbacks.load(AtomicOrd::Relaxed), 1);
        let status = dpi.status_json();
        assert_eq!(status["mode"], "split");
        assert_eq!(status["fallbackNotice"], AUTO_FALLBACK_NOTICE);
        assert_eq!(notified.lock().len(), 1);

        // Manually switching back to TlsRec clears the notice.
        dpi.update_settings(DpiSettings { enabled: true, mode: DpiMode::TlsRec, split_pos: 2, doh: false }).await.unwrap();
        assert!(dpi.status_json()["fallbackNotice"].is_null());

        dpi.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
