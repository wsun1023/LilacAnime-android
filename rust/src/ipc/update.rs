//! 업데이트 (updater.cjs, main.cjs' update:*) for Android: the GitHub releases of LilacAnime-android, whose .apk is
//! downloaded (checked against the size and SHA-256 GitHub gives) and handed to the system installer
//! (AppUpdater.kt, /update/install), which asks the person to confirm. 자동 업데이트 on: looked for 5 s after start
//! and every 3 hours, and downloaded at once; installing always waits for 지금 설치.

use crate::ipc::{js_string, Answer};
use crate::server::App;
use serde_json::{json, Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn releases() -> String {
    std::env::var("LILAC_UPDATE_API").unwrap_or_else(|_| "https://api.github.com/repos/wsun1023/LilacAnime-android/releases".into())
}
const RELEASE_PAGE: &str = "https://github.com/wsun1023/LilacAnime-android/releases";

#[derive(Clone)]
struct Asset {
    url: String,
    size: u64,
    digest: String,
}

#[derive(Default)]
struct Inner {
    state: Map<String, Value>,
    asset: Option<Asset>,
    installer: Option<PathBuf>,
}

#[derive(Default)]
pub struct State {
    inner: Mutex<Inner>,
    download: tokio::sync::Mutex<()>,
}

fn state(app: &App) -> &State {
    &app.ipc.update
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    Some(match channel {
        "update:state" => Ok(current(app)),
        "update:notes" => Ok(notes(app).await),
        "update:check" => Ok(check(app, false).await),
        "update:download" => Ok(download(app).await),
        "update:install" => install(app).await,
        "update:auto" => Ok(set_auto(app, args.first() != Some(&json!(false)))),
        _ => return None,
    })
}

/// At start: old installers go, and with 자동 업데이트 on (on the phone) the releases are looked at now and then.
pub fn start(app: &Arc<App>) {
    cleanup(app);
    if app.config.bridge.is_empty() {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        loop {
            check(&app, true).await;
            tokio::time::sleep(Duration::from_secs(3 * 60 * 60)).await;
        }
    });
}

fn version(app: &App) -> String {
    app.config.version.clone()
}

fn dir(app: &App) -> PathBuf {
    app.config.temp.clone().unwrap_or_else(|| app.config.user_data.clone()).join("LilacAnime-update")
}

fn prefs_file(app: &App) -> PathBuf {
    app.config.user_data.join("update-prefs.json")
}

fn notes_file(app: &App) -> PathBuf {
    app.config.user_data.join("update-notes.json")
}

fn read_auto(app: &App) -> bool {
    std::fs::read_to_string(prefs_file(app)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).is_none_or(|p| p.get("auto") != Some(&json!(false)))
}

/// The state, made on first use ({status: 'idle', current, auto}).
fn current(app: &App) -> Value {
    let mut inner = state(app).inner.lock().unwrap();
    if inner.state.is_empty() {
        inner.state = json!({ "status": "idle", "current": version(app), "auto": read_auto(app) }).as_object().unwrap().clone();
    }
    Value::Object(inner.state.clone())
}

fn set(app: &App, patch: Value) -> Value {
    current(app);
    let value = {
        let mut inner = state(app).inner.lock().unwrap();
        if let Value::Object(patch) = patch {
            for (key, value) in patch {
                inner.state.insert(key, value);
            }
        }
        Value::Object(inner.state.clone())
    };
    app.send("update:state", &value);
    value
}

fn status_of(app: &App) -> String {
    js_string(current(app).get("status"))
}

fn auto(app: &App) -> bool {
    current(app).get("auto") != Some(&json!(false))
}

fn set_auto(app: &App, auto: bool) -> Value {
    let _ = std::fs::write(prefs_file(app), json!({ "auto": auto }).to_string());
    set(app, json!({ "auto": auto }))
}

pub fn parse_version(value: &str) -> [i64; 3] {
    let value = value.trim();
    let value = value.strip_prefix(['v', 'V']).unwrap_or(value);
    let mut out = [0; 3];
    for (i, part) in value.split(['.', '-']).take(3).enumerate() {
        let digits: String = part.trim_start().chars().enumerate().take_while(|(j, c)| c.is_ascii_digit() || (*j == 0 && (*c == '-' || *c == '+'))).map(|(_, c)| c).collect();
        out[i] = digits.parse().unwrap_or(0);
    }
    out
}

fn is_newer(latest: &str, current: &str) -> bool {
    parse_version(latest) > parse_version(current)
}

/// Installers of earlier updates (this version's and older) and downloads cut short go; a newer one stays.
fn cleanup(app: &App) -> usize {
    let Ok(entries) = std::fs::read_dir(dir(app)) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let old = name.strip_prefix("LilacAnime-").and_then(|n| n.strip_suffix(".apk")).is_some_and(|v| !is_newer(v, &version(app)));
        if (name.to_ascii_lowercase().ends_with(".part") || old) && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// This phone's APK among a release's files: one named for its processor, else one named for none.
fn apk_asset(assets: &[Value]) -> Option<&Value> {
    let name = |a: &Value| js_string(a.get("name")).to_ascii_lowercase();
    let apks: Vec<&Value> = assets.iter().filter(|a| name(a).ends_with(".apk")).collect();
    let mine: &[&str] = if cfg!(target_arch = "arm") { &["armeabi", "armv7"] } else { &["arm64", "aarch64"] };
    const ARCHES: [&str; 6] = ["arm64", "aarch64", "armeabi", "armv7", "x86", "x86_64"];
    apks.iter().find(|a| mine.iter().any(|m| name(a).contains(m))).or_else(|| apks.iter().find(|a| !ARCHES.iter().any(|m| name(a).contains(m)))).copied()
}

fn utf16_prefix(text: &str, units: usize) -> String {
    let mut count = 0;
    text.chars().take_while(|c| {
        count += c.len_utf16();
        count <= units
    }).collect()
}

fn github(app: &App, url: &str) -> reqwest::RequestBuilder {
    app.web.get(url).header("Accept", "application/vnd.github+json").header("User-Agent", format!("LilacAnime-Android/{}", version(app)))
}

/// scheduled: the app's own periodic check, skipped while 자동 업데이트 is off.
async fn check(app: &Arc<App>, scheduled: bool) -> Value {
    if scheduled && !auto(app) {
        return current(app);
    }
    if matches!(status_of(app).as_str(), "checking" | "downloading" | "ready") {
        return current(app);
    }
    set(app, json!({ "status": "checking", "error": null }));
    match release(app).await {
        Ok(value) => value,
        Err(error) => set(app, json!({ "status": "error", "error": error })),
    }
}

async fn release(app: &Arc<App>) -> Result<Value, String> {
    let response = github(app, &format!("{}/latest", releases())).send().await.map_err(|_| "fetch failed".to_string())?;
    if !response.status().is_success() {
        return Err(format!("GitHub HTTP {}", response.status().as_u16()));
    }
    let release: Value = response.json().await.map_err(|e| e.to_string())?;
    let tag = js_string(release.get("tag_name").filter(|v| crate::ipc::truthy(v)).or(release.get("name")));
    let latest = tag.strip_prefix(['v', 'V']).unwrap_or(&tag).to_string();
    // Whatever GitHub marks as Latest is installed when it differs from this build, even an older version.
    if latest.is_empty() || parse_version(&latest) == parse_version(&version(app)) {
        let shown = if latest.is_empty() { version(app) } else { latest };
        return Ok(set(app, json!({ "status": "latest", "latest": shown })));
    }
    let assets = release.get("assets").and_then(Value::as_array).cloned().unwrap_or_default();
    let asset = apk_asset(&assets).ok_or("릴리스에 안드로이드 설치 파일(.apk)이 없습니다.")?;
    let digest = js_string(asset.get("digest")).to_ascii_lowercase();
    let digest = digest.strip_prefix("sha256:").filter(|d| d.len() == 64 && d.chars().all(|c| c.is_ascii_hexdigit())).unwrap_or("").to_string();
    let size = asset.get("size").and_then(Value::as_u64).unwrap_or(0);
    state(app).inner.lock().unwrap().asset = Some(Asset { url: js_string(asset.get("browser_download_url")), size, digest });
    let notes = utf16_prefix(&js_string(release.get("body")), 20000);
    let value = set(app, json!({ "status": "available", "latest": latest, "notes": notes, "url": js_string(release.get("html_url")), "size": size }));
    // Downloaded right away when updates are automatic; installing still waits for the person.
    if auto(app) {
        let app = app.clone();
        tokio::spawn(async move {
            let run: std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send + '_>> = Box::pin(download(&app));
            run.await;
        });
    }
    Ok(value)
}

/// (Boxed: a check it starts may start a download in turn.)
fn download(app: &Arc<App>) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send + '_>> {
    Box::pin(download_now(app))
}

async fn download_now(app: &Arc<App>) -> Value {
    if status_of(app) == "ready" {
        return current(app);
    }
    let _turn = state(app).download.lock().await;
    if status_of(app) == "ready" {
        return current(app);
    }
    if state(app).inner.lock().unwrap().asset.is_none() {
        let again: std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send + '_>> = Box::pin(check(app, false));
        again.await;
    }
    let Some(asset) = state(app).inner.lock().unwrap().asset.clone() else { return current(app) };
    if status_of(app) == "ready" {
        return current(app);
    }
    let dir = dir(app);
    let latest = js_string(current(app).get("latest").filter(|v| crate::ipc::truthy(v)));
    let latest = if latest.is_empty() { "update".to_string() } else { latest };
    let safe: String = latest.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '_' }).collect();
    let file = dir.join(format!("LilacAnime-{safe}.apk"));
    let partial = PathBuf::from(format!("{}.part", file.display()));
    set(app, json!({ "status": "downloading", "percent": 0 }));
    match fetch(app, &asset, &dir, &partial).await {
        Ok(()) => match std::fs::rename(&partial, &file) {
            Ok(()) => {
                state(app).inner.lock().unwrap().installer = Some(file);
                set(app, json!({ "status": "ready", "percent": 100 }))
            }
            Err(error) => {
                let _ = std::fs::remove_file(&partial);
                set(app, json!({ "status": "error", "error": error.to_string() }))
            }
        },
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            set(app, json!({ "status": "error", "error": error }))
        }
    }
}

async fn fetch(app: &App, asset: &Asset, dir: &Path, partial: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut response = app
        .web
        .get(&asset.url)
        .header("User-Agent", format!("LilacAnime-Android/{}", version(app)))
        .header("Accept", "application/octet-stream")
        .send()
        .await
        .map_err(|_| "fetch failed".to_string())?;
    if !response.status().is_success() {
        return Err(format!("다운로드 HTTP {}", response.status().as_u16()));
    }
    let total = response.content_length().filter(|n| *n > 0).unwrap_or(asset.size);
    let mut out = std::fs::File::create(partial).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let (mut received, mut last) = (0u64, None::<u64>);
    while let Some(chunk) = response.chunk().await.map_err(|_| "다운로드가 중간에 끊겼습니다.".to_string())? {
        out.write_all(&chunk).map_err(|e| e.to_string())?;
        hash.update(&chunk);
        received += chunk.len() as u64;
        if total > 0 {
            let percent = received * 100 / total;
            if last != Some(percent) {
                last = Some(percent);
                set(app, json!({ "percent": percent }));
            }
        }
    }
    drop(out);
    if asset.size > 0 && received != asset.size {
        return Err("설치 파일 크기가 릴리스와 다릅니다.".into());
    }
    // It is installed as the app: it must be the file the release names, byte for byte.
    if !asset.digest.is_empty() && hash.hex() != asset.digest {
        return Err("설치 파일이 릴리스의 것과 다릅니다 (SHA-256 불일치).".into());
    }
    Ok(())
}

async fn install(app: &Arc<App>) -> Answer {
    let installer = state(app).inner.lock().unwrap().installer.clone().filter(|f| f.is_file()).ok_or("다운로드된 설치 파일이 없습니다.")?;
    // The new version shows these notes on its first start, even offline.
    let now = current(app);
    let saved = json!({ "version": now.get("latest").cloned().unwrap_or(Value::Null), "notes": js_string(now.get("notes")), "url": js_string(now.get("url")) });
    let _ = std::fs::write(notes_file(app), saved.to_string());
    let answer = app.bridge.call("/update/install", json!({ "path": installer.to_string_lossy() })).await.ok_or("이 기기에서는 설치할 수 없습니다.")?;
    if let Some(error) = answer.get("error").filter(|e| crate::ipc::truthy(e)) {
        return Err(crate::ipc::sites::js_text(error));
    }
    Ok(json!(true))
}

/// Release notes of this build: the ones saved when it was installed, else the GitHub release of its tag.
async fn notes(app: &App) -> Value {
    let version = version(app);
    let same = |value: &str| parse_version(value) == parse_version(&version);
    if let Some(saved) = std::fs::read_to_string(notes_file(app)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        let _ = std::fs::remove_file(notes_file(app));
        let text = js_string(saved.get("notes"));
        if same(&js_string(saved.get("version"))) && !text.is_empty() {
            return json!({ "version": version, "notes": text, "url": js_string(saved.get("url")) });
        }
    }
    for tag in [format!("v{version}"), version.clone()] {
        let url = format!("{}/tags/{}", releases(), crate::files::encode_component(&tag));
        let Ok(response) = github(app, &url).timeout(Duration::from_secs(15)).send().await else { continue };
        if !response.status().is_success() {
            continue;
        }
        let Ok(release) = response.json::<Value>().await else { continue };
        return json!({ "version": version, "notes": utf16_prefix(&js_string(release.get("body")), 20000), "url": js_string(release.get("html_url")) });
    }
    json!({ "version": version, "notes": "", "url": RELEASE_PAGE })
}

// --- SHA-256 (FIPS 180-4) ------------------------------------------------------------------------------------------

struct Sha256 {
    h: [u32; 8],
    buffer: Vec<u8>,
    length: u64,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    fn new() -> Self {
        Sha256 { h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19], buffer: Vec::with_capacity(64), length: 0 }
    }

    fn block(&mut self, block: &[u8]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in self.h.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.length += data.len() as u64;
        if !self.buffer.is_empty() {
            let take = (64 - self.buffer.len()).min(data.len());
            self.buffer.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buffer.len() == 64 {
                let block = std::mem::take(&mut self.buffer);
                self.block(&block);
            }
        }
        while data.len() >= 64 {
            self.block(&data[..64]);
            data = &data[64..];
        }
        self.buffer.extend_from_slice(data);
    }

    fn hex(mut self) -> String {
        let bits = self.length * 8;
        let mut tail = std::mem::take(&mut self.buffer);
        tail.push(0x80);
        while tail.len() % 64 != 56 {
            tail.push(0);
        }
        tail.extend_from_slice(&bits.to_be_bytes());
        for block in tail.chunks(64) {
            self.block(block);
        }
        self.h.iter().map(|v| format!("{v:08x}")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_versions() {
        let digest = |data: &[u8]| {
            let mut hash = Sha256::new();
            for piece in data.chunks(7) {
                hash.update(piece);
            }
            hash.hex()
        };
        assert_eq!(digest(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(digest(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(digest(&[b'a'; 1000]), "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3");
        assert_eq!(parse_version("v0.5.67"), [0, 5, 67]);
        assert_eq!(parse_version("1.2-beta"), [1, 2, 0]);
        assert!(is_newer("0.5.68", "0.5.67") && !is_newer("0.5.67", "v0.5.67") && !is_newer("0.4.99", "0.5.0"));
        let assets = vec![json!({ "name": "LilacAnime-armeabi-v7a.apk" }), json!({ "name": "LilacAnime.apk" }), json!({ "name": "notes.txt" })];
        assert_eq!(apk_asset(&assets).map(|a| js_string(a.get("name"))), Some(if cfg!(target_arch = "arm") { "LilacAnime-armeabi-v7a.apk" } else { "LilacAnime.apk" }.to_string()));
        assert_eq!(utf16_prefix("가나다", 2), "가나");
    }
}
