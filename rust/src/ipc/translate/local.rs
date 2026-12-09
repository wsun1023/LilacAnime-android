//! local-ai.cjs' model list and its management on Android (설정 > 로컬 AI): the presets and the GGUF files added by
//! hand, downloads from Hugging Face (kept in `<file>.part` and resumed), and the Snapdragon runtime's probe. Running
//! the model is llama.rs'.

use super::target;
use crate::ipc::subsync::Abort;
use crate::ipc::{js_string, json_number, truthy, Answer};
use crate::server::App;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;

#[derive(Default)]
pub struct State {
    /// model id -> (done, total, stop switch)
    downloads: Mutex<HashMap<String, (f64, f64, Arc<Abort>)>>,
    probe: tokio::sync::OnceCell<Value>,
}

/// MODELS, best first; `ram` and `legacy` where local-ai.cjs has them.
pub fn preset_list() -> Vec<Map<String, Value>> {
    presets()
}

fn presets() -> Vec<Map<String, Value>> {
    let model = |id: &str, label: &str, note: &str, repo: &str, file: &str, size: i64, ram: Option<i64>, legacy: bool| {
        let mut m = Map::new();
        for (k, v) in [("id", id), ("label", label), ("note", note), ("repo", repo), ("file", file)] {
            m.insert(k.into(), json!(v));
        }
        m.insert("size".into(), json!(size));
        if let Some(ram) = ram {
            m.insert("ram".into(), json!(ram));
        }
        if legacy {
            m.insert("legacy".into(), json!(true));
        }
        m
    };
    vec![
        model("gemma-4-e4b", "Gemma 4 E4B", "기본 · 5.2GB · 가장 정확하고 빠름", "google/gemma-4-E4B-it-qat-q4_0-gguf", "gemma-4-E4B_q4_0-it.gguf", 5_150_000_000, None, false),
        model("aya-expanse-8b", "Aya Expanse 8B", "5.1GB · 정확함 · 형/누나를 잘 맞춤 · 그래픽카드 메모리 6GB 이상이면 빠름", "bartowski/aya-expanse-8b-GGUF", "aya-expanse-8b-Q4_K_M.gguf", 5_057_000_000, None, false),
        model("hy-mt2-7b", "Hy-MT2 7B", "4.6GB · 목록에서 빠짐 · 형/누나를 자주 틀림", "tencent/Hy-MT2-7B-GGUF", "Hy-MT2-7B-Q4_K_M.gguf", 4_620_000_000, None, true),
        model("gemma-4-26b-a4b", "Gemma 4 26B-A4B", "14.4GB · 목록에서 빠짐 · E4B보다 느리고 형/누나를 틀림", "google/gemma-4-26B-A4B-it-qat-q4_0-gguf", "gemma-4-26B_q4_0-it.gguf", 14_440_000_000, Some(24), true),
        model("ja-ko-vn-7b", "ja-ko-vn 7B", "4.6GB · 목록에서 빠짐 · 이름을 자주 틀림", "hell0ks/ja-ko-vn-7b-v1-gguf", "model-Q4_K_M.gguf", 4_630_000_000, None, true),
        model("hy-mt2-30b-a3b", "Hy-MT2 30B-A3B", "18GB · 목록에서 빠짐 · 존댓말이 섞임", "tencent/Hy-MT2-30B-A3B-GGUF", "Hy-MT2-30B-A3B-Q4_K_M.gguf", 18_240_000_000, Some(24), true),
        model("gemma-4-e2b", "Gemma 4 E2B", "3.4GB · 가볍고 빠름 · 가끔 뜻을 틀림", "google/gemma-4-E2B-it-qat-q4_0-gguf", "gemma-4-E2B_q4_0-it.gguf", 3_350_000_000, None, false),
        model("hy-mt2-1.8b", "Hy-MT2 1.8B", "1.1GB · 가장 가볍고 빠름 · 존댓말이 섞이고 자주 틀림", "tencent/Hy-MT2-1.8B-GGUF", "Hy-MT2-1.8B-Q4_K_M.gguf", 1_133_000_000, None, false),
        model("hy-mt-7b", "HY-MT1.5 7B", "이전 버전 · Gemma 4 E4B를 권장", "tencent/HY-MT1.5-7B-GGUF", "HY-MT1.5-7B-Q4_K_M.gguf", 4_620_000_000, None, true),
        model("hy-mt-1.8b", "HY-MT1.5 1.8B", "이전 버전 · Hy-MT2 1.8B를 권장", "tencent/HY-MT1.5-1.8B-GGUF", "HY-MT1.5-1.8B-Q4_K_M.gguf", 1_133_000_000, None, true),
    ]
}

/// Android's order and notes (androidModelView): its four models first.
fn android_presets() -> Vec<Map<String, Value>> {
    const FIRST: [&str; 4] = ["gemma-4-e4b", "gemma-4-e2b", "hy-mt2-1.8b", "aya-expanse-8b"];
    let all = presets();
    let id = |m: &Map<String, Value>| m["id"].as_str().unwrap_or("").to_string();
    let mut list: Vec<Map<String, Value>> = FIRST.iter().filter_map(|first| all.iter().find(|m| id(m) == *first).cloned()).collect();
    list.extend(all.iter().filter(|m| !FIRST.contains(&id(m).as_str())).cloned());
    for m in &mut list {
        let (note, ram) = match id(m).as_str() {
            "gemma-4-e4b" => ("기본 · 5.2GB · 최고 정확도 · NPU/GPU 가속 (12GB+ 램 권장)", Some(10)),
            "gemma-4-e2b" => ("3.4GB · 빠르고 가벼움 · NPU/GPU 가속 (8GB+ 램 권장)", None),
            "hy-mt2-1.8b" => ("1.1GB · 가장 가볍고 빠름 · 모바일 고속 번역", None),
            "aya-expanse-8b" => ("5.1GB · 정확함 · 형/누나 호칭 우수 · 12GB+ 램 권장", Some(10)),
            _ => continue,
        };
        m.insert("note".into(), json!(note));
        if let Some(ram) = ram {
            m.insert("ram".into(), json!(ram));
        }
    }
    list
}

fn root(app: &App) -> PathBuf {
    app.config.user_data.join("local-ai")
}

pub fn path_of(app: &App, model: &Value) -> PathBuf {
    model_path(app, &model.as_object().cloned().unwrap_or_default())
}

/// modelPath: an added file where it is, a preset under local-ai/models (its name made safe).
fn model_path(app: &App, model: &Map<String, Value>) -> PathBuf {
    if let Some(path) = model.get("path").filter(|v| truthy(v)) {
        return PathBuf::from(js_string(Some(path)));
    }
    let file: String = js_string(model.get("file")).chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
    root(app).join("models").join(file)
}

fn part_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// added.json: the files still there (anything unreadable is none).
fn added(app: &App) -> Vec<Map<String, Value>> {
    let Some(Value::Array(items)) = read_json(&root(app).join("added.json")) else { return Vec::new() };
    let mut list = Vec::new();
    for item in items {
        let Value::Object(item) = item else { return Vec::new() };
        if item.get("path").and_then(Value::as_str).is_some_and(|p| Path::new(p).exists()) {
            list.push(item);
        }
    }
    list
}

fn write_added(app: &App, list: &[Map<String, Value>]) -> Result<(), String> {
    std::fs::write(root(app).join("added.json"), Value::Array(list.iter().cloned().map(Value::Object).collect()).to_string()).map_err(|e| e.to_string())
}

/// os.totalmem() in GB, rounded.
fn memory() -> f64 {
    (total_memory() / 1_073_741_824.0).round()
}

#[cfg(windows)]
pub fn total_memory() -> f64 {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        load: u32,
        total_phys: u64,
        rest: [u64; 6],
    }
    extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, load: 0, total_phys: 0, rest: [0; 6] };
    // SAFETY: the buffer is the size the call is told.
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        status.total_phys as f64
    } else {
        0.0
    }
}

#[cfg(not(windows))]
pub fn total_memory() -> f64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| text.lines().find(|l| l.starts_with("MemTotal:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok()))
        .map_or(0.0, |kb| kb * 1024.0)
}

/// models(): every model the settings list, with whether it is on disk, its download, where it last ran.
pub fn models(app: &App) -> Vec<Value> {
    let ran = match read_json(&root(app).join("runs.json")) {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    let downloads = app.ipc.translate.local.downloads.lock().iter().map(|(k, v)| (k.clone(), (v.0, v.1))).collect::<HashMap<_, _>>();
    let memory = memory();
    let mut list = android_presets();
    for item in added(app) {
        let path = js_string(item.get("path"));
        let mut m = Map::new();
        m.insert("id".into(), json!(format!("file:{path}")));
        m.insert("label".into(), json!(Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()));
        m.insert("note".into(), json!("직접 추가한 파일"));
        m.insert("path".into(), json!(path));
        if let Some(size) = item.get("size") {
            m.insert("size".into(), size.clone());
        }
        for (key, default) in [("inputMode", "auto"), ("sourceLanguage", "auto"), ("customPrompt", "")] {
            m.insert(key.into(), item.get(key).filter(|v| truthy(v)).cloned().unwrap_or(json!(default)));
        }
        list.push(m);
    }
    list.into_iter()
        .filter_map(|mut m| {
            let id = js_string(m.get("id"));
            let path = model_path(app, &m);
            let installed = path.exists();
            let has_path = m.get("path").is_some_and(truthy);
            m.insert("installed".into(), json!(installed));
            m.insert("downloading".into(), downloads.get(&id).map_or(Value::Null, |(done, total)| json!({ "done": json_number(*done), "total": json_number(*total) })));
            let partial = if !has_path && !downloads.contains_key(&id) { std::fs::metadata(part_of(&path)).map_or(0, |m| m.len()) } else { 0 };
            m.insert("partial".into(), json!(partial));
            let run = ran.get(&path.to_string_lossy().to_string()).filter(|v| truthy(v)).cloned().unwrap_or(Value::Null);
            let only = run.get("languageTemplate").is_some_and(truthy);
            m.insert("run".into(), run);
            if let Some(ram) = m.get("ram").filter(|v| truthy(v)).and_then(Value::as_f64) {
                m.insert("memory".into(), json_number(memory));
                m.insert("lowMemory".into(), json!(memory < ram));
            }
            m.insert("translationOnly".into(), json!(only));
            (!m.get("legacy").is_some_and(truthy) || installed).then_some(Value::Object(m))
        })
        .collect()
}

/// The picked model, or the first one on disk when the picked one is not.
pub fn installed_model(app: &App, id: &str) -> String {
    let list = models(app);
    let on_disk = |m: &&Value| m["installed"] == json!(true);
    if list.iter().filter(on_disk).any(|m| m["id"] == json!(id)) {
        return id.to_string();
    }
    list.iter().find(on_disk).map(|m| js_string(m.get("id"))).unwrap_or_else(|| id.to_string())
}

pub fn add_file(app: &App, file: &str) -> Result<String, String> {
    if !file.to_ascii_lowercase().ends_with(".gguf") || !Path::new(file).exists() {
        return Err("GGUF 파일을 골라 주세요.".into());
    }
    let saved = added(app);
    let previous = saved.iter().find(|item| item.get("path").and_then(Value::as_str) == Some(file)).cloned();
    let mut list: Vec<_> = saved.into_iter().filter(|item| item.get("path").and_then(Value::as_str) != Some(file)).collect();
    let mut item = previous.unwrap_or_default();
    item.insert("path".into(), json!(file));
    item.insert("size".into(), json!(std::fs::metadata(file).map_or(0, |m| m.len())));
    list.push(item);
    std::fs::create_dir_all(root(app)).map_err(|e| e.to_string())?;
    write_added(app, &list)?;
    Ok(format!("file:{file}"))
}

pub fn set_model_options(app: &App, id: &str, options: Option<&Value>) -> Result<(), String> {
    let mut list = added(app);
    let Some(index) = list.iter().position(|item| format!("file:{}", js_string(item.get("path"))) == id) else {
        return Err("직접 추가한 모델을 선택해 주세요.".into());
    };
    let options = match options {
        None => Value::Object(Map::new()),
        Some(Value::Null) => return Err("Cannot read properties of null (reading 'inputMode')".into()),
        Some(v) => v.clone(),
    };
    let input = options.get("inputMode").and_then(Value::as_str).filter(|v| ["auto", "chat", "translation"].contains(v));
    let Some(input) = input else { return Err("올바른 입력 형식을 선택해 주세요.".into()) };
    let source = options.get("sourceLanguage").and_then(Value::as_str).filter(|v| ["auto", "ja", "en", "zh", "ko"].contains(v));
    let Some(source) = source else { return Err("올바른 원문 언어를 선택해 주세요.".into()) };
    let prompt = options.get("customPrompt").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
    if prompt.encode_utf16().count() > 8000 || !prompt.is_empty() && !prompt.contains("{text}") {
        return Err("프롬프트에는 원문이 들어갈 {text}를 넣어 주세요.".into());
    }
    if !prompt.is_empty() && input == "auto" && models(app).iter().find(|m| m["id"] == json!(id)).is_some_and(|m| m["translationOnly"] == json!(true)) {
        return Err("이 모델은 번역 전용이라 프롬프트를 지시로 따르지 않고 원문과 함께 번역해 버립니다. 프롬프트를 비워 주세요.".into());
    }
    let item = &mut list[index];
    item.insert("inputMode".into(), json!(input));
    item.insert("sourceLanguage".into(), json!(source));
    item.insert("customPrompt".into(), json!(prompt));
    write_added(app, &list)
}

/// removeModel: an added file leaves the list (it stays where it is); a preset's file and its part are deleted, after
/// its llama.cpp stops if it runs that model.
pub async fn remove_model(app: &App, id: &str) {
    let Some(model) = models(app).into_iter().find(|m| m["id"] == json!(id)) else { return };
    let model = model.as_object().cloned().unwrap_or_default();
    if model.get("path").is_some_and(truthy) {
        let path = js_string(model.get("path"));
        let list: Vec<_> = added(app).into_iter().filter(|item| item.get("path").and_then(Value::as_str) != Some(path.as_str())).collect();
        let _ = write_added(app, &list);
        return;
    }
    let path = model_path(app, &model);
    super::llama::release(app, &path);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(part_of(&path));
}

/// installModel: the preset from Hugging Face, progress as it comes (done, total).
pub async fn install_model(app: &App, id: &str, progress: &(dyn Fn(f64, f64) + Sync)) -> Result<(), String> {
    let Some(model) = presets().into_iter().find(|m| m["id"] == json!(id)) else { return Err("모델을 찾지 못했습니다.".into()) };
    let size = model["size"].as_f64().unwrap_or(0.0);
    let abort = Arc::new(Abort::default());
    {
        let mut downloads = app.ipc.translate.local.downloads.lock();
        if downloads.contains_key(id) {
            return Err("이미 받는 중입니다.".into());
        }
        downloads.insert(id.to_string(), (0.0, size, abort.clone()));
    }
    let url = format!("https://huggingface.co/{}/resolve/main/{}?download=true", js_string(model.get("repo")), crate::files::encode_component(&js_string(model.get("file"))));
    let report = |done: f64, total: f64| {
        let total = if total != 0.0 { total } else { size };
        if let Some(entry) = app.ipc.translate.local.downloads.lock().get_mut(id) {
            entry.0 = done;
            entry.1 = total;
        }
        progress(done, total);
    };
    let target = model_path(app, &model);
    let result = tokio::select! {
        result = download(app, &url, &target, &report) => result,
        _ = abort.wait() => Err(String::new()),
    };
    app.ipc.translate.local.downloads.lock().remove(id);
    if abort.is() && result.is_err() {
        return Err("받기를 멈췄습니다. 다시 받으면 이어서 받습니다.".into());
    }
    result
}

pub fn cancel_install(app: &App, id: &str) {
    if let Some(entry) = app.ipc.translate.local.downloads.lock().get(id) {
        entry.2.abort();
    }
}

/// download(): into `<target>.part` first, going on from what an earlier try left (a Range request); a 416 starts over.
async fn download(app: &App, url: &str, target: &Path, progress: &(dyn Fn(f64, f64) + Sync)) -> Result<(), String> {
    let partial = part_of(target);
    loop {
        let mut have = std::fs::metadata(&partial).map_or(0, |m| m.len());
        let mut request = app.web.get(target_url(url)).header("User-Agent", "LilacAnime-Desktop");
        if have > 0 {
            request = request.header("Range", format!("bytes={have}-"));
        }
        let mut response = request.send().await.map_err(|_| "fetch failed".to_string())?;
        let status = response.status().as_u16();
        if have > 0 && status == 416 {
            let _ = std::fs::remove_file(&partial);
            continue;
        }
        if !response.status().is_success() {
            return Err(format!("다운로드 HTTP {status}"));
        }
        if status != 206 {
            have = 0;
        }
        let length = response.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(0.0);
        let total = length + have as f64;
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let mut out = tokio::fs::OpenOptions::new().create(true).write(true).append(have > 0).truncate(have == 0).open(&partial).await.map_err(|e| e.to_string())?;
        let mut done = have as f64;
        let mut last: Option<Instant> = None;
        while let Some(chunk) = response.chunk().await.map_err(|_| "terminated".to_string())? {
            out.write_all(&chunk).await.map_err(|e| e.to_string())?;
            done += chunk.len() as f64;
            if last.is_none_or(|t| t.elapsed() > Duration::from_millis(500)) {
                last = Some(Instant::now());
                progress(done, total);
            }
        }
        out.flush().await.map_err(|e| e.to_string())?;
        drop(out);
        if total > have as f64 && done != total {
            return Err(format!("다운로드가 중간에 끊겼습니다 ({}%). 다시 받으면 이어서 받습니다.", crate::ipc::subsync::align::js_round(done / total * 100.0)));
        }
        std::fs::rename(&partial, target).map_err(|e| e.to_string())?;
        progress(done, if total != 0.0 { total } else { done });
        return Ok(());
    }
}

fn target_url(url: &str) -> String {
    target(url)
}

/// The hardware probe if it has been asked already.
pub fn probed(app: &App) -> Option<Value> {
    app.ipc.translate.local.probe.get().cloned()
}

/// The hardware probe (asked once; a failed one is kept as unsupported).
pub async fn probe(app: &App) -> Value {
    app.ipc
        .translate
        .local
        .probe
        .get_or_init(|| async {
            match app.bridge.post("/localai/probe", json!({}), Duration::from_secs(15)).await {
                Ok(hw) => hw,
                Err(error) => json!({ "supported": false, "hexagon": false, "opencl": false, "vulkan": false, "snapdragon": false, "exynos": false, "error": error }),
            }
        })
        .await
        .clone()
}

fn runtime_label(hw: &Value) -> String {
    if !hw.get("supported").is_some_and(truthy) {
        return "64비트(arm64-v8a) 기기 필요".into();
    }
    let is_exynos = hw.get("exynos").is_some_and(truthy);
    let is_snapdragon = hw.get("snapdragon").is_some_and(truthy);
    let mut parts = Vec::new();
    if hw.get("hexagon").is_some_and(truthy) {
        parts.push("Hexagon NPU");
    }
    if hw.get("opencl").is_some_and(truthy) {
        parts.push("Adreno GPU(OpenCL)");
    }
    if hw.get("vulkan").is_some_and(truthy) {
        parts.push(if is_exynos { "GPU(Vulkan)" } else { "Vulkan GPU" });
    }
    if parts.is_empty() {
        parts.push("ARM64 CPU");
    }
    let prefix = if is_snapdragon {
        "Snapdragon "
    } else if is_exynos {
        "Exynos "
    } else {
        ""
    };
    let soc = hw.get("socModel").filter(|v| truthy(v)).map(|v| format!(" · {}", js_string(Some(v)))).unwrap_or_default();
    format!("{prefix}{}{soc} (내장)", parts.join(" + "))
}

// --- 가속 방식 (Android) ----------------------------------------------------------------------------------------------

/// The 가속 방식 choices this phone has, as the probe found them: auto, then each device llama.cpp can use here, then the
/// CPU. A choice the phone does not have is never offered. Each is (id, title, the line under it on its card).
pub fn accel_choices(hw: &Value) -> Vec<(&'static str, String, String)> {
    let on = |key: &str| hw.get(key).is_some_and(truthy);
    let gpu = if on("opencl") {
        Some(("Adreno GPU", "OpenCL"))
    } else if on("vulkan") {
        Some((if on("exynos") { "Exynos GPU" } else { "GPU" }, "Vulkan"))
    } else {
        None
    };
    let mut order = Vec::new();
    if on("hexagon") {
        order.push("NPU");
    }
    if gpu.is_some() {
        order.push("GPU");
    }
    order.push("CPU");
    let mut list = vec![("auto", "자동".to_string(), order.join(" → "))];
    if on("hexagon") {
        list.push(("npu", "Hexagon NPU".to_string(), "Snapdragon".to_string()));
    }
    if let Some((title, api)) = gpu {
        list.push(("gpu", title.to_string(), api.to_string()));
    }
    list.push(("cpu", "CPU만".to_string(), "기본 모드".to_string()));
    list
}

fn accel_file(app: &App) -> PathBuf {
    root(app).join("accel.json")
}

/// The saved 가속 방식; auto when none is saved or the phone does not have it.
pub fn accel_setting(app: &App, hw: &Value) -> String {
    let saved = read_json(&accel_file(app)).and_then(|v| v.get("accel").and_then(Value::as_str).map(String::from)).unwrap_or_else(|| "auto".into());
    if accel_choices(hw).iter().any(|(id, ..)| *id == saved) {
        saved
    } else {
        "auto".into()
    }
}

pub async fn set_accel(app: &App, id: &str) -> Answer {
    let hw = probe(app).await;
    if !accel_choices(&hw).iter().any(|(accel, ..)| *accel == id) {
        return Err("이 기기에서 쓸 수 없는 가속 방식입니다.".into());
    }
    let _ = std::fs::create_dir_all(root(app));
    std::fs::write(accel_file(app), json!({ "accel": id }).to_string()).map_err(|e| e.to_string())?;
    Ok(runtime_status(app).await)
}

pub async fn runtime_status(app: &App) -> Value {
    let hw = probe(app).await;
    let label = runtime_label(&hw);
    let supported = hw.get("supported").is_some_and(truthy);
    let kind = if hw.get("exynos").is_some_and(truthy) {
        "exynos"
    } else if hw.get("snapdragon").is_some_and(truthy) {
        "snapdragon"
    } else if hw.get("vulkan").is_some_and(truthy) {
        "vulkan"
    } else {
        "android"
    };
    json!({
        "best": { "kind": kind, "label": label, "installed": supported },
        "installed": if supported { json!([label]) } else { json!([]) },
        "installing": null,
        "size": 0,
        "android": true,
        "accel": accel_setting(app, &hw),
        "accels": accel_choices(&hw).into_iter().map(|(id, title, sub)| json!({ "id": id, "label": title, "sub": sub })).collect::<Vec<_>>(),
        "hardware": hw,
    })
}

pub async fn install_runtimes(app: &App) -> Answer {
    let status = runtime_status(app).await;
    if status["best"]["installed"] != json!(true) {
        return Err("로컬 AI는 64비트(arm64-v8a) 안드로이드 기기에서만 사용할 수 있습니다.".into());
    }
    Ok(status)
}


#[cfg(test)]
mod tests {
    use super::accel_choices;
    use serde_json::json;

    #[test]
    fn accel_choices_are_what_the_phone_has() {
        let ids = |hw| accel_choices(&hw).into_iter().map(|(id, ..)| id).collect::<Vec<_>>();
        let card = |hw, i: usize| {
            let (_, title, sub) = accel_choices(&hw).swap_remove(i);
            format!("{title}/{sub}")
        };
        let snapdragon = json!({ "hexagon": true, "opencl": true, "vulkan": true, "snapdragon": true });
        assert_eq!(ids(snapdragon.clone()), ["auto", "npu", "gpu", "cpu"]);
        assert_eq!(card(snapdragon.clone(), 0), "자동/NPU → GPU → CPU");
        assert_eq!(card(snapdragon.clone(), 1), "Hexagon NPU/Snapdragon");
        assert_eq!(card(snapdragon.clone(), 2), "Adreno GPU/OpenCL");
        assert_eq!(card(snapdragon, 3), "CPU만/기본 모드");
        let exynos = json!({ "hexagon": false, "opencl": false, "vulkan": true, "exynos": true });
        assert_eq!(ids(exynos.clone()), ["auto", "gpu", "cpu"]);
        assert_eq!(card(exynos.clone(), 0), "자동/GPU → CPU");
        assert_eq!(card(exynos, 1), "Exynos GPU/Vulkan");
        assert_eq!(ids(json!({})), ["auto", "cpu"]);
    }
}
