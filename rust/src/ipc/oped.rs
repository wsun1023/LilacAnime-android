//! Offline OP/ED audio fingerprint detection (ported from dream150/LilacAnime's LinkkfChapterService &
//! OfflineOpEdFingerprintStore).
//!
//! AniSkip timestamps saved on the download job always win. When AniSkip has no timestamps for a
//! downloaded episode, this module asks Android's `AudioFingerprintExtractor` (`/media/fingerprint/*`,
//! MediaExtractor + MediaCodec — no FFmpeg needed) for 100 ms / 32-band normalized log-mel audio
//! fingerprints, learns recurring OP/ED audio templates across completed episodes of the same anime,
//! and matches each episode against the learned templates.

use crate::ipc::subsync::audio::{aes128_cbc_decrypt, media_part};
use crate::ipc::{js_number, js_string, json_number, truthy, Answer};
use crate::server::App;
use base64::Engine;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const FINGERPRINT_BINS: usize = 32;
pub const FINGERPRINT_FRAME_SECONDS: f64 = 0.1;

const CACHE_VERSION: u32 = 1;
const CACHE_FILENAME: &str = "oped-fingerprint-cache.json";
const MAX_TRAINING_EPISODES: usize = 5;
const MIN_TRAINING_EPISODES: usize = 2;
const MIN_TEMPLATE_FRAMES: usize = 300; // 30 s
const MAX_TEMPLATE_FRAMES: usize = 1500; // 150 s
const POSITION_FRONT_RATIO: f64 = 0.50;
const POSITION_ROLE_MIN_RATIO: f64 = 0.60;

#[derive(Default)]
pub struct State {
    cache: Mutex<Option<CacheFile>>,
    run_lock: tokio::sync::Mutex<()>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    #[serde(default)]
    templates: HashMap<String, StoredTemplate>,
    #[serde(default)]
    analyses: HashMap<String, StoredAnalysis>,
}

impl Default for CacheFile {
    fn default() -> Self {
        Self { version: CACHE_VERSION, templates: HashMap::new(), analyses: HashMap::new() }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredTemplate {
    op: Option<String>,
    ed: Option<String>,
    #[serde(default, rename = "trainingCount")]
    training_count: usize,
    #[serde(default)]
    updated: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredAnalysis {
    segments: Vec<SkipSegment>,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    updated: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkipSegment {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "startTime")]
    pub start_time: f64,
    #[serde(rename = "endTime")]
    pub end_time: f64,
}

impl SkipSegment {
    pub fn to_value(&self) -> Value {
        json!({
            "type": self.kind,
            "startTime": json_number(self.start_time),
            "endTime": json_number(self.end_time),
        })
    }
}

#[derive(Clone, Debug)]
struct Match {
    start_seconds: f64,
    end_seconds: f64,
    score: f64,
    continuity: f64,
}

#[derive(Clone, Debug)]
struct EpisodeCandidate {
    job_id: String,
    episode_number: f64,
    file_path: String,
    duration: f64,
}

struct TempCleanup {
    paths: Vec<PathBuf>,
}

impl Drop for TempCleanup {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

struct ServiceGuard<'a> {
    app: &'a App,
    active: bool,
}

impl<'a> ServiceGuard<'a> {
    fn new(app: &'a App) -> Self {
        Self { app, active: false }
    }

    fn update(&mut self, title: &str, text: &str) {
        if !self.app.bridge.present() {
            return;
        }
        self.active = true;
        self.app.bridge.send("/oped/state", json!({ "active": true, "title": title, "text": text }));
    }
}

impl Drop for ServiceGuard<'_> {
    fn drop(&mut self) {
        if self.active && self.app.bridge.present() {
            self.app.bridge.send("/oped/state", json!({ "active": false }));
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn cache_path(app: &App) -> PathBuf {
    app.config.user_data.join(CACHE_FILENAME)
}

fn tmp_dir(app: &App) -> PathBuf {
    app.config.user_data.join("oped-tmp")
}

fn analysis_key(anime_key: &str, job_id: &str) -> String {
    format!("{anime_key}::{job_id}")
}

/// Same anime grouping identity used by `downloadedSeries` in app.js and `key_of` in downloads/mod.rs.
pub fn anime_key_of(job: &Value) -> String {
    let anime = job.get("anime");
    for candidate in [
        anime.and_then(|a| a.get("mal_id")),
        anime.and_then(|a| a.get("id")),
        job.get("title"),
        anime.and_then(|a| a.get("title")),
    ] {
        if let Some(v) = candidate.filter(|v| truthy(v)) {
            let s = js_string(Some(v));
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

fn load_cache(app: &App) -> CacheFile {
    let mut guard = app.ipc.oped.cache.lock();
    if let Some(cached) = guard.as_ref() {
        return cached.clone();
    }
    let path = cache_path(app);
    let loaded = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<CacheFile>(&raw).ok())
        .filter(|c| c.version == CACHE_VERSION)
        .unwrap_or_default();
    *guard = Some(loaded.clone());
    loaded
}

fn save_cache(app: &App, cache: &CacheFile) {
    {
        let mut guard = app.ipc.oped.cache.lock();
        *guard = Some(cache.clone());
    }
    let path = cache_path(app);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(json_bytes) = serde_json::to_vec(cache) else { return };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &json_bytes).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::write(&path, &json_bytes);
        let _ = std::fs::remove_file(&tmp);
    }
}

/// `oped:clear`: mode can be `"analysis"`, `"fingerprint"`, or `"all"` (default).
pub fn clear(app: &App, mode: Option<&str>) -> Answer {
    let mode = mode.unwrap_or("all").trim().to_ascii_lowercase();
    match mode.as_str() {
        "analysis" => {
            let mut cache = load_cache(app);
            cache.analyses.clear();
            save_cache(app, &cache);
            Ok(json!(true))
        }
        "fingerprint" => {
            let mut cache = load_cache(app);
            cache.templates.clear();
            save_cache(app, &cache);
            Ok(json!(true))
        }
        _ => {
            *app.ipc.oped.cache.lock() = Some(CacheFile::default());
            let file = cache_path(app);
            let _ = std::fs::remove_dir_all(tmp_dir(app));
            match std::fs::remove_file(&file) {
                Ok(()) => Ok(json!(true)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!(true)),
                Err(error) => Err(format!("{error}, unlink '{}'", file.display())),
            }
        }
    }
}

/// Fast cache lookup for a downloaded episode's analyzed segments (separate from AniSkip).
pub fn cached_segments(app: &App, job: &Value) -> Option<Vec<Value>> {
    let anime_key = anime_key_of(job);
    let job_id = job.get("id").and_then(Value::as_str).unwrap_or("");
    if anime_key.is_empty() || job_id.is_empty() {
        return None;
    }
    let cache = load_cache(app);
    let entry = cache.analyses.get(&analysis_key(&anime_key, job_id))?;
    Some(entry.segments.iter().map(SkipSegment::to_value).collect())
}

/// Offline audio-fingerprint OP/ED detection for a downloaded episode.
/// Returns detected segments (or empty vec if insufficient episodes or no recurring OP/ED).
pub async fn analyze_offline_job(app: &Arc<App>, job: &Value, duration_hint: f64, notify_player: bool) -> Vec<Value> {
    if !app.bridge.present() {
        return Vec::new();
    }
    if job.get("episode").and_then(|e| e.get("special")).is_some_and(truthy) {
        return Vec::new();
    }
    let anime_key = anime_key_of(job);
    let job_id = job.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let file_path = job.get("filePath").and_then(Value::as_str).unwrap_or("").to_string();
    if anime_key.is_empty() || job_id.is_empty() || file_path.is_empty() || !Path::new(&file_path).is_file() {
        return Vec::new();
    }
    let title = job.get("title").and_then(Value::as_str).unwrap_or("OP/ED 분석").to_string();

    // Fast path before acquiring the serialization lock.
    if let Some(hit) = cached_segments(app, job) {
        return hit;
    }

    let _guard = app.ipc.oped.run_lock.lock().await;

    // Re-check cache after acquiring the lock (another download or playback might have just finished training).
    if let Some(hit) = cached_segments(app, job) {
        return hit;
    }

    let emit = |msg: &str| {
        if notify_player {
            app.send("oped:status", &json!(msg));
        }
    };

    let completed = completed_series_episodes(app, &anime_key).await;
    let current_ep_num = js_number(job.get("episodeNumber"));
    let current = EpisodeCandidate {
        job_id: job_id.clone(),
        episode_number: if current_ep_num.is_finite() { current_ep_num } else { 0.0 },
        file_path,
        duration: if duration_hint.is_finite() && duration_hint > 0.0 {
            duration_hint
        } else {
            js_number(job.get("duration")).max(0.0)
        },
    };

    let existing_template = load_cache(app).templates.get(&anime_key).cloned();
    let mut service = ServiceGuard::new(app);

    // 1. Existing template path (unless it was a negative result trained on <5 episodes and we now have more).
    if let Some(stored) = existing_template {
        let op = stored.op.as_deref().and_then(decode_fingerprint);
        let ed = stored.ed.as_deref().and_then(decode_fingerprint);
        let has_any = op.is_some() || ed.is_some();
        let can_retry_negative = !has_any && stored.training_count < MAX_TRAINING_EPISODES && completed.len() > stored.training_count;
        if !can_retry_negative {
            if !has_any {
                save_analysis(app, &anime_key, &current.job_id, Vec::new(), current.duration);
                return Vec::new();
            }
            emit("학습된 오디오 지문으로 OP/ED 찾는 중");
            service.update(&title, "학습된 오디오 지문으로 OP/ED를 찾는 중...");
            let Some(fp) = extract_episode_fingerprint(app, &current).await else {
                return Vec::new();
            };
            let segments = match_episode_against_templates(&fp, current.duration, op.as_deref(), ed.as_deref());
            let duration = resolve_duration(current.duration, &fp);
            save_analysis(app, &anime_key, &current.job_id, segments.clone(), duration);
            return segments.iter().map(SkipSegment::to_value).collect();
        }
    }

    // 2. Training path: pick up to 5 lowest numbered completed episodes deterministically.
    if completed.len() < MIN_TRAINING_EPISODES {
        emit("비교할 다운로드 회차가 2개 이상 필요합니다");
        return Vec::new();
    }
    let training: Vec<EpisodeCandidate> = completed.into_iter().take(MAX_TRAINING_EPISODES).collect();
    let total = training.len();
    log::info!("[oped] training start anime={anime_key} episodes={total}");

    let mut decoded: Vec<(EpisodeCandidate, Vec<f32>)> = Vec::with_capacity(total);
    for (idx, ep) in training.iter().enumerate() {
        let msg = format!("오디오 지문 추출 중 ({}/{total})", idx + 1);
        emit(&msg);
        service.update(&title, &msg);
        if let Some(fp) = extract_episode_fingerprint(app, ep).await {
            decoded.push((ep.clone(), fp));
        }
    }

    if decoded.len() < MIN_TRAINING_EPISODES {
        emit("오디오 지문을 추출하지 못했습니다");
        return Vec::new();
    }

    emit("회차 간 반복 OP/ED 구간 분석 중");
    service.update(&title, "회차 간 반복 OP/ED 구간을 분석하는 중...");

    let decoded_for_cpu: Vec<(String, Vec<f32>)> = decoded.iter().map(|(ep, fp)| (ep.job_id.clone(), fp.clone())).collect();
    let (op_template, ed_template) = tokio::task::spawn_blocking(move || train_templates(&decoded_for_cpu))
        .await
        .unwrap_or((None, None));

    log::info!(
        "[oped] training done anime={anime_key} op_sec={:.1} ed_sec={:.1}",
        op_template.as_ref().map_or(0.0, |v| frames_of(v) as f64 * FINGERPRINT_FRAME_SECONDS),
        ed_template.as_ref().map_or(0.0, |v| frames_of(v) as f64 * FINGERPRINT_FRAME_SECONDS),
    );

    // Persist the template (including explicit negative result with training_count so we don't loop).
    {
        let mut cache = load_cache(app);
        cache.templates.insert(
            anime_key.clone(),
            StoredTemplate {
                op: op_template.as_deref().and_then(encode_fingerprint),
                ed: ed_template.as_deref().and_then(encode_fingerprint),
                training_count: decoded.len(),
                updated: now_ms(),
            },
        );
        save_cache(app, &cache);
    }

    // Score & cache all training episodes immediately so future plays don't re-decode them.
    let mut current_segments: Option<Vec<SkipSegment>> = None;
    let decoded_count = decoded.len();
    let op_ref = op_template.clone();
    let ed_ref = ed_template.clone();
    let scored_training: Vec<(EpisodeCandidate, Vec<SkipSegment>, f64)> = tokio::task::spawn_blocking(move || {
        decoded
            .into_iter()
            .map(|(ep, fp)| {
                let dur = resolve_duration(ep.duration, &fp);
                let segs = match_episode_against_templates(&fp, dur, op_ref.as_deref(), ed_ref.as_deref());
                (ep, segs, dur)
            })
            .collect()
    })
    .await
    .unwrap_or_default();

    {
        let mut cache = load_cache(app);
        for (ep, segs, dur) in &scored_training {
            if ep.job_id == current.job_id {
                current_segments = Some(segs.clone());
            }
            cache.analyses.insert(
                analysis_key(&anime_key, &ep.job_id),
                StoredAnalysis { segments: segs.clone(), duration: *dur, updated: now_ms() },
            );
        }
        save_cache(app, &cache);
    }
    log::info!("[oped] cached training analyses count={decoded_count}");

    if let Some(segs) = current_segments {
        return segs.iter().map(SkipSegment::to_value).collect();
    }

    // Current episode wasn't in the first 5 training episodes: decode and match it now.
    if op_template.is_none() && ed_template.is_none() {
        save_analysis(app, &anime_key, &current.job_id, Vec::new(), current.duration);
        return Vec::new();
    }
    emit("현재 회차에서 OP/ED 위치 찾는 중");
    service.update(&title, "현재 회차에서 OP/ED 위치를 찾는 중...");
    let Some(fp) = extract_episode_fingerprint(app, &current).await else {
        return Vec::new();
    };
    let dur = resolve_duration(current.duration, &fp);
    let segs = tokio::task::spawn_blocking(move || {
        match_episode_against_templates(&fp, dur, op_template.as_deref(), ed_template.as_deref())
    })
    .await
    .unwrap_or_default();
    save_analysis(app, &anime_key, &current.job_id, segs.clone(), dur);
    segs.iter().map(SkipSegment::to_value).collect()
}

fn save_analysis(app: &App, anime_key: &str, job_id: &str, segments: Vec<SkipSegment>, duration: f64) {
    let mut cache = load_cache(app);
    cache.analyses.insert(
        analysis_key(anime_key, job_id),
        StoredAnalysis { segments, duration, updated: now_ms() },
    );
    save_cache(app, &cache);
}

fn resolve_duration(hint: f64, fp: &[f32]) -> f64 {
    if hint.is_finite() && hint > 0.0 {
        hint
    } else {
        frames_of(fp) as f64 * FINGERPRINT_FRAME_SECONDS
    }
}

async fn completed_series_episodes(app: &Arc<App>, anime_key: &str) -> Vec<EpisodeCandidate> {
    let list = crate::ipc::downloads::call(app, "downloads:list", &[]).await.and_then(Result::ok).unwrap_or(Value::Null);
    let mut out: Vec<EpisodeCandidate> = Vec::new();
    for job in list.as_array().into_iter().flatten() {
        if job.get("status").and_then(Value::as_str) != Some("completed") {
            continue;
        }
        if job.get("missing").is_some_and(truthy) {
            continue;
        }
        if job.get("episode").and_then(|e| e.get("special")).is_some_and(truthy) {
            continue;
        }
        if anime_key_of(job) != anime_key {
            continue;
        }
        let job_id = job.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        let file_path = job.get("filePath").and_then(Value::as_str).unwrap_or("").to_string();
        if job_id.is_empty() || file_path.is_empty() || !Path::new(&file_path).is_file() {
            continue;
        }
        let ep_num = js_number(job.get("episodeNumber"));
        let duration = js_number(job.get("duration"));
        out.push(EpisodeCandidate {
            job_id,
            episode_number: if ep_num.is_finite() { ep_num } else { f64::MAX },
            file_path,
            duration: if duration.is_finite() && duration > 0.0 { duration } else { 0.0 },
        });
    }
    out.sort_by(|a, b| {
        a.episode_number
            .partial_cmp(&b.episode_number)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.job_id.cmp(&b.job_id))
    });
    // Keep one entry per episode number (avoid duplicates from re-downloads).
    let mut seen_eps: HashSet<i64> = HashSet::new();
    out.retain(|ep| {
        if !ep.episode_number.is_finite() || ep.episode_number == f64::MAX {
            return true;
        }
        seen_eps.insert((ep.episode_number * 100.0).round() as i64)
    });
    out
}

/// Materializes local HLS playlist (if needed) and calls Kotlin `/media/fingerprint/*` to decode
/// the 100 ms / 32-band normalized log-mel fingerprint.
async fn extract_episode_fingerprint(app: &App, ep: &EpisodeCandidate) -> Option<Vec<f32>> {
    let dir = tmp_dir(app);
    let _ = std::fs::create_dir_all(&dir);
    let safe_id: String = ep.job_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    let stamp = now_ms();
    let fp_path = dir.join(format!("fp_{safe_id}_{stamp}.f32"));
    let mut cleanup = TempCleanup { paths: vec![fp_path.clone()] };

    let media_path = if ep.file_path.to_ascii_lowercase().ends_with(".m3u8") {
        let src = PathBuf::from(&ep.file_path);
        let dir_clone = dir.clone();
        let name = format!("hls_{safe_id}_{stamp}");
        let materialized = tokio::task::spawn_blocking(move || materialize_local_hls(&src, &dir_clone, &name))
            .await
            .ok()
            .and_then(Result::ok)?;
        cleanup.paths.push(materialized.clone());
        materialized.to_string_lossy().into_owned()
    } else {
        ep.file_path.clone()
    };

    let started = app
        .bridge
        .call(
            "/media/fingerprint/start",
            json!({
                "path": media_path,
                "outPath": fp_path.to_string_lossy(),
                "duration": ep.duration,
            }),
        )
        .await?;
    let id = started.get("id").filter(|v| truthy(v))?.clone();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    loop {
        if tokio::time::Instant::now() > deadline {
            app.bridge.send("/media/fingerprint/cancel", json!({ "id": id }));
            log::warn!("[oped] fingerprint timeout job={}", ep.job_id);
            return None;
        }
        tokio::time::sleep(Duration::from_millis(350)).await;
        let state = app.bridge.call("/media/fingerprint/status", json!({ "id": id })).await?;
        if state.get("done").is_some_and(truthy) {
            if state.get("error").is_some_and(truthy) {
                log::warn!("[oped] fingerprint error job={}: {}", ep.job_id, js_string(state.get("error")));
                return None;
            }
            break;
        }
    }

    let bytes = tokio::fs::read(&fp_path).await.ok()?;
    if bytes.len() < FINGERPRINT_BINS * 10 * 4 || bytes.len() % 4 != 0 {
        return None;
    }
    let mut floats = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.as_chunks::<4>().0 {
        floats.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(floats)
}

/// Concatenates a downloaded local HLS episode (`master.m3u8` / `audio.m3u8` / `video.m3u8`) into a
/// single temporary media file (`MediaExtractor` cannot open `.m3u8` directly on disk).
fn materialize_local_hls(m3u8_path: &Path, out_dir: &Path, base_name: &str) -> Result<PathBuf, String> {
    let folder = m3u8_path.parent().ok_or("invalid playlist folder")?;
    let mut playlist_path = m3u8_path.to_path_buf();
    let mut text = std::fs::read_to_string(&playlist_path).map_err(|e| e.to_string())?;

    static STREAM_INF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)#EXT-X-STREAM-INF").unwrap());
    static URI_ATTR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"URI="([^"]+)""#).unwrap());
    static KEY_ATTR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"([A-Z0-9-]+)=("[^"]*"|[^,]*)"#).unwrap());

    if STREAM_INF.is_match(&text) {
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        // Prefer separate audio rendition when present (much smaller & faster to decode).
        let audio_uri = lines
            .iter()
            .find(|l| l.to_ascii_uppercase().starts_with("#EXT-X-MEDIA:") && l.to_ascii_uppercase().contains("TYPE=AUDIO"))
            .and_then(|l| URI_ATTR.captures(l))
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string());
        let chosen = audio_uri.or_else(|| {
            lines
                .iter()
                .enumerate()
                .find(|(_, l)| l.to_ascii_uppercase().starts_with("#EXT-X-STREAM-INF"))
                .and_then(|(i, _)| lines[i + 1..].iter().find(|l| !l.is_empty() && !l.starts_with('#')))
                .map(|s| (*s).to_string())
        });
        if let Some(rel) = chosen {
            if let Some(child) = safe_local_child(folder, &rel) {
                if child.is_file() {
                    playlist_path = child;
                    text = std::fs::read_to_string(&playlist_path).map_err(|e| e.to_string())?;
                }
            }
        }
    }

    let base_folder = playlist_path.parent().unwrap_or(folder);
    let mut sequence: i64 = 0;
    let mut map_file: Option<PathBuf> = None;
    let mut cur_key: Option<(Vec<u8>, Option<String>)> = None;
    let mut segments: Vec<(PathBuf, Option<(Vec<u8>, Option<String>)>, i64)> = Vec::new();

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let upper = line.to_ascii_uppercase();
        if upper.starts_with("#EXT-X-MEDIA-SEQUENCE:") {
            sequence = line.split(':').nth(1).and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(0);
        } else if upper.starts_with("#EXT-X-MAP:") {
            if let Some(rel) = URI_ATTR.captures(line).and_then(|c| c.get(1)).map(|m| m.as_str()) {
                if let Some(child) = safe_local_child(base_folder, rel) {
                    if child.is_file() {
                        map_file = Some(child);
                    }
                }
            }
        } else if upper.starts_with("#EXT-X-KEY:") {
            let mut method = String::new();
            let mut uri = String::new();
            let mut iv = None;
            for cap in KEY_ATTR.captures_iter(line) {
                let k = cap[1].to_ascii_uppercase();
                let v = cap[2].trim_matches('"').to_string();
                match k.as_str() {
                    "METHOD" => method = v,
                    "URI" => uri = v,
                    "IV" => iv = Some(v),
                    _ => {}
                }
            }
            if method.eq_ignore_ascii_case("NONE") {
                cur_key = None;
            } else if method.eq_ignore_ascii_case("AES-128") {
                let key_path = safe_local_child(base_folder, &uri).ok_or("invalid key path")?;
                let key_bytes = std::fs::read(&key_path).map_err(|e| e.to_string())?;
                cur_key = Some((key_bytes, iv));
            } else {
                return Err(format!("unsupported HLS encryption: {method}"));
            }
        } else if !line.starts_with('#') {
            if let Some(child) = safe_local_child(base_folder, line) {
                if child.is_file() {
                    let seq = sequence + segments.len() as i64;
                    segments.push((child, cur_key.clone(), seq));
                }
            }
        }
    }

    if segments.is_empty() {
        return Err("no local HLS segments found".into());
    }

    let tmp_path = out_dir.join(format!("{base_name}.media"));
    let mut out = std::fs::File::create(&tmp_path).map_err(|e| e.to_string())?;
    let mut kind: Option<&'static str> = None;

    if let Some(init) = &map_file {
        let bytes = std::fs::read(init).map_err(|e| e.to_string())?;
        out.write_all(&bytes).map_err(|e| e.to_string())?;
        kind = Some("mp4");
    }

    let has_map = map_file.is_some();
    for (seg_path, key, seq) in segments {
        let raw = std::fs::read(&seg_path).map_err(|e| e.to_string())?;
        let data = match key {
            Some((secret, iv)) => {
                let mut iv_bytes = [0u8; 16];
                match iv {
                    Some(hex_iv) => {
                        let hex = hex_iv.trim_start_matches("0x").trim_start_matches("0X");
                        let hex = format!("{hex:0>32}");
                        for (i, byte) in iv_bytes.iter_mut().enumerate() {
                            *byte = u8::from_str_radix(hex.get(i * 2..i * 2 + 2).unwrap_or("00"), 16).unwrap_or(0);
                        }
                    }
                    None => iv_bytes[12..].copy_from_slice(&(seq as u32).to_be_bytes()),
                }
                aes128_cbc_decrypt(&secret, &iv_bytes, &raw)?
            }
            None => raw,
        };
        let (body, part) = if has_map { (&data[..], "mp4") } else { media_part(&data) };
        kind.get_or_insert(part);
        out.write_all(body).map_err(|e| e.to_string())?;
    }
    drop(out);

    let ext = match kind {
        Some("mp4") => "mp4",
        Some("aac") => "aac",
        _ => "ts",
    };
    let final_path = out_dir.join(format!("{base_name}.{ext}"));
    std::fs::rename(&tmp_path, &final_path).map_err(|e| e.to_string())?;
    Ok(final_path)
}

fn safe_local_child(folder: &Path, rel: &str) -> Option<PathBuf> {
    let clean = rel.split('?').next().unwrap_or(rel).trim();
    if clean.is_empty() || clean.starts_with('/') || clean.starts_with('\\') || clean.contains("://") {
        return None;
    }
    let mut path = folder.to_path_buf();
    for component in Path::new(clean).components() {
        match component {
            std::path::Component::Normal(part) => path.push(part),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    Some(path)
}

// --- Fingerprint encoding (gzip + base64, compact storage) ---------------------------------------------------------

fn encode_fingerprint(values: &[f32]) -> Option<String> {
    if values.is_empty() {
        return None;
    }
    let mut raw = Vec::with_capacity(values.len() * 4);
    for &v in values {
        raw.extend_from_slice(&v.to_le_bytes());
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&raw).ok()?;
    let gz = encoder.finish().ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(gz))
}

fn decode_fingerprint(encoded: &str) -> Option<Vec<f32>> {
    if encoded.is_empty() {
        return None;
    }
    let gz = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
    let mut decoder = GzDecoder::new(&gz[..]);
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw).ok()?;
    if raw.len() < FINGERPRINT_BINS * 4 || raw.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len() / 4);
    for chunk in raw.as_chunks::<4>().0 {
        out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

// --- Pure DSP / Cross-episode matching & training ------------------------------------------------------------------

fn frames_of(values: &[f32]) -> usize {
    values.len() / FINGERPRINT_BINS
}

/// Pre-normalizes every 32-band frame to unit L2 norm so frame cosine similarity becomes a plain dot product.
fn normalize_frames(values: &[f32]) -> Vec<f32> {
    let n = frames_of(values);
    let mut out = vec![0.0f32; n * FINGERPRINT_BINS];
    for f in 0..n {
        let base = f * FINGERPRINT_BINS;
        let src = &values[base..base + FINGERPRINT_BINS];
        let mut sq = 0.0f32;
        for &v in src {
            sq += v * v;
        }
        if sq > 1e-9 {
            let inv = 1.0 / sq.sqrt();
            let dst = &mut out[base..base + FINGERPRINT_BINS];
            for k in 0..FINGERPRINT_BINS {
                dst[k] = src[k] * inv;
            }
        }
    }
    out
}

#[inline]
fn frame_dot(a: &[f32], af: usize, b: &[f32], bf: usize) -> f32 {
    let pa = &a[af * FINGERPRINT_BINS..af * FINGERPRINT_BINS + FINGERPRINT_BINS];
    let pb = &b[bf * FINGERPRINT_BINS..bf * FINGERPRINT_BINS + FINGERPRINT_BINS];
    let mut sum = 0.0f32;
    for k in 0..FINGERPRINT_BINS {
        sum += pa[k] * pb[k];
    }
    sum
}

/// Average per-frame cosine similarity over `frames` consecutive pre-normalized frames.
fn sequence_cosine_norm(a: &[f32], a_frame: usize, b: &[f32], b_frame: usize, frames: usize) -> f64 {
    let avail_a = frames_of(a).saturating_sub(a_frame);
    let avail_b = frames_of(b).saturating_sub(b_frame);
    let count = frames.min(avail_a).min(avail_b);
    if count == 0 {
        return 0.0;
    }
    let mut sum = 0.0f64;
    for f in 0..count {
        sum += frame_dot(a, a_frame + f, b, b_frame + f) as f64;
    }
    sum / count as f64
}

/// Global flattened cosine similarity (used for clustering equivalent candidate templates).
fn flat_cosine(a: &[f32], b: &[f32], len: usize) -> f64 {
    let mut dot = 0.0f64;
    let mut aa = 0.0f64;
    let mut bb = 0.0f64;
    for k in 0..len {
        let x = a[k] as f64;
        let y = b[k] as f64;
        dot += x * y;
        aa += x * x;
        bb += y * y;
    }
    if aa <= 1e-9 || bb <= 1e-9 {
        0.0
    } else {
        dot / (aa * bb).sqrt()
    }
}

fn slice_fingerprint(values: &[f32], start_seconds: f64, end_seconds: f64) -> Vec<f32> {
    let count = frames_of(values);
    let s = ((start_seconds / FINGERPRINT_FRAME_SECONDS).floor().max(0.0) as usize).min(count);
    let e = ((end_seconds / FINGERPRINT_FRAME_SECONDS).round().max(0.0) as usize).clamp(s, count);
    values[s * FINGERPRINT_BINS..e * FINGERPRINT_BINS].to_vec()
}

fn ranges_overlap(a_start: f64, a_end: f64, b_start: f64, b_end: f64) -> bool {
    a_start < b_end && b_start < a_end
}

/// Finds contiguous repeated audio regions between two complete episode fingerprints.
/// Seeds (20 s of `a`, every 2 s) are matched against every frame offset of `b`: a song repeated 15 s later in the other
/// episode is found as well as one 10 s later (a 2 s grid on both sides only saw shifts that were a multiple of 2 s).
/// Along one shift a seed's score is a sliding window over chunks, each comparing one frame pair in `SAMPLE`; the
/// region found is then grown and checked frame by frame.
fn find_top_repeated_regions(a_norm: &[f32], b_norm: &[f32], max_results: usize) -> Vec<Match> {
    const SEED_BLOCK: usize = 200; // 20 s
    const EXT_BLOCK: usize = 50; // 5 s
    const STEP: usize = 20; // 2 s between seeds in a
    const SAMPLE: usize = 10; // 1 s: one frame pair in SAMPLE is compared while seeding
    const CHUNKS: usize = SEED_BLOCK / STEP; // 10 chunks of 20 frames
    const SAMPLES: usize = SEED_BLOCK / SAMPLE; // frame pairs in a seed's score

    let a_frames = frames_of(a_norm);
    let b_frames = frames_of(b_norm);
    if a_frames < SEED_BLOCK || b_frames < SEED_BLOCK {
        return Vec::new();
    }

    let n_a = (a_frames - SEED_BLOCK) / STEP + 1;
    let max_a_start = (n_a - 1) * STEP;
    let max_b_start = b_frames - SEED_BLOCK;
    let mut best_bi_for_a = vec![usize::MAX; n_a];
    let mut best_score_for_a = vec![-1.0f64; n_a];

    // Sweep every shift d = b_start - a_start (in frames) so each seed score updates by one chunk per seed.
    let mut ring = [0.0f64; CHUNKS];
    for d in -(max_a_start as isize)..=(max_b_start as isize) {
        // The seeds whose b start (ia * STEP + d) lies in 0..=max_b_start.
        let start_ia = if d >= 0 { 0 } else { d.unsigned_abs().div_ceil(STEP) };
        let end_ia = n_a.min((max_b_start as isize - d) as usize / STEP + 1);
        if start_ia >= end_ia {
            continue;
        }
        let b_of = |a_frame: usize| (a_frame as isize + d) as usize;
        let mut window_sum = 0.0f64;
        // Prime first CHUNKS - 1 chunks before the first full window at start_ia.
        let base_a = start_ia * STEP;
        for (c, slot) in ring.iter_mut().enumerate().take(CHUNKS - 1) {
            let s = chunk_sample_sum(a_norm, base_a + c * STEP, b_norm, b_of(base_a + c * STEP), STEP, SAMPLE);
            *slot = s;
            window_sum += s;
        }
        let mut ring_pos = CHUNKS - 1;
        for ia in start_ia..end_ia {
            let chunk_a = ia * STEP + (CHUNKS - 1) * STEP;
            let added = chunk_sample_sum(a_norm, chunk_a, b_norm, b_of(chunk_a), STEP, SAMPLE);
            window_sum += added;
            if ia > start_ia {
                window_sum -= ring[ring_pos];
            }
            ring[ring_pos] = added;
            ring_pos = (ring_pos + 1) % CHUNKS;

            let score = window_sum / SAMPLES as f64;
            if score > best_score_for_a[ia] {
                best_score_for_a[ia] = score;
                best_bi_for_a[ia] = b_of(ia * STEP);
            }
        }
    }

    let mut seeds: Vec<Match> = Vec::new();
    for ia in 0..n_a {
        let ai = ia * STEP;
        let best_bi = best_bi_for_a[ia];
        let best_score = best_score_for_a[ia];
        if best_bi == usize::MAX || best_score < 0.55 {
            continue;
        }

        let mut left_a = ai;
        let mut left_b = best_bi;
        let mut right_a = ai + SEED_BLOCK;
        let mut right_b = best_bi + SEED_BLOCK;
        let mut good_blocks = 1usize;
        let mut total_blocks = 1usize;
        let mut ext_score_sum = best_score;

        while left_a >= EXT_BLOCK && left_b >= EXT_BLOCK {
            let score = sequence_cosine_norm(a_norm, left_a - EXT_BLOCK, b_norm, left_b - EXT_BLOCK, EXT_BLOCK);
            total_blocks += 1;
            if score < 0.55 {
                break;
            }
            good_blocks += 1;
            ext_score_sum += score;
            left_a -= EXT_BLOCK;
            left_b -= EXT_BLOCK;
        }

        while right_a + EXT_BLOCK <= a_frames && right_b + EXT_BLOCK <= b_frames {
            let score = sequence_cosine_norm(a_norm, right_a, b_norm, right_b, EXT_BLOCK);
            total_blocks += 1;
            if score < 0.55 {
                break;
            }
            good_blocks += 1;
            ext_score_sum += score;
            right_a += EXT_BLOCK;
            right_b += EXT_BLOCK;
        }

        let continuity = good_blocks as f64 / total_blocks.max(1) as f64;
        let average = ext_score_sum / total_blocks.max(1) as f64;
        let score = best_score * 0.45 + average * 0.35 + continuity * 0.20;
        let duration = (right_a - left_a) as f64 * FINGERPRINT_FRAME_SECONDS;
        if score >= 0.60 && continuity >= 0.50 && duration >= 40.0 {
            seeds.push(Match {
                start_seconds: left_a as f64 * FINGERPRINT_FRAME_SECONDS,
                end_seconds: right_a as f64 * FINGERPRINT_FRAME_SECONDS,
                score,
                continuity,
            });
        }
    }

    seeds.sort_by(|x, y| y.score.partial_cmp(&x.score).unwrap_or(std::cmp::Ordering::Equal));
    let mut selected: Vec<Match> = Vec::new();
    for candidate in seeds {
        if selected.iter().all(|s| {
            (s.start_seconds - candidate.start_seconds).abs() >= 30.0
                && !ranges_overlap(s.start_seconds, s.end_seconds, candidate.start_seconds, candidate.end_seconds)
        }) {
            selected.push(candidate);
            if selected.len() >= max_results {
                break;
            }
        }
    }
    selected.sort_by(|x, y| x.start_seconds.partial_cmp(&y.start_seconds).unwrap_or(std::cmp::Ordering::Equal));
    selected
}

/// Sum of the frame-pair cosines over `len` frames, one pair in `every`.
#[inline]
fn chunk_sample_sum(a_norm: &[f32], a_frame: usize, b_norm: &[f32], b_frame: usize, len: usize, every: usize) -> f64 {
    (0..len).step_by(every).map(|f| frame_dot(a_norm, a_frame + f, b_norm, b_frame + f) as f64).sum()
}

/// Average cosine of `frames` template frames at `start` of the current episode, one frame in `every`.
fn sampled_cosine_norm(current: &[f32], start: usize, template: &[f32], frames: usize, every: usize) -> f64 {
    let count = frames.div_ceil(every);
    if count == 0 {
        return 0.0;
    }
    chunk_sample_sum(current, start, template, 0, frames, every) / count as f64
}

/// Searches the complete current-episode fingerprint for a stored audio template.
/// Coarse scan of every start on sampled frames, then 0.1 s full-frame refinement around the peak, then a 5 s block
/// continuity check.
fn score_template_against_current(current_norm: &[f32], template_norm: &[f32], min_start_seconds: f64) -> Option<Match> {
    let current_frames = frames_of(current_norm);
    let template_frames = frames_of(template_norm);
    if template_frames < 10 || current_frames < template_frames {
        return None;
    }

    let sample = 10usize; // coarse scan: one template frame in 10 (1.0 s apart)
    let min_start_frame = ((min_start_seconds / FINGERPRINT_FRAME_SECONDS).ceil().max(0.0) as usize).min(current_frames);
    let max_start = current_frames - template_frames;
    if min_start_frame > max_start {
        return None;
    }

    // Coarse scan at every start frame (a 1 s grid of starts missed a template sitting half a second off it).
    let mut best_start = usize::MAX;
    let mut best_cosine = -1.0f64;
    for i in min_start_frame..=max_start {
        let c = sampled_cosine_norm(current_norm, i, template_norm, template_frames, sample);
        if c > best_cosine {
            best_cosine = c;
            best_start = i;
        }
    }

    if best_start == usize::MAX || best_cosine < 0.60 {
        return None;
    }

    // Fine refinement (±1 s at 0.1 s step) on every frame, for crisp skip boundaries: the sampled score is only a guide.
    let refine_lo = best_start.saturating_sub(sample).max(min_start_frame);
    let refine_hi = (best_start + sample).min(max_start);
    best_cosine = -1.0;
    for pos in refine_lo..=refine_hi {
        let c = sequence_cosine_norm(current_norm, pos, template_norm, 0, template_frames);
        if c > best_cosine {
            best_cosine = c;
            best_start = pos;
        }
    }

    if best_cosine < 0.65 {
        return None;
    }

    // Validate continuity over the entire template in 5-second blocks.
    let block = 50usize;
    let mut good = 0usize;
    let mut total = 0usize;
    let mut sum = 0.0f64;
    let mut q = 0usize;
    while q + block <= template_frames {
        let c = sequence_cosine_norm(current_norm, best_start + q, template_norm, q, block);
        sum += c;
        total += 1;
        if c >= 0.55 {
            good += 1;
        }
        q += block;
    }
    if q < template_frames {
        let remaining = template_frames - q;
        if remaining >= 10 {
            let c = sequence_cosine_norm(current_norm, best_start + q, template_norm, q, remaining);
            sum += c;
            total += 1;
            if c >= 0.55 {
                good += 1;
            }
        }
    }

    let continuity = good as f64 / total.max(1) as f64;
    let average = sum / total.max(1) as f64;
    let score = best_cosine * 0.40 + continuity * 0.35 + average * 0.25;
    if score < 0.65 || continuity < 0.60 {
        return None;
    }

    let start = best_start as f64 * FINGERPRINT_FRAME_SECONDS;
    let end = (best_start + template_frames) as f64 * FINGERPRINT_FRAME_SECONDS;
    Some(Match { start_seconds: start, end_seconds: end, score, continuity })
}

#[derive(Clone, Debug)]
struct Occurrence {
    episode_id: String,
    start_seconds: f64,
    score: f64,
}

#[derive(Clone, Debug)]
struct TrainingCandidate {
    fingerprint: Vec<f32>,
    occurrences: Vec<Occurrence>,
    quality: f64,
}

#[derive(Clone, Debug)]
struct TrainingCluster {
    fingerprint: Vec<f32>,
    occurrences: Vec<Occurrence>,
    quality: f64,
}

/// Learns OP and/or ED audio templates from 2..5 complete episode fingerprints.
fn train_templates(episodes: &[(String, Vec<f32>)]) -> (Option<Vec<f32>>, Option<Vec<f32>>) {
    if episodes.len() < MIN_TRAINING_EPISODES {
        return (None, None);
    }
    let normalized: Vec<(String, Vec<f32>, f64)> = episodes
        .iter()
        .map(|(id, fp)| (id.clone(), normalize_frames(fp), frames_of(fp) as f64 * FINGERPRINT_FRAME_SECONDS))
        .collect();

    // Two-episode fast path: require high similarity & continuity and consistent front/back half in both episodes.
    if normalized.len() == 2 {
        return train_two_episodes(&normalized[0], &normalized[1]);
    }

    let required_occurrences = (normalized.len() - 1).max(2);
    let mut candidates: Vec<TrainingCandidate> = Vec::new();

    for a_idx in 0..normalized.len() {
        for b_idx in (a_idx + 1)..normalized.len() {
            let found = find_top_repeated_regions(&normalized[a_idx].1, &normalized[b_idx].1, 12);
            let source_id = &normalized[a_idx].0;
            let source_dur = normalized[a_idx].2;

            for seed in found {
                let template = slice_fingerprint(&normalized[a_idx].1, seed.start_seconds, seed.end_seconds);
                let t_frames = frames_of(&template);
                if !(MIN_TEMPLATE_FRAMES..=MAX_TEMPLATE_FRAMES).contains(&t_frames) {
                    continue;
                }

                let mut occurrences: Vec<Occurrence> = Vec::new();
                let mut quality_sum = 0.0f64;

                for (ep_id, ep_fp, _) in &normalized {
                    if ep_id == source_id {
                        continue;
                    }
                    if let Some(m) = score_template_against_current(ep_fp, &template, 0.0) {
                        if m.score >= 0.76 && m.end_seconds > m.start_seconds {
                            occurrences.push(Occurrence {
                                episode_id: ep_id.clone(),
                                start_seconds: m.start_seconds,
                                score: m.score,
                            });
                            quality_sum += m.score;
                        }
                    }
                }

                if occurrences.len() >= required_occurrences {
                    // Include source episode position for position-ratio stats (after corroboration passed!).
                    let quality = quality_sum / occurrences.len() as f64;
                    let mut all_occ = occurrences;
                    if source_dur > 0.0 {
                        all_occ.push(Occurrence {
                            episode_id: source_id.clone(),
                            start_seconds: seed.start_seconds,
                            score: quality,
                        });
                    }
                    candidates.push(TrainingCandidate { fingerprint: template, occurrences: all_occ, quality });
                }
            }
        }
    }

    if candidates.is_empty() {
        return (None, None);
    }

    // Cluster equivalent templates by audio fingerprint similarity (never by timestamp).
    candidates.sort_by(|a, b| b.quality.partial_cmp(&a.quality).unwrap_or(std::cmp::Ordering::Equal));
    let mut clusters: Vec<TrainingCluster> = Vec::new();
    for cand in candidates {
        let mut matched_idx = None;
        for (idx, cluster) in clusters.iter().enumerate() {
            let min_len = cand.fingerprint.len().min(cluster.fingerprint.len());
            let max_len = cand.fingerprint.len().max(cluster.fingerprint.len());
            if min_len < FINGERPRINT_BINS * 10 || (min_len as f64 / max_len as f64) < 0.60 {
                continue;
            }
            if flat_cosine(&cand.fingerprint, &cluster.fingerprint, min_len) >= 0.90 {
                matched_idx = Some(idx);
                break;
            }
        }
        match matched_idx {
            None => clusters.push(TrainingCluster {
                fingerprint: cand.fingerprint,
                occurrences: cand.occurrences,
                quality: cand.quality,
            }),
            Some(idx) => {
                let cluster = &mut clusters[idx];
                for occ in cand.occurrences {
                    if let Some(existing) = cluster.occurrences.iter_mut().find(|o| o.episode_id == occ.episode_id) {
                        if occ.score > existing.score {
                            *existing = occ;
                        }
                    } else {
                        cluster.occurrences.push(occ);
                    }
                }
                if cand.quality > cluster.quality {
                    cluster.fingerprint = cand.fingerprint;
                    cluster.quality = cand.quality;
                }
            }
        }
    }

    let mut recurring: Vec<TrainingCluster> = clusters
        .into_iter()
        .filter(|c| c.occurrences.len() >= required_occurrences)
        .collect();
    if recurring.is_empty() {
        return (None, None);
    }

    let n_total = normalized.len() as f64;
    recurring.sort_by(|a, b| {
        let score_of = |c: &TrainingCluster| {
            let avg = c.occurrences.iter().map(|o| o.score).sum::<f64>() / c.occurrences.len().max(1) as f64;
            avg + (c.occurrences.len() as f64 / n_total) * 0.10
        };
        score_of(b).partial_cmp(&score_of(a)).unwrap_or(std::cmp::Ordering::Equal)
    });

    // Compute front/back normalized position frequency for each recurring cluster.
    let mut stats: Vec<(usize, f64, f64, f64)> = Vec::new();
    for (idx, cluster) in recurring.iter().enumerate() {
        let mut front = 0usize;
        let mut count = 0usize;
        for (ep_id, _, ep_dur) in &normalized {
            if *ep_dur <= 0.0 {
                continue;
            }
            if let Some(occ) = cluster.occurrences.iter().find(|o| &o.episode_id == ep_id) {
                count += 1;
                if (occ.start_seconds / ep_dur) < POSITION_FRONT_RATIO {
                    front += 1;
                }
            }
        }
        if count >= required_occurrences {
            let front_ratio = front as f64 / count as f64;
            let back_ratio = (count - front) as f64 / count as f64;
            stats.push((idx, front_ratio, back_ratio, cluster.quality));
        }
    }

    let op_idx = stats
        .iter()
        .filter(|(_, front_r, _, _)| *front_r >= POSITION_ROLE_MIN_RATIO)
        .max_by(|a, b| {
            a.1.partial_cmp(&b.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.3.partial_cmp(&b.3).unwrap_or(std::cmp::Ordering::Equal))
        })
        .map(|x| x.0);

    let ed_idx = stats
        .iter()
        .filter(|(idx, _, back_r, _)| Some(*idx) != op_idx && *back_r >= POSITION_ROLE_MIN_RATIO)
        .max_by(|a, b| {
            a.2.partial_cmp(&b.2)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.3.partial_cmp(&b.3).unwrap_or(std::cmp::Ordering::Equal))
        })
        .map(|x| x.0);

    let op = op_idx.map(|i| recurring[i].fingerprint.clone());
    let ed = ed_idx.map(|i| recurring[i].fingerprint.clone());
    (op, ed)
}

fn train_two_episodes(a: &(String, Vec<f32>, f64), b: &(String, Vec<f32>, f64)) -> (Option<Vec<f32>>, Option<Vec<f32>>) {
    let found = find_top_repeated_regions(&a.1, &b.1, 12);
    let mut best_op: Option<(f64, Vec<f32>)> = None;
    let mut best_ed: Option<(f64, Vec<f32>)> = None;

    for seed in found {
        let dur_sec = seed.end_seconds - seed.start_seconds;
        if !(40.0..=130.0).contains(&dur_sec) {
            continue;
        }
        let template = slice_fingerprint(&a.1, seed.start_seconds, seed.end_seconds);
        let Some(m) = score_template_against_current(&b.1, &template, 0.0) else {
            continue;
        };
        if m.score < 0.78 || m.continuity < 0.65 {
            continue;
        }
        if a.2 <= 0.0 || b.2 <= 0.0 {
            continue;
        }
        let pos_a = seed.start_seconds / a.2;
        let pos_b = m.start_seconds / b.2;
        if pos_a < POSITION_FRONT_RATIO && pos_b < POSITION_FRONT_RATIO {
            if best_op.as_ref().is_none_or(|(s, _)| m.score > *s) {
                best_op = Some((m.score, template));
            }
        } else if pos_a >= POSITION_FRONT_RATIO && pos_b >= POSITION_FRONT_RATIO
            && best_ed.as_ref().is_none_or(|(s, _)| m.score > *s) {
                best_ed = Some((m.score, template));
            }
    }
    (best_op.map(|x| x.1), best_ed.map(|x| x.1))
}

fn match_episode_against_templates(
    fp: &[f32],
    duration_hint: f64,
    op_template: Option<&[f32]>,
    ed_template: Option<&[f32]>,
) -> Vec<SkipSegment> {
    let duration = resolve_duration(duration_hint, fp);
    if duration <= 0.0 {
        return Vec::new();
    }
    let current_norm = normalize_frames(fp);
    let mut out: Vec<SkipSegment> = Vec::new();

    if let Some(op) = op_template {
        let op_norm = normalize_frames(op);
        if let Some(m) = score_template_against_current(&current_norm, &op_norm, 0.0) {
            let end = m.end_seconds.min(duration);
            if end > m.start_seconds {
                out.push(SkipSegment { kind: "op".into(), start_time: round1(m.start_seconds), end_time: round1(end) });
            }
        }
    }
    if let Some(ed) = ed_template {
        let ed_norm = normalize_frames(ed);
        if let Some(m) = score_template_against_current(&current_norm, &ed_norm, 0.0) {
            let end = m.end_seconds.min(duration);
            if end > m.start_seconds {
                out.push(SkipSegment { kind: "ed".into(), start_time: round1(m.start_seconds), end_time: round1(end) });
            }
        }
    }

    out.sort_by(|a, b| a.start_time.partial_cmp(&b.start_time).unwrap_or(std::cmp::Ordering::Equal));
    out
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pseudo-random unit-like log-mel frames (distinct spectral signatures per seed).
    fn synth_frames(frames: usize, mut seed: u64) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * FINGERPRINT_BINS);
        for _ in 0..frames {
            let mut row = [0.0f32; FINGERPRINT_BINS];
            let mut mean = 0.0f32;
            for v in &mut row {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let x = ((seed >> 33) as f32 / (u32::MAX as f32)) * 2.0 - 1.0;
                *v = x;
                mean += x;
            }
            mean /= FINGERPRINT_BINS as f32;
            let mut var = 0.0f32;
            for v in &mut row {
                *v -= mean;
                var += *v * *v;
            }
            let scale = (var / FINGERPRINT_BINS as f32 + 1e-8).sqrt();
            for v in &row {
                out.push(*v / scale);
            }
        }
        out
    }

    fn overlay(base: &mut [f32], at_sec: f64, clip: &[f32], noise_seed: u64) {
        let start = (at_sec / FINGERPRINT_FRAME_SECONDS).round() as usize * FINGERPRINT_BINS;
        let noise = synth_frames(frames_of(clip), noise_seed);
        for i in 0..clip.len() {
            if start + i < base.len() {
                // Slight encode difference (~95% signal + 5% noise).
                base[start + i] = clip[i] * 0.95 + noise[i] * 0.05;
            }
        }
    }

    #[test]
    fn fingerprint_gzip_roundtrip() {
        let fp = synth_frames(120, 42);
        let encoded = encode_fingerprint(&fp).unwrap();
        let decoded = decode_fingerprint(&encoded).unwrap();
        assert_eq!(fp.len(), decoded.len());
        for (a, b) in fp.iter().zip(decoded.iter()) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn five_episode_training_and_shifted_matching() {
        // 5-minute synthetic episodes (300 s = 3000 frames) with 60 s OP and 55 s ED at varied positions.
        let op_song = synth_frames(600, 1001);
        let ed_song = synth_frames(550, 2002);

        let layouts = [
            ("ep1", 30.0, 220.0),  // 30s cold open, ED near end
            ("ep2", 10.0, 230.0),  // 10s cold open
            ("ep3", 45.0, 210.0),  // 45s cold open
            ("ep4", 20.0, 225.0),
            ("ep5", 15.0, 235.0),
        ];

        let mut episodes = Vec::new();
        for (idx, (id, op_at, ed_at)) in layouts.iter().enumerate() {
            let mut ep = synth_frames(3000, 500 + idx as u64 * 17);
            overlay(&mut ep, *op_at, &op_song, 9000 + idx as u64);
            overlay(&mut ep, *ed_at, &ed_song, 9500 + idx as u64);
            episodes.push(((*id).to_string(), ep));
        }

        let (op_tpl, ed_tpl) = train_templates(&episodes);
        assert!(op_tpl.is_some(), "OP template should be learned");
        assert!(ed_tpl.is_some(), "ED template should be learned");

        // Test an episode where OP is unusually placed at the end (200s) and ED at the start (15s)!
        let mut ep6 = synth_frames(3000, 777);
        overlay(&mut ep6, 200.0, &op_song, 9901);
        overlay(&mut ep6, 15.0, &ed_song, 9902);
        let segs = match_episode_against_templates(&ep6, 300.0, op_tpl.as_deref(), ed_tpl.as_deref());
        assert_eq!(segs.len(), 2, "expected both ED and OP in ep6, got {segs:?}");
        assert_eq!(segs[0].kind, "ed");
        assert!((segs[0].start_time - 15.0).abs() <= 5.5, "ED start={}", segs[0].start_time);
        assert_eq!(segs[1].kind, "op");
        assert!((segs[1].start_time - 200.0).abs() <= 5.5, "OP start={}", segs[1].start_time);
    }

    #[test]
    fn two_episode_training_detects_op_and_ed() {
        let op_song = synth_frames(600, 3003);
        let ed_song = synth_frames(500, 4004);
        let mut ep1 = synth_frames(3000, 11);
        let mut ep2 = synth_frames(3000, 22);
        overlay(&mut ep1, 20.0, &op_song, 101);
        overlay(&mut ep1, 230.0, &ed_song, 102);
        overlay(&mut ep2, 35.0, &op_song, 201);
        overlay(&mut ep2, 220.0, &ed_song, 202);

        let (op_tpl, ed_tpl) = train_templates(&[("e1".into(), ep1.clone()), ("e2".into(), ep2.clone())]);
        assert!(op_tpl.is_some());
        assert!(ed_tpl.is_some());
        let segs = match_episode_against_templates(&ep2, 300.0, op_tpl.as_deref(), ed_tpl.as_deref());
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].kind, "op");
        assert_eq!(segs[1].kind, "ed");
    }

    #[test]
    fn unrelated_episodes_produce_no_templates() {
        let episodes: Vec<(String, Vec<f32>)> = (0..3).map(|i| (format!("ep{i}"), synth_frames(2000, 100 + i))).collect();
        let (op, ed) = train_templates(&episodes);
        assert!(op.is_none());
        assert!(ed.is_none());
    }

    #[test]
    fn local_hls_master_prefers_audio_playlist() {
        let base = std::env::temp_dir().join(format!("lilac_oped_hls_test_{}", now_ms()));
        let out_dir = base.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();
        std::fs::write(
            base.join("master.m3u8"),
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"ja\",URI=\"audio.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=1000\nvideo.m3u8\n",
        )
        .unwrap();
        std::fs::write(
            base.join("audio.m3u8"),
            "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:4.0,\nseg0.m4s\n#EXTINF:4.0,\nseg1.m4s\n",
        )
        .unwrap();
        std::fs::write(base.join("init.mp4"), b"\x00\x00\x00\x08ftyp").unwrap();
        std::fs::write(base.join("seg0.m4s"), b"AAAA").unwrap();
        std::fs::write(base.join("seg1.m4s"), b"BBBB").unwrap();

        let merged = materialize_local_hls(&base.join("master.m3u8"), &out_dir, "test").unwrap();
        assert_eq!(merged.extension().and_then(|e| e.to_str()), Some("mp4"));
        assert_eq!(std::fs::read(&merged).unwrap(), b"\x00\x00\x00\x08ftypAAAABBBB");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Timing on a real episode's length (24 min): `cargo test --release --lib oped_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn oped_timing_24_minutes() {
        let op_song = synth_frames(900, 31);
        let mut ep1 = synth_frames(14400, 41);
        let mut ep2 = synth_frames(14400, 42);
        overlay(&mut ep1, 63.0, &op_song, 51);
        overlay(&mut ep2, 97.3, &op_song, 52);
        let (a, b) = (normalize_frames(&ep1), normalize_frames(&ep2));
        let started = std::time::Instant::now();
        let found = find_top_repeated_regions(&a, &b, 12);
        let repeated = started.elapsed();
        let template = slice_fingerprint(&a, 63.0, 153.0);
        let started = std::time::Instant::now();
        let m = score_template_against_current(&b, &template, 0.0);
        eprintln!("repeated regions {repeated:?} -> {found:?}; template scan {:?} -> {m:?}", started.elapsed());
    }
}
