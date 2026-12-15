//! Whisper AI 자막 (whisper.cjs, main.cjs' whisper:*) on Android: the models (base and Kotoba-Whisper, from Hugging Face),
//! and a run that makes the episode's Japanese speech into a subtitle, from where it is playing, then the beginning.
//! WhisperService.kt reads the audio and runs whisper.cpp (/whisper/start|status|cancel); an HLS stream is fetched
//! here two minutes of segments at a time. Lines are filtered, kept and saved as the PC does.

use crate::ipc::subsync::audio::{self, Playlist, Source};
use crate::ipc::subsync::{canceled, Abort, CANCELED};
use crate::ipc::{js_number, js_string, json_number, truthy, Answer};
use crate::server::App;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

struct Model {
    id: &'static str,
    label: &'static str,
    file: &'static str,
    size: u64,
    note: &'static str,
    /// Where the file is (its folder, the file's name added).
    repo: &'static str,
    /// The file's SHA-256 (as Hugging Face lists it): a download that differs is thrown away.
    sha256: &'static str,
    /// The longest piece of audio given to it at once (seconds; cut at the quietest moment past 60% of it).
    /// Kotoba-Whisper does better on short pieces (its makers found 15 s chunks better than 30 s ones).
    piece: u32,
}

const WHISPER_CPP: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/";
// Kotoba-Whisper v2.2 (v2.0's weights: large-v3's encoder, 2 decoder layers, Japanese only), quantized for whisper.cpp.
const KOTOBA: &str = "https://huggingface.co/Pomni/kotoba-whisper-v2.2-ggml-allquants/resolve/main/";
const MODELS: [Model; 3] = [
    Model { id: "base", label: "Base", file: "ggml-base.bin", size: 147951465, note: "빠름 · 대사를 반복해 만들어 내는 일이 있어요", repo: WHISPER_CPP, sha256: "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe", piece: 30 },
    Model { id: "kotoba-v2.2-q8", label: "Kotoba v2.2 Q8_0", file: "ggml-kotoba-v2.2-q8_0.bin", size: 818305955, note: "일본어 특화 · 가장 정확 · 메모리를 많이 써 고사양 폰 전용", repo: KOTOBA, sha256: "c4071b2f8f0129d463c6c7fd2e72c82f7276f9882a8f9cd9474e0c2b699100c4", piece: 15 },
    Model { id: "kotoba-v2.2-q5", label: "Kotoba v2.2 Q5_0", file: "ggml-kotoba-v2.2-q5_0.bin", size: 537819875, note: "일본어 특화 · Q8_0보다 가벼움 · Base보다 느려요", repo: KOTOBA, sha256: "4a3b92192b5d3578ff854a5876213e2e27af0c2d357492c2d14271e82c303658", piece: 15 },
];
const DEFAULT_MODEL: &str = "base";
/// Files of models no longer offered (Tiny): removed from the models folder.
const DROPPED: [&str; 1] = ["ggml-tiny.bin"];

/// LILAC_WHISPER_MODELS (a test's model server) stands in for every model's folder; its files are not checked.
fn model_url(model: &Model) -> (String, bool) {
    match std::env::var("LILAC_WHISPER_MODELS") {
        Ok(folder) => (format!("{folder}{}", model.file), false),
        Err(_) => (format!("{}{}", model.repo, model.file), true),
    }
}

pub(crate) fn sha256_of(file: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut input = std::fs::File::open(file)?;
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        context.update(&buffer[..read]);
    }
    Ok(context.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

/// whisper.cpp is built into the app for 64-bit ARM only (libwhisperjni.so).
fn runtime() -> bool {
    cfg!(target_arch = "aarch64") || std::env::var("LILAC_WHISPER_TEST").is_ok()
}

#[derive(Default)]
pub struct State {
    current: Mutex<Option<Arc<Run>>>,
    downloads: Mutex<HashMap<String, tokio::sync::watch::Receiver<Option<Result<(), String>>>>>,
    /// The ggml device the last run used (WhisperService's /whisper/status "device").
    device: Mutex<Option<String>>,
}

fn state(app: &App) -> &State {
    &app.ipc.whisper
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let arg = |i: usize| js_string(args.get(i).filter(|v| truthy(v)));
    Some(match channel {
        "whisper:status" | "whisper:install" => {
            crate::ipc::translate::local::probe(app).await;
            Ok(status(app))
        }
        "whisper:accel" => select_accel(app, &arg(0)),
        "whisper:select" => select(app, &arg(0)),
        "whisper:download" => download(app, &arg(0)).await,
        "whisper:remove" => {
            let id = arg(0);
            if let Some(file) = model_file(app, &id) {
                // Models of up to ~1.5GB: deleted off the runtime's worker threads.
                let part = part_of(&file);
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = std::fs::remove_file(&file);
                    let _ = std::fs::remove_file(part);
                })
                .await;
            }
            Ok(status(app))
        }
        "whisper:transcribe" => {
            let request = args.first().filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
            match transcribe(app, &request).await {
                Err(error) if error == CANCELED => Ok(json!({ "canceled": true })),
                other => other,
            }
        }
        "whisper:cancel" => {
            cancel(app);
            Ok(json!(true))
        }
        "whisper:jump" => {
            let seconds = js_number(args.first());
            let run = state(app).current.lock().clone();
            if let Some(run) = run {
                run.jump(if seconds.is_nan() { 0.0 } else { seconds });
            }
            Ok(json!(true))
        }
        _ => return None,
    })
}

// --- Models --------------------------------------------------------------------------------------------------------

fn root(app: &App) -> PathBuf {
    app.config.user_data.join("whisper")
}

fn model_file(app: &App, id: &str) -> Option<PathBuf> {
    MODELS.iter().find(|m| m.id == id).map(|m| root(app).join("models").join(m.file))
}

fn part_of(file: &Path) -> PathBuf {
    PathBuf::from(format!("{}.part", file.display()))
}

fn installed(app: &App, id: &str) -> bool {
    let Some(model) = MODELS.iter().find(|m| m.id == id) else { return false };
    model_file(app, id).and_then(|f| std::fs::metadata(f).ok()).is_some_and(|m| m.len() as f64 >= model.size as f64 * 0.98)
}

fn picked(app: &App) -> String {
    let saved = std::fs::read_to_string(root(app).join("settings.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let model = saved.as_ref().and_then(|s| s.get("model")).and_then(Value::as_str).unwrap_or(DEFAULT_MODEL);
    if MODELS.iter().any(|m| m.id == model) { model.to_string() } else { DEFAULT_MODEL.to_string() }
}

fn status(app: &App) -> Value {
    for file in DROPPED {
        let file = root(app).join("models").join(file);
        let _ = std::fs::remove_file(part_of(&file));
        let _ = std::fs::remove_file(file);
    }
    let downloads = state(app).downloads.lock();
    let running = state(app).current.lock().as_ref().map(|run| run.key.clone());
    let models: Vec<Value> = MODELS
        .iter()
        .map(|m| {
            let partial = model_file(app, m.id).and_then(|f| std::fs::metadata(part_of(&f)).ok()).map_or(0, |meta| meta.len());
            json!({ "id": m.id, "label": m.label, "file": m.file, "size": m.size, "note": m.note, "installed": installed(app, m.id), "partial": partial, "downloading": downloads.contains_key(m.id) })
        })
        .collect();
    let hw = crate::ipc::translate::local::probed(app).unwrap_or(Value::Null);
    let devices = devices_of(&hw);
    let file = MODELS.iter().find(|m| m.id == picked(app)).map_or("", |m| m.file);
    let failed = failed_devices(app);
    let accels = accel_list(&devices, &failed, file);
    let engine = match state(app).device.lock().as_deref() {
        Some(device) => format!("{}(whisper.cpp)", device_label(device)),
        None => "휴대폰(whisper.cpp)".into(),
    };
    json!({
        "runtime": runtime(), "installing": false, "model": picked(app), "running": running,
        "native": false, "gpu": null, "engine": engine, "installSize": 0, "models": models,
        "accel": accel_setting(app), "accels": accels,
    })
}

fn save_setting(app: &App, key: &str, value: &str) -> Result<(), String> {
    let file = root(app).join("settings.json");
    let mut settings = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Map<String, Value>>(&t).ok()).unwrap_or_default();
    settings.insert(key.into(), json!(value));
    crate::files::write_atomic(&file, Value::Object(settings).to_string()).map_err(|e| e.to_string())
}

fn select(app: &App, id: &str) -> Answer {
    if !MODELS.iter().any(|m| m.id == id) {
        return Err("지원하지 않는 Whisper 모델입니다.".into());
    }
    save_setting(app, "model", id)?;
    Ok(status(app))
}

// --- Acceleration ---------------------------------------------------------------------------------------------------

/// The choices of 가속 방식: auto tries the NPU, then the GPU, then the CPU.
/// (id, title, the line under it on its card in 설정)
const ACCELS: [(&str, &str, &str); 3] = [("auto", "자동", "NPU → CPU"), ("npu", "Hexagon NPU", "Snapdragon"), ("cpu", "CPU만", "기본 모드")];

/// The choices of 가속 방식 this phone has; none at all (so 설정 hides it) when whisper.cpp has no accelerator here, as
/// auto and CPU만 would then be the same. One whisper.cpp stopped on with the model in use is marked failed.
fn accel_list(devices: &[&str], failed: &[String], file: &str) -> Vec<Value> {
    if devices.is_empty() {
        return Vec::new();
    }
    ACCELS
        .iter()
        .filter(|(id, ..)| match *id {
            "npu" => devices.contains(&"HTP0"),
            _ => true,
        })
        .map(|(id, label, sub)| {
            let device = match *id {
                "npu" => Some("HTP0"),
                _ => None,
            };
            let failed = device.is_some_and(|d| failed.iter().any(|f| *f == format!("{d}:{file}")));
            json!({ "id": id, "label": label, "sub": sub, "failed": failed })
        })
        .collect()
}

fn accel_setting(app: &App) -> String {
    let saved = std::fs::read_to_string(root(app).join("settings.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let accel = saved.as_ref().and_then(|s| s.get("accel")).and_then(Value::as_str).unwrap_or("auto");
    if ACCELS.iter().any(|(id, ..)| *id == accel) { accel.to_string() } else { "auto".into() }
}

fn select_accel(app: &App, id: &str) -> Answer {
    if !ACCELS.iter().any(|(accel, ..)| *accel == id) {
        return Err("지원하지 않는 가속 방식입니다.".into());
    }
    save_setting(app, "accel", id)?;
    Ok(status(app))
}

/// The ggml devices this phone has, in the order auto tries them (the local AI's probe).
fn devices_of(hw: &Value) -> Vec<&'static str> {
    let mut devices = Vec::new();
    if hw.get("hexagon").is_some_and(truthy) && hw.get("hexagonDir").is_some_and(truthy) {
        devices.push("HTP0");
    }
    // No GPU: OpenCL crashes in libggml-opencl.so on whisper's encoder, and Vulkan stutters the screen.
    devices
}

fn device_label(device: &str) -> &'static str {
    match device {
        d if d.starts_with("HTP") => "Snapdragon Hexagon NPU",
        "GPUOpenCL" => "Adreno GPU(OpenCL)",
        d if d.starts_with("Vulkan") => "GPU(Vulkan)",
        _ => "휴대폰 CPU",
    }
}

/// The devices WhisperService.kt found failing (whisper/accel.json "failed": "<device>:<model file>").
fn failed_devices(app: &App) -> Vec<String> {
    let saved = std::fs::read_to_string(root(app).join("accel.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    saved.as_ref().and_then(|s| s.get("failed")).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
}

/// One download per model; a second ask waits for the first.
async fn download(app: &Arc<App>, id: &str) -> Answer {
    if !MODELS.iter().any(|m| m.id == id) {
        return Err("지원하지 않는 Whisper 모델입니다.".into());
    }
    if installed(app, id) {
        return Ok(status(app));
    }
    let mut done = {
        let mut downloads = state(app).downloads.lock();
        match downloads.get(id) {
            Some(running) => running.clone(),
            None => {
                let (tx, rx) = tokio::sync::watch::channel(None);
                downloads.insert(id.to_string(), rx.clone());
                let (app, id) = (app.clone(), id.to_string());
                tokio::spawn(async move {
                    let result = fetch_model(&app, &id).await;
                    state(&app).downloads.lock().remove(&id);
                    let _ = tx.send(Some(result));
                });
                rx
            }
        }
    };
    let result = match done.wait_for(Option::is_some).await {
        Ok(result) => result.clone().unwrap_or(Ok(())),
        Err(_) => Err("다운로드가 중간에 끊겼습니다. 다시 받으면 이어서 받습니다.".into()),
    };
    result.map(|()| status(app))
}

/// Into <file>.part first; a download cut short goes on from there the next time (an HTTP range request).
async fn fetch_model(app: &App, id: &str) -> Result<(), String> {
    let model = MODELS.iter().find(|m| m.id == id).ok_or("지원하지 않는 Whisper 모델입니다.")?;
    let target = model_file(app, id).unwrap();
    let partial = part_of(&target);
    let progress = |value: f64| app.send("whisper:progress", &json!({ "kind": "model", "id": id, "progress": json_number(value) }));
    let cut = || "다운로드가 중간에 끊겼습니다. 다시 받으면 이어서 받습니다.".to_string();
    let (url, check) = model_url(model);
    loop {
        let mut have = std::fs::metadata(&partial).map_or(0, |m| m.len());
        let mut request = app.web.get(&url).header("User-Agent", "LilacAnime-Android");
        if have > 0 {
            request = request.header("Range", format!("bytes={have}-"));
        }
        let mut response = request.send().await.map_err(|e| format!("다운로드에 실패했습니다: {e}"))?;
        if have > 0 && response.status().as_u16() == 416 {
            let _ = std::fs::remove_file(&partial);
            continue;
        }
        if !response.status().is_success() {
            return Err(format!("다운로드 HTTP {}", response.status().as_u16()));
        }
        if response.status().as_u16() != 206 {
            have = 0;
        }
        let total = response.content_length().unwrap_or(0) + have;
        std::fs::create_dir_all(target.parent().unwrap()).map_err(|e| e.to_string())?;
        let mut out = std::fs::OpenOptions::new().create(true).write(true).append(have > 0).truncate(have == 0).open(&partial).map_err(|e| e.to_string())?;
        let (mut done, mut last) = (have, Instant::now() - Duration::from_secs(1));
        while let Some(chunk) = response.chunk().await.map_err(|_| cut())? {
            out.write_all(&chunk).map_err(|e| e.to_string())?;
            done += chunk.len() as u64;
            if last.elapsed() > Duration::from_millis(400) {
                last = Instant::now();
                progress(if total > 0 { done as f64 / total as f64 } else { 0.0 });
            }
        }
        drop(out);
        if total > have && done != total {
            return Err(cut());
        }
        if check {
            app.send("whisper:progress", &json!({ "kind": "model", "id": id, "progress": 1, "status": "받은 파일 확인 중" }));
            let file = partial.clone();
            let sha = tokio::task::spawn_blocking(move || sha256_of(&file)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
            if sha != model.sha256 {
                let _ = std::fs::remove_file(&partial);
                return Err("받은 모델 파일이 올바르지 않습니다(SHA-256 불일치). 다시 받아 주세요.".into());
            }
        }
        std::fs::rename(&partial, &target).map_err(|e| e.to_string())?;
        progress(1.0);
        return Ok(());
    }
}

/// The ggml devices whisper.cpp tries, as the local AI (translate/llama.rs) does: the Hexagon NPU, then the Adreno GPU
/// (OpenCL) or another GPU (Vulkan), then the CPU (as 가속 방식 allows); with the environment those backends read when
/// first listed.
async fn accel(app: &App) -> Value {
    let hw = crate::ipc::translate::local::probe(app).await;
    let field = |key: &str| hw.get(key).filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
    let setting = accel_setting(app);
    let mut devices: Vec<&str> = devices_of(&hw)
        .into_iter()
        .filter(|d| match setting.as_str() {
            "npu" => *d == "HTP0",
            "cpu" => false,
            _ => true,
        })
        .collect();
    let mut env = Map::new();
    // The environment for every device the phone has, whatever is tried now: ggml reads it once, when libwhisperimpl.so
    // is first loaded, and 가속 방식 may change before it is unloaded.
    let all = devices_of(&hw);
    let hex_dir = field("hexagonDir");
    if all.contains(&"HTP0") {
        let dsp = format!("{hex_dir};/vendor/lib/rfsa/adsp;/vendor/dsp/cdsp;/system/lib/rfsa/adsp;/dsp");
        for (k, v) in [("GGML_HEXAGON_LIBHTP_DIR", hex_dir.as_str()), ("ADSP_LIBRARY_PATH", dsp.as_str()), ("CDSP_LIBRARY_PATH", dsp.as_str()), ("GGML_HEXAGON_POWER_MODE", "sustained_high_performance"), ("GGML_HEXAGON_DEVICES", "HTP0")] {
            env.insert(k.into(), json!(v));
        }
    }
    let cache = field("openclCacheDir");
    if all.contains(&"GPUOpenCL") && !cache.is_empty() {
        env.insert("GGML_OPENCL_KERNEL_CACHE_DIR".into(), json!(cache));
    }
    let lib_dir = field("nativeLibDir");
    if !lib_dir.is_empty() {
        env.insert("LILAC_NATIVE_LIB_DIR".into(), json!(lib_dir));
    }
    devices.push("cpu");
    json!({ "devices": devices, "env": env })
}

// --- Lines ---------------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
struct Line {
    start: f64,
    end: f64,
    text: String,
}

impl Line {
    fn json(&self) -> Value {
        json!({ "start": json_number(self.start), "end": json_number(self.end), "text": self.text })
    }
}

// Lines Whisper is known to make up over music or silence, sound captions, and loops: left out.
const MADE_UP: [&str; 10] = ["ご視聴ありがとうございました", "ご視聴ありがとうございます", "チャンネル登録", "字幕", "by H.", "エンディング", "おやすみなさい", "お疲れ様でした", "ありがとうございました。", "Thank you for watching"];

fn keep_line(text: &str, recent: &mut Vec<String>) -> bool {
    static NOT_SPEECH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s♪♫~〜ー…・.。、!！?？]*$|^\s*[(（\[【][^)）\]】]*[)）\]】][\s♪~〜]*$").unwrap());
    if text.is_empty() || NOT_SPEECH.is_match(text) || MADE_UP.iter().any(|made| text.contains(made)) || recent.iter().any(|r| r == text) {
        return false;
    }
    let distinct: std::collections::HashSet<char> = text.chars().filter(|c| *c != ' ').collect();
    if distinct.len() <= 2 && text.encode_utf16().count() > 4 {
        return false;
    }
    recent.push(text.to_string());
    let extra = recent.len().saturating_sub(4);
    recent.drain(..extra);
    true
}

fn vtt_stamp(value: f64) -> String {
    let ms = (value * 1000.0).round().max(0.0) as u64;
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3600000, ms / 60000 % 60, ms / 1000 % 60, ms % 1000)
}

fn cue_text(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn vtt_of(lines: &[Line]) -> String {
    let mut sorted: Vec<&Line> = lines.iter().collect();
    sorted.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
    let cues: Vec<String> = sorted.iter().map(|l| format!("{} --> {}\n{}\n", vtt_stamp(l.start), vtt_stamp(l.end.max(l.start + 0.5)), cue_text(&l.text))).collect();
    format!("WEBVTT\n\n{}", cues.join("\n"))
}

/// The parts of the episode transcribed so far, as merged [start, end] spans (end infinite: to the end).
#[derive(Default)]
struct Spans(Vec<(f64, f64)>);

impl Spans {
    fn add(&mut self, start: f64, end: f64) {
        if !(end > start) {
            return;
        }
        let list = &mut self.0;
        list.push((start, end));
        list.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut i = 1;
        while i < list.len() {
            if list[i].0 <= list[i - 1].1 + 0.05 {
                list[i - 1].1 = list[i - 1].1.max(list[i].1);
                list.remove(i);
            } else {
                i += 1;
            }
        }
    }
    fn has(&self, time: f64) -> bool {
        self.0.iter().any(|(start, end)| time >= start - 0.5 && time < *end)
    }
    /// The first part not transcribed from `from` on: (start, end) (end 0: to the end of the episode).
    fn gap_from(&self, from: f64, duration: f64) -> Option<(f64, f64)> {
        let mut time = from;
        for (start, end) in &self.0 {
            if time >= start - 0.05 && time < *end {
                time = *end;
            }
        }
        if !time.is_finite() || (duration > 0.0 && time >= duration - 1.0) {
            return None;
        }
        Some((time, self.0.iter().find(|(start, _)| *start > time).map_or(0.0, |(start, _)| *start)))
    }
    fn length(&self, duration: f64) -> f64 {
        self.0.iter().map(|(start, end)| end.min(if duration != 0.0 { duration } else { *end }) - start).sum()
    }
}

// --- A run ---------------------------------------------------------------------------------------------------------

struct Run {
    key: String,
    background: bool,
    abort: Abort,
    /// The part being read; a jump stops it.
    piece: Mutex<Option<Arc<Abort>>>,
    target: Mutex<Option<f64>>,
    reached: Mutex<Option<f64>>,
    done: Mutex<Spans>,
}

impl Run {
    fn jump(&self, time: f64) {
        // Done already, or just ahead of where it is (it gets there in a moment): nothing to move.
        let reached = *self.reached.lock();
        if self.done.lock().has(time) || reached.is_some_and(|r| time >= r && time - r < 45.0) {
            return;
        }
        *self.target.lock() = Some((time - 2.0).max(0.0));
        if let Some(piece) = &*self.piece.lock() {
            piece.abort();
        }
    }
}

fn cancel(app: &App) {
    if let Some(run) = state(app).current.lock().take() {
        run.abort.abort();
        if let Some(piece) = &*run.piece.lock() {
            piece.abort();
        }
    }
}

enum Input {
    Path(String),
    Url(String),
    Hls(Playlist),
}

fn file_for(app: &App, key: &str, model: &str) -> PathBuf {
    static UNSAFE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[^a-z0-9가-힣._-]+").unwrap());
    let name: String = UNSAFE.replace_all(key, "_").chars().take(120).collect();
    app.config.user_data.join("subtitles").join("whisper").join(format!("{name}.{model}.vtt"))
}

fn result(file: &Path, lines: usize, complete: bool) -> Value {
    let path = file.to_string_lossy();
    json!({ "path": path, "url": crate::files::file_url(&path), "lines": lines, "complete": complete })
}

/// request: {id, key (the episode), videoUrl, headers, startAt (where it is playing), duration, background}. Events
/// (whisper:progress, {kind: 'run', id, ...}): {lines}, {at, done, duration}, {partial, count}, {status}.
async fn transcribe(app: &Arc<App>, request: &Value) -> Answer {
    let background = request.get("background") == Some(&json!(true));
    if background && state(app).current.lock().as_ref().is_some_and(|run| !run.background) {
        return Ok(json!({ "busy": true }));
    }
    if !runtime() {
        return Err("이 기기에서는 Whisper를 쓸 수 없습니다 (64비트 ARM 전용).".into());
    }
    let model = picked(app);
    if !installed(app, &model) {
        let label = MODELS.iter().find(|m| m.id == model).map_or("", |m| m.label);
        return Err(format!("Whisper {label} 모델을 먼저 받아 주세요 (설정 > 자막 > Whisper AI 자막)."));
    }
    let key = js_string(request.get("key").filter(|v| truthy(v)));
    let video = js_string(request.get("videoUrl").filter(|v| truthy(v)));
    if key.is_empty() || video.is_empty() {
        return Err("재생 중인 영상이 없습니다.".into());
    }
    let file = file_for(app, &key, &model);
    let done_file = PathBuf::from(format!("{}.done", file.display()));
    if file.exists() && done_file.exists() {
        let lines = std::fs::read_to_string(&done_file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).map_or(0.0, |d| js_number(d.get("lines")));
        return Ok(result(&file, if lines.is_nan() { 0 } else { lines as usize }, true));
    }
    cancel(app);
    let run = Arc::new(Run { key, background, abort: Abort::default(), piece: Mutex::new(None), target: Mutex::new(None), reached: Mutex::new(None), done: Mutex::new(Spans::default()) });
    *state(app).current.lock() = Some(run.clone());
    let headers = request.get("headers").and_then(Value::as_object).cloned().unwrap_or_default();
    let duration = js_number(request.get("duration"));
    let start_at = js_number(request.get("startAt"));
    let mut work = Work {
        app,
        run: &run,
        id: request.get("id").map(|v| json!(js_number(Some(v)))).map(|v| if v.as_f64().is_some_and(f64::is_nan) { json!(0) } else { v }).unwrap_or(json!(0)),
        model: model_file(app, &model).unwrap().to_string_lossy().into_owned(),
        piece: MODELS.iter().find(|m| m.id == model).map_or(30, |m| m.piece),
        accel: accel(app).await,
        file: file.clone(),
        duration: if duration.is_nan() { 0.0 } else { duration },
        lines: Vec::new(),
        headers,
        dir: root(app).join("work"),
    };
    let outcome = work.all(&video, if start_at.is_nan() { 0.0 } else { start_at }).await;
    let _ = std::fs::remove_dir_all(&work.dir);
    {
        let mut current = state(app).current.lock();
        if current.as_ref().is_some_and(|c| Arc::ptr_eq(c, &run)) {
            *current = None;
        }
    }
    match outcome {
        Ok(()) => {
            let _ = std::fs::create_dir_all(file.parent().unwrap());
            std::fs::write(&file, vtt_of(&work.lines)).map_err(|e| e.to_string())?;
            std::fs::write(&done_file, json!({ "lines": work.lines.len(), "model": model, "at": crate::ipc::sites::now_ms() as u64 }).to_string()).map_err(|e| e.to_string())?;
            Ok(result(&file, work.lines.len(), true))
        }
        Err(error) => {
            // What was recognized before a stop stays (shown and saved); the run is not marked done.
            if !work.lines.is_empty() {
                let _ = std::fs::create_dir_all(file.parent().unwrap());
                let _ = std::fs::write(&file, vtt_of(&work.lines));
            }
            Err(error)
        }
    }
}

struct Work<'a> {
    app: &'a Arc<App>,
    run: &'a Run,
    id: Value,
    model: String,
    piece: u32,
    /// {devices, env} for WhisperService.kt: the ggml devices to try in order and the backends' environment.
    accel: Value,
    file: PathBuf,
    duration: f64,
    lines: Vec<Line>,
    headers: Map<String, Value>,
    dir: PathBuf,
}

impl Work<'_> {
    fn event(&self, value: Value) {
        let mut out = json!({ "kind": "run", "id": self.id });
        if let (Some(out), Value::Object(value)) = (out.as_object_mut(), value) {
            out.extend(value);
        }
        self.app.send("whisper:progress", &out);
    }

    /// The subtitle so far, written where the finished one goes (for the live translation).
    fn write_partial(&self) {
        let _ = std::fs::create_dir_all(self.file.parent().unwrap());
        let _ = std::fs::write(&self.file, vtt_of(&self.lines));
        self.event(json!({ "partial": self.file.to_string_lossy(), "count": self.lines.len() }));
    }

    async fn input(&self, video: &str) -> Result<Input, String> {
        match audio::source_of(video) {
            Source::File(path) => {
                if !Path::new(&path).exists() {
                    return Err("영상 파일을 찾지 못했습니다.".into());
                }
                Ok(Input::Path(path))
            }
            Source::Url(url) => {
                let list = audio::hls_playlist(self.app, &url, &self.headers, &self.run.abort).await.map_err(|e| self.read_error(e))?;
                match list {
                    None => Ok(Input::Url(url)),
                    // Without #EXTINF times the part cannot be picked: the whole audio is fetched once.
                    Some(list) if list.segments.iter().any(|s| s.duration <= 0.0) => {
                        let status = |done: usize, total: usize| self.event(json!({ "status": format!("영상 음성 받는 중 {}%", done * 100 / total.max(1)) }));
                        let _ = std::fs::create_dir_all(&self.dir);
                        let file = audio::write_segments(self.app, &list, 0..list.segments.len(), &self.headers, &self.dir, "audio", &status, &self.run.abort).await.map_err(|e| self.read_error(e))?;
                        Ok(Input::Path(file.to_string_lossy().into_owned()))
                    }
                    Some(list) => Ok(Input::Hls(list)),
                }
            }
        }
    }

    fn read_error(&self, error: String) -> String {
        if error == CANCELED || self.run.abort.is() { canceled() } else { format!("영상 음성을 읽지 못했습니다: {error}") }
    }

    /// From a little before where it is playing to the end, then what is left from the beginning; a jump moves it.
    async fn all(&mut self, video: &str, start_at: f64) -> Result<(), String> {
        let input = self.input(video).await?;
        let mut target = if start_at > 60.0 { (start_at - 5.0).max(0.0) } else { 0.0 };
        loop {
            let gap = {
                let done = self.run.done.lock();
                done.gap_from(target, self.duration).or_else(|| done.gap_from(0.0, self.duration))
            };
            let Some((start, to)) = gap else { break };
            let piece = Arc::new(Abort::default());
            *self.run.piece.lock() = Some(piece.clone());
            *self.run.reached.lock() = Some(start);
            if self.run.abort.is() {
                piece.abort();
            }
            let mut reached = start;
            let outcome = self.part(&input, start, to, &piece, &mut reached).await;
            *self.run.piece.lock() = None;
            match outcome {
                Ok(()) => {
                    // Read to its end: the part is done to there (to the end of the episode when it had none).
                    let end = if to > 0.0 { to } else { f64::INFINITY };
                    self.run.done.lock().add(reached, end);
                    target = end;
                }
                Err(error) => {
                    let jumped = self.run.target.lock().take();
                    match jumped {
                        Some(time) if !self.run.abort.is() && piece.is() => target = time,
                        _ => return Err(if self.run.abort.is() { canceled() } else { error }),
                    }
                }
            }
        }
        Ok(())
    }

    /// [start, to) (to 0: to the end) through WhisperService.kt: in one go for a file or an address it reads, two
    /// minutes of segments at a time for an HLS stream.
    async fn part(&mut self, input: &Input, start: f64, to: f64, piece: &Abort, reached: &mut f64) -> Result<(), String> {
        let mut recent = Vec::new();
        let (model, max_piece, accel) = (self.model.clone(), self.piece, self.accel.clone());
        let body = |source: Value, from: f64, to: f64, offset: Option<f64>, last: bool| {
            let mut body = json!({ "model": model, "piece": max_piece, "devices": accel["devices"], "env": accel["env"], "from": from, "to": to, "last": last });
            if let (Some(body), Value::Object(source)) = (body.as_object_mut(), source) {
                body.extend(source);
                if let Some(offset) = offset {
                    body.insert("offset".into(), json!(offset));
                }
            }
            body
        };
        match input {
            Input::Path(path) => {
                let request = body(json!({ "path": path }), start, to, None, true);
                self.job(request, piece, reached, &mut recent).await
            }
            Input::Url(url) => {
                let request = body(json!({ "url": url, "headers": self.headers }), start, to, None, true);
                self.job(request, piece, reached, &mut recent).await
            }
            Input::Hls(list) => {
                let segments = &list.segments;
                let end = if to > 0.0 { to } else { f64::INFINITY };
                let (mut cursor, mut window, mut first) = (start, 120.0, true);
                loop {
                    let Some(i0) = segments.iter().position(|s| s.start + s.duration > cursor + 0.01) else { return Ok(()) };
                    if segments[i0].start >= end {
                        return Ok(());
                    }
                    let limit = (cursor + window).min(end);
                    let mut i1 = i0 + 1;
                    while i1 < segments.len() && segments[i1].start < limit {
                        i1 += 1;
                    }
                    let last = i1 == segments.len() || segments[i1].start >= end;
                    if first {
                        self.event(json!({ "status": "영상 음성 받는 중" }));
                        first = false;
                    }
                    std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
                    let file = audio::write_segments(self.app, list, i0..i1, &self.headers, &self.dir, "piece", &|_, _| {}, piece).await.map_err(|e| self.read_error(e))?;
                    let request = body(json!({ "path": file.to_string_lossy() }), cursor, if last { to } else { 0.0 }, Some(segments[i0].start), last);
                    let before = *reached;
                    self.job(request, piece, reached, &mut recent).await?;
                    if last {
                        return Ok(());
                    }
                    // Nothing read in a window (too short to cut): a longer one next.
                    window = if *reached <= before + 1.0 { window + 120.0 } else { 120.0 };
                    cursor = *reached;
                }
            }
        }
    }

    /// One WhisperService.kt job, its lines and progress passed on as they come.
    async fn job(&mut self, request: Value, piece: &Abort, reached: &mut f64, recent: &mut Vec<String>) -> Result<(), String> {
        let bridge = &self.app.bridge;
        let started = bridge.call("/whisper/start", request).await;
        let Some(id) = started.as_ref().and_then(|s| s.get("id")).filter(|v| truthy(v)).cloned() else {
            return Err(started.and_then(|s| s.get("error").filter(|e| truthy(e)).map(crate::ipc::sites::js_text)).unwrap_or_else(|| "이 기기에서 Whisper를 시작하지 못했습니다.".into()));
        };
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(400)) => {}
                _ = piece.wait() => {}
            }
            if piece.is() {
                bridge.send("/whisper/cancel", json!({ "id": id }));
                return Err(canceled());
            }
            let Some(state) = bridge.call("/whisper/status", json!({ "id": id })).await else {
                return Err("Whisper 상태를 받지 못했습니다.".into());
            };
            let done = state.get("done").is_some_and(truthy);
            if !done && state.get("error").is_some_and(truthy) {
                return Err(crate::ipc::sites::js_text(&state["error"]));
            }
            let mut added = false;
            for line in state.get("lines").and_then(Value::as_array).into_iter().flatten() {
                let text = js_string(line.get(2)).trim().to_string();
                if keep_line(&text, recent) {
                    let line = Line { start: js_number(line.get(0)), end: js_number(line.get(1)), text };
                    self.event(json!({ "lines": [line.json()] }));
                    self.lines.push(line);
                    added = true;
                }
            }
            let at = js_number(state.get("reached"));
            if at.is_finite() && at > *reached {
                self.run.done.lock().add(*reached, at);
                *reached = at;
                *self.run.reached.lock() = Some(at);
                let length = self.run.done.lock().length(self.duration);
                self.event(json!({ "at": json_number(at), "done": json_number(length), "duration": json_number(self.duration) }));
                self.write_partial();
            } else if added {
                self.write_partial();
            }
            if let Some(message) = state.get("status").filter(|s| truthy(s)) {
                self.event(json!({ "status": message }));
            }
            if let Some(device) = state.get("device").and_then(Value::as_str) {
                *self.app.ipc.whisper.device.lock() = Some(device.to_string());
            }
            if done {
                return match state.get("error").filter(|e| truthy(e)).map(crate::ipc::sites::js_text) {
                    Some(error) if error == "canceled" => Err(canceled()),
                    Some(error) => Err(format!("Whisper 음성 인식에 실패했습니다: {error}")),
                    None => Ok(()),
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_spans() {
        let mut recent = Vec::new();
        assert!(keep_line("おはよう", &mut recent));
        assert!(!keep_line("おはよう", &mut recent));
        assert!(!keep_line("♪〜", &mut recent));
        assert!(!keep_line("(拍手)", &mut recent));
        assert!(!keep_line("ご視聴ありがとうございました", &mut recent));
        assert!(!keep_line("あああああ", &mut recent));
        assert!(keep_line("ああ", &mut recent));
        assert_eq!(vtt_stamp(3725.4567), "01:02:05.457");
        let vtt = vtt_of(&[Line { start: 5.0, end: 5.2, text: "b<i>".into() }, Line { start: 1.0, end: 2.0, text: "a&".into() }]);
        assert_eq!(vtt, "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\na&amp;\n\n00:00:05.000 --> 00:00:05.500\nb&lt;i&gt;\n");
        let mut spans = Spans::default();
        spans.add(100.0, 130.0);
        spans.add(130.02, 160.0);
        assert_eq!(spans.0, vec![(100.0, 160.0)]);
        assert!(spans.has(99.6) && !spans.has(160.0));
        assert_eq!(spans.gap_from(120.0, 0.0), Some((160.0, 0.0)));
        assert_eq!(spans.gap_from(0.0, 0.0), Some((0.0, 100.0)));
        spans.add(160.0, f64::INFINITY);
        assert_eq!(spans.gap_from(120.0, 0.0), None);
        assert_eq!(spans.length(1000.0), 900.0);
    }

    #[test]
    fn accel_devices() {
        assert_eq!(devices_of(&json!({ "hexagon": true, "hexagonDir": "/h", "opencl": true, "vulkan": true })), ["HTP0"]);
        assert!(devices_of(&json!({ "hexagon": true, "vulkan": true })).is_empty());
        assert!(devices_of(&Value::Null).is_empty());
        assert_eq!(device_label("HTP0"), "Snapdragon Hexagon NPU");
        assert_eq!(device_label("cpu"), "휴대폰 CPU");
        let ids = |list: Vec<Value>| list.iter().map(|a| js_string(a.get("id"))).collect::<Vec<_>>();
        assert_eq!(ids(accel_list(&["HTP0"], &[], "m.bin")), ["auto", "npu", "cpu"]);
        assert!(accel_list(&[], &[], "m.bin").is_empty());
        assert_eq!(accel_list(&["HTP0"], &["HTP0:m.bin".into()], "m.bin")[1]["failed"], json!(true));
        let cards = accel_list(&["HTP0"], &[], "m.bin").iter().map(|a| format!("{}/{}", js_string(a.get("label")), js_string(a.get("sub")))).collect::<Vec<_>>();
        assert_eq!(cards, ["자동/NPU → CPU", "Hexagon NPU/Snapdragon", "CPU만/기본 모드"]);
    }

    #[test]
    fn models_and_sha256() {
        assert_eq!(MODELS.map(|m| m.id), ["base", "kotoba-v2.2-q8", "kotoba-v2.2-q5"]);
        assert!(MODELS.iter().any(|m| m.id == DEFAULT_MODEL));
        assert!(MODELS.iter().all(|m| m.sha256.len() == 64 && m.repo.ends_with('/') && (5..=30).contains(&m.piece)));
        let file = std::env::temp_dir().join(format!("lilac-whisper-sha-{}.bin", std::process::id()));
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(sha256_of(&file).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let _ = std::fs::remove_file(&file);
    }
}
