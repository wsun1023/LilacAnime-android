//! TLS 1.3 Encrypted Client Hello (ECH) over DoH-resolved IPs using rustls + ring (RFC 9180 HPKE).
//!
//! Korean ISPs drop TLS connections to blocked domains (e.g. a101.ohli24.com, reanime.cz) by inspecting the
//! plaintext SNI in ClientHello. Android's OkHttp only supports ECH on Android 17+, so we resolve HTTPS DNS
//! records (`ech=...`, `ipv4hint=...`) over Cloudflare/Google DoH (direct IP, never SNI-blocked) and perform
//! real TLS 1.3 ECH directly in Rust on every Android version.

use base64::Engine;
use bytes::Bytes;
use flate2::read::GzDecoder;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use ring::aead::{self, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, X25519};
use ring::hmac;
use ring::rand::SystemRandom;
use rustls::client::{EchConfig, EchMode};
use rustls::crypto::hpke::{EncapsulatedSecret, Hpke, HpkeOpener, HpkePrivateKey, HpkePublicKey, HpkeSealer, HpkeSuite};
use rustls::internal::msgs::enums::{HpkeAead, HpkeKdf, HpkeKem};
use rustls::internal::msgs::handshake::HpkeSymmetricCipherSuite;
use rustls::pki_types::{EchConfigListBytes, ServerName};
use rustls::{ClientConfig, Error as TlsError, RootCertStore};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

// --- RFC 9180 HPKE (DHKEM(X25519, HKDF-SHA256) + HKDF-SHA256 + AES-128/256-GCM / ChaCha20-Poly1305) ----------------

const HPKE_VERSION: &[u8] = b"HPKE-v1";
const KEM_SUITE_ID: [u8; 5] = [b'K', b'E', b'M', 0x00, 0x20];

fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    let key_bytes = if salt.is_empty() { &[0u8; 32][..] } else { salt };
    let key = hmac::Key::new(hmac::HMAC_SHA256, key_bytes);
    let tag = hmac::sign(&key, ikm);
    let mut out = [0u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

fn labeled_extract(salt: &[u8], suite_id: &[u8], label: &[u8], ikm: &[u8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(HPKE_VERSION.len() + suite_id.len() + label.len() + ikm.len());
    buf.extend_from_slice(HPKE_VERSION);
    buf.extend_from_slice(suite_id);
    buf.extend_from_slice(label);
    buf.extend_from_slice(ikm);
    hkdf_extract(salt, &buf)
}

fn labeled_expand(prk: &[u8; 32], suite_id: &[u8], label: &[u8], info: &[u8], len: usize) -> Vec<u8> {
    let mut labeled_info = Vec::with_capacity(2 + HPKE_VERSION.len() + suite_id.len() + label.len() + info.len());
    labeled_info.extend_from_slice(&(len as u16).to_be_bytes());
    labeled_info.extend_from_slice(HPKE_VERSION);
    labeled_info.extend_from_slice(suite_id);
    labeled_info.extend_from_slice(label);
    labeled_info.extend_from_slice(info);

    let key = hmac::Key::new(hmac::HMAC_SHA256, prk);
    let mut out = Vec::with_capacity(len);
    let mut prev: Vec<u8> = Vec::new();
    let mut counter: u8 = 1;
    while out.len() < len {
        let mut ctx = hmac::Context::with_key(&key);
        ctx.update(&prev);
        ctx.update(&labeled_info);
        ctx.update(&[counter]);
        let tag = ctx.sign();
        prev.clear();
        prev.extend_from_slice(tag.as_ref());
        let take = (len - out.len()).min(prev.len());
        out.extend_from_slice(&prev[..take]);
        counter = counter.wrapping_add(1);
    }
    out
}

fn dhkem_extract_and_expand(dh: &[u8], enc: &[u8], pk_r: &[u8]) -> [u8; 32] {
    let mut kem_ctx = Vec::with_capacity(enc.len() + pk_r.len());
    kem_ctx.extend_from_slice(enc);
    kem_ctx.extend_from_slice(pk_r);
    let eae_prk = labeled_extract(b"", &KEM_SUITE_ID, b"eae_prk", dh);
    let secret = labeled_expand(&eae_prk, &KEM_SUITE_ID, b"shared_secret", &kem_ctx, 32);
    let mut out = [0u8; 32];
    out.copy_from_slice(&secret);
    out
}

#[derive(Debug, Clone, Copy)]
enum AeadKind {
    Aes128Gcm,
    Aes256Gcm,
    ChaCha20Poly1305,
}

impl AeadKind {
    fn id(self) -> HpkeAead {
        match self {
            Self::Aes128Gcm => HpkeAead::AES_128_GCM,
            Self::Aes256Gcm => HpkeAead::AES_256_GCM,
            Self::ChaCha20Poly1305 => HpkeAead::CHACHA20_POLY_1305,
        }
    }

    fn key_len(self) -> usize {
        match self {
            Self::Aes128Gcm => 16,
            Self::Aes256Gcm | Self::ChaCha20Poly1305 => 32,
        }
    }

    fn algorithm(self) -> &'static aead::Algorithm {
        match self {
            Self::Aes128Gcm => &aead::AES_128_GCM,
            Self::Aes256Gcm => &aead::AES_256_GCM,
            Self::ChaCha20Poly1305 => &aead::CHACHA20_POLY1305,
        }
    }

    fn hpke_suite_id(self) -> [u8; 10] {
        let aead_id: u16 = match self {
            Self::Aes128Gcm => 0x0001,
            Self::Aes256Gcm => 0x0002,
            Self::ChaCha20Poly1305 => 0x0003,
        };
        [b'H', b'P', b'K', b'E', 0x00, 0x20, 0x00, 0x01, (aead_id >> 8) as u8, (aead_id & 0xff) as u8]
    }
}

fn key_schedule_base(aead_kind: AeadKind, shared_secret: &[u8; 32], info: &[u8]) -> Result<(LessSafeKey, [u8; 12]), TlsError> {
    let suite_id = aead_kind.hpke_suite_id();
    let psk_id_hash = labeled_extract(b"", &suite_id, b"psk_id_hash", b"");
    let info_hash = labeled_extract(b"", &suite_id, b"info_hash", info);
    let mut ks_ctx = Vec::with_capacity(1 + 32 + 32);
    ks_ctx.push(0x00); // mode_base
    ks_ctx.extend_from_slice(&psk_id_hash);
    ks_ctx.extend_from_slice(&info_hash);

    let secret = labeled_extract(shared_secret, &suite_id, b"secret", b"");
    let key_bytes = labeled_expand(&secret, &suite_id, b"key", &ks_ctx, aead_kind.key_len());
    let nonce_bytes = labeled_expand(&secret, &suite_id, b"base_nonce", &ks_ctx, 12);

    let unbound = UnboundKey::new(aead_kind.algorithm(), &key_bytes).map_err(|_| TlsError::General("hpke key".into()))?;
    let mut base_nonce = [0u8; 12];
    base_nonce.copy_from_slice(&nonce_bytes);
    Ok((LessSafeKey::new(unbound), base_nonce))
}

struct RingHpkeSealer {
    key: LessSafeKey,
    base_nonce: [u8; 12],
    seq: u64,
}

impl std::fmt::Debug for RingHpkeSealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RingHpkeSealer").field("seq", &self.seq).finish()
    }
}

impl RingHpkeSealer {
    fn next_nonce(&mut self) -> Result<Nonce, TlsError> {
        let mut n = self.base_nonce;
        let seq_bytes = self.seq.to_be_bytes();
        for i in 0..8 {
            n[4 + i] ^= seq_bytes[i];
        }
        self.seq = self.seq.checked_add(1).ok_or_else(|| TlsError::General("hpke seq overflow".into()))?;
        Ok(Nonce::assume_unique_for_key(n))
    }
}

impl HpkeSealer for RingHpkeSealer {
    fn seal(&mut self, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, TlsError> {
        let nonce = self.next_nonce()?;
        let mut buf = plaintext.to_vec();
        self.key.seal_in_place_append_tag(nonce, Aad::from(aad), &mut buf).map_err(|_| TlsError::EncryptError)?;
        Ok(buf)
    }
}

#[derive(Debug)]
struct RingHpke {
    aead: AeadKind,
}

impl Hpke for RingHpke {
    fn seal(&self, info: &[u8], aad: &[u8], plaintext: &[u8], pub_key: &HpkePublicKey) -> Result<(EncapsulatedSecret, Vec<u8>), TlsError> {
        let (enc, mut sealer) = self.setup_sealer(info, pub_key)?;
        let ct = sealer.seal(aad, plaintext)?;
        Ok((enc, ct))
    }

    fn setup_sealer(&self, info: &[u8], pub_key: &HpkePublicKey) -> Result<(EncapsulatedSecret, Box<dyn HpkeSealer + 'static>), TlsError> {
        if pub_key.0.len() != 32 {
            return Err(TlsError::General("invalid x25519 public key length".into()));
        }
        let rng = SystemRandom::new();
        let sk_e = EphemeralPrivateKey::generate(&X25519, &rng).map_err(|_| TlsError::General("x25519 keygen".into()))?;
        let pk_e = sk_e.compute_public_key().map_err(|_| TlsError::General("x25519 pubkey".into()))?;
        let enc_bytes = pk_e.as_ref().to_vec();
        let peer = UnparsedPublicKey::new(&X25519, &pub_key.0);
        let shared = agreement::agree_ephemeral(sk_e, &peer, |dh| dhkem_extract_and_expand(dh, &enc_bytes, &pub_key.0))
            .map_err(|_| TlsError::General("x25519 agree".into()))?;
        let (key, base_nonce) = key_schedule_base(self.aead, &shared, info)?;
        Ok((EncapsulatedSecret(enc_bytes), Box::new(RingHpkeSealer { key, base_nonce, seq: 0 })))
    }

    fn open(&self, _enc: &EncapsulatedSecret, _info: &[u8], _aad: &[u8], _ct: &[u8], _sk: &HpkePrivateKey) -> Result<Vec<u8>, TlsError> {
        Err(TlsError::General("client-only hpke".into()))
    }

    fn setup_opener(&self, _enc: &EncapsulatedSecret, _info: &[u8], _sk: &HpkePrivateKey) -> Result<Box<dyn HpkeOpener + 'static>, TlsError> {
        Err(TlsError::General("client-only hpke".into()))
    }

    fn generate_key_pair(&self) -> Result<(HpkePublicKey, HpkePrivateKey), TlsError> {
        Err(TlsError::General("client-only hpke".into()))
    }

    fn suite(&self) -> HpkeSuite {
        HpkeSuite {
            kem: HpkeKem::DHKEM_X25519_HKDF_SHA256,
            sym: HpkeSymmetricCipherSuite { kdf_id: HpkeKdf::HKDF_SHA256, aead_id: self.aead.id() },
        }
    }
}

static HPKE_AES128: RingHpke = RingHpke { aead: AeadKind::Aes128Gcm };
static HPKE_AES256: RingHpke = RingHpke { aead: AeadKind::Aes256Gcm };
static HPKE_CHACHA: RingHpke = RingHpke { aead: AeadKind::ChaCha20Poly1305 };
static HPKE_SUITES: &[&dyn Hpke] = &[&HPKE_AES128, &HPKE_AES256, &HPKE_CHACHA];

// --- DoH HTTPS + A record cache ------------------------------------------------------------------------------------

#[derive(Clone)]
struct HostDns {
    ech_configs: Vec<u8>,
    ips: Vec<IpAddr>,
    expires: Instant,
}

#[derive(Clone)]
struct IpDnsEntry {
    ips: Vec<IpAddr>,
    expires: Instant,
}

static DNS_CACHE: LazyLock<Mutex<HashMap<String, HostDns>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static IP_DNS_CACHE: LazyLock<Mutex<HashMap<String, IpDnsEntry>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static DOH_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(6))
        .read_timeout(Duration::from_secs(8))
        .build()
        .expect("doh http client")
});
static ROOT_STORE: LazyLock<Arc<RootCertStore>> = LazyLock::new(|| {
    let mut store = RootCertStore::empty();
    store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Arc::new(store)
});

/// Dedicated `no_proxy` HTTP client for DoH lookups so DNS resolution never loops through the local DPI proxy.
pub fn doh_client() -> &'static reqwest::Client {
    &DOH_CLIENT
}

/// Resolves public IP addresses (A, falling back to AAAA) for `host` via DoH with a short TTL cache.
pub async fn resolve_ips_doh(host: &str) -> Vec<IpAddr> {
    let key = host.trim_end_matches('.').to_ascii_lowercase();
    if key.is_empty() {
        return Vec::new();
    }
    let now = Instant::now();
    if let Some(entry) = IP_DNS_CACHE.lock().get(&key).cloned() {
        if entry.expires > now {
            return entry.ips;
        }
    }

    let client = doh_client();
    let mut ips: Vec<IpAddr> = Vec::new();
    let mut ttl: u64 = 300;
    for (rr_name, rr_code) in [("A", 1u64), ("AAAA", 28u64)] {
        if !ips.is_empty() {
            break;
        }
        if let Some(json) = doh_query(client, &key, rr_name).await {
            if let Some(answers) = json.get("Answer").and_then(Value::as_array) {
                for ans in answers {
                    if ans.get("type").and_then(Value::as_u64) == Some(rr_code) {
                        if let Some(ip) = ans.get("data").and_then(Value::as_str).and_then(|s| s.parse::<IpAddr>().ok()) {
                            if crate::stream::public_ip(&ip) && !ips.contains(&ip) {
                                ips.push(ip);
                            }
                        }
                        if let Some(t) = ans.get("TTL").and_then(Value::as_u64) {
                            ttl = t.clamp(60, 600);
                        }
                    }
                }
            }
        }
    }

    let cache_ttl = if ips.is_empty() { 30 } else { ttl };
    let mut cache = IP_DNS_CACHE.lock();
    if cache.len() > 512 {
        cache.retain(|_, v| v.expires > now);
    }
    cache.insert(key, IpDnsEntry { ips: ips.clone(), expires: now + Duration::from_secs(cache_ttl) });
    ips
}

/// The DoH servers' JSON APIs, tried in order. Google's is /resolve: its /dns-query only takes the RFC 8484 wire format
/// (?dns=…) and answers ?name=… with 400, so on a network where 1.1.1.1 cannot be reached ECH never got a record.
const DOH_JSON_ENDPOINTS: [&str; 2] = ["https://1.1.1.1/dns-query", "https://dns.google/resolve"];

async fn doh_query(client: &reqwest::Client, host: &str, rr_type: &str) -> Option<Value> {
    for endpoint in DOH_JSON_ENDPOINTS {
        if let Some(json) = doh_query_at(client, endpoint, host, rr_type).await {
            return Some(json);
        }
    }
    None
}

async fn doh_query_at(client: &reqwest::Client, endpoint: &str, host: &str, rr_type: &str) -> Option<Value> {
    let url = format!("{endpoint}?name={host}&type={rr_type}");
    let resp = client.get(&url).header("Accept", "application/dns-json").timeout(Duration::from_secs(6)).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Value>().await.ok().filter(dns_answered)
}

/// NOERROR (0) and NXDOMAIN (3) are real answers; SERVFAIL and the like say nothing about the host's records.
fn dns_answered(json: &Value) -> bool {
    matches!(json.get("Status").and_then(Value::as_u64), Some(0 | 3))
}

fn parse_https_rr(data: &str) -> (Option<Vec<u8>>, Vec<IpAddr>) {
    let mut ech: Option<Vec<u8>> = None;
    let mut ips: Vec<IpAddr> = Vec::new();
    for token in data.split_whitespace() {
        if let Some(b64) = token.strip_prefix("ech=") {
            if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64.trim_matches('"')) {
                if !bytes.is_empty() {
                    ech = Some(bytes);
                }
            }
        } else if let Some(hints) = token.strip_prefix("ipv4hint=") {
            for part in hints.trim_matches('"').split(',') {
                if let Ok(ip) = part.parse::<IpAddr>() {
                    ips.push(ip);
                }
            }
        }
    }
    (ech, ips)
}

/// How long "no ECH" is kept: when DNS said so, and when the lookup itself failed (e.g. while the network changes).
/// The failure is still kept briefly, so a network that blocks DoH does not add its timeouts to every request.
const NO_ECH_TTL: Duration = Duration::from_secs(300);
const DOH_FAILED_TTL: Duration = Duration::from_secs(30);

async fn resolve_ech(client: &reqwest::Client, host: &str, force_refresh: bool) -> Option<HostDns> {
    let key = host.to_ascii_lowercase();
    if !force_refresh {
        if let Some(entry) = DNS_CACHE.lock().get(&key).cloned() {
            if entry.expires > Instant::now() {
                return (!entry.ech_configs.is_empty() && !entry.ips.is_empty()).then_some(entry);
            }
        }
    }

    let https_json = doh_query(client, &key, "HTTPS").await;
    let mut ech_configs: Option<Vec<u8>> = None;
    let mut ips: Vec<IpAddr> = Vec::new();
    let mut ttl: u64 = 300;

    if let Some(answers) = https_json.as_ref().and_then(|v| v.get("Answer")).and_then(Value::as_array) {
        for ans in answers {
            if ans.get("type").and_then(Value::as_u64) == Some(65) {
                if let Some(data) = ans.get("data").and_then(Value::as_str) {
                    let (e, h_ips) = parse_https_rr(data);
                    if ech_configs.is_none() {
                        ech_configs = e;
                    }
                    ips.extend(h_ips);
                    if let Some(t) = ans.get("TTL").and_then(Value::as_u64) {
                        ttl = t.clamp(60, 600);
                    }
                }
            }
        }
    }

    let Some(ech_bytes) = ech_configs else {
        // Cache negative result briefly so non-ECH hosts don't pay a DoH roundtrip on every call.
        let keep = if https_json.is_some() { NO_ECH_TTL } else { DOH_FAILED_TTL };
        DNS_CACHE.lock().insert(key, HostDns { ech_configs: Vec::new(), ips: Vec::new(), expires: Instant::now() + keep });
        return None;
    };

    if ips.is_empty() {
        if let Some(a_json) = doh_query(client, &key, "A").await {
            if let Some(answers) = a_json.get("Answer").and_then(Value::as_array) {
                for ans in answers {
                    if ans.get("type").and_then(Value::as_u64) == Some(1) {
                        if let Some(ip) = ans.get("data").and_then(Value::as_str).and_then(|s| s.parse::<IpAddr>().ok()) {
                            ips.push(ip);
                        }
                    }
                }
            }
        }
    }

    if ips.is_empty() {
        return None;
    }

    let entry = HostDns { ech_configs: ech_bytes, ips, expires: Instant::now() + Duration::from_secs(ttl) };
    DNS_CACHE.lock().insert(key, entry.clone());
    Some(entry)
}

// --- ECH HTTPS request (HTTP/1.1 with redirect & gzip support) -----------------------------------------------------

pub struct EchResponse {
    pub status: u16,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub set_cookies: Vec<String>,
    pub body: Vec<u8>,
}

#[allow(deprecated)]
fn ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

async fn send_once(
    ech_configs: Vec<u8>,
    ips: &[IpAddr],
    host: &str,
    port: u16,
    path_and_query: &str,
    method: &str,
    headers: &[(&str, String)],
    body: Option<&str>,
) -> Result<(u16, Option<String>, HashMap<String, String>, Vec<String>, Vec<u8>), (bool, String)> {
    let provider = ring_provider();
    let ech_config = EchConfig::new(EchConfigListBytes::from(ech_configs), HPKE_SUITES)
        .map_err(|e| (false, format!("ech config: {e}")))?;
    let mut tls_cfg = ClientConfig::builder_with_provider(provider)
        .with_ech(EchMode::Enable(ech_config))
        .map_err(|e| (false, format!("ech builder: {e}")))?
        .with_root_certificates(ROOT_STORE.clone())
        .with_no_client_auth();
    tls_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];

    let connector = TlsConnector::from(Arc::new(tls_cfg));
    let server_name = ServerName::try_from(host.to_string()).map_err(|_| (false, "invalid server name".into()))?;

    let mut tcp = None;
    for &ip in ips.iter().take(3) {
        let addr = SocketAddr::new(ip, port);
        if let Ok(Ok(stream)) = tokio::time::timeout(Duration::from_secs(8), TcpStream::connect(addr)).await {
            let _ = stream.set_nodelay(true);
            tcp = Some(stream);
            break;
        }
    }
    let tcp = tcp.ok_or_else(|| (false, "tcp connect failed".into()))?;

    let tls = match connector.connect(server_name, tcp).await {
        Ok(s) => s,
        Err(io_err) => {
            let rejected = matches!(
                io_err.get_ref().and_then(|e| e.downcast_ref::<TlsError>()),
                Some(TlsError::PeerIncompatible(rustls::PeerIncompatible::ServerRejectedEncryptedClientHello(_)))
            );
            return Err((rejected, format!("ech tls: {io_err}")));
        }
    };

    let io = TokioIo::new(tls);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io).await.map_err(|e| (false, format!("http1 handshake: {e}")))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let host_header = if port == 443 { host.to_string() } else { format!("{host}:{port}") };
    let http_method = http::Method::from_bytes(method.as_bytes()).unwrap_or(http::Method::GET);
    let mut req_builder = http::Request::builder()
        .method(http_method)
        .uri(path_and_query)
        .header("Host", host_header)
        .header("Accept-Encoding", "gzip")
        .header("Connection", "close");

    let mut has_ua = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("host") || k.eq_ignore_ascii_case("accept-encoding") || k.eq_ignore_ascii_case("connection") {
            continue;
        }
        if k.eq_ignore_ascii_case("user-agent") {
            has_ua = true;
        }
        req_builder = req_builder.header(*k, v.as_str());
    }
    if !has_ua {
        req_builder = req_builder.header("User-Agent", crate::ipc::downloads::transfer::USER_AGENT);
    }

    let payload = body.map(|b| Bytes::copy_from_slice(b.as_bytes())).unwrap_or_default();
    if body.is_some() {
        req_builder = req_builder.header("Content-Length", payload.len().to_string());
    }
    let req = req_builder.body(Full::new(payload)).map_err(|e| (false, format!("http req: {e}")))?;

    let resp = sender.send_request(req).await.map_err(|e| (false, format!("http send: {e}")))?;
    let status = resp.status().as_u16();
    let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
    let is_gzip = resp.headers().get("content-encoding").and_then(|v| v.to_str().ok()).is_some_and(|v| v.to_ascii_lowercase().contains("gzip"));
    let mut resp_headers: HashMap<String, String> = HashMap::new();
    let mut set_cookies: Vec<String> = Vec::new();
    for (k, v) in resp.headers() {
        let name = k.as_str().to_ascii_lowercase();
        if name == "content-encoding" || name == "content-length" {
            continue;
        }
        if let Ok(val) = v.to_str() {
            if name == "set-cookie" {
                set_cookies.push(val.to_string());
            }
            resp_headers.entry(name).and_modify(|e| { e.push_str(", "); e.push_str(val); }).or_insert_with(|| val.to_string());
        }
    }
    let raw = resp.into_body().collect().await.map_err(|e| (false, format!("http body: {e}")))?.to_bytes();

    let body = if is_gzip {
        let mut decoder = GzDecoder::new(raw.as_ref());
        let mut decoded = Vec::new();
        if decoder.read_to_end(&mut decoded).is_ok() { decoded } else { raw.to_vec() }
    } else {
        raw.to_vec()
    };

    Ok((status, location, resp_headers, set_cookies, body))
}

/// Performs an HTTPS request with TLS 1.3 ECH if the host publishes an ECH config via DoH.
/// Returns `None` when the host has no ECH config or ECH fails so callers can fall back cleanly.
pub async fn fetch(
    _doh_client: &reqwest::Client,
    method: &str,
    url_in: &str,
    headers: &[(&str, String)],
    body: Option<&str>,
) -> Option<EchResponse> {
    let doh_client = doh_client();
    let mut current_url = url::Url::parse(url_in).ok()?;
    let mut current_method = method.to_string();
    let mut current_body = body.map(str::to_string);

    for _hop in 0..=5 {
        if current_url.scheme() != "https" {
            return None;
        }
        let host = current_url.host_str()?.to_string();
        if host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok() {
            return None;
        }
        let port = current_url.port().unwrap_or(443);
        let path_and_query = match current_url.query() {
            Some(q) => format!("{}?{q}", current_url.path()),
            None => current_url.path().to_string(),
        };

        let mut dns = resolve_ech(doh_client, &host, false).await?;
        // Only public addresses: a name must not lead this into the LAN or back to the phone (stream.rs).
        dns.ips.retain(crate::stream::public_ip);
        if dns.ips.is_empty() {
            log::warn!("ECH fetch: {host} has no public address");
            return None;
        }
        let res = match send_once(dns.ech_configs.clone(), &dns.ips, &host, port, &path_and_query, &current_method, headers, current_body.as_deref()).await {
            Ok(v) => Ok(v),
            Err((true, _)) => {
                // Server rotated ECH keys: refresh HTTPS DNS record via DoH and retry once.
                let mut fresh = resolve_ech(doh_client, &host, true).await?;
                fresh.ips.retain(crate::stream::public_ip);
                send_once(fresh.ech_configs, &fresh.ips, &host, port, &path_and_query, &current_method, headers, current_body.as_deref())
                    .await
                    .map_err(|(_, e)| e)
            }
            Err((false, e)) => Err(e),
        };

        let (status, location, resp_headers, set_cookies, resp_body) = match res {
            Ok(v) => v,
            Err(err) => {
                log::warn!("ECH fetch failed for {host}: {err}");
                return None;
            }
        };

        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = location {
                if let Ok(next) = current_url.join(&loc) {
                    if status == 303 || ((status == 301 || status == 302) && current_method.eq_ignore_ascii_case("POST")) {
                        current_method = "GET".into();
                        current_body = None;
                    }
                    // Never forward browser cookies to another origin.
                    if next.origin() != current_url.origin() && headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie")) {
                        return Some(EchResponse { status, url: current_url.to_string(), headers: resp_headers, set_cookies, body: resp_body });
                    }
                    current_url = next;
                    continue;
                }
            }
        }
        return Some(EchResponse { status, url: current_url.to_string(), headers: resp_headers, set_cookies, body: resp_body });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hpke_key_schedule_and_sealer_roundtrip() {
        let shared = dhkem_extract_and_expand(&[0x11; 32], &[0x22; 32], &[0x33; 32]);
        let info = b"tls ech\0test-config";
        let aad = b"header-aad";
        let pt = b"Beauty is truth, truth beauty";

        let (key, base_nonce) = key_schedule_base(AeadKind::Aes128Gcm, &shared, info).unwrap();
        let mut sealer = RingHpkeSealer { key, base_nonce, seq: 0 };
        let ct0 = sealer.seal(aad, pt).unwrap();
        let ct1 = sealer.seal(aad, pt).unwrap();
        assert_eq!(ct0.len(), pt.len() + 16);
        assert_ne!(ct0, ct1, "seq increment must change nonce and ciphertext");

        // Open ct0 with the derived key and base_nonce (seq = 0)
        let (verify_key, verify_nonce) = key_schedule_base(AeadKind::Aes128Gcm, &shared, info).unwrap();
        let mut buf = ct0;
        let opened = verify_key.open_in_place(Nonce::assume_unique_for_key(verify_nonce), Aad::from(aad), &mut buf).unwrap();
        assert_eq!(opened, pt);
    }

    #[test]
    fn parse_cloudflare_https_rr() {
        let data = "1 . alpn=h3,h2 ipv4hint=104.21.13.201,172.67.157.84 ech=AEX+DQBBCwAgACDQZamTXnXRRJ//elWSIKYtPgR1BpYrurrYu8v/tkg9JgAEAAEAAQASY2xvdWRmbGFyZS1lY2guY29tAAA=";
        let (ech, ips) = parse_https_rr(data);
        let ech = ech.expect("ech bytes");
        assert!(!ech.is_empty());
        assert_eq!(ips.len(), 2);
        // Verify rustls parses Cloudflare's ECHConfigList with our HPKE_SUITES!
        assert!(EchConfig::new(EchConfigListBytes::from(ech), HPKE_SUITES).is_ok());
    }

    #[test]
    fn only_real_dns_answers_count() {
        for (status, answered) in [(0, true), (3, true), (2, false), (5, false)] {
            assert_eq!(dns_answered(&serde_json::json!({ "Status": status })), answered, "status {status}");
        }
        assert!(!dns_answered(&serde_json::json!({})));
    }

    #[tokio::test]
    async fn failed_lookup_is_not_kept_as_no_ech() {
        // Nothing listens on the proxy's port, so both DoH servers fail at once.
        let client = reqwest::Client::builder().proxy(reqwest::Proxy::all("http://127.0.0.1:1").unwrap()).build().unwrap();
        let host = "doh-failed.lilac.test";
        assert!(resolve_ech(&client, host, false).await.is_none());
        let left = DNS_CACHE.lock().get(host).expect("entry").expires.saturating_duration_since(Instant::now());
        assert!(left <= DOH_FAILED_TTL, "kept for {left:?}");
    }

    /// Every DoH endpoint answers a JSON HTTPS query on its own (each one, not only the first that works).
    #[tokio::test]
    #[ignore]
    async fn live_doh_endpoints_answer_json() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut failed = Vec::new();
        for endpoint in DOH_JSON_ENDPOINTS {
            let json = doh_query_at(&client, endpoint, "cloudflare.com", "HTTPS").await;
            let https = json.as_ref().and_then(|j| j.get("Answer")).and_then(Value::as_array).is_some_and(|a| a.iter().any(|a| a.get("type").and_then(Value::as_u64) == Some(65)));
            println!("{endpoint}: {}", if https { "HTTPS record" } else { "no answer" });
            if !https {
                failed.push(endpoint);
            }
        }
        assert!(failed.is_empty(), "no HTTPS record from {failed:?}");
    }

    #[tokio::test]
    #[ignore]
    async fn live_ech_cloudflare_and_ohli24() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let trace = fetch(&client, "GET", "https://crypto.cloudflare.com/cdn-cgi/trace", &[], None).await.expect("cloudflare trace");
        let text = String::from_utf8_lossy(&trace.body);
        assert_eq!(trace.status, 200);
        assert!(text.contains("sni=encrypted"), "expected sni=encrypted, got:\n{text}");

        let ohli = fetch(&client, "GET", "https://a101.ohli24.com/%EB%B0%A9%EC%98%81%EC%A4%91", &[], None).await.expect("ohli24");
        let html = String::from_utf8_lossy(&ohli.body);
        assert_eq!(ohli.status, 200, "ohli24 status {}", ohli.status);
        assert!(html.contains("data-page"), "ohli24 missing Inertia data-page");
    }
}
