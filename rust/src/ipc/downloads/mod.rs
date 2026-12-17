//! 내 목록 > 다운로드 (download-manager.cjs): episodes saved for offline playback, two at a time, with their
//! subtitles, subtitle tracks, OP/ED times, titles and poster.
//!
//! The list (downloads.json), the transfers (HLS segments six at a time, or one file, both resumable) and the files
//! are Rust's. What needs code not ported yet is asked of Node (android-download-manager.cjs gives main.cjs' own
//! functions as download-node:* channels): the episode's stream, its Korean subtitle, Jimaku, the translations, the
//! subtitle tracks, AniSkip and the titles.
//!
//! Android has no FFmpeg, so an HLS episode is kept as its playlist and segments (<episode>.hls/video.m3u8) and a file
//! as it was sent; the subtitles and tracks of such an episode go beside its folder (<episode>.vtt), as an MP4's do.

mod attach;
mod hls;
pub(crate) mod transfer;

use super::{js_number, js_string, json_number, text, truthy, Answer};
use crate::files::file_url;
use crate::server::App;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch, Notify};

pub type Job = Map<String, Value>;
type Queued = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

const MAX_CONCURRENT_DOWNLOADS: usize = 2;
const ACTIVE: [&str; 3] = ["queued", "resolving", "downloading"];
const PROGRESS_DISK_INTERVAL: Duration = Duration::from_secs(2);
/// Node's fetch, when its request is stopped.
pub const ABORTED: &str = "This operation was aborted";

pub struct Manager {
    inner: Mutex<Inner>,
    /// Streams are resolved one at a time (they share one hidden browser session on the Node side).
    resolving: tokio::sync::Mutex<()>,
    /// The subtitle tracks and translations, one episode at a time after its download, holding no download slot.
    tracks: mpsc::UnboundedSender<Queued>,
    /// For the videos, segments, subtitles and posters (no overall timeout: a video takes as long as it takes).
    client: reqwest::Client,
    default_root: String,
    settings_file: PathBuf,
    state_file: PathBuf,
}

#[derive(Default)]
struct NotifyState {
    seq: u64,
    last_signature: String,
    had_active: bool,
    completed: Vec<String>,
    failed: usize,
}

struct Inner {
    jobs: Vec<Job>,
    root: Option<String>,
    active: HashMap<String, Active>,
    retry: HashMap<String, tokio::task::AbortHandle>,
    backfilling: bool,
    notify: NotifyState,
    last_saved: Option<std::time::Instant>,
}

struct Active {
    cancel: Cancel,
    done: watch::Receiver<bool>,
}

/// AbortController: stopped once, by pause or removal (or, for an HLS transfer, by one segment failing).
#[derive(Clone, Default)]
pub struct Cancel(Arc<(AtomicBool, Notify)>, Option<Arc<(AtomicBool, Notify)>>);

impl Cancel {
    /// Stopped with this one, or by itself.
    pub fn child(&self) -> Cancel {
        Cancel(Arc::default(), Some(self.0.clone()))
    }
    pub fn cancel(&self) {
        self.0 .0.store(true, Ordering::SeqCst);
        self.0 .1.notify_waiters();
    }
    pub fn is(&self) -> bool {
        self.0 .0.load(Ordering::SeqCst) || self.1.as_ref().is_some_and(|p| p.0.load(Ordering::SeqCst))
    }
    async fn wait_one(state: &(AtomicBool, Notify)) {
        loop {
            let notified = state.1.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if state.0.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }
    pub async fn wait(&self) {
        match &self.1 {
            None => Self::wait_one(&self.0).await,
            Some(parent) => tokio::select! {
                _ = Self::wait_one(&self.0) => {},
                _ = Self::wait_one(parent) => {},
            },
        }
    }
    /// The future's result, or ABORTED once stopped.
    pub async fn guard<T>(&self, future: impl std::future::Future<Output = Result<T, String>>) -> Result<T, String> {
        if self.is() {
            return Err(ABORTED.into());
        }
        tokio::select! {
            result = future => result,
            _ = self.wait() => Err(ABORTED.into()),
        }
    }
    pub async fn sleep(&self, time: Duration) -> Result<(), String> {
        self.guard(async {
            tokio::time::sleep(time).await;
            Ok(())
        })
        .await
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn random_base36(len: usize) -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let mut n = hasher.finish();
    (0..len)
        .map(|_| {
            let c = std::char::from_digit((n % 36) as u32, 36).unwrap();
            n /= 36;
            c
        })
        .collect()
}

// --- Small JavaScript-isms ---------------------------------------------------------------------------------------

/// A job's field (or any object's), None for undefined.
pub fn field<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    value.as_object().and_then(|map| map.get(name))
}

/// A field as String(value || '').
pub fn ftext(value: &Value, name: &str) -> String {
    field(value, name).map(text).unwrap_or_default()
}

pub fn ftruthy(value: &Value, name: &str) -> bool {
    field(value, name).is_some_and(truthy)
}

/// fs.existsSync(value): a non-empty string naming something there.
pub fn exists(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|p| !p.is_empty() && Path::new(p).exists())
}

pub fn exists_str(path: &str) -> bool {
    !path.is_empty() && Path::new(path).exists()
}

/// `a || b || c`: the first truthy value, else the last.
pub fn or<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    values.iter().copied().find(|v| v.is_some_and(truthy)).unwrap_or_else(|| values.last().copied().flatten())
}

/// path.join(a, b).
pub fn join(dir: &str, name: &str) -> String {
    Path::new(dir).join(name).to_string_lossy().into_owned()
}

/// path.dirname.
pub fn dirname(path: &str) -> String {
    Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| ".".into())
}

pub fn basename(path: &str) -> &str {
    let cut = if cfg!(windows) { path.rfind(['/', '\\']) } else { path.rfind('/') };
    cut.map(|i| &path[i + 1..]).unwrap_or(path)
}

/// path.extname: ".vtt" ("" for none, or for a name that only starts with a dot).
pub fn extname(path: &str) -> String {
    let name = basename(path);
    match name.rfind('.') {
        Some(0) | None => String::new(),
        Some(i) => name[i..].to_string(),
    }
}

/// A file or folder name made safe for the download folder (download-manager.cjs' safeName).
pub fn safe_name(value: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let replaced: String = value.nfkc().map(|c| if "<>:\"/\\|?*".contains(c) || (c as u32) < 0x20 { '_' } else { c }).collect();
    let stripped = replaced.trim_end_matches(['.', ' ']).trim();
    // .slice(0, 120): 120 UTF-16 units.
    let mut units = 0;
    let cut: String = stripped
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= 120
        })
        .collect();
    if cut.is_empty() { "episode".into() } else { cut }
}

/// The episode's files without their extension: "<series>/001화" for "<series>/001화.mp4", and for an HLS episode
/// kept as "<series>/001화.hls/video.m3u8" too (its subtitles and tracks go beside its folder, as an MP4's).
pub fn stem(file_path: &str) -> String {
    if file_path.len() >= 4 && file_path.as_bytes()[file_path.len() - 4..].eq_ignore_ascii_case(b".mp4") {
        return file_path[..file_path.len() - 4].to_string();
    }
    if let Some(folder) = hls_folder(file_path) {
        return folder[..folder.len() - 4].to_string();
    }
    file_path.to_string()
}

/// "<series>/001화.hls" for an HLS episode's "<series>/001화.hls/video.m3u8".
pub fn hls_folder(file_path: &str) -> Option<String> {
    let parent = dirname(file_path);
    (parent.len() > 4 && parent.as_bytes()[parent.len() - 4..].eq_ignore_ascii_case(b".hls")).then_some(parent)
}

/// The series folder an episode is in (an HLS episode's stem leaves its .hls folder).
fn series_dir(file_path: &str) -> String {
    dirname(&stem(file_path))
}

fn track_dir(file_path: &str) -> String {
    format!("{}_자막트랙", stem(file_path))
}

/// fs.rmSync(target, recursive) for a folder directly in `parent` only.
fn remove_owned_folder(target: &str, parent: &str) -> Result<(), String> {
    let (resolved, root) = (resolve(target), resolve(parent));
    if resolved.parent() != Some(root.as_path()) || resolved == root {
        return Err("다운로드 임시 폴더 경로가 올바르지 않습니다.".into());
    }
    if resolved.is_dir() {
        let _ = std::fs::remove_dir_all(&resolved);
    } else {
        let _ = std::fs::remove_file(&resolved);
    }
    Ok(())
}

fn resolve(path: &str) -> PathBuf {
    let path = Path::new(path);
    let absolute = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(path) };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

// --- The manager ----------------------------------------------------------------------------------------------------

/// The folder downloads go to (subtitle:translate takes their tracks), when it is set.
pub fn current_root(app: &App) -> Option<String> {
    app.ipc.downloads.get().and_then(|m| m.inner.lock().root.clone())
}

pub fn manager(app: &App) -> &Manager {
    app.ipc.downloads.get().expect("downloads started")
}

/// Reads the list and the download folder, and starts what was queued or downloading (the app was closed meanwhile).
pub fn start(app: &Arc<App>) {
    let user_data = &app.config.user_data;
    // Videos\LilacAnime on a PC; Android's shim gives the app's own folder for 'videos'.
    let default_root = join(&user_data.to_string_lossy(), "LilacAnime");
    let settings_file = user_data.join("download-settings.json");
    let saved = std::fs::read(&settings_file)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .map(|v| ftext(&v, "root"))
        .unwrap_or_default();
    let mut root = None;
    let mut roots = vec![saved.clone(), default_root.clone()];
    roots.dedup();
    for candidate in roots.into_iter().filter(|r| !r.is_empty()) {
        // An unplugged custom drive stays selected in settings for when it returns.
        if candidate == saved && !exists_str(&candidate) {
            continue;
        }
        if std::fs::create_dir_all(&candidate).is_err() {
            continue;
        }
        if writable_dir(&candidate).is_ok() {
            root = Some(candidate);
            break;
        }
    }
    let state_file = user_data.join("downloads.json");
    let jobs: Vec<Job> = std::fs::read(&state_file)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .map(|job| {
            let mut job = job.as_object().cloned().unwrap_or_default();
            let status = job.get("status").and_then(Value::as_str).unwrap_or("");
            if status == "downloading" || status == "resolving" {
                job.insert("status".into(), json!("queued"));
            } else if job.get("stage").is_some_and(truthy) {
                job.insert("stage".into(), json!(""));
            }
            job
        })
        .collect();
    let (tracks, mut queue) = mpsc::unbounded_channel::<Queued>();
    tokio::spawn(async move {
        while let Some(task) = queue.recv().await {
            task.await;
        }
    });
    let client = reqwest::Client::builder()
        .proxy(crate::dpi_proxy::reqwest_proxy(app.dpi.clone()))
        .connect_timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::limited(20))
        .build()
        .expect("http client");
    let created = Manager {
        inner: Mutex::new(Inner { jobs, root, active: HashMap::new(), retry: HashMap::new(), backfilling: false, notify: NotifyState::default(), last_saved: None }),
        resolving: tokio::sync::Mutex::new(()),
        tracks,
        client,
        default_root,
        settings_file,
        state_file,
    };
    if app.ipc.downloads.set(created).is_err() {
        return;
    }
    {
        let mut inner = manager(app).inner.lock();
        relink(&mut inner);
        save(app, &mut inner);
    }
    let app = app.clone();
    tokio::spawn(async move {
        pump(&app);
        attach::backfill(&app).await;
    });
}

fn writable_dir(dir: &str) -> Result<(), String> {
    let meta = std::fs::metadata(dir).map_err(|_| "폴더를 찾을 수 없습니다.".to_string())?;
    if !meta.is_dir() {
        return Err("폴더를 찾을 수 없습니다.".into());
    }
    if meta.permissions().readonly() {
        return Err(format!("EACCES: permission denied, access '{dir}'"));
    }
    Ok(())
}

impl Manager {
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// A copy of the job (None once it left the list).
    pub fn job(&self, id: &str) -> Option<Value> {
        let inner = self.inner.lock();
        inner.jobs.iter().find(|job| job_id(job) == id).map(|job| Value::Object(job.clone()))
    }

    pub fn has(&self, id: &str) -> bool {
        self.inner.lock().jobs.iter().any(|job| job_id(job) == id)
    }

    pub fn all(&self) -> Vec<Value> {
        self.inner.lock().jobs.iter().map(|job| Value::Object(job.clone())).collect()
    }

    /// Changes the job, if it is still in the list; `save`: written and sent to the page.
    pub fn update(&self, app: &App, id: &str, save_after: bool, change: impl FnOnce(&mut Job)) -> bool {
        let mut inner = self.inner.lock();
        let Some(job) = inner.jobs.iter_mut().find(|job| job_id(job) == id) else {
            if save_after {
                save(app, &mut inner);
            }
            return false;
        };
        change(job);
        if save_after {
            save(app, &mut inner);
        }
        true
    }

    pub fn save(&self, app: &App) {
        save(app, &mut self.inner.lock());
    }

    /// Updates a job's progress: UI and Android notifications go out immediately, disk flush is throttled to 2 s.
    pub fn set_progress(&self, app: &App, id: &str, value: Value) {
        let mut inner = self.inner.lock();
        let Some(job) = inner.jobs.iter_mut().find(|job| job_id(job) == id) else {
            return;
        };
        if job.get("progress") == Some(&value) {
            return;
        }
        job.insert("progress".into(), value);
        save_throttled(app, &mut inner);
    }

    pub fn queue_track_work(&self, work: Queued) {
        let _ = self.tracks.send(work);
    }
}

fn job_id(job: &Job) -> &str {
    job.get("id").and_then(Value::as_str).unwrap_or("")
}

fn write_state(app: &App, inner: &mut Inner) {
    let file = &manager(app).state_file;
    let all: Vec<Value> = inner.jobs.iter().map(|job| Value::Object(job.clone())).collect();
    if let Ok(text) = serde_json::to_string(&all) {
        if let Err(error) = crate::files::write_atomic(file, text) {
            log::warn!("downloads: {error}");
        } else {
            inner.last_saved = Some(std::time::Instant::now());
        }
    }
}

fn notify(app: &App, inner: &mut Inner) {
    app.send("downloads:changed", &list_of(inner));
    sync_notification(app, inner);
}

/// Written to downloads.json and sent to the page (downloads:changed), as save() did.
fn save(app: &App, inner: &mut Inner) {
    write_state(app, inner);
    notify(app, inner);
}

/// Sends UI/notification updates immediately and writes downloads.json only if at least 2 s passed since the last write.
fn save_throttled(app: &App, inner: &mut Inner) {
    if inner.last_saved.is_none_or(|last| last.elapsed() >= PROGRESS_DISK_INTERVAL) {
        write_state(app, inner);
    }
    notify(app, inner);
}

fn job_display_label(job: &Job) -> String {
    let shown_ko = job
        .get("displayTitles")
        .and_then(|v| v.get("ko"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let title = shown_ko
        .or_else(|| job.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("애니메이션");
    let ep_label = job.get("episodeLabel").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    match ep_label {
        Some(label) => format!("{title} {label}"),
        None => {
            let num = job.get("episodeNumber").map(|v| js_number(Some(v))).filter(|n| n.is_finite() && *n > 0.0);
            match num {
                Some(n) if n.fract() == 0.0 => format!("{title} {}화", n as u64),
                Some(n) => format!("{title} {n}화"),
                None => title.to_string(),
            }
        }
    }
}

fn job_progress(job: &Job) -> u64 {
    job.get("progress")
        .map(|v| js_number(Some(v)))
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| (n.floor() as u64).min(100))
        .unwrap_or(0)
}

fn build_notification_update(inner: &mut Inner) -> Option<Value> {
    let mut downloading: Vec<&Job> = Vec::new();
    let mut resolving: Vec<&Job> = Vec::new();
    let mut queued: Vec<&Job> = Vec::new();
    let mut post: Vec<&Job> = Vec::new();
    let mut retrying: Vec<&Job> = Vec::new();

    for job in &inner.jobs {
        let status = job.get("status").and_then(Value::as_str).unwrap_or("");
        let stage = job.get("stage").and_then(Value::as_str).unwrap_or("");
        match status {
            "downloading" => downloading.push(job),
            "resolving" => resolving.push(job),
            "queued" => queued.push(job),
            "completed" if stage == "subtitle" || stage == "translate" => post.push(job),
            "failed" if inner.retry.contains_key(job_id(job)) => retrying.push(job),
            _ => {}
        }
    }

    let total_active = downloading.len() + resolving.len() + queued.len() + post.len() + retrying.len();
    if total_active > 0 {
        let (title, text, sub_text, progress, indeterminate) = if !downloading.is_empty() {
            let sum: u64 = downloading.iter().map(|j| job_progress(j)).sum();
            let avg = (sum / downloading.len() as u64).min(100);
            let first_label = job_display_label(downloading[0]);
            if total_active == 1 {
                (first_label, format!("다운로드 중 · {avg}%"), format!("{avg}%"), avg, false)
            } else {
                let title = format!("{first_label} 외 {}개 다운로드 중", total_active - 1);
                let text = if downloading.len() >= 2 {
                    format!(
                        "{first_label} {}% · {} {}%",
                        job_progress(downloading[0]),
                        job_display_label(downloading[1]),
                        job_progress(downloading[1])
                    )
                } else {
                    format!("다운로드 중 · {avg}% (대기 {}개)", total_active - 1)
                };
                (title, text, format!("{avg}%"), avg, false)
            }
        } else if !resolving.is_empty() {
            let first_label = job_display_label(resolving[0]);
            let title = if total_active == 1 { first_label } else { format!("{first_label} 외 {}개", total_active - 1) };
            let sub = if total_active > 1 { format!("{total_active}개 진행") } else { String::new() };
            (title, "영상 주소 확인 중...".to_string(), sub, 0, true)
        } else if !post.is_empty() {
            let first_label = job_display_label(post[0]);
            let stage = post[0].get("stage").and_then(Value::as_str).unwrap_or("");
            let title = if total_active == 1 { first_label } else { format!("{first_label} 외 {}개", total_active - 1) };
            let text = if stage == "translate" { "자막 번역 중..." } else { "자막 저장 중..." };
            (title, text.to_string(), String::new(), 100, true)
        } else if !retrying.is_empty() {
            let first_label = job_display_label(retrying[0]);
            let title = if total_active == 1 { first_label } else { format!("{first_label} 외 {}개", total_active - 1) };
            (title, "연결 재시도 대기 중...".to_string(), String::new(), 0, true)
        } else {
            let first_label = job_display_label(queued[0]);
            let title = if total_active == 1 { first_label } else { format!("{first_label} 외 {}개", total_active - 1) };
            (title, "다운로드 대기 중...".to_string(), String::new(), 0, true)
        };

        inner.notify.had_active = true;
        let signature = format!("1|{title}|{text}|{sub_text}|{progress}|{indeterminate}");
        if signature == inner.notify.last_signature {
            return None;
        }
        inner.notify.seq += 1;
        inner.notify.last_signature = signature;
        return Some(json!({
            "seq": inner.notify.seq,
            "active": true,
            "title": title,
            "text": text,
            "subText": sub_text,
            "progress": progress,
            "indeterminate": indeterminate,
        }));
    }

    if !inner.notify.had_active && inner.notify.last_signature.is_empty() {
        return None;
    }

    let (done_title, done_text) = if inner.notify.had_active {
        let completed = inner.notify.completed.len();
        let failed = inner.notify.failed;
        if completed > 0 && failed == 0 {
            let text = if completed == 1 {
                inner.notify.completed[0].clone()
            } else {
                format!("{} 외 {}개", inner.notify.completed[0], completed - 1)
            };
            ("다운로드 완료".to_string(), text)
        } else if completed > 0 && failed > 0 {
            ("다운로드 완료 (일부 실패)".to_string(), format!("{completed}개 완료 · {failed}개 실패"))
        } else if failed > 0 {
            ("다운로드 실패".to_string(), format!("{failed}개 회차 다운로드에 실패했습니다."))
        } else {
            (String::new(), String::new())
        }
    } else {
        (String::new(), String::new())
    };

    inner.notify.had_active = false;
    inner.notify.completed.clear();
    inner.notify.failed = 0;

    if inner.notify.last_signature == "0" && done_title.is_empty() {
        return None;
    }
    inner.notify.seq += 1;
    inner.notify.last_signature = "0".into();
    Some(json!({
        "seq": inner.notify.seq,
        "active": false,
        "doneTitle": done_title,
        "doneText": done_text,
    }))
}

fn sync_notification(app: &App, inner: &mut Inner) {
    if !app.bridge.present() {
        return;
    }
    if let Some(payload) = build_notification_update(inner) {
        app.bridge.send("/downloads/state", payload);
    }
}

/// Latest change first; a finished episode whose video is not where it was saved is marked missing.
fn list_of(inner: &Inner) -> Value {
    let mut jobs: Vec<&Job> = inner.jobs.iter().collect();
    let updated = |job: &Job| job.get("updated").map(|v| js_number(Some(v))).filter(|n| !n.is_nan() && *n != 0.0).unwrap_or(0.0);
    jobs.sort_by(|a, b| updated(b).partial_cmp(&updated(a)).unwrap_or(std::cmp::Ordering::Equal));
    Value::Array(
        jobs.into_iter()
            .map(|job| {
                let mut job = job.clone();
                if job.get("status").and_then(Value::as_str) == Some("completed") && !exists(job.get("filePath")) {
                    job.insert("missing".into(), json!(true));
                }
                Value::Object(job)
            })
            .collect(),
    )
}

/// Episodes whose files were moved (the series folders copied to another drive) are found again under the download
/// folder by their series folder and file name; every file of the episode moves with its video.
fn relink(inner: &mut Inner) -> usize {
    let Some(root) = inner.root.clone() else { return 0 };
    let mut found = 0;
    for job in inner.jobs.iter_mut() {
        let file_path = job.get("filePath").and_then(Value::as_str).unwrap_or("").to_string();
        if job.get("status").and_then(Value::as_str) != Some("completed") || file_path.is_empty() || exists_str(&file_path) {
            continue;
        }
        let parts: Vec<&str> = file_path.split(['\\', '/']).collect();
        // <series>/<episode>.mp4, or <series>/<episode>.hls/video.m3u8.
        let keep = if hls_folder(&file_path).is_some() { 3 } else { 2 };
        let mut candidate = PathBuf::from(&root);
        for part in &parts[parts.len().saturating_sub(keep)..] {
            candidate.push(part);
        }
        let candidate = candidate.to_string_lossy().into_owned();
        if !exists_str(&candidate) {
            continue;
        }
        let (from, to) = if keep == 3 { (dirname(&dirname(&file_path)), dirname(&dirname(&candidate))) } else { (dirname(&file_path), dirname(&candidate)) };
        let move_value = |value: &mut Value| {
            if let Some(file) = value.as_str() {
                if file.starts_with(&from) {
                    *value = Value::String(format!("{to}{}", &file[from.len()..]));
                }
            }
        };
        for key in ["filePath", "subtitlePath", "subtitleAssPath", "posterPath", "partialPath"] {
            if let Some(value) = job.get_mut(key).filter(|v| truthy(v)) {
                move_value(value);
            }
        }
        for key in ["subtitleFonts", "subtitleOriginals"] {
            if let Some(Value::Array(items)) = job.get_mut(key) {
                items.iter_mut().for_each(move_value);
            }
        }
        if let Some(Value::Array(tracks)) = job.get_mut("subtitleTracks") {
            for track in tracks.iter_mut().filter_map(Value::as_object_mut) {
                for key in ["path", "assPath", "translatedPath"] {
                    if let Some(value) = track.get_mut(key).filter(|v| truthy(v)) {
                        move_value(value);
                    }
                }
            }
        }
        if let Some(poster) = job.get("posterPath").filter(|v| truthy(v)).map(|v| js_string(Some(v))) {
            job.insert("posterUrl".into(), json!(file_url(&poster)));
        }
        found += 1;
    }
    found
}

/// Starts queued episodes while fewer than two download.
fn pump(app: &Arc<App>) {
    loop {
        let manager = manager(app);
        let mut inner = manager.inner.lock();
        if inner.root.is_none() || inner.active.len() >= MAX_CONCURRENT_DOWNLOADS {
            return;
        }
        // A job resumed while its previous run is still winding down is left to that run.
        let id = {
            let active: Vec<String> = inner.active.keys().cloned().collect();
            let Some(job) = inner.jobs.iter_mut().find(|job| job.get("status").and_then(Value::as_str) == Some("queued") && !active.iter().any(|a| a == job_id(job))) else {
                return;
            };
            job.insert("status".into(), json!("resolving"));
            job.insert("updated".into(), json!(now_ms()));
            job_id(job).to_string()
        };
        let cancel = Cancel::default();
        let (done_tx, done) = watch::channel(false);
        inner.active.insert(id.clone(), Active { cancel: cancel.clone(), done });
        save(app, &mut inner);
        drop(inner);
        let app = app.clone();
        tokio::spawn(async move { run(app, id, cancel, done_tx).await });
    }
}

async fn run(app: Arc<App>, id: String, cancel: Cancel, done: watch::Sender<bool>) {
    let manager = manager(&app);
    let stopped = || cancel.is() || !manager.has(&id);
    let started = std::time::Instant::now();
    log::debug!("[downloads] {id} start");
    let result = transfer_episode(&app, &id, &cancel).await;
    match &result {
        Ok(()) => log::debug!("[downloads] {id} finished in {} s", started.elapsed().as_secs()),
        Err(error) if stopped() => log::debug!("[downloads] {id} stopped after {} s: {error}", started.elapsed().as_secs()),
        Err(error) => log::warn!("[downloads] {id} failed after {} s: {error}", started.elapsed().as_secs()),
    }
    if let Err(error) = result {
        if !stopped() {
            let mut inner = manager.inner.lock();
            let mut retry_in = None;
            if let Some(job) = inner.jobs.iter_mut().find(|job| job_id(job) == id) {
                let status = job.get("status").and_then(Value::as_str).unwrap_or("");
                if status != "paused" && status != "queued" {
                    job.insert("status".into(), json!("failed"));
                    job.insert("error".into(), json!(error));
                    job.insert("updated".into(), json!(now_ms()));
                    // A server that did not answer or a dropped connection: tried again by itself twice (after half a
                    // minute, then two minutes), keeping what was downloaded; then it waits for 다시 시작.
                    let retries = job.get("retries").map(|v| js_number(Some(v))).filter(|n| !n.is_nan() && *n != 0.0).unwrap_or(0.0) + 1.0;
                    job.insert("retries".into(), json_number(retries));
                    if retries <= 2.0 {
                        job.insert("error".into(), json!(format!("{error} · {} 뒤 다시 시도", if retries == 1.0 { "30초" } else { "2분" })));
                        retry_in = Some(if retries == 1.0 { 30 } else { 120 });
                    } else {
                        inner.notify.failed += 1;
                    }
                }
            }
            if let Some(seconds) = retry_in {
                log::debug!("[downloads] {id} retry in {seconds} s");
                let retry_app = app.clone();
                let retry_id = id.clone();
                let timer = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                    let manager = self::manager(&retry_app);
                    let requeued = {
                        let mut inner = manager.inner.lock();
                        let job = inner.jobs.iter_mut().find(|job| job_id(job) == retry_id && job.get("status").and_then(Value::as_str) == Some("failed"));
                        let requeued = job.map(|job| {
                            job.insert("status".into(), json!("queued"));
                            job.insert("updated".into(), json!(now_ms()));
                        });
                        if requeued.is_some() {
                            save(&retry_app, &mut inner);
                        }
                        requeued.is_some()
                    };
                    if requeued {
                        pump(&retry_app);
                    }
                });
                if let Some(old) = inner.retry.insert(id.clone(), timer.abort_handle()) {
                    old.abort();
                }
            }
            save(&app, &mut inner);
        }
    }
    manager.inner.lock().active.remove(&id);
    let _ = done.send(true);
    let app = app.clone();
    tokio::spawn(async move { pump(&app) });
}

/// The stream, its transfer and the files beside it.
async fn transfer_episode(app: &Arc<App>, id: &str, cancel: &Cancel) -> Result<(), String> {
    let manager = manager(app);
    let stopped = || cancel.is() || !manager.has(id);
    let Some(job) = manager.job(id) else { return Ok(()) };
    let stream = {
        let _turn = manager.resolving.lock().await;
        if stopped() {
            Value::Null
        } else if ftext(&job, "resolveKind") == "linkkf" {
            crate::ipc::play::resolve_linkkf(app, field(&job, "episode").unwrap_or(&Value::Null), Default::default()).await?
        } else {
            resolve_episode(app, field(&job, "episode").unwrap_or(&Value::Null), &job).await?
        }
    };
    if stopped() {
        return Ok(());
    }
    let Some(root) = manager.inner.lock().root.clone() else { return Ok(()) };
    let server = field(&stream, "server").filter(|v| truthy(v)).cloned();
    let mut file_path = String::new();
    let mut partial_path = String::new();
    manager.update(app, id, true, |job| {
        if let Some(server) = server {
            job.insert("videoServer".into(), server); // Animenosub: which server the video came from
        }
        // A special (OVA, SP) is saved by its label ("OVA 1화.mp4"), not over the numbered episode it shares a number with.
        let anime_dir = join(&root, &safe_name(&js_string(job.get("title"))));
        let label = job.get("episodeLabel").filter(|v| truthy(v)).map(|v| js_string(Some(v)));
        let base = match label {
            Some(label) => safe_name(&label),
            None => format!("{:0>3}화", js_string(job.get("episodeNumber"))),
        };
        let _ = std::fs::create_dir_all(&anime_dir);
        let current = job.get("filePath").filter(|v| truthy(v)).map(|v| js_string(Some(v)));
        // An HLS episode downloaded again (its folder was gone) starts over from the MP4 name its folder is made from.
        file_path = match current {
            Some(path) if hls_folder(&path).is_none() => path,
            Some(path) => format!("{}.mp4", stem(&path)),
            None => join(&anime_dir, &format!("{base}.mp4")),
        };
        partial_path = format!("{file_path}.part");
        let _ = std::fs::create_dir_all(dirname(&file_path));
        job.insert("filePath".into(), json!(file_path));
        job.insert("partialPath".into(), json!(partial_path));
        job.insert("status".into(), json!("downloading"));
        job.insert("updated".into(), json!(now_ms()));
    });
    if stream.is_null() {
        return Err("Cannot read properties of null (reading 'url')".into());
    }
    let url = ftext(&stream, "url");
    let parsed = url::Url::parse(&url).map_err(|_| "Invalid URL".to_string())?;
    let lower = url.to_ascii_lowercase();
    let m3u8 = lower.match_indices(".m3u8").any(|(i, _)| lower[i + 5..].is_empty() || lower[i + 5..].starts_with('?'));
    let is_hls = ftruthy(&stream, "mirror") || ftruthy(&stream, "hls") || m3u8 || parsed.path().starts_with("/__flix/");
    let report = |value: u64| manager.set_progress(app, id, json!(value));
    let local = app.local_token();
    let first = if is_hls {
        hls::mirror(manager.client(), &local, &stream, &partial_path, &file_path, cancel, &report).await?
    } else {
        transfer::mirror_file(manager.client(), &local, &stream, &partial_path, cancel, &|received, total| {
            if total > 0 {
                let value = Value::from(((received as f64 / total as f64) * 95.0).floor().min(95.0) as u64);
                manager.set_progress(app, id, value);
            } else if manager.job(id).and_then(|job| field(&job, "progress").cloned()).filter(truthy).is_none() {
                manager.set_progress(app, id, json!(0));
            }
        })
        .await?
    };
    if stopped() {
        return Ok(());
    }
    // No FFmpeg here: an HLS episode stays its playlist and segments (<episode>.hls/video.m3u8), a file as it came.
    if !exists_str(&first) {
        return Err("이 스트림은 로컬 변환 없이 다운로드할 수 없습니다.".into());
    }
    if first.ends_with(".m3u8") {
        let source = dirname(&first);
        let target = format!("{}.hls", stem(&file_path));
        // An earlier copy of the episode (hundreds of segments) is deleted off the worker threads, as remove() does.
        let old = target.clone();
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(old)).await;
        std::fs::rename(&source, &target).map_err(|e| e.to_string())?;
        file_path = join(&target, basename(&first));
        manager.update(app, id, true, |job| {
            job.insert("filePath".into(), json!(file_path));
            job.insert("progress".into(), json!(99));
        });
    } else {
        std::fs::rename(&first, &partial_path).map_err(|e| e.to_string())?;
        manager.update(app, id, true, |job| {
            job.insert("progress".into(), json!(99));
        });
    }
    if stopped() {
        return Ok(());
    }
    if exists_str(&partial_path) {
        let _ = std::fs::remove_file(&file_path);
        std::fs::rename(&partial_path, &file_path).map_err(|e| e.to_string())?;
        clean_transfer(&file_path);
    }
    let now = now_ms();
    {
        let mut inner = manager.inner.lock();
        if let Some(job) = inner.jobs.iter_mut().find(|job| job_id(job) == id) {
            job.insert("partialPath".into(), json!(""));
            job.insert("status".into(), json!("completed"));
            job.insert("retries".into(), json!(0));
            job.insert("progress".into(), json!(100));
            job.insert("completed".into(), json!(now));
            job.insert("updated".into(), json!(now));
            job.insert("stage".into(), json!("subtitle"));
            let label = job_display_label(job);
            inner.notify.completed.push(label);
        }
        save(app, &mut inner);
    }
    attach::subtitle(app, id, &stream).await;
    manager.update(app, id, true, |job| {
        job.insert("stage".into(), json!(""));
        job.insert("updated".into(), json!(now_ms()));
    });
    if stopped() {
        return Ok(());
    }
    attach::skips(app, id).await;
    attach::titles(app, id).await;
    attach::poster(app, id).await;
    if !stopped() {
        attach::queue_tracks(app, id, stream);
    }
    Ok(())
}

/// The transfer's own files (<episode>.mp4.part.hls, .part.source and its .json).
fn clean_transfer(file_path: &str) {
    if file_path.is_empty() {
        return;
    }
    let partial = format!("{file_path}.part");
    let _ = remove_owned_folder(&format!("{partial}.hls"), &dirname(file_path));
    for file in [format!("{partial}.source"), format!("{partial}.source.json")] {
        let _ = std::fs::remove_file(file);
    }
}

/// Animenosub and Miruro downloads follow the player: the RAW video when the episode has a Korean subtitle (saved or
/// found by the search the download attaches afterwards) or a Jimaku file it will translate, else SUB with its burned-in English.
async fn resolve_episode(app: &Arc<App>, episode: &Value, job: &Value) -> Result<Value, String> {
    if !matches!(episode.get("provider").and_then(Value::as_str), Some("animenosub" | "miruro")) {
        return crate::ipc::play::resolve_provider(app, episode).await;
    }
    let korean = crate::ipc::subfind::community::find_download_subtitle(app, job, None).await.is_some();
    let jimaku = if !korean && crate::ipc::translate::run::jimaku_translation(app).is_some() {
        let anime = job.get("anime").and_then(Value::as_object).cloned().unwrap_or_default();
        let ep = js_number(job.get("episodeNumber"));
        let ep = if ep != 0.0 && ep.is_finite() { ep } else { 1.0 };
        crate::ipc::subfind::jimaku::episode_files(app, &anime, ep, "")
            .await
            .ok()
            .and_then(|v| v.as_array().map(|a| !a.is_empty()))
            .unwrap_or(false)
    } else {
        false
    };
    let prefer = if korean || jimaku { "raw" } else { "sub" };
    let mut episode = episode.as_object().cloned().unwrap_or_default();
    episode.insert("prefer".into(), json!(prefer));
    episode.insert("download".into(), json!(true));
    crate::ipc::play::resolve_provider(app, &Value::Object(episode)).await
}


// --- The page's channels --------------------------------------------------------------------------------------------

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
    Some(match channel {
        "downloads:list" => Ok(list_of(&manager(app).inner.lock())),
        "downloads:add" => enqueue(app, arg(0)),
        "downloads:cancel" => Ok(json!(cancel(app, arg(0)))),
        "downloads:group" => group(app, arg(0), args.get(1)),
        "downloads:resume" => Ok(json!(resume(app, arg(0)))),
        "downloads:remove" => remove(app, arg(0)).await,
        "downloads:play" => local_playback(app, arg(0)),
        "downloads:open-folder" => open_folder(app).await,
        "downloads:root" => Ok(manager(app).inner.lock().root.clone().map(Value::String).unwrap_or(Value::Null)),
        "downloads:choose-root" => choose_root(app).await,
        "downloads:reset-root" => {
            let default_root = manager(app).default_root.clone();
            set_root(app, &default_root)
        }
        "downloads:clear" => clear(app).await,
        // For Node's oped:get (the OP/ED times saved with a download).
        "downloads:job" => Ok(manager(app).inner.lock().jobs.iter().find(|job| job.get("id") == Some(arg(0))).cloned().map(Value::Object).unwrap_or(Value::Null)),
        _ => return None,
    })
}

fn key_of(request: &Value) -> String {
    let anime = field(request, "anime").cloned().unwrap_or(Value::Null);
    let episode = field(request, "episode").cloned().unwrap_or(Value::Null);
    format!(
        "{}:{}:{}",
        js_string(or(&[field(&anime, "mal_id"), field(&anime, "id"), field(request, "title")])),
        js_string(or(&[field(&episode, "provider"), field(request, "resolveKind")])),
        js_string(or(&[field(&episode, "url"), field(&episode, "token"), field(&episode, "id"), field(request, "episodeNumber")])),
    )
}

fn enqueue(app: &Arc<App>, request: &Value) -> Answer {
    let manager = manager(app);
    let mut inner = manager.inner.lock();
    if inner.root.is_none() {
        return Err("사용 가능한 다운로드 폴더가 없습니다. 다운로드 목록에서 저장 폴더를 선택해 주세요.".into());
    }
    if request.is_null() {
        return Err("Cannot read properties of null (reading 'anime')".into());
    }
    let key = key_of(request);
    let existing = inner.jobs.iter().position(|job| job.get("key").and_then(Value::as_str) == Some(key.as_str()));
    if let Some(index) = existing {
        let job = &mut inner.jobs[index];
        let status = job.get("status").and_then(Value::as_str).unwrap_or("").to_string();
        if status == "completed" && exists(job.get("filePath")) {
            let backfill = !job.get("subtitlePath").is_some_and(truthy);
            if backfill {
                job.insert("subtitleChecked".into(), json!(false));
            }
            let answer = Value::Object(job.clone());
            drop(inner);
            if backfill {
                let app = app.clone();
                tokio::spawn(async move { attach::backfill(&app).await });
            }
            return Ok(answer);
        }
        if ACTIVE.contains(&status.as_str()) {
            return Ok(Value::Object(job.clone()));
        }
    }
    let now = now_ms();
    let previous_progress = existing.and_then(|i| inner.jobs[i].get("progress").filter(|v| truthy(v)).cloned()).unwrap_or(json!(0));
    let anime = field(request, "anime").cloned().unwrap_or(Value::Null);
    let episode = field(request, "episode").cloned().unwrap_or(Value::Null);
    let title = or(&[field(request, "title"), field(&anime, "title")]).filter(|v| truthy(v)).cloned().unwrap_or(json!("애니메이션"));
    let number = js_number(Some(
        or(&[field(request, "episodeNumber"), field(&episode, "number"), field(&episode, "name")]).filter(|v| truthy(v)).unwrap_or(&json!(1)),
    ));
    let image = field(request, "image").filter(|v| truthy(v)).cloned().unwrap_or(json!(""));
    let mut job = match existing {
        Some(index) => inner.jobs[index].clone(),
        None => {
            let mut job = Map::new();
            job.insert("id".into(), json!(format!("dl_{now}_{}", random_base36(6))));
            job.insert("key".into(), json!(key));
            job.insert("created".into(), json!(now));
            job
        }
    };
    if let Some(request) = request.as_object() {
        for (name, value) in request {
            job.insert(name.clone(), value.clone());
        }
    }
    job.insert("title".into(), title);
    job.insert("episodeNumber".into(), json_number(number));
    job.insert("image".into(), image);
    job.insert("status".into(), json!("queued"));
    job.insert("progress".into(), previous_progress);
    job.insert("error".into(), json!(""));
    job.insert("updated".into(), json!(now));
    match existing {
        Some(index) => inner.jobs[index] = job.clone(),
        None => inner.jobs.push(job.clone()),
    }
    save(app, &mut inner);
    drop(inner);
    pump(app);
    Ok(manager.job(job_id(&job)).unwrap_or(Value::Object(job)))
}

fn cancel(app: &Arc<App>, id: &Value) -> bool {
    let manager = manager(app);
    let mut inner = manager.inner.lock();
    let Some(index) = inner.jobs.iter().position(|job| job.get("id") == Some(id)) else { return false };
    if inner.jobs[index].get("status").and_then(Value::as_str) == Some("completed") {
        return false;
    }
    let key = job_id(&inner.jobs[index]).to_string();
    if let Some(timer) = inner.retry.remove(&key) {
        timer.abort();
    }
    if let Some(active) = inner.active.get(&key) {
        active.cancel.cancel();
    }
    let job = &mut inner.jobs[index];
    job.insert("status".into(), json!("paused"));
    job.insert("updated".into(), json!(now_ms()));
    save(app, &mut inner);
    true
}

fn resume(app: &Arc<App>, id: &Value) -> bool {
    let manager = manager(app);
    {
        let mut inner = manager.inner.lock();
        let Some(index) = inner.jobs.iter().position(|job| job.get("id") == Some(id)) else { return false };
        let status = inner.jobs[index].get("status").and_then(Value::as_str).unwrap_or("");
        if status != "paused" && status != "failed" {
            return false;
        }
        let key = job_id(&inner.jobs[index]).to_string();
        if let Some(timer) = inner.retry.remove(&key) {
            timer.abort();
        }
        let job = &mut inner.jobs[index];
        job.insert("status".into(), json!("queued"));
        job.insert("error".into(), json!(""));
        job.insert("retries".into(), json!(0));
        job.insert("updated".into(), json!(now_ms()));
        save(app, &mut inner);
    }
    pump(app);
    true
}

fn group(app: &Arc<App>, action: &Value, ids: Option<&Value>) -> Answer {
    let action = action.as_str().filter(|a| *a == "cancel" || *a == "resume").ok_or("지원하지 않는 다운로드 작업입니다.")?;
    let ids = match ids {
        None => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => Vec::new(),
    };
    // new Set(ids): one of each (objects are never the same one).
    let mut unique: Vec<Value> = Vec::new();
    for id in ids {
        if id.is_object() || id.is_array() || !unique.contains(&id) {
            unique.push(id);
        }
    }
    Ok(Value::Array(unique.iter().map(|id| json!(if action == "cancel" { cancel(app, id) } else { resume(app, id) })).collect()))
}

async fn remove(app: &Arc<App>, id: &Value) -> Answer {
    let manager = manager(app);
    let (job, done) = {
        let mut inner = manager.inner.lock();
        let Some(index) = inner.jobs.iter().position(|job| job.get("id") == Some(id)) else { return Ok(json!(false)) };
        let key = job_id(&inner.jobs[index]).to_string();
        if let Some(timer) = inner.retry.remove(&key) {
            timer.abort();
        }
        let done = inner.active.get(&key).map(|active| {
            active.cancel.cancel();
            active.done.clone()
        });
        let job = inner.jobs.remove(index);
        save(app, &mut inner);
        (job, done)
    };
    if let Some(mut done) = done {
        let _ = done.wait_for(|finished| *finished).await;
    }
    let job = Value::Object(job);
    let mut files: Vec<Option<&Value>> = vec![field(&job, "filePath"), field(&job, "subtitlePath"), field(&job, "subtitleAssPath"), field(&job, "partialPath")];
    if let Some(Value::Array(originals)) = field(&job, "subtitleOriginals") {
        files.extend(originals.iter().map(Some));
    }
    let files: Vec<String> = files.into_iter().flatten().filter_map(Value::as_str).filter(|f| !f.is_empty()).map(str::to_string).collect();
    let file_path = ftext(&job, "filePath");
    // A video of a few hundred MB, or an HLS folder of hundreds of segments, can take a while to delete on a phone:
    // done off the runtime's four worker threads, which also serve the stream proxy and the page.
    let _ = tokio::task::spawn_blocking(move || {
        for file in &files {
            let _ = std::fs::remove_file(file);
        }
        clean_transfer(&file_path);
        if !file_path.is_empty() {
            let series = series_dir(&file_path);
            let _ = remove_owned_folder(&track_dir(&file_path), &series);
            // An HLS episode's folder (its playlist and segments) goes with it.
            if let Some(folder) = hls_folder(&file_path) {
                let _ = remove_owned_folder(&folder, &series);
            }
        }
    })
    .await;
    // The series poster goes with its last episode.
    if let Some(poster) = field(&job, "posterPath").filter(|v| truthy(v)) {
        let shared = manager.inner.lock().jobs.iter().any(|item| item.get("posterPath") == Some(poster));
        if !shared {
            let _ = std::fs::remove_file(js_string(Some(poster)));
        }
    }
    manager.save(app);
    Ok(json!(true))
}

/// 전체 삭제: every entry not downloading now is removed with its files, and the series folders left empty go too.
async fn clear(app: &Arc<App>) -> Answer {
    let (ids, series): (Vec<Value>, Vec<String>) = {
        let inner = manager(app).inner.lock();
        let done = inner.jobs.iter().filter(|job| !ACTIVE.contains(&job.get("status").and_then(Value::as_str).unwrap_or("")));
        done.map(|job| (job.get("id").cloned().unwrap_or(Value::Null), series_dir(&ftext(&Value::Object(job.clone()), "filePath")))).unzip()
    };
    let mut removed = 0;
    for id in ids.iter().filter(|id| !id.is_null()) {
        if remove(app, id).await? == json!(true) {
            removed += 1;
        }
    }
    let root = current_root(app).unwrap_or_default();
    for folder in series.iter().filter(|f| !f.is_empty() && *f != "." && **f != root) {
        // remove_dir only takes an empty folder: one holding the user's own files stays.
        let _ = std::fs::remove_dir(folder);
    }
    Ok(json!(removed))
}

async fn open_folder(app: &Arc<App>) -> Answer {
    let root = manager(app).inner.lock().root.clone().ok_or("먼저 다운로드 저장 폴더를 선택해 주세요.")?;
    app.bridge.call("/shell/open-path", json!({ "path": root })).await;
    Ok(json!(""))
}

/// The system's folder picker (Android answers that the app's own download folder is used).
async fn choose_root(app: &Arc<App>) -> Answer {
    let answer = app.bridge.call("/dialog/open", json!({ "title": "다운로드 저장 폴더 선택", "directory": true, "filters": [] })).await;
    let picked = answer
        .filter(|a| !a.get("canceled").and_then(Value::as_bool).unwrap_or(true))
        .and_then(|a| a.get("filePaths")?.as_array()?.first()?.as_str().map(str::to_string))
        .filter(|p| !p.is_empty());
    match picked {
        Some(dir) => set_root(app, &dir),
        None => Ok(Value::Null),
    }
}

/// A new download folder: kept for the next start, and the episodes moved into it are found again.
pub fn set_root(app: &Arc<App>, dir: &str) -> Answer {
    if dir.is_empty() || !exists_str(dir) || !Path::new(dir).is_dir() {
        return Err("폴더를 찾을 수 없습니다.".into());
    }
    writable_dir(dir)?;
    let manager = manager(app);
    let answer = {
        let mut inner = manager.inner.lock();
        inner.root = Some(dir.to_string());
        let saved = if dir == manager.default_root { "" } else { dir };
        if let Err(error) = crate::files::write_atomic(&manager.settings_file, json!({ "root": saved }).to_string()) {
            log::warn!("downloads settings: {error}");
        }
        let found = relink(&mut inner);
        save(app, &mut inner);
        let missing = list_of(&inner).as_array().map(|jobs| jobs.iter().filter(|job| ftruthy(job, "missing")).count()).unwrap_or(0);
        json!({ "root": dir, "found": found, "missing": missing })
    };
    pump(app);
    Ok(answer)
}

/// A finished episode for the player: its video, subtitle and saved tracks.
fn local_playback(app: &Arc<App>, id: &Value) -> Answer {
    let job = manager(app).inner.lock().jobs.iter().find(|job| job.get("id") == Some(id)).cloned().map(Value::Object);
    let Some(job) = job.filter(|job| ftext(job, "status") == "completed" && exists(field(job, "filePath"))) else {
        return Err("다운로드 파일을 찾지 못했습니다.".into());
    };
    let url = |value: Option<&Value>| if exists(value) { json!(file_url(value.and_then(Value::as_str).unwrap_or(""))) } else { Value::Null };
    let ass = if exists(field(&job, "subtitleAssPath")) {
        let fonts: Vec<Value> = field(&job, "subtitleFonts")
            .and_then(Value::as_array)
            .map(|fonts| fonts.iter().filter(|f| exists(Some(f))).map(|f| json!(file_url(f.as_str().unwrap_or("")))).collect())
            .unwrap_or_default();
        json!({ "url": url(field(&job, "subtitleAssPath")), "path": field(&job, "subtitleAssPath"), "fonts": fonts })
    } else {
        Value::Null
    };
    // Saved tracks with file URLs for the player; the remote URL stays as the track's identity.
    let tracks: Vec<Value> = field(&job, "subtitleTracks")
        .and_then(Value::as_array)
        .map(|tracks| {
            tracks
                .iter()
                .filter(|track| exists(field(track, "path")))
                .map(|track| {
                    let mut out = track.as_object().cloned().unwrap_or_default();
                    let translated = url(field(track, "translatedPath"));
                    out.insert("localUrl".into(), url(field(track, "path")));
                    out.insert("assUrl".into(), url(field(track, "assPath")));
                    out.insert("translatedUrl".into(), translated.clone());
                    out.insert("translatedPath".into(), if translated.is_null() { Value::Null } else { field(track, "translatedPath").cloned().unwrap_or(Value::Null) });
                    Value::Object(out)
                })
                .collect()
        })
        .unwrap_or_default();
    // If an older HLS download pointed directly at video.m3u8 while audio.m3u8 sits beside it, synthesize master.m3u8
    // so hls.js plays both video and audio together without needing to re-download.
    let mut play_path = ftext(&job, "filePath");
    if basename(&play_path).eq_ignore_ascii_case("video.m3u8") {
        let dir = dirname(&play_path);
        if exists_str(&join(&dir, "audio.m3u8")) {
            let master_path = join(&dir, "master.m3u8");
            if !exists_str(&master_path) {
                let _ = std::fs::write(&master_path, hls::master_playlist(None, None));
            }
            if exists_str(&master_path) {
                play_path = master_path;
            }
        }
    }
    Ok(json!({
        "url": file_url(&play_path),
        "subtitleUrl": url(field(&job, "subtitlePath")),
        "subtitleAss": ass,
        "subtitleLabel": ftext(&job, "subtitleLabel"),
        "subtitleTracks": tracks,
        "job": job,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(safe_name("귀멸의 칼날: 무한열차 편..."), "귀멸의 칼날_ 무한열차 편");
        assert_eq!(safe_name(" a/b? "), "a_b_");
        assert_eq!(safe_name("..."), "episode");
        assert_eq!(safe_name("ｆｕｌｌ　ｗｉｄｔｈ"), "full width");
        assert_eq!(safe_name(&"가".repeat(130)).chars().count(), 120);
        assert_eq!(extname("/a/b.c/file.ko.vtt"), ".vtt");
        assert_eq!(extname("/a/.hidden"), "");
        assert_eq!(extname("/a/b.c/file"), "");
    }

    #[test]
    fn stems() {
        let sep = std::path::MAIN_SEPARATOR;
        let hls = format!("{sep}d{sep}시리즈{sep}001화.hls{sep}video.m3u8");
        assert_eq!(stem(&format!("{sep}d{sep}시리즈{sep}001화.MP4")), format!("{sep}d{sep}시리즈{sep}001화"));
        assert_eq!(stem(&hls), format!("{sep}d{sep}시리즈{sep}001화"));
        assert_eq!(track_dir(&hls), format!("{sep}d{sep}시리즈{sep}001화_자막트랙"));
        assert_eq!(hls_folder(&hls), Some(format!("{sep}d{sep}시리즈{sep}001화.hls")));
        assert_eq!(series_dir(&hls), format!("{sep}d{sep}시리즈"));
        assert_eq!(series_dir(&format!("{sep}d{sep}시리즈{sep}001화.mp4")), format!("{sep}d{sep}시리즈"));
        // Non-ASCII folder/file endings must never panic on len - 4 byte boundary checks.
        let korean_dir = format!("{sep}storage{sep}emulated{sep}0{sep}Download{sep}어메이징기{sep}001화.mp4");
        assert_eq!(hls_folder(&korean_dir), None);
        let korean_no_ext = format!("{sep}storage{sep}emulated{sep}0{sep}Download{sep}어메이징기");
        assert_eq!(stem(&korean_no_ext), korean_no_ext);
    }

    #[test]
    fn keys() {
        let request = json!({ "anime": { "mal_id": 5 }, "episode": { "provider": "reanime", "url": "https://x/1" } });
        assert_eq!(key_of(&request), "5:reanime:https://x/1");
        let request = json!({ "title": "T", "resolveKind": "linkkf", "episodeNumber": 3 });
        assert_eq!(key_of(&request), "T:linkkf:3");
        assert_eq!(key_of(&json!({})), "undefined:undefined:undefined");
    }

    #[test]
    fn notification_payloads() {
        let make_job = |id: &str, title: &str, ep: u64, status: &str, progress: u64| -> Job {
            json!({ "id": id, "title": title, "episodeNumber": ep, "status": status, "progress": progress })
                .as_object()
                .unwrap()
                .clone()
        };
        let mut inner = Inner {
            jobs: vec![make_job("1", "귀멸의 칼날", 1, "downloading", 42)],
            root: None,
            active: HashMap::new(),
            retry: HashMap::new(),
            backfilling: false,
            notify: NotifyState::default(),
            last_saved: None,
        };
        let first = build_notification_update(&mut inner).expect("active update");
        assert_eq!(first["active"], true);
        assert_eq!(first["title"], "귀멸의 칼날 1화");
        assert_eq!(first["text"], "다운로드 중 · 42%");
        assert_eq!(first["progress"], 42);
        assert_eq!(first["indeterminate"], false);
        assert!(build_notification_update(&mut inner).is_none(), "deduplicated");

        inner.jobs.push(make_job("2", "귀멸의 칼날", 2, "downloading", 18));
        let multi = build_notification_update(&mut inner).expect("multi update");
        assert_eq!(multi["title"], "귀멸의 칼날 1화 외 1개 다운로드 중");
        assert_eq!(multi["progress"], 30);

        inner.jobs[0].insert("status".into(), json!("completed"));
        inner.jobs[0].insert("progress".into(), json!(100));
        inner.notify.completed.push(job_display_label(&inner.jobs[0]));
        inner.jobs[1].insert("status".into(), json!("completed"));
        inner.jobs[1].insert("progress".into(), json!(100));
        inner.notify.completed.push(job_display_label(&inner.jobs[1]));
        let done = build_notification_update(&mut inner).expect("done update");
        assert_eq!(done["active"], false);
        assert_eq!(done["doneTitle"], "다운로드 완료");
        assert_eq!(done["doneText"], "귀멸의 칼날 1화 외 1개");
        assert!(build_notification_update(&mut inner).is_none(), "no repeat done");
    }
}
