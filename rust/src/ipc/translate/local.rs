//! local-ai.cjs' model list and its management on Android (설정 > 로컬 AI): the presets and the model files added by
//! hand (GGUF for llama.cpp, .litertlm for LiteRT-LM: a model's `engine`), downloads from Hugging Face (kept in
//! `<file>.part`, resumed, checked against the preset's SHA-256), and the phone's probe. Running the model is llama.rs'.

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

/// LiteRT-LM's models (litert-community, Apache-2.0): (id, label, note, repo, file, size, ram, SHA-256, the phones that
/// see it: "" every one, "npu" one that compiles NPU models itself (Snapdragon with LiteRT's Qualcomm dispatch,
/// MediaTek with NeuroPilot), "tensor-G5" / "tensor-G6" that Google Tensor).
type LitertPreset = (&'static str, &'static str, &'static str, &'static str, &'static str, i64, Option<i64>, &'static str, &'static str);
const LITERT: [LitertPreset; 5] = [
    ("gemma-4-e4b-litert", "Gemma 4 E4B (LiteRT-LM)", "3.7GB · E4B와 같은 모델 · GPU 가속 · 더 작고 메모리를 덜 씀 (12GB+ 램 권장)", "litert-community/gemma-4-E4B-it-litert-lm", "gemma-4-E4B-it.litertlm", 3_659_530_240, Some(10), "0b2a8980ce155fd97673d8e820b4d29d9c7d99b8fa6806f425d969b145bd52e0", ""),
    ("gemma-4-e2b-litert", "Gemma 4 E2B (LiteRT-LM)", "2.6GB · E2B와 같은 모델 · GPU 가속 · 가볍고 빠름 (8GB+ 램 권장)", "litert-community/gemma-4-E2B-it-litert-lm", "gemma-4-E2B-it.litertlm", 2_588_147_712, None, "181938105e0eefd105961417e8da75903eacda102c4fce9ce90f50b97139a63c", ""),
    ("gemma-4-e2b-litert-npu", "Gemma 4 E2B NPU (LiteRT-LM)", "2.6GB · Snapdragon·MediaTek NPU용 · 처음 한 번 기기에서 컴파일 · Snapdragon은 NPU 런타임 필요 (시험 기능)", "litert-community/gemma-4-E2B-it-litert-lm", "gemma-4-E2B-it_NPU_Uncompiled.litertlm", 2_614_578_293, None, "b4f86de05f54bda24e8633ef20375b81b3fcc5dace7c6ac9f4269644267ca4aa", "npu"),
    ("gemma-4-e2b-litert-tensor-g5", "Gemma 4 E2B Tensor G5 (LiteRT-LM)", "3.2GB · Google Tensor G5 NPU 전용 · 미리 컴파일돼 바로 실행 (시험 기능)", "litert-community/gemma-4-E2B-it-litert-lm", "gemma-4-E2B-it_Google_Tensor_G5.litertlm", 3_206_299_658, None, "72d056066f34362adcecf6b76995de67ad899f6f33dfe9079593c1acd2984191", "tensor-G5"),
    ("gemma-4-e2b-litert-tensor-g6", "Gemma 4 E2B Tensor G6 (LiteRT-LM)", "3.5GB · Google Tensor G6 NPU 전용 · 미리 컴파일돼 바로 실행 (시험 기능)", "litert-community/gemma-4-E2B-it-litert-lm", "gemma-4-E2B-it_Google_Tensor_G6.litertlm", 3_453_960_202, None, "d6cbe8d625f4965a8c32565f65ae774d19598d0d967a4c2101a7e04988daaf58", "tensor-G6"),
];

/// The engine a model runs on: "litert" for a .litertlm file, "llama" (llama.cpp) for the rest.
pub fn engine_of(model: &Value) -> &'static str {
    let name = model.get("path").filter(|v| truthy(v)).or_else(|| model.get("file")).and_then(Value::as_str).unwrap_or("");
    if model.get("engine").and_then(Value::as_str) == Some("litert") || name.to_ascii_lowercase().ends_with(".litertlm") {
        "litert"
    } else {
        "llama"
    }
}

fn model_name(model: &Value) -> String {
    format!("{} {}", js_string(model.get("id")), model.get("path").filter(|v| truthy(v)).or_else(|| model.get("file")).map(|v| js_string(Some(v))).unwrap_or_default())
}

/// A model built for an NPU (LiteRT-LM's NPU backend), not the GPU/CPU one.
pub fn npu_model(model: &Value) -> bool {
    static NPU: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)npu|qualcomm|_(?:sm|qcs)\d{4}|exynos|samsung|_e9\d{3}\b|s5e\d{4}|mediatek|_mt\d{4}|google_tensor|tensor[-_ ]?g\d").unwrap());
    engine_of(model) == "litert" && NPU.is_match(&model_name(model))
}

/// The NPU vendor a model was compiled ahead for ("qualcomm", "samsung", "mediatek", "google"); none for one the phone
/// compiles itself (NPU_Uncompiled), which any NPU here can take.
pub fn npu_vendor_of_model(model: &Value) -> Option<&'static str> {
    static VENDORS: std::sync::LazyLock<[(regex::Regex, &str); 4]> = std::sync::LazyLock::new(|| {
        let re = |p: &str| regex::Regex::new(p).unwrap();
        [(re(r"(?i)qualcomm|_(?:sm|qcs)\d{4}"), "qualcomm"), (re(r"(?i)exynos|samsung|_e9\d{3}\b|s5e\d{4}"), "samsung"), (re(r"(?i)mediatek|_mt\d{4}"), "mediatek"), (re(r"(?i)google_tensor|tensor[-_ ]?g\d"), "google")]
    });
    let name = model_name(model);
    VENDORS.iter().find(|(re, _)| re.is_match(&name)).map(|(_, vendor)| *vendor)
}

/// The chip a model was compiled ahead for, as the phone names its own (hw's qualcommSoc / exynosSoc / mediatekSoc /
/// tensorSoc): "SM8750", "QCS8275", "E9955", "MT6989", "G5". None for one with no chip in its name.
pub fn npu_soc_of_model(model: &Value) -> Option<String> {
    static SOC: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)_((?:sm|qcs|sdm)\d{3,4})|_(e9\d{3})\b|s5e(\d{4})|_(mt\d{4})|tensor[-_ ]?(g\d)").unwrap()
    });
    let name = model_name(model);
    let caps = SOC.captures(&name)?;
    let code = caps.iter().skip(1).flatten().next()?.as_str().to_ascii_uppercase();
    Some(if caps.get(3).is_some() { format!("E{code}") } else { code })
}

/// This phone's own chip for a vendor's NPU, from the probe ("" when it could not tell).
pub fn device_soc(hw: &Value, vendor: &str) -> String {
    let key = match vendor { "qualcomm" => "qualcommSoc", "samsung" => "exynosSoc", "mediatek" => "mediatekSoc", _ => "tensorSoc" };
    hw.get(key).and_then(Value::as_str).unwrap_or("").to_ascii_uppercase()
}

/// The LiteRT-LM presets this phone can run (LITERT's last field), from the probe.
fn preset_gates(hw: &Value) -> Vec<String> {
    let on = |key: &str| hw.get(key).is_some_and(truthy);
    let mut gates = Vec::new();
    if on("litert") && (on("snapdragon") && on("qualcommDispatch") || on("mediatekNpu")) {
        gates.push("npu".to_string());
    }
    if on("googleTensorNpu") {
        gates.push(format!("tensor-{}", js_string(hw.get("tensorSoc")).to_ascii_uppercase()));
    }
    gates
}

/// Android's order and notes (androidModelView): its four models first, then LiteRT-LM's (an NPU one only on a phone
/// that can run it, see preset_gates; all of them when `gates` is None).
fn android_presets(gates: Option<&[String]>) -> Vec<Map<String, Value>> {
    const FIRST: [&str; 6] = ["gemma-4-e4b", "gemma-4-e2b", "hy-mt2-1.8b", "aya-expanse-8b", "gemma-4-e4b-litert", "gemma-4-e2b-litert"];
    let mut all = presets();
    for (id, label, note, repo, file, size, ram, sha256, gate) in LITERT {
        if !gate.is_empty() && gates.is_some_and(|gates| !gates.iter().any(|g| g.eq_ignore_ascii_case(gate))) {
            continue;
        }
        let mut m = Map::new();
        for (k, v) in [("id", id), ("label", label), ("note", note), ("repo", repo), ("file", file), ("engine", "litert"), ("sha256", sha256)] {
            m.insert(k.into(), json!(v));
        }
        m.insert("size".into(), json!(size));
        if let Some(ram) = ram {
            m.insert("ram".into(), json!(ram));
        }
        all.push(m);
    }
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

pub(crate) fn part_of(path: &Path) -> PathBuf {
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
    crate::files::write_atomic(&root(app).join("added.json"), Value::Array(list.iter().cloned().map(Value::Object).collect()).to_string()).map_err(|e| e.to_string())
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
    let gates = probed(app).map(|hw| preset_gates(&hw)).unwrap_or_default();
    let mut list = android_presets(Some(&gates));
    list.extend(found_presets(app, &list));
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
            let engine = engine_of(&Value::Object(m.clone()));
            m.insert("engine".into(), json!(engine));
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

/// The engines 로컬 AI 실행 환경 offers: llama.cpp (GGUF) and LiteRT-LM (.litertlm).
pub const ENGINES: [&str; 2] = ["llama", "litert"];

/// The model 로컬 AI 모델 shows for an engine when none of its own is on disk.
fn default_model(engine: &str) -> &'static str {
    if engine == "litert" { "gemma-4-e4b-litert" } else { "gemma-4-e4b" }
}

/// The picked model when it is on disk and runs on the picked engine; else the engine's first model on disk, else its
/// default (not downloaded yet: 설정 asks for it).
pub fn installed_model(app: &App, id: &str, engine: &str) -> String {
    let list: Vec<Value> = models(app).into_iter().filter(|m| m.get("engine").and_then(Value::as_str).unwrap_or("llama") == engine).collect();
    let on_disk = |m: &&Value| m["installed"] == json!(true);
    if list.iter().filter(on_disk).any(|m| m["id"] == json!(id)) {
        return id.to_string();
    }
    if let Some(first) = list.iter().find(on_disk) {
        return js_string(first.get("id"));
    }
    if list.iter().any(|m| m["id"] == json!(id)) {
        return id.to_string();
    }
    default_model(engine).to_string()
}

/// The engine a model id runs on (llama.cpp when the id is not listed).
pub fn engine_of_id(app: &App, id: &str) -> &'static str {
    models(app).iter().find(|m| m["id"] == json!(id)).map_or(if id.to_ascii_lowercase().ends_with(".litertlm") { "litert" } else { "llama" }, engine_of)
}

pub fn add_file(app: &App, file: &str) -> Result<String, String> {
    let lower = file.to_ascii_lowercase();
    if !(lower.ends_with(".gguf") || lower.ends_with(".litertlm")) || !Path::new(file).exists() {
        return Err("GGUF 또는 LiteRT-LM(.litertlm) 모델 파일을 골라 주세요.".into());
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
    // A model is up to ~5GB: deleting it can take a while, so not on the runtime's worker threads.
    let part = part_of(&path);
    let _ = tokio::task::spawn_blocking(move || {
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(part);
    })
    .await;
}

/// installModel: the preset from Hugging Face, progress as it comes (done, total).
pub async fn install_model(app: &App, id: &str, progress: &(dyn Fn(f64, f64) + Sync)) -> Result<(), String> {
    let presets = android_presets(None);
    let found = found_presets(app, &presets);
    let Some(model) = presets.into_iter().chain(found).find(|m| m["id"] == json!(id)) else { return Err("모델을 찾지 못했습니다.".into()) };
    // A model found in a repository's history is fetched at the commit that has it.
    let revision = model.get("revision").and_then(Value::as_str).filter(|r| !r.is_empty()).unwrap_or("main");
    let url = format!("https://huggingface.co/{}/resolve/{revision}/{}?download=true", js_string(model.get("repo")), crate::files::encode_component(&js_string(model.get("file"))));
    let sha256 = model.get("sha256").and_then(Value::as_str).map(String::from);
    fetch(app, id, &url, &model_path(app, &model), model["size"].as_f64().unwrap_or(0.0), sha256.as_deref(), progress).await
}

/// A download 설정 shows (a model's, or the NPU runtime's): its progress, its stop switch, its SHA-256 check when there
/// is one (a file that does not match is deleted: the next try starts over).
pub(crate) async fn fetch(app: &App, id: &str, url: &str, target: &Path, size: f64, sha256: Option<&str>, progress: &(dyn Fn(f64, f64) + Sync)) -> Result<(), String> {
    let abort = Arc::new(Abort::default());
    {
        let mut downloads = app.ipc.translate.local.downloads.lock();
        if downloads.contains_key(id) {
            return Err("이미 받는 중입니다.".into());
        }
        downloads.insert(id.to_string(), (0.0, size, abort.clone()));
    }
    let report = |done: f64, total: f64| {
        let total = if total != 0.0 { total } else { size };
        if let Some(entry) = app.ipc.translate.local.downloads.lock().get_mut(id) {
            entry.0 = done;
            entry.1 = total;
        }
        progress(done, total);
    };
    let result = tokio::select! {
        result = download(app, url, target, &report) => result,
        _ = abort.wait() => Err(String::new()),
    };
    let result = match (result, sha256) {
        (Ok(()), Some(expected)) => {
            let file = target.to_path_buf();
            let actual = tokio::task::spawn_blocking(move || crate::ipc::whisper::sha256_of(&file)).await.map_err(|e| e.to_string()).and_then(|r| r.map_err(|e| e.to_string()));
            match actual {
                Ok(actual) if actual.eq_ignore_ascii_case(expected) => Ok(()),
                Ok(_) => {
                    let _ = std::fs::remove_file(target);
                    Err("받은 파일이 손상되었습니다 (SHA-256 불일치). 다시 받아 주세요.".into())
                }
                Err(error) => Err(format!("받은 파일을 확인하지 못했습니다: {error}")),
            }
        }
        (result, _) => result,
    };
    app.ipc.translate.local.downloads.lock().remove(id);
    if abort.is() && result.is_err() {
        return Err("받기를 멈췄습니다. 다시 받으면 이어서 받습니다.".into());
    }
    result
}

/// A download in progress: (done, total).
pub(crate) fn download_progress(app: &App, id: &str) -> Option<(f64, f64)> {
    app.ipc.translate.local.downloads.lock().get(id).map(|v| (v.0, v.1))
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

/// The NPU models npu_find found for this phone's chip, but for a file a preset already offers.
fn found_presets(app: &App, presets: &[Map<String, Value>]) -> Vec<Map<String, Value>> {
    let Some(soc) = probed(app).and_then(|hw| super::npu_find::chip(&hw)) else { return Vec::new() };
    super::npu_find::found(app, &soc)
        .into_iter()
        .filter(|m| !presets.iter().any(|p| p.get("file") == m.get("file")))
        .collect()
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

/// The probe with what changes after it: whether LiteRT-LM can use the Snapdragon NPU (its QNN runtime downloaded).
pub async fn hardware(app: &App) -> Value {
    let mut hw = probe(app).await;
    let on = |key: &str| hw.get(key).is_some_and(truthy);
    let qualcomm = on("snapdragon") && on("litert") && on("qualcommDispatch") && super::qnn::installed(app);
    if let Some(map) = hw.as_object_mut() {
        map.insert("qualcommNpu".into(), json!(qualcomm));
        map.insert("qnnDir".into(), json!(super::qnn::dir(app).to_string_lossy()));
    }
    hw
}

/// What 로컬 AI 실행 환경 says the engine runs on here: its devices on this phone, then the chip.
fn runtime_label(hw: &Value, engine: &str) -> String {
    if !hw.get("supported").is_some_and(truthy) {
        return "64비트(arm64-v8a) 기기 필요".into();
    }
    let on = |key: &str| hw.get(key).is_some_and(truthy);
    let is_exynos = on("exynos");
    let is_snapdragon = on("snapdragon");
    let mut parts = Vec::new();
    if engine == "litert" {
        if !on("litert") {
            return "이 기기에서는 LiteRT-LM을 쓸 수 없어요".into();
        }
        if on("qualcommNpu") {
            parts.push("Hexagon NPU(QNN)");
        }
        if on("exynosNpu") {
            parts.push("Exynos NPU(ENN)");
        }
        if on("mediatekNpu") {
            parts.push("MediaTek NPU(NeuroPilot)");
        }
        if on("googleTensorNpu") {
            parts.push("Tensor NPU(Edge TPU)");
        }
        parts.push("GPU(ML Drift)");
        parts.push("CPU");
    } else {
        if on("hexagon") {
            parts.push("Hexagon NPU");
        }
        if on("opencl") {
            parts.push("Adreno GPU(OpenCL)");
        }
        if on("vulkan") {
            parts.push(if is_exynos { "GPU(Vulkan)" } else { "Vulkan GPU" });
        }
        if parts.is_empty() {
            parts.push("ARM64 CPU");
        }
    }
    let prefix = if is_snapdragon {
        "Snapdragon "
    } else if is_exynos {
        "Exynos "
    } else if on("mediatek") {
        "MediaTek "
    } else if on("tensor") {
        "Google Tensor "
    } else {
        ""
    };
    let soc = hw.get("socModel").filter(|v| truthy(v)).map(|v| format!(" · {}", js_string(Some(v)))).unwrap_or_default();
    format!("{prefix}{}{soc} (내장)", parts.join(" + "))
}

// --- 가속 방식 (Android) ----------------------------------------------------------------------------------------------

/// The 가속 방식 choices this phone has for an engine, as the probe found them: auto, then each device the engine can
/// use here, then the CPU. A choice the phone does not have is never offered. Each is (id, title, the line under it on
/// its card). llama.cpp: Hexagon NPU, Adreno OpenCL or Vulkan; LiteRT-LM: its own NPU (Snapdragon with its runtime
/// downloaded, Exynos with ENN) and GPU (ML Drift).
pub fn accel_choices(hw: &Value, engine: &str) -> Vec<(&'static str, String, String)> {
    let on = |key: &str| hw.get(key).is_some_and(truthy);
    let gpu_title = if on("exynos") { "Exynos GPU" } else if on("snapdragon") { "Adreno GPU" } else if on("mediatek") || on("tensor") { "Mali GPU" } else { "GPU" };
    let (gpu, npu) = if engine == "litert" {
        let gpu = on("litert").then_some((gpu_title, "ML Drift"));
        let npu = if on("qualcommNpu") {
            Some(("Hexagon NPU", "Snapdragon · QNN"))
        } else if on("exynosNpu") {
            Some(("Exynos NPU", "ENN"))
        } else if on("mediatekNpu") {
            Some(("MediaTek NPU", "NeuroPilot"))
        } else if on("googleTensorNpu") {
            Some(("Tensor NPU", "Google Tensor"))
        } else {
            None
        };
        (gpu, npu)
    } else {
        let gpu = if on("opencl") {
            Some(("Adreno GPU", "OpenCL"))
        } else if on("vulkan") {
            Some((if on("exynos") { "Exynos GPU" } else { "GPU" }, "Vulkan"))
        } else {
            None
        };
        (gpu, on("hexagon").then_some(("Hexagon NPU", "Snapdragon")))
    };
    let mut order = Vec::new();
    if npu.is_some() {
        order.push("NPU");
    }
    if gpu.is_some() {
        order.push("GPU");
    }
    order.push("CPU");
    let mut list = vec![("auto", "자동".to_string(), order.join(" → "))];
    if let Some((title, sub)) = npu {
        list.push(("npu", title.to_string(), sub.to_string()));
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

/// accel.json's key for an engine's 가속 방식 ("accel": llama.cpp's, as before LiteRT-LM).
fn accel_key(engine: &str) -> &'static str {
    if engine == "litert" { "litertAccel" } else { "accel" }
}

/// The saved 가속 방식 of an engine; auto when none is saved or the phone does not have it.
pub fn accel_setting(app: &App, hw: &Value, engine: &str) -> String {
    let saved = read_json(&accel_file(app)).and_then(|v| v.get(accel_key(engine)).and_then(Value::as_str).map(String::from)).unwrap_or_else(|| "auto".into());
    if accel_choices(hw, engine).iter().any(|(id, ..)| *id == saved) {
        saved
    } else {
        "auto".into()
    }
}

/// The engine 로컬 AI 실행 환경 has picked (translation.json's localEngine).
pub fn engine_setting(app: &App) -> String {
    super::read(app).get("localEngine").and_then(Value::as_str).unwrap_or("llama").to_string()
}

pub async fn set_accel(app: &App, id: &str) -> Answer {
    let hw = hardware(app).await;
    let engine = engine_setting(app);
    if !accel_choices(&hw, &engine).iter().any(|(accel, ..)| *accel == id) {
        return Err("이 기기에서 쓸 수 없는 가속 방식입니다.".into());
    }
    let _ = std::fs::create_dir_all(root(app));
    let mut saved = match read_json(&accel_file(app)) {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    saved.insert(accel_key(&engine).into(), json!(id));
    crate::files::write_atomic(&accel_file(app), Value::Object(saved).to_string()).map_err(|e| e.to_string())?;
    // A new choice tries LiteRT-LM's NPU/GPU again where they failed or crashed before.
    let _ = std::fs::remove_file(root(app).join("litert-accel.json"));
    Ok(runtime_status(app).await)
}

pub async fn runtime_status(app: &App) -> Value {
    let hw = hardware(app).await;
    let engine = engine_setting(app);
    let label = runtime_label(&hw, &engine);
    let supported = hw.get("supported").is_some_and(truthy);
    let kind = if hw.get("exynos").is_some_and(truthy) {
        "exynos"
    } else if hw.get("snapdragon").is_some_and(truthy) {
        "snapdragon"
    } else if hw.get("mediatek").is_some_and(truthy) {
        "mediatek"
    } else if hw.get("tensor").is_some_and(truthy) {
        "tensor"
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
        "engine": engine,
        "engines": [
            { "id": "llama", "label": "llama.cpp", "sub": "GGUF 모델", "available": supported },
            { "id": "litert", "label": "LiteRT-LM", "sub": ".litertlm 모델 · Google", "available": supported && hw.get("litert").is_some_and(truthy) },
        ],
        "accel": accel_setting(app, &hw, &engine),
        "accels": accel_choices(&hw, &engine).into_iter().map(|(id, title, sub)| json!({ "id": id, "label": title, "sub": sub })).collect::<Vec<_>>(),
        "npuRuntime": if engine == "litert" { super::qnn::status(app, &hw) } else { Value::Null },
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
        let ids = |hw| accel_choices(&hw, "llama").into_iter().map(|(id, ..)| id).collect::<Vec<_>>();
        let card = |hw, i: usize| {
            let (_, title, sub) = accel_choices(&hw, "llama").swap_remove(i);
            format!("{title}/{sub}")
        };
        let litert_ids = |hw| accel_choices(&hw, "litert").into_iter().map(|(id, ..)| id).collect::<Vec<_>>();
        let litert_card = |hw, i: usize| {
            let (_, title, sub) = accel_choices(&hw, "litert").swap_remove(i);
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
        // LiteRT-LM has its own: Exynos NPU (its dispatch and ENN); a Snapdragon's NPU once QNN is downloaded (not
        // llama.cpp's Hexagon); its GPU wherever it runs.
        let exynos_npu = json!({ "vulkan": true, "exynos": true, "litert": true, "exynosNpu": true });
        assert_eq!(ids(exynos_npu.clone()), ["auto", "gpu", "cpu"]);
        assert_eq!(litert_ids(exynos_npu.clone()), ["auto", "npu", "gpu", "cpu"]);
        assert_eq!(litert_card(exynos_npu.clone(), 0), "자동/NPU → GPU → CPU");
        assert_eq!(litert_card(exynos_npu, 1), "Exynos NPU/ENN");
        let snapdragon = json!({ "hexagon": true, "opencl": true, "snapdragon": true, "litert": true });
        assert_eq!(litert_ids(snapdragon.clone()), ["auto", "gpu", "cpu"]);
        assert_eq!(litert_card(snapdragon.clone(), 1), "Adreno GPU/ML Drift");
        let with_qnn = json!({ "hexagon": true, "opencl": true, "snapdragon": true, "litert": true, "qualcommNpu": true });
        assert_eq!(litert_card(with_qnn, 1), "Hexagon NPU/Snapdragon · QNN");
        assert_eq!(litert_ids(json!({})), ["auto", "cpu"]);
        let mediatek = json!({ "mediatek": true, "litert": true, "mediatekNpu": true });
        assert_eq!(litert_ids(mediatek.clone()), ["auto", "npu", "gpu", "cpu"]);
        assert_eq!(litert_card(mediatek.clone(), 1), "MediaTek NPU/NeuroPilot");
        assert_eq!(litert_card(mediatek, 2), "Mali GPU/ML Drift");
        assert_eq!(litert_card(json!({ "tensor": true, "litert": true, "googleTensorNpu": true }), 1), "Tensor NPU/Google Tensor");
    }

    #[test]
    fn engines() {
        use super::{engine_of, npu_model};
        assert_eq!(engine_of(&json!({ "id": "gemma-4-e4b", "file": "gemma-4-E4B_q4_0-it.gguf" })), "llama");
        assert_eq!(engine_of(&json!({ "id": "gemma-4-e4b-litert", "file": "gemma-4-E4B-it.litertlm", "engine": "litert" })), "litert");
        assert_eq!(engine_of(&json!({ "id": "file:/sdcard/x.LITERTLM", "path": "/sdcard/x.LITERTLM" })), "litert");
        assert!(npu_model(&json!({ "id": "gemma-4-e2b-litert-npu", "file": "gemma-4-E2B-it_NPU_Uncompiled.litertlm" })));
        assert!(!npu_model(&json!({ "id": "gemma-4-e2b-litert", "file": "gemma-4-E2B-it.litertlm" })));
        assert!(!npu_model(&json!({ "id": "file:/a/npu.gguf", "path": "/a/npu.gguf" })));
        use super::{npu_soc_of_model, npu_vendor_of_model};
        let tensor = json!({ "id": "gemma-4-e2b-litert-tensor-g5", "file": "gemma-4-E2B-it_Google_Tensor_G5.litertlm" });
        assert!(npu_model(&tensor));
        assert_eq!(npu_vendor_of_model(&tensor), Some("google"));
        assert_eq!(npu_vendor_of_model(&json!({ "file": "gemma-4-E4B-it_qualcomm_sm8750.litertlm" })), Some("qualcomm"));
        assert_eq!(npu_vendor_of_model(&json!({ "id": "gemma-4-e2b-litert-npu", "file": "gemma-4-E2B-it_NPU_Uncompiled.litertlm" })), None);
        // The chip itself, so a model built for one chip is not tried on another of the same vendor.
        let soc = |file: &str| npu_soc_of_model(&json!({ "file": file }));
        assert_eq!(soc("gemma-4-E2B-it_qualcomm_sm8750.litertlm").as_deref(), Some("SM8750"));
        assert_eq!(soc("gemma-4-E2B-it_Qualcomm_QCS8275.litertlm").as_deref(), Some("QCS8275"));
        assert_eq!(soc("gemma-4-E2B-it_E9955.litertlm").as_deref(), Some("E9955"));
        assert_eq!(soc("model_s5e9965.litertlm").as_deref(), Some("E9965"));
        assert_eq!(soc("gemma-4-E2B-it_Google_Tensor_G5.litertlm").as_deref(), Some("G5"));
        assert_eq!(soc("gemma-4-E2B-it_NPU_Uncompiled.litertlm"), None);
        assert_eq!(soc("gemma-4-E2B-it.litertlm"), None);
        assert_eq!(npu_vendor_of_model(&json!({ "file": "gemma-4-E2B-it_E9955.litertlm" })), Some("samsung"));
        assert!(npu_model(&json!({ "file": "gemma-4-E2B-it_E9955.litertlm" })));
        assert_eq!(npu_vendor_of_model(&json!({ "file": "gemma-4-E2B-it_Qualcomm_QCS8275.litertlm" })), Some("qualcomm"));
    }

    #[test]
    fn litert_presets() {
        let ids = |gates: &[&str]| {
            let gates: Vec<String> = gates.iter().map(|g| g.to_string()).collect();
            super::android_presets(Some(&gates)).into_iter().map(|m| m["id"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        };
        let list = ids(&[]);
        assert_eq!(&list[..6], ["gemma-4-e4b", "gemma-4-e2b", "hy-mt2-1.8b", "aya-expanse-8b", "gemma-4-e4b-litert", "gemma-4-e2b-litert"]);
        assert!(!list.iter().any(|id| id == "gemma-4-e2b-litert-npu"));
        assert!(ids(&["npu"]).iter().any(|id| id == "gemma-4-e2b-litert-npu"));
        assert!(!ids(&["npu"]).iter().any(|id| id.contains("tensor")));
        let g5 = ids(&["tensor-G5"]);
        assert!(g5.iter().any(|id| id == "gemma-4-e2b-litert-tensor-g5") && !g5.iter().any(|id| id == "gemma-4-e2b-litert-tensor-g6"));
        // The phone's NPU picks the presets: Snapdragon/MediaTek compile NPU models themselves, Tensor G5 has its own.
        use super::preset_gates;
        assert_eq!(preset_gates(&json!({ "litert": true, "snapdragon": true, "qualcommDispatch": true })), ["npu"]);
        assert_eq!(preset_gates(&json!({ "litert": true, "mediatek": true, "mediatekNpu": true })), ["npu"]);
        assert_eq!(preset_gates(&json!({ "litert": true, "tensor": true, "googleTensorNpu": true, "tensorSoc": "g5" })), ["tensor-G5"]);
        assert!(preset_gates(&json!({ "litert": true, "tensor": true, "tensorSoc": "G4" })).is_empty());
        for m in super::android_presets(None).into_iter().filter(|m| m.get("engine") == Some(&json!("litert"))) {
            assert_eq!(m["sha256"].as_str().unwrap().len(), 64);
        }
    }
}
