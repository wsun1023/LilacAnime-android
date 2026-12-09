//! local-ai.cjs' translation on Android: llama.cpp (.gguf: Hexagon NPU, Adreno OpenCL, Vulkan GPU for Exynos/ARM64,
//! then the CPU) or LiteRT-LM (.litertlm: Snapdragon/Exynos NPU, GPU, then the CPU) started by the Kotlin side in
//! :localai (/localai/start|status|stop), one line at a time through the same OpenAI-style server: llama.cpp two lines
//! at once (one on a GPU with 재생 중 GPU 부하 줄이기, resting between lines), LiteRT-LM one. The server stops half a minute after its last answer,
//! or as soon as the player closes (localai:release).

use super::glossary::{character_terms, speaker_terms, terms_for, Term};
use super::local;
use crate::ipc::{js_string, text, truthy};
use crate::server::App;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

const PARALLEL: usize = 2;
const IDLE_STOP: Duration = Duration::from_secs(30);
/// 재생 중 GPU 부하 줄이기 (on by default): on a GPU the translation shares the chip with the video and the screen, so
/// it goes one line at a time and rests after each line for this share of the time the line took (at most
/// GPU_REST_MAX), so playback is not starved of GPU time.
const GPU_REST: f64 = 0.5;
const GPU_REST_MAX: Duration = Duration::from_millis(2000);
/// The nice value llama-server's threads run at (all of them inherit it): the screen and the video player go first.
const SERVER_NICE: &str = "4";

/// Whether this backend runs the model on the GPU (llama.cpp's OpenCL / Vulkan, LiteRT-LM's GPU).
fn on_gpu(backend: &str) -> bool {
    backend.starts_with("opencl") || backend.starts_with("vulkan") || backend == "litert-gpu"
}

/// 재생 중 GPU 부하 줄이기 (translation.json's gpuSmooth): "high" (also true), "mid", "low" or "off" (unset or false).
fn smooth_setting(app: &App) -> &'static str {
    super::smooth_level(super::read(app).get("gpuSmooth").unwrap_or(&Value::Null))
}

/// The level a server on this backend runs at: off the GPU there is nothing to share, so "off".
fn smooth_on(app: &App, backend: &str) -> &'static str {
    if on_gpu(backend) { smooth_setting(app) } else { "off" }
}

/// 로컬 AI 고급 설정 (translation.json's localGen): only the values the user set.
fn gen_setting(app: &App) -> Map<String, Value> {
    super::local_gen(super::read(app).get("localGen").unwrap_or(&Value::Null))
}

/// The 고급 설정 sampler values over the model's own, in llama-server's names (LiteRT-LM reads the ones it has).
fn apply_gen(body: &mut Value, gen: &Map<String, Value>) {
    const NAMES: [(&str, &str); 11] = [
        ("temperature", "temperature"),
        ("topP", "top_p"),
        ("topK", "top_k"),
        ("maxTokens", "max_tokens"),
        ("repeatPenalty", "repeat_penalty"),
        ("repeatLastN", "repeat_last_n"),
        ("minP", "min_p"),
        ("typicalP", "typical_p"),
        ("frequencyPenalty", "frequency_penalty"),
        ("presencePenalty", "presence_penalty"),
        ("seed", "seed"),
    ];
    for (name, key) in NAMES {
        if let Some(value) = gen.get(name) {
            body[key] = value.clone();
        }
    }
}

#[derive(Clone)]
struct Server {
    port: u16,
    model: PathBuf,
    template: String,
    run_id: String,
    engine: &'static str,
    /// The Step it was loaded with ("opencl", "hexagon-nohost", "cpu", "litert-gpu", ...).
    backend: &'static str,
    /// On a GPU with 재생 중 GPU 부하 줄이기 on: one line at a time, resting between lines (GPU_REST).
    smooth: &'static str,
}

#[derive(Default)]
pub struct State {
    server: Mutex<Option<Server>>,
    /// Bumped by every start and stop: a load that sees another number was taken over.
    generation: AtomicU64,
    loading: AtomicBool,
    start: tokio::sync::Mutex<()>,
    busy: AtomicUsize,
    idle: AtomicU64,
    hexagon_failed: AtomicBool,
    opencl_failed: AtomicBool,
    vulkan_failed: AtomicBool,
    /// Vulkan (q8_0 cache, flash attention) died or lost the GPU mid-translation: vulkan-safe is still tried.
    vulkan_fast_failed: AtomicBool,
}

fn state(app: &App) -> &State {
    &app.ipc.translate.llama
}

/// stop(): llama.cpp told to stop when one runs or loads.
pub fn stop(app: &App) {
    let s = state(app);
    s.generation.fetch_add(1, Ordering::SeqCst);
    s.idle.fetch_add(1, Ordering::SeqCst);
    let had = s.server.lock().take().is_some();
    if had || s.loading.load(Ordering::SeqCst) {
        app.bridge.send("/localai/stop", json!({}));
    }
}

/// 가속 방식 changed: a model loaded on the old devices stops so the next translation loads it again; one translating
/// now finishes first (it is loaded again after it goes idle).
pub fn stop_if_idle(app: &App) {
    let s = state(app);
    if s.busy.load(Ordering::SeqCst) == 0 && !s.loading.load(Ordering::SeqCst) {
        stop(app);
    }
}

/// The player closed: cancels player-owned translations (current episode, Whisper live, next-episode pre-translation)
/// and unloads the local model immediately unless a background download translation still uses it.
pub fn release_unused(app: &App) -> bool {
    super::run::cancel_player_runs(app);
    if super::run::any_running(app) {
        return false;
    }
    let s = state(app);
    s.generation.fetch_add(1, Ordering::SeqCst);
    s.idle.fetch_add(1, Ordering::SeqCst);
    s.server.lock().take();
    // Always notify Kotlin to stop any lingering :localai process (even if still mid-init before `server` was stored).
    app.bridge.send("/localai/stop", json!({}));
    true
}

/// A model about to be removed: its server stops.
pub fn release(app: &App, file: &Path) {
    let running = state(app).server.lock().as_ref().is_some_and(|s| s.model == file);
    if running {
        stop(app);
    }
}

/// touch(): stopped half a minute after the last answer, never while one is being written.
fn touch(app: &Arc<App>) {
    let s = state(app);
    let mine = s.idle.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(IDLE_STOP).await;
        let s = state(&app);
        if s.idle.load(Ordering::SeqCst) != mine {
            return;
        }
        if s.busy.load(Ordering::SeqCst) > 0 {
            touch(&app);
        } else {
            stop(&app);
        }
    });
}

async fn bridge(app: &App, endpoint: &str, payload: Value) -> Result<Value, String> {
    app.bridge.post(endpoint, payload, Duration::from_secs(15)).await
}

async fn healthy(app: &App, port: u16, timeout: u64) -> bool {
    app.web.get(format!("http://127.0.0.1:{port}/health")).timeout(Duration::from_millis(timeout)).send().await.is_ok_and(|r| r.status().is_success())
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").ok().and_then(|l| l.local_addr().ok()).map_or(0, |a| a.port())
}

fn file_size(path: &Path) -> f64 {
    std::fs::metadata(path).map_or(0.0, |m| m.len() as f64)
}

/// smallerAdvice: the listed models smaller than this one, or "close other apps" on the smallest.
fn smaller_advice(app: &App, model: &Value, others: &str) -> String {
    let size = model.get("size").and_then(Value::as_f64).filter(|s| *s != 0.0).unwrap_or_else(|| file_size(&local::path_of(app, model)));
    let mut smaller: Vec<(f64, String)> = local::preset_list()
        .into_iter()
        .filter(|m| !m.get("legacy").is_some_and(truthy) && m["size"].as_f64().unwrap_or(0.0) < size * 0.9)
        .map(|m| (m["size"].as_f64().unwrap_or(0.0), format!("{} {:.1}GB", js_string(m.get("label")), m["size"].as_f64().unwrap_or(0.0) / 1e9)))
        .collect();
    smaller.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    if smaller.is_empty() {
        let others = others.strip_suffix("는 것").map(|s| format!("{s}고")).unwrap_or_else(|| others.to_string());
        format!("가장 작은 모델이에요. {others} 다시 해 보세요.")
    } else {
        format!("설정 > 로컬 AI > 로컬 AI 모델에서 더 작은 모델({})로 바꿔 보세요. {others}도 도움이 됩니다.", smaller.into_iter().map(|s| s.1).collect::<Vec<_>>().join(", "))
    }
}

struct Step {
    backend: &'static str,
    label: &'static str,
    status: &'static str,
    args: Vec<String>,
    env: Map<String, Value>,
    timeout: u64,
    only_if_iova: bool,
    only_if_ocl_retry: bool,
    only_if_vk_retry: bool,
    /// LiteRT-LM's settings for LiteRtLmServer (its backend among them); None for llama.cpp.
    litert: Option<Value>,
}

#[derive(Default)]
struct Failure {
    message: String,
    iova: bool,
    hex_perm: bool,
    oom: bool,
    ocl_compile: bool,
    vk_error: bool,
    no_offload: bool,
    aborted: bool,
}

impl Failure {
    fn plain(message: impl Into<String>) -> Self {
        Self { message: message.into(), ..Default::default() }
    }
}

struct Started {
    backend: &'static str,
    port: u16,
    run_id: String,
    device: String,
    layers: f64,
    total: f64,
    smooth: &'static str,
}

async fn launch(app: &App, file: &Path, step: &Step, threads: &str, generation: u64, abort: &crate::ipc::subsync::Abort, status: &(dyn Fn(String) + Sync)) -> Result<Started, Failure> {
    static DEVICE_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)using device \S+ \(([^\r\n]+?)\)(?:\s+\(\d|\s*$)").unwrap());
    static DEVICE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"using device \S+ \(([^)]+)\)").unwrap());
    static ARCH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)Hexagon Arch version (v\d+)").unwrap());
    static OFFLOADED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"offloaded (\d+)/(\d+) layers to GPU").unwrap());
    static IOVA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)out of IOVA|fastrpc_mmap failed|rpcmem_alloc failed").unwrap());
    static PERM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)failed to load libcdsprpc|failed to open session|failed to enable unsigned PD|remote_handle_control is not supported").unwrap());
    static OOM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)OutOfDeviceMemory|VK_ERROR_OUT_OF_DEVICE_MEMORY|VK_ERROR_OUT_OF_HOST_MEMORY|unable to allocate|failed to allocate|out of memory|CL_MEM_OBJECT_ALLOCATION_FAILURE|CL_OUT_OF_RESOURCES").unwrap());
    static COMPILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)clBuildProgram|CL_BUILD_PROGRAM_FAILURE|Flash Attention").unwrap());
    static VK_ERR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)VK_ERROR_|ggml_vulkan|vk::|vulkan.*(failed|error)|shader|pipeline").unwrap());
    static ERROR_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i) E |error|failed|abort|assert|invalid|exception").unwrap());
    let port = free_port();
    // vulkan-safe runs with flash attention off, and llama.cpp refuses a quantized V cache without it ("quantized V cache
    // requires flash_attn to be enabled"), so it needs f16.
    let kv = if step.backend == "vulkan-safe" { "f16" } else { "q8_0" };
    // On the GPU the CPU threads sleep instead of spinning while they wait for it; with 재생 중 GPU 부하 줄이기 the prompt
    // also goes in smaller pieces (shorter stretches of GPU work between the video's frames).
    let gpu = on_gpu(step.backend);
    let smooth = smooth_on(app, step.backend);
    let poll = if gpu { "0" } else { "50" };
    // 높음 goes in the smallest pieces, 중간 and 낮음 a little bigger; off on the GPU bigger still (Adreno OpenCL was killed
    // mid-translation at 512/256), the CPU at full size. 높음 and 중간 also go one line at a time with rests, and on a
    // low-priority queue (see below).
    let (batch, ubatch) = match smooth {
        "high" => ("256", "64"),
        "mid" | "low" => ("256", "128"),
        _ if gpu => ("384", "192"),
        _ => ("512", "256"),
    };
    let quiet = smooth == "high" || smooth == "mid";
    let ctx = gen_setting(app).get("ctx").map_or_else(|| "2048".to_string(), Value::to_string);
    // Adreno OpenCL aborts (clEnqueueNDRangeKernel error -54) on the first step that decodes two lines together, with an
    // f16 or a q8_0 cache alike: it gets one slot, so lines (from any job) go one after another.
    let slots = if step.backend.starts_with("opencl") { 1 } else { PARALLEL };
    let mut args: Vec<String> = ["-m", &file.to_string_lossy(), "--host", "127.0.0.1", "--port", &port.to_string(), "-c", ctx.as_str(), "-np", &slots.to_string(), "-t", threads, "-b", batch, "-ub", ubatch, "--poll", poll, "-ctk", kv, "-ctv", kv, "--jinja", "--no-webui", "-lv", "4"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    args.extend(step.args.iter().cloned());
    let mut env = step.env.clone();
    env.insert("LILAC_THREAD_NICE".into(), json!(SERVER_NICE));
    if quiet && step.backend.starts_with("opencl") {
        // opencl_proxy.cpp makes ggml-opencl's command queue a low-priority one (cl_khr_priority_hints): the screen's
        // and the video's GPU work go before it.
        env.insert("LILAC_OCL_QUEUE_PRIORITY".into(), json!("low"));
    } else if quiet && step.backend.starts_with("vulkan") {
        // Vulkan has no such hint here: the graph goes to the GPU in more, smaller submissions instead (100 nodes
        // each by default), so the compositor's work gets in between them sooner.
        env.insert("GGML_VK_MAX_NODES_PER_SUBMIT".into(), json!("24"));
    }
    let body = match &step.litert {
        Some(config) => {
            let mut config = config.clone();
            config["port"] = json!(port);
            json!({ "engine": "litert", "litert": config })
        }
        None => json!({ "args": args, "env": env }),
    };
    if abort.is() || state(app).generation.load(Ordering::SeqCst) != generation {
        return Err(Failure { message: "번역을 취소했습니다.".into(), aborted: true, ..Default::default() });
    }
    let started = bridge(app, "/localai/start", body).await.map_err(Failure::plain)?;
    let run_id = started.get("runId").filter(|v| truthy(v)).map(|v| js_string(Some(v)));
    let (true, Some(run_id)) = (started.get("ok").is_some_and(truthy), run_id) else {
        return Err(Failure::plain(started.get("error").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_else(|| "로컬 AI 서비스를 시작하지 못했습니다.".into())));
    };
    let (mut log, mut offset, mut device, mut arch, mut layers, mut total) = (String::new(), json!(0), String::new(), String::new(), 0.0, 0.0);
    let mut ingest = |chunk: &str, log: &mut String| {
        if chunk.is_empty() {
            return;
        }
        let text = format!("{log}{chunk}");
        if device.is_empty() {
            device = DEVICE_LINE.captures(&text).or_else(|| DEVICE.captures(&text)).map(|c| c[1].to_string()).unwrap_or_default();
        }
        if arch.is_empty() {
            arch = ARCH.captures(&text).map(|c| c[1].to_string()).unwrap_or_default();
        }
        if let Some(c) = OFFLOADED.captures(&text) {
            layers = c[1].parse().unwrap_or(0.0);
            total = c[2].parse().unwrap_or(0.0);
        }
        let chars: Vec<char> = text.chars().collect();
        *log = chars[chars.len().saturating_sub(12000)..].iter().collect();
    };
    let begun = Instant::now();
    let mut told = false;
    loop {
        if abort.is() || state(app).generation.load(Ordering::SeqCst) != generation {
            let _ = bridge(app, "/localai/stop", json!({})).await;
            return Err(Failure { message: if abort.is() { "번역을 취소했습니다.".into() } else { "다른 번역을 시작해 이 모델 불러오기를 멈췄습니다.".into() }, aborted: true, ..Default::default() });
        }
        let st = bridge(app, "/localai/status", json!({ "runId": run_id, "logOffset": offset }))
            .await
            .unwrap_or_else(|_| json!({ "running": false, "exited": true, "exitCode": -1, "error": "bridge status failed" }));
        if let Some(chunk) = st.get("logChunk").filter(|v| truthy(v)) {
            ingest(&js_string(Some(chunk)), &mut log);
        }
        if st.get("logOffset").is_some_and(Value::is_number) {
            offset = st["logOffset"].clone();
        }
        if st.get("exited").is_some_and(truthy) {
            let lines: Vec<&str> = log.trim().split('\n').map(str::trim).filter(|l| !l.is_empty()).collect();
            let last = lines
                .iter()
                .rev()
                .find(|l| ERROR_LINE.is_match(l))
                .or(lines.last())
                .map(|l| l.to_string())
                .or_else(|| st.get("error").filter(|v| truthy(v)).map(|v| js_string(Some(v))))
                .unwrap_or_else(|| format!("code {}", js_string(st.get("exitCode"))));
            return Err(Failure {
                message: last.chars().take(260).collect(),
                iova: IOVA.is_match(&log),
                hex_perm: PERM.is_match(&log),
                oom: st.get("killedBySystem").is_some_and(truthy) || OOM.is_match(&log),
                ocl_compile: COMPILE.is_match(&log),
                vk_error: VK_ERR.is_match(&log),
                ..Default::default()
            });
        }
        if healthy(app, port, 1500).await {
            if let Ok(tail) = bridge(app, "/localai/status", json!({ "runId": run_id, "logOffset": offset })).await {
                if let Some(chunk) = tail.get("logChunk").filter(|v| truthy(v)) {
                    ingest(&js_string(Some(chunk)), &mut log);
                }
            }
            if step.litert.is_some() {
                return Ok(Started { backend: step.backend, port, run_id, device: step.label.into(), layers: 0.0, total: 0.0, smooth });
            }
            let hex = step.backend.starts_with("hexagon");
            let ocl = step.backend.starts_with("opencl");
            let vk = step.backend.starts_with("vulkan");
            if (hex || ocl || vk) && layers == 0.0 {
                let _ = bridge(app, "/localai/stop", json!({})).await;
                return Err(Failure { message: format!("{}에 레이어를 올리지 못했습니다.", step.label), no_offload: true, ..Default::default() });
            }
            let device = if hex {
                format!("Snapdragon Hexagon NPU{}", if arch.is_empty() { String::new() } else { format!(" ({arch})") })
            } else if ocl {
                format!("{} · OpenCL", if device.is_empty() { "QUALCOMM Adreno" } else { &device })
            } else if vk {
                format!("{} · Vulkan", if device.is_empty() { step.label } else { &device })
            } else {
                String::new()
            };
            return Ok(Started { backend: step.backend, port, run_id, device, layers: if hex || ocl || vk { layers } else { 0.0 }, total, smooth });
        }
        if begun.elapsed() > Duration::from_millis(step.timeout) {
            let _ = bridge(app, "/localai/stop", json!({})).await;
            return Err(Failure::plain("모델을 불러오는 데 너무 오래 걸립니다."));
        }
        if step.backend == "opencl" && !told && begun.elapsed() > Duration::from_secs(10) {
            told = true;
            status("Adreno GPU(OpenCL) 커널 준비 중 (최초 1회, 잠시 걸려요)".into());
        } else if step.backend == "vulkan" && !told && begun.elapsed() > Duration::from_secs(10) {
            told = true;
            status("Vulkan GPU 셰이더 준비 중 (최초 1회, 잠시 걸려요)".into());
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(450)) => {}
            _ = abort.wait() => {}
        }
    }
}

/// start(): the server for this model (the running one when it still answers), loaded the Snapdragon way.
async fn start(app: &Arc<App>, model: &Value, abort: &crate::ipc::subsync::Abort, status: &(dyn Fn(String) + Sync)) -> Result<Server, String> {
    if abort.is() {
        return Err("번역을 취소했습니다.".into());
    }
    let s = state(app);
    let file = local::path_of(app, model);
    let _one = tokio::select! {
        guard = s.start.lock() => guard,
        _ = abort.wait() => return Err("번역을 취소했습니다.".into()),
    };
    if abort.is() {
        return Err("번역을 취소했습니다.".into());
    }
    let running = s.server.lock().clone();
    // (Started before 재생 중 GPU 부하 줄이기 changed: loaded again with the new setting.)
    if let Some(server) = running.filter(|r| r.model == file && r.smooth == smooth_on(app, r.backend)) {
        if healthy(app, server.port, 1200).await {
            if abort.is() {
                return Err("번역을 취소했습니다.".into());
            }
            touch(app);
            return Ok(server);
        }
        *s.server.lock() = None;
    }
    stop(app);
    if !file.exists() {
        return Err(format!("{} 모델을 먼저 받아 주세요 (설정 > 자막 자동 번역).", js_string(model.get("label"))));
    }
    let generation = s.generation.load(Ordering::SeqCst);
    s.loading.store(true, Ordering::SeqCst);
    let result = start_android(app, model, &file, generation, abort, status).await;
    s.loading.store(false, Ordering::SeqCst);
    let server = result?;
    if abort.is() || s.generation.load(Ordering::SeqCst) != generation {
        let _ = bridge(app, "/localai/stop", json!({})).await;
        return Err("번역을 취소했습니다.".into());
    }
    *s.server.lock() = Some(server.clone());
    touch(app);
    Ok(server)
}

async fn start_android(app: &Arc<App>, model: &Value, file: &Path, generation: u64, abort: &crate::ipc::subsync::Abort, status: &(dyn Fn(String) + Sync)) -> Result<Server, String> {
    let s = state(app);
    status("로컬 AI 엔진 확인 중".into());
    let hw = local::hardware(app).await;
    if abort.is() || s.generation.load(Ordering::SeqCst) != generation {
        return Err("번역을 취소했습니다.".into());
    }
    if !hw.get("supported").is_some_and(truthy) {
        return Err("로컬 AI는 64비트(arm64-v8a) 안드로이드 기기에서만 사용할 수 있습니다.".into());
    }
    let _ = bridge(app, "/localai/stop", json!({})).await;
    let bytes = std::fs::metadata(file).map(|m| m.len() as f64).unwrap_or_else(|_| model.get("size").and_then(Value::as_f64).unwrap_or(0.0));
    let cpus = std::thread::available_parallelism().map_or(8, |n| n.get());
    let threads = gen_setting(app).get("threads").map_or_else(|| ((cpus as f64 * 0.75).floor() as usize).clamp(4, 6).to_string(), Value::to_string);
    if local::engine_of(model) == "litert" {
        return start_litert(app, model, file, &hw, &threads, generation, abort, status).await;
    }
    let env_or = |key: &str, name: &str| hw.get(key).filter(|v| truthy(v)).map(|v| js_string(Some(v))).or_else(|| std::env::var(name).ok().filter(|v| !v.is_empty())).unwrap_or_default();
    let hex_dir = env_or("hexagonDir", "LILAC_HEXAGON_DIR");
    let ocl_dir = env_or("openclCacheDir", "LILAC_OPENCL_CACHE_DIR");
    let native_lib_dir = env_or("nativeLibDir", "LILAC_NATIVE_LIB_DIR");
    let dsp = if hex_dir.is_empty() { String::new() } else { format!("{hex_dir};/vendor/lib/rfsa/adsp;/vendor/dsp/cdsp;/system/lib/rfsa/adsp;/dsp") };
    let mut hex_env = Map::new();
    if !hex_dir.is_empty() {
        for (k, v) in [("GGML_HEXAGON_LIBHTP_DIR", hex_dir.as_str()), ("ADSP_LIBRARY_PATH", dsp.as_str()), ("CDSP_LIBRARY_PATH", dsp.as_str()), ("GGML_HEXAGON_POWER_MODE", "sustained_high_performance"), ("GGML_HEXAGON_OPPOLL", "20")] {
            hex_env.insert(k.into(), json!(v));
        }
    }
    let mut ocl_env = Map::new();
    if !ocl_dir.is_empty() {
        ocl_env.insert("GGML_OPENCL_KERNEL_CACHE_DIR".into(), json!(ocl_dir));
    }
    let mut vk_env = Map::new();
    vk_env.insert("LILAC_LOAD_VULKAN".into(), json!("1"));
    if !native_lib_dir.is_empty() {
        vk_env.insert("LILAC_NATIVE_LIB_DIR".into(), json!(native_lib_dir));
    }
    let is_exynos = hw.get("exynos").is_some_and(truthy);
    let is_snapdragon = hw.get("snapdragon").is_some_and(truthy);
    let htp = if bytes > 2.6e9 { "HTP0:0,HTP0:1" } else { "HTP0" };
    let strings = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let merged = |parts: &[&Map<String, Value>], extra: &[(&str, &str)]| {
        let mut env = Map::new();
        for part in parts {
            env.extend((*part).clone());
        }
        for (k, v) in extra {
            env.insert((*k).into(), json!(v));
        }
        env
    };
    let mut steps = Vec::new();
    if hw.get("hexagon").is_some_and(truthy) && !s.hexagon_failed.load(Ordering::SeqCst) {
        steps.push(Step { backend: "hexagon", label: "Snapdragon Hexagon NPU", status: "Snapdragon Hexagon NPU로 모델 불러오는 중", args: strings(&["--device", htp, "-ngl", "99", "-fa", "on", "--load-mode", "none"]), env: merged(&[&hex_env, &ocl_env], &[("GGML_HEXAGON_DEVICES", htp)]), timeout: 180_000, only_if_iova: false, only_if_ocl_retry: false, only_if_vk_retry: false, litert: None });
        if bytes > 2.6e9 {
            steps.push(Step { backend: "hexagon-nohost", label: "Snapdragon Hexagon NPU", status: "Hexagon NPU 메모리 최적화(--no-host)로 다시 불러오는 중", args: strings(&["--device", htp, "-ngl", "99", "-fa", "on", "--load-mode", "none", "--no-host"]), env: merged(&[&hex_env, &ocl_env], &[("GGML_HEXAGON_DEVICES", htp), ("GGML_HEXAGON_HOSTBUF", "0")]), timeout: 180_000, only_if_iova: true, only_if_ocl_retry: false, only_if_vk_retry: false, litert: None });
        }
    }
    if hw.get("opencl").is_some_and(truthy) && !s.opencl_failed.load(Ordering::SeqCst) {
        let first = if steps.is_empty() { "Snapdragon Adreno GPU(OpenCL)로 모델 불러오는 중" } else { "Adreno GPU(OpenCL)로 모델 불러오는 중" };
        steps.push(Step { backend: "opencl", label: "Snapdragon Adreno GPU(OpenCL)", status: first, args: strings(&["--device", "GPUOpenCL", "-ngl", "99", "-fa", "on", "--fit-target", "1024"]), env: merged(&[&ocl_env], &[("LLAMA_ARG_LOAD_MODE", "none"), ("LLAMA_ARG_NO_MMAP", "1")]), timeout: 240_000, only_if_iova: false, only_if_ocl_retry: false, only_if_vk_retry: false, litert: None });
        steps.push(Step { backend: "opencl-safe", label: "Snapdragon Adreno GPU(OpenCL)", status: "Adreno GPU 여유 메모리 모드로 다시 불러오는 중", args: strings(&["--device", "GPUOpenCL", "-ngl", "99", "-fa", "auto", "--fit-target", "2048"]), env: merged(&[&ocl_env], &[("LLAMA_ARG_LOAD_MODE", "none"), ("LLAMA_ARG_NO_MMAP", "1")]), timeout: 240_000, only_if_iova: false, only_if_ocl_retry: true, only_if_vk_retry: false, litert: None });
    }
    if hw.get("vulkan").is_some_and(truthy) && !s.vulkan_failed.load(Ordering::SeqCst) {
        let vk_label = if is_exynos { "Exynos GPU(Vulkan)" } else { "Vulkan GPU" };
        let vk_status = if is_exynos { "Exynos GPU(Vulkan)로 모델 불러오는 중" } else { "Vulkan GPU로 모델 불러오는 중" };
        steps.push(Step { backend: "vulkan", label: vk_label, status: vk_status, args: strings(&["--device", "Vulkan0", "-ngl", "99", "-fa", "auto", "--fit-target", "1024"]), env: merged(&[&vk_env], &[("LLAMA_ARG_LOAD_MODE", "none"), ("LLAMA_ARG_NO_MMAP", "1")]), timeout: 240_000, only_if_iova: false, only_if_ocl_retry: false, only_if_vk_retry: false, litert: None });
        steps.push(Step { backend: "vulkan-safe", label: vk_label, status: "Vulkan GPU 호환 모드로 다시 불러오는 중", args: strings(&["--device", "Vulkan0", "-ngl", "99", "-fa", "off", "--fit-target", "2048"]), env: merged(&[&vk_env], &[("LLAMA_ARG_LOAD_MODE", "none"), ("LLAMA_ARG_NO_MMAP", "1")]), timeout: 240_000, only_if_iova: false, only_if_ocl_retry: false, only_if_vk_retry: true, litert: None });
    }
    if s.vulkan_fast_failed.load(Ordering::SeqCst) {
        steps.retain(|step| step.backend != "vulkan");
    }
    // 가속 방식: only the devices picked; the CPU stays last whatever is picked.
    // llama.cpp has no Exynos NPU: 'npu' there keeps the GPU (its NPU is LiteRT-LM's).
    let accel = local::accel_setting(app, &hw, "llama");
    let has_hexagon = steps.iter().any(|step| step.backend.starts_with("hexagon"));
    steps.retain(|step| match accel.as_str() {
        "npu" if !has_hexagon => step.backend.starts_with("opencl") || step.backend.starts_with("vulkan"),
        "npu" => step.backend.starts_with("hexagon"),
        "gpu" => step.backend.starts_with("opencl") || step.backend.starts_with("vulkan"),
        "cpu" => false,
        _ => true,
    });
    let cpu_label = if is_exynos { "Exynos ARM64 CPU" } else if is_snapdragon { "Snapdragon ARM64 CPU" } else { "ARM64 CPU" };
    let cpu_status = if steps.is_empty() {
        if is_exynos { "Exynos ARM64 CPU로 모델 불러오는 중" } else if is_snapdragon { "Snapdragon ARM64 CPU로 모델 불러오는 중" } else { "ARM64 CPU로 모델 불러오는 중" }
    } else {
        "GPU/NPU를 쓸 수 없어 ARM64 CPU로 불러오는 중"
    };
    steps.push(Step { backend: "cpu", label: cpu_label, status: cpu_status, args: strings(&["--device", "none", "-ngl", "0", "-fa", "on"]), env: Map::new(), timeout: 240_000, only_if_iova: false, only_if_ocl_retry: false, only_if_vk_retry: false, litert: None });

    let (mut started, mut last, mut reason, mut iova, mut ocl_retry, mut vk_retry) = (None, None::<Failure>, String::new(), false, false, false);
    for step in &steps {
        if step.only_if_iova && !iova || step.only_if_ocl_retry && !ocl_retry || step.only_if_vk_retry && !vk_retry {
            continue;
        }
        status(step.status.into());
        match launch(app, file, step, &threads, generation, abort, status).await {
            Ok(done) => {
                started = Some(done);
                break;
            }
            Err(error) if error.aborted => return Err(error.message),
            Err(error) => {
                match step.backend {
                    "hexagon" => {
                        iova |= error.iova;
                        if error.hex_perm {
                            s.hexagon_failed.store(true, Ordering::SeqCst);
                        }
                        reason = (if error.iova { "Hexagon NPU 메모리 한도" } else if error.hex_perm { "Hexagon NPU 권한 제한" } else { "Hexagon NPU 미지원" }).into();
                    }
                    "hexagon-nohost" => reason = "Hexagon NPU 메모리 부족".into(),
                    "opencl" => {
                        if error.oom || error.ocl_compile {
                            ocl_retry = true;
                        } else if error.no_offload {
                            s.opencl_failed.store(true, Ordering::SeqCst);
                        }
                        reason = (if error.oom { "GPU 메모리 부족" } else { "Adreno OpenCL 미지원" }).into();
                    }
                    "opencl-safe" => reason = "GPU 메모리 부족".into(),
                    "vulkan" => {
                        if error.oom || error.vk_error {
                            vk_retry = true;
                        } else if error.no_offload {
                            s.vulkan_failed.store(true, Ordering::SeqCst);
                        }
                        reason = (if error.oom { "Vulkan GPU 메모리 부족" } else { "Vulkan GPU 미지원" }).into();
                    }
                    "vulkan-safe" => {
                        s.vulkan_failed.store(true, Ordering::SeqCst);
                        reason = (if error.oom { "Vulkan GPU 메모리 부족" } else { "Vulkan GPU 호환 실패" }).into();
                    }
                    _ => {}
                }
                let _ = bridge(app, "/localai/stop", json!({})).await;
                last = Some(error);
            }
        }
    }
    let Some(started) = started else {
        if last.as_ref().is_some_and(|l| l.oom) {
            return Err(format!("기기 메모리(RAM)가 부족해 모델을 불러오지 못했습니다 (모델 {:.1}GB, 기기 {}GB). {}", bytes / 1e9, (local::total_memory() / 1e9).round(), smaller_advice(app, model, "다른 앱을 닫는 것")));
        }
        return Err(format!("로컬 AI(llama.cpp)를 시작하지 못했습니다: {}", last.map(|l| l.message).filter(|m| !m.is_empty()).unwrap_or_else(|| "알 수 없는 오류".into())));
    };
    let device = if started.layers != 0.0 { started.device.clone() } else { String::new() };
    let reason = if started.layers != 0.0 { String::new() } else if reason.is_empty() { "CPU 모드".into() } else { reason };
    save_run(app, file, json!({ "device": device, "layers": started.layers, "total": started.total, "reason": reason, "time": crate::ipc::json_number(now()) }));
    let template = async {
        let response = app.web.get(format!("http://127.0.0.1:{}/props", started.port)).timeout(Duration::from_secs(3)).send().await.ok()?;
        let root: Value = response.json().await.ok()?;
        root.get("chat_template").filter(|v| truthy(v)).map(|v| js_string(Some(v)))
    }
    .await
    .unwrap_or_default();
    if s.generation.load(Ordering::SeqCst) != generation {
        let _ = bridge(app, "/localai/stop", json!({})).await;
        return Err("다른 번역을 시작해 이 모델 불러오기를 멈췄습니다.".into());
    }
    Ok(Server { port: started.port, model: file.to_path_buf(), template, run_id: started.run_id, engine: "llama", backend: started.backend, smooth: started.smooth })
}

/// litert-accel.json: per "<backend>:<model file>", how LiteRT-LM's NPU/GPU went ("trying" while loading, then "good" or
/// "failed"). One left "trying" crashed the app before it finished: like one that failed, it is not tried again (the
/// next device is) until 가속 방식 is chosen again.
fn litert_guard(app: &App) -> Map<String, Value> {
    std::fs::read_to_string(app.config.user_data.join("local-ai").join("litert-accel.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

fn litert_mark(app: &App, key: &str, state: &str) {
    let mut guard = litert_guard(app);
    guard.insert(key.into(), json!(state));
    let path = app.config.user_data.join("local-ai").join("litert-accel.json");
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
    let _ = std::fs::write(&path, Value::Object(guard).to_string());
}

/// The LiteRT-LM steps for this model and phone, best first: the NPU (a model built for it, and a vendor runtime here),
/// then the GPU, then the CPU, as 가속 방식 allows. A model built for the NPU runs nowhere else.
fn litert_steps(model: &Value, hw: &Value, guard: &Map<String, Value>, accel: &str, name: &str, base: &Value) -> Result<Vec<Step>, String> {
    let on = |key: &str| hw.get(key).is_some_and(truthy);
    let tried = |backend: &str| guard.get(&format!("{backend}:{name}")).and_then(Value::as_str).is_some_and(|s| s == "trying" || s == "failed");
    let with = |extra: Value| {
        let mut config = base.clone();
        if let (Some(c), Some(e)) = (config.as_object_mut(), extra.as_object()) {
            c.extend(e.clone());
        }
        Some(config)
    };
    let step = |backend: &'static str, label: &'static str, status: &'static str, timeout: u64, litert: Option<Value>| Step { backend, label, status, args: Vec::new(), env: Map::new(), timeout, only_if_iova: false, only_if_ocl_retry: false, only_if_vk_retry: false, litert };
    let npu_only = local::npu_model(model);
    let vendor = if on("qualcommNpu") {
        Some(("qualcomm", "Snapdragon Hexagon NPU · LiteRT-LM", "Snapdragon NPU(LiteRT-LM)로 모델 불러오는 중 (처음엔 NPU용 컴파일로 몇 분 걸려요)", js_string(hw.get("qnnDir"))))
    } else if on("exynosNpu") {
        Some(("samsung", "Exynos NPU · LiteRT-LM", "Exynos NPU(LiteRT-LM)로 모델 불러오는 중", String::new()))
    } else if on("mediatekNpu") {
        Some(("mediatek", "MediaTek NPU · LiteRT-LM", "MediaTek NPU(LiteRT-LM)로 모델 불러오는 중 (처음엔 NPU용 컴파일로 몇 분 걸려요)", String::new()))
    } else if on("googleTensorNpu") {
        Some(("google", "Google Tensor NPU · LiteRT-LM", "Google Tensor NPU(LiteRT-LM)로 모델 불러오는 중", String::new()))
    } else {
        None
    };
    if npu_only {
        let Some((vendor, label, status, dir)) = vendor else {
            return Err("이 모델은 NPU 전용입니다. 설정 > 로컬 AI > 실행 환경에서 NPU를 쓸 수 있는지 확인하거나(Snapdragon은 NPU 런타임 받기) 다른 모델을 골라 주세요.".into());
        };
        // A model compiled ahead for one vendor's NPU runs on that vendor's only.
        if let Some(built_for) = local::npu_vendor_of_model(model).filter(|v| *v != vendor) {
            let name = match built_for { "qualcomm" => "Snapdragon", "samsung" => "Exynos", "mediatek" => "MediaTek", _ => "Google Tensor" };
            return Err(format!("이 모델은 {name} NPU 전용입니다. 이 기기에서는 다른 모델을 골라 주세요."));
        }
        // ...and for one chip: another chip's NPU of the same vendor cannot load it.
        if let Some(built_for) = local::npu_soc_of_model(model) {
            let here = local::device_soc(hw, vendor);
            if !here.is_empty() && !here.starts_with(&built_for) && !built_for.starts_with(&here) {
                return Err(format!("이 모델은 {built_for} 칩 전용입니다. 이 기기({here})에서는 다른 모델을 골라 주세요."));
            }
        }
        if accel == "gpu" || accel == "cpu" {
            return Err("이 모델은 NPU 전용입니다. 가속 방식을 자동이나 NPU로 바꿔 주세요.".into());
        }
        if tried("npu") {
            return Err("이 기기의 NPU에서 이 모델을 불러오지 못했습니다. 가속 방식을 다시 고르면 한 번 더 시도합니다.".into());
        }
        // npuJit: compiled here (NPU_Uncompiled), so LiteRtLmServer checks the NPU compiler took it.
        let jit = local::npu_vendor_of_model(model).is_none();
        return Ok(vec![step("litert-npu", label, status, 900_000, with(json!({ "backend": "npu", "npuVendor": vendor, "npuLibDir": dir, "npuJit": jit })))]);
    }
    let mut steps = Vec::new();
    if (accel == "auto" || accel == "npu" || accel == "gpu") && !tried("gpu") {
        steps.push(step("litert-gpu", "GPU · LiteRT-LM", "GPU(LiteRT-LM)로 모델 불러오는 중 (처음엔 잠시 걸려요)", 300_000, with(json!({ "backend": "gpu" }))));
    }
    let cpu_status = if steps.is_empty() { "ARM64 CPU(LiteRT-LM)로 모델 불러오는 중" } else { "GPU를 쓸 수 없어 ARM64 CPU(LiteRT-LM)로 불러오는 중" };
    steps.push(step("litert-cpu", "CPU · LiteRT-LM", cpu_status, 300_000, with(json!({ "backend": "cpu" }))));
    Ok(steps)
}

async fn start_litert(app: &Arc<App>, model: &Value, file: &Path, hw: &Value, threads: &str, generation: u64, abort: &crate::ipc::subsync::Abort, status: &(dyn Fn(String) + Sync)) -> Result<Server, String> {
    if !hw.get("litert").is_some_and(truthy) {
        return Err("이 기기에서는 LiteRT-LM을 쓸 수 없습니다.".into());
    }
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let base = json!({
        "modelPath": file.to_string_lossy(),
        "maxNumTokens": 2048,
        "threads": threads.parse::<u32>().unwrap_or(4),
        "cacheDir": js_string(hw.get("litertCacheDir")),
        "nativeLibDir": js_string(hw.get("nativeLibDir")),
    });
    let accel = local::accel_setting(app, hw, "litert");
    let steps = litert_steps(model, hw, &litert_guard(app), &accel, &name, &base)?;
    let bytes = file_size(file);
    let (mut started, mut last, mut reason) = (None, None::<Failure>, String::new());
    for step in &steps {
        let device = step.backend.trim_start_matches("litert-");
        let key = format!("{device}:{name}");
        status(step.status.into());
        if device != "cpu" {
            litert_mark(app, &key, "trying");
        }
        match launch(app, file, step, threads, generation, abort, status).await {
            Ok(done) => {
                if device != "cpu" {
                    litert_mark(app, &key, "good");
                }
                started = Some(done);
                break;
            }
            Err(error) if error.aborted => {
                if device != "cpu" {
                    litert_mark(app, &key, "");
                }
                return Err(error.message);
            }
            Err(error) => {
                if device != "cpu" {
                    litert_mark(app, &key, if error.oom { "" } else { "failed" });
                }
                reason = match (device, error.oom) {
                    ("npu", _) => "NPU(LiteRT-LM) 미지원".into(),
                    ("gpu", true) => "GPU 메모리 부족".into(),
                    ("gpu", false) => "GPU(LiteRT-LM) 미지원".into(),
                    _ => reason,
                };
                let _ = bridge(app, "/localai/stop", json!({})).await;
                last = Some(error);
            }
        }
    }
    let Some(started) = started else {
        if last.as_ref().is_some_and(|l| l.oom) {
            return Err(format!("기기 메모리(RAM)가 부족해 모델을 불러오지 못했습니다 (모델 {:.1}GB, 기기 {}GB). {}", bytes / 1e9, (local::total_memory() / 1e9).round(), smaller_advice(app, model, "다른 앱을 닫는 것")));
        }
        return Err(format!("로컬 AI(LiteRT-LM)를 시작하지 못했습니다: {}", last.map(|l| l.message).filter(|m| !m.is_empty()).unwrap_or_else(|| "알 수 없는 오류".into())));
    };
    let reason = if started.device.starts_with("CPU") && reason.is_empty() { "CPU 모드".to_string() } else if started.device.starts_with("CPU") { reason } else { String::new() };
    save_run(app, file, json!({ "engine": "litert", "device": started.device, "layers": 0, "total": 0, "reason": reason, "time": crate::ipc::json_number(now()) }));
    if state(app).generation.load(Ordering::SeqCst) != generation {
        let _ = bridge(app, "/localai/stop", json!({})).await;
        return Err("다른 번역을 시작해 이 모델 불러오기를 멈췄습니다.".into());
    }
    Ok(Server { port: started.port, model: file.to_path_buf(), template: String::new(), run_id: started.run_id, engine: "litert", backend: started.backend, smooth: started.smooth })
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64)
}

/// saveRun: where a model last ran (runs.json, shown under the model in the settings).
fn save_run(app: &App, file: &Path, run: Value) {
    let path = app.config.user_data.join("local-ai").join("runs.json");
    let mut runs = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default();
    runs.insert(file.to_string_lossy().to_string(), run);
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
    let _ = std::fs::write(&path, Value::Object(runs).to_string());
}

fn run_of(app: &App, file: &Path) -> Value {
    let path = app.config.user_data.join("local-ai").join("runs.json");
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v.get(file.to_string_lossy().as_ref()).cloned()).unwrap_or(Value::Null)
}

// --- the requests ----------------------------------------------------------------------------------------------------

const INSTRUCTION: &str = "Translate the following segment into Korean, without additional explanation.";
const HY_MT2_INSTRUCTION: &str = "Translate the following text into Korean. Note that you should only output the translated result without any additional explanation:";

fn language_template(template: &str) -> bool {
    static SOURCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bsource_lang_code\b").unwrap());
    static TARGET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\btarget_lang_code\b").unwrap());
    SOURCE.is_match(template) && TARGET.is_match(template)
}

fn translation_input(model: &Value, template: &str) -> bool {
    let mode = model.get("inputMode").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_else(|| "auto".into());
    mode == "translation" || mode == "auto" && language_template(template)
}

fn source_language(source: &str, configured: &str) -> String {
    static JA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{Hiragana}\p{Katakana}\p{Han}]").unwrap());
    static KO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Hangul}").unwrap());
    if configured != "auto" {
        return configured.into();
    }
    (if JA.is_match(source) { "ja" } else if KO.is_match(source) { "ko" } else { "en" }).into()
}

pub(crate) fn model_kind(model: &Value, template: &str) -> &'static str {
    static JAKO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)ja-ko-vn|jako").unwrap());
    static JAKO_TEMPLATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"일한 번역가|고유명사 및 용어 규칙").unwrap());
    static GEMMA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)gemma-?4").unwrap());
    static GENERAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)exaone|qwen3\.[5-9]|aya[-_ ]?(?:expanse|\d)").unwrap());
    static HY_MT2: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)hy-mt2").unwrap());
    static MOE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)a3b|30b").unwrap());
    static HY_MT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)hy-mt").unwrap());
    let name = format!("{} {} {}", js_string(model.get("id")), model.get("file").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default(), js_string(model.get("label")));
    if JAKO.is_match(&name) || JAKO_TEMPLATE.is_match(template) {
        "jako"
    } else if GEMMA.is_match(&name) || template.contains("<|turn>") {
        "gemma"
    } else if GENERAL.is_match(&name) {
        "general"
    } else if HY_MT2.is_match(&name) {
        if MOE.is_match(&name) { "hy-mt2-moe" } else { "hy-mt2" }
    } else if HY_MT.is_match(&name) {
        "hy-mt"
    } else {
        "chat"
    }
}

fn names_of(model: &Value) -> String {
    format!(
        "{} {} {}",
        js_string(model.get("id")),
        model.get("file").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default(),
        js_string(model.get("label"))
    )
}

pub(crate) fn is_gemma_4_e4b(model: &Value) -> bool {
    static E4B: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)gemma[-_ ]?4[-_ ]?e4b").unwrap());
    E4B.is_match(&names_of(model))
}

pub(crate) fn is_gemma_4_e2b(model: &Value) -> bool {
    static E2B: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)gemma[-_ ]?4[-_ ]?e2b").unwrap());
    E2B.is_match(&names_of(model))
}

/// The built-in system rules made for this Gemma 4 model (E4B's long list; a short, literal one for E2B, which copies
/// examples it is given); none for other models.
pub(crate) fn gemma_4_rules(model: &Value) -> Option<&'static str> {
    if is_gemma_4_e4b(model) {
        Some(super::GEMMA_4_E4B_TRANSLATION_RULES)
    } else if is_gemma_4_e2b(model) {
        Some(super::GEMMA_4_E2B_TRANSLATION_RULES)
    } else {
        None
    }
}

fn joined(terms: &[Term], f: impl Fn(&Term) -> String, sep: &str) -> String {
    terms.iter().map(f).collect::<Vec<_>>().join(sep)
}

fn request(source: &str, terms: &[Term], kind: &str, before: &[String], cast: &[String], rules: &super::run::Rules, gemma_rules: Option<&str>) -> Value {
    let user = |content: String| json!([{ "role": "user", "content": content }]);
    let extra = if rules.extra.is_empty() { None } else { Some(format!("Additional rules from the user (follow these first where they differ):\n{}", rules.extra)) };
    let with = |mut body: Value, sampling: Value| {
        if let (Some(b), Some(s)) = (body.as_object_mut(), sampling.as_object()) {
            b.extend(s.clone());
        }
        body
    };
    match kind {
        "jako" => {
            let mut messages = Vec::new();
            if !terms.is_empty() {
                messages.push(json!({ "role": "system", "content": joined(terms, |t| format!("{}={}", t.ja, t.ko), ",") }));
            }
            messages.push(json!({ "role": "user", "content": source }));
            json!({ "messages": messages, "temperature": 0.1, "top_p": 0.9, "repeat_penalty": 1.05 })
        }
        "hy-mt2" | "hy-mt2-moe" => {
            let sampling = if kind == "hy-mt2-moe" { json!({ "temperature": 0.7, "top_p": 1, "top_k": 0, "repeat_penalty": 1 }) } else { json!({ "temperature": 0.7, "top_p": 0.6, "top_k": 20, "repeat_penalty": 1.05 }) };
            let reference = if terms.is_empty() { String::new() } else { format!("Reference the following translations:\n{}\n\n", joined(terms, |t| format!("{} translates to {}", t.ja, t.ko), "\n")) };
            if kind == "hy-mt2" && !before.is_empty() {
                return with(json!({ "messages": user(format!("[Background Information]\n{}\n\n{reference}Please translate the following text into Korean, taking the provided background information into consideration.\n\n[Source Text]\n{source}", before.join("\n"))) }), sampling);
            }
            with(json!({ "messages": user(format!("{reference}{HY_MT2_INSTRUCTION}\n\n{source}")) }), sampling)
        }
        "gemma" | "general" => {
            let mut parts = Vec::new();
            if !terms.is_empty() {
                parts.push(format!("Names and terms (use these Korean spellings):\n{}", joined(terms, |t| format!("{} = {}", t.ja, t.ko), "\n")));
            }
            if !before.is_empty() {
                parts.push(format!("Previous lines (context only, do not translate them):\n{}", before.join("\n")));
            }
            parts.push(format!("Translate this line:\n{source}"));
            let mut system: Vec<String> = if !rules.custom.is_empty() {
                vec![rules.custom.clone()]
            } else if let Some(gemma) = gemma_rules {
                vec![gemma.to_string()]
            } else {
                vec![
                    "You translate Japanese anime subtitles into natural spoken Korean, keeping each speaker's tone (반말 or 존댓말 as the scene calls for).".into(),
                    "Words for family follow the speaker: お兄ちゃん / 兄さん → 형 from a boy, 오빠 from a girl; お姉ちゃん / 姉さん → 누나 from a boy, 언니 from a girl.".into(),
                    "A speaker's name or a sound in brackets at the start stays in brackets, translated: （創太） → (소타), （ため息） → (한숨). Keep the line breaks.".into(),
                ]
            };
            if !cast.is_empty() {
                system.push(format!("Main characters (Japanese name = Korean spelling, gender):\n{}", cast.join("\n")));
            }
            system.extend(extra);
            system.push("Answer with the Korean line only: no notes, quotes or romanization.".into());
            json!({ "messages": [{ "role": "system", "content": system.join("\n") }, { "role": "user", "content": parts.join("\n\n") }], "temperature": 0.3, "top_p": 0.95, "top_k": 64, "chat_template_kwargs": { "enable_thinking": false } })
        }
        "hy-mt" => {
            let content = if terms.is_empty() { format!("{INSTRUCTION}\n\n{source}") } else { format!("参考下面的翻译：\n{}\n\n{INSTRUCTION}\n\n{source}", joined(terms, |t| format!("{} 翻译成 {}", t.ja, t.ko), "\n")) };
            json!({ "messages": user(content), "temperature": 0.7, "top_p": 0.6, "top_k": 20, "repeat_penalty": 1.05 })
        }
        _ => {
            let mut instruction = vec![if rules.custom.is_empty() { INSTRUCTION.to_string() } else { rules.custom.clone() }];
            instruction.extend(extra);
            let instruction = instruction.join("\n");
            let content = if terms.is_empty() { format!("{instruction}\n\n{source}") } else { format!("This is a line from a Japanese anime. Use these Korean translations:\n{}\n\n{instruction}\n\n{source}", joined(terms, |t| format!("{} = {}", t.ja, t.ko), "\n")) };
            json!({ "messages": user(content), "temperature": 0.7, "top_p": 0.8, "top_k": 20, "repeat_penalty": 1.05 })
        }
    }
}

/// clean(): the model's answer without wrappers, as many last lines as the source has.
pub fn clean(output: &str, original: &str) -> String {
    static END_MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<\|[a-z_]+\|>").unwrap());
    static TARGET_EDGES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^<target>|</target>$").unwrap());
    static FENCE_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^```(?:text|plaintext|korean|ko)?\s*").unwrap());
    static FENCE_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*```$").unwrap());
    static LABELLED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<target>(.*?)</target>").unwrap());
    let value = END_MARK.replace_all(output, "").replace("\r\n", "\n").replace('\r', "\n");
    let value = super::js_trim(&TARGET_EDGES.replace_all(&super::js_trim(&value), ""));
    let value = FENCE_START.replace(&value, "").to_string();
    let mut value = super::js_trim(&FENCE_END.replace(&value, ""));
    if let Some(labelled) = LABELLED.captures(&value).map(|c| super::js_trim(&c[1])).filter(|l| !l.is_empty()) {
        value = labelled;
    }
    let lines: Vec<&str> = value.split('\n').map(str::trim_end).filter(|l| !l.is_empty()).collect();
    let wanted = original.split('\n').filter(|l| !l.is_empty()).count().max(1);
    lines[lines.len().saturating_sub(wanted)..].join("\n")
}

fn kana_left(text: &str) -> bool {
    text.chars().any(|c| ('\u{3040}'..='\u{309f}').contains(&c) || ('\u{30a0}'..='\u{30fa}').contains(&c) || ('\u{30fd}'..='\u{30ff}').contains(&c))
}

pub struct Lines<'a> {
    pub texts: Vec<String>,
    pub model_id: String,
    pub context: &'a Value,
    pub rules: &'a super::run::Rules,
    pub abort: &'a crate::ipc::subsync::Abort,
    pub progress: &'a (dyn Fn(usize, usize) + Sync),
    pub status: &'a (dyn Fn(String) + Sync),
    pub on_line: &'a (dyn Fn(usize, String) + Sync),
    /// The index of the line to translate next (None: none left).
    pub pick: &'a (dyn Fn() -> Option<usize> + Sync),
}

/// The last line of a llama-server log that says what went wrong (a GGML_ABORT, an OpenCL error, ...).
fn error_line(log: &str) -> Option<String> {
    static ERROR_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i) E |error|failed|abort|assert|invalid|exception").unwrap());
    log.lines().map(str::trim).filter(|l| !l.is_empty()).rev().find(|l| ERROR_LINE.is_match(l)).map(|l| l.chars().take(200).collect())
}

/// Whether the log shows the server crashed by itself (an assert, an abort, a driver error) rather than being killed.
fn crashed_in_log(log: &str) -> bool {
    static CRASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)GGML_ASSERT|GGML_ABORT|ggml_opencl: .*error|\berror -?\d+ at \S+:\d+|Fatal signal|SIGSEGV|SIGABRT|SIGBUS|terminate called|VK_ERROR_DEVICE_LOST|ErrorDeviceLost|device lost on").unwrap());
    CRASH.is_match(log)
}

/// What the user calls the device a backend runs on, for "… stopped, loading again another way".
fn backend_name(backend: &str) -> &'static str {
    if backend.starts_with("opencl") {
        "Adreno GPU(OpenCL)"
    } else if backend.starts_with("hexagon") {
        "Hexagon NPU"
    } else if backend.starts_with("vulkan") {
        "Vulkan GPU"
    } else {
        "가속기"
    }
}

/// translateLines(): every line once, two at a time (one on LiteRT-LM); failed lines are left out. A GPU/NPU server
/// that crashes mid-way is not tried again this session: the model is loaded the next way (down to the CPU) and the
/// lines it was answering are asked again.
pub async fn translate_lines(app: &Arc<App>, job: Lines<'_>) -> Result<usize, String> {
    static LETTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{L}").unwrap());
    static HANGUL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Hangul}").unwrap());
    static DEVICE_LOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)ErrorDeviceLost|VK_ERROR_DEVICE_LOST|device lost on").unwrap());
    let list = local::models(app);
    let model = list.iter().find(|m| m["id"] == json!(job.model_id)).or_else(|| list.iter().find(|m| m["installed"] == json!(true))).cloned();
    let Some(model) = model else { return Err("로컬 AI 모델이 없습니다. 설정 > 자막 자동 번역에서 모델을 받아 주세요.".into()) };
    let file = local::path_of(app, &model);
    let characters: Vec<Value> = job.context.get("characters").and_then(Value::as_array).cloned().unwrap_or_default();
    let names = character_terms(&characters);
    let gemma_rules = gemma_4_rules(&model);
    let cast: Vec<String> = characters
        .iter()
        .take(15)
        .filter_map(|c| {
            let native = text(c.get("native").unwrap_or(&Value::Null));
            let full = names.iter().find(|t| t.ja == native.trim())?;
            let gender = text(c.get("gender").unwrap_or(&Value::Null)).to_lowercase();
            Some(format!("{} = {}{}", full.ja, full.ko, if gender == "male" || gender == "female" { format!(" ({gender})") } else { String::new() }))
        })
        .collect();
    let custom = model.get("customPrompt").filter(|v| truthy(v)).map(|v| js_string(Some(v)));
    let configured = model.get("sourceLanguage").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_else(|| "auto".into());
    let s = state(app);
    let (done, translated) = (AtomicUsize::new(0), AtomicUsize::new(0));
    // Lines whose answer a crashed server never gave: the next server asks them first.
    let redo = Mutex::new(Vec::<usize>::new());
    let total = job.texts.len();
    (job.progress)(0, total);
    loop {
        if job.abort.is() {
            return Ok(translated.load(Ordering::SeqCst));
        }
        let server = match start(app, &model, job.abort, job.status).await {
            Ok(server) => server,
            Err(error) if translated.load(Ordering::SeqCst) == 0 => return Err(error),
            Err(_) => return Ok(translated.load(Ordering::SeqCst)),
        };
        let language_input = translation_input(&model, &server.template);
        if !server.template.is_empty() && model.get("translationOnly").is_some_and(truthy) != language_template(&server.template) {
            let mut run = run_of(app, &file).as_object().cloned().unwrap_or_default();
            run.insert("languageTemplate".into(), json!(language_template(&server.template)));
            save_run(app, &file, Value::Object(run));
        }
        let kind = if model.get("inputMode") == Some(&json!("chat")) { "chat" } else { model_kind(&model, &server.template) };
        let engine_name = if server.engine == "litert" { "LiteRT-LM" } else { "llama.cpp" };
        let accelerated = server.engine == "llama" && server.backend != "cpu";
        let smooth = server.smooth == "high" || server.smooth == "mid";
        let gen = gen_setting(app);
        let ask = |body: Value, source: &str| {
            let body = {
                let mut body = body;
                if body.get("max_tokens").is_none() {
                    body["max_tokens"] = json!(512.min(48 + source.encode_utf16().count() * 3));
                }
                body["stream"] = json!(false);
                body
            };
            struct BusyGuard<'a>(&'a AtomicUsize);
            impl Drop for BusyGuard<'_> {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            async move {
                s.busy.fetch_add(1, Ordering::SeqCst);
                let _guard = BusyGuard(&s.busy);
                let response = super::cloud::client().post(format!("http://127.0.0.1:{}/v1/chat/completions", server.port)).timeout(Duration::from_secs(120)).json(&body).send().await.map_err(|e| if e.is_timeout() { "The operation was aborted due to timeout".to_string() } else { "fetch failed".to_string() })?;
                if !response.status().is_success() {
                    return Err(format!("{} HTTP {}", engine_name, response.status().as_u16()));
                }
                let root: Value = response.json().await.map_err(|e| e.to_string())?;
                Ok(root.pointer("/choices/0/message/content").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default())
            }
        };
        // fatal: stop and report; crash: this GPU/NPU server died, load the next way and go on.
        let (fatal, crash) = (Mutex::new(None::<String>), Mutex::new(None::<String>));
        let worker = || async {
            while fatal.lock().is_none() && crash.lock().is_none() && !job.abort.is() {
                let next = redo.lock().pop();
                let Some(index) = next.or_else(|| (job.pick)()) else { break };
                let begun = Instant::now();
                let source = &job.texts[index];
                let body = if language_input {
                    json!({ "messages": [{ "role": "user", "content": source }], "temperature": 0, "chat_template_kwargs": { "type": "text", "source_lang_code": source_language(source, &configured), "target_lang_code": "ko" } })
                } else if let Some(prompt) = &custom {
                    static SLOT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{(text|source_lang|target_lang)\}").unwrap());
                    let content = SLOT.replace_all(prompt, |c: &regex::Captures| match &c[1] {
                        "text" => source.clone(),
                        "source_lang" => source_language(source, &configured),
                        _ => "ko".into(),
                    });
                    json!({ "messages": [{ "role": "user", "content": content }], "temperature": 0.3 })
                } else {
                    let mut terms = terms_for(source, &names);
                    terms.extend(speaker_terms(source, &characters));
                    let before: Vec<String> = job.texts[index.saturating_sub(2)..index].to_vec();
                    request(source, &terms, kind, &before, &cast, job.rules, gemma_rules)
                };
                let mut body = body;
                apply_gen(&mut body, &gen);
                let mut result = Ok(String::new());
                for attempt in 0..3 {
                    if job.abort.is() {
                        break;
                    }
                    let mut asked = body.clone();
                    if attempt > 0 {
                        // Asked again the same way, a model gives the same answer (LiteRT-LM samples with a fixed
                        // seed): a retry samples warmer, with a seed of its own.
                        let warmer = asked.get("temperature").and_then(Value::as_f64).unwrap_or(0.0).max(0.5);
                        asked["temperature"] = json!(warmer);
                        asked["seed"] = json!(attempt);
                    }
                    let asked_res = tokio::select! {
                        r = ask(asked, source) => r,
                        _ = job.abort.wait() => break,
                    };
                    result = asked_res.map(|out| clean(&out, source));
                    let Ok(text) = &mut result else { break };
                    if language_input && LETTER.is_match(text) && !HANGUL.is_match(text) {
                        text.clear();
                    }
                    if !text.is_empty() && !kana_left(text) {
                        break;
                    }
                }
                if job.abort.is() {
                    break;
                }
                match result {
                    Ok(text) if !text.is_empty() => {
                        translated.fetch_add(1, Ordering::SeqCst);
                        (job.on_line)(index, text);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let st = bridge(app, "/localai/status", json!({ "runId": server.run_id, "logTail": 16384 })).await.ok();
                        // A lost Vulkan device leaves llama-server running, answering every line with an error: stop it and
                        // load the next way, as when it dies.
                        let lost = accelerated && st.as_ref().is_some_and(|st| !st.get("exited").is_some_and(truthy) && DEVICE_LOST.is_match(&js_string(st.get("logChunk"))));
                        if lost {
                            {
                                let mut current = s.server.lock();
                                if current.as_ref().is_some_and(|c| c.run_id == server.run_id) {
                                    *current = None;
                                }
                            }
                            let _ = bridge(app, "/localai/stop", json!({})).await;
                            redo.lock().push(index);
                            crash.lock().get_or_insert("GPU device lost".into());
                            continue;
                        }
                        if let Some(st) = st.filter(|st| st.get("exited").is_some_and(truthy)) {
                            {
                                let mut current = s.server.lock();
                                if current.as_ref().is_some_and(|c| c.run_id == server.run_id) {
                                    *current = None;
                                }
                            }
                            let log = st.get("logChunk").map(|v| js_string(Some(v))).unwrap_or_default();
                            let crashed = st.get("crashed").is_some_and(truthy) || crashed_in_log(&log);
                            if st.get("killedBySystem").is_some_and(truthy) && !crashed {
                                *fatal.lock() = Some(format!("기기 메모리 부족으로 로컬 AI가 종료되었습니다. {}", smaller_advice(app, &model, "다른 앱을 닫는 것")));
                            } else {
                                let why = error_line(&log).or_else(|| st.get("error").filter(|v| truthy(v)).map(|v| js_string(Some(v)))).unwrap_or_else(|| format!("code {}", js_string(st.get("exitCode"))));
                                if accelerated {
                                    redo.lock().push(index);
                                    crash.lock().get_or_insert(why);
                                    continue;
                                }
                                *fatal.lock() = Some(format!("로컬 AI({engine_name})가 예기치 않게 종료되었습니다 ({why})."));
                            }
                        }
                        if s.server.lock().is_none() {
                            fatal.lock().get_or_insert(error);
                        }
                    }
                }
                touch(app);
                (job.progress)(done.fetch_add(1, Ordering::SeqCst) + 1, total);
                if smooth && !job.abort.is() {
                    tokio::time::sleep(begun.elapsed().mul_f64(GPU_REST).min(GPU_REST_MAX)).await;
                }
            }
        };
        // LiteRT-LM's engine and OpenCL's one slot answer one request at a time; a smooth GPU one line at a time as well
        // (see GPU_REST).
        let parallel = if server.engine == "litert" || server.backend.starts_with("opencl") || smooth { 1 } else { PARALLEL };
        futures_util::future::join_all((0..parallel).map(|_| worker())).await;
        if let Some(fatal) = fatal.into_inner() {
            return if translated.load(Ordering::SeqCst) == 0 { Err(fatal) } else { Ok(translated.load(Ordering::SeqCst)) };
        }
        if crash.into_inner().is_none() || job.abort.is() {
            return Ok(translated.load(Ordering::SeqCst));
        }
        if server.backend.starts_with("opencl") {
            s.opencl_failed.store(true, Ordering::SeqCst);
        } else if server.backend.starts_with("hexagon") {
            s.hexagon_failed.store(true, Ordering::SeqCst);
        } else if server.backend == "vulkan" {
            s.vulkan_fast_failed.store(true, Ordering::SeqCst);
        } else if server.backend.starts_with("vulkan") {
            s.vulkan_failed.store(true, Ordering::SeqCst);
        }
        (job.status)(format!("{}에서 로컬 AI가 멈춰 다른 방식으로 다시 불러오는 중", backend_name(server.backend)));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cleans() {
        assert_eq!(super::clean("```text\n안녕<|im_end|>\n```", "こんにちは"), "안녕");
        assert_eq!(super::clean("앞 <target>안녕</target> 뒤", "x"), "안녕");
        assert_eq!(super::clean("하나\n둘\n셋", "a\nb"), "둘\n셋");
    }

    #[test]
    fn crash_logs() {
        let opencl = "srv  update_slots: id 0 | task 3 | prompt processing\nggml_opencl: clEnqueueNDRangeKernel error -5 at ggml-opencl.cpp:9120\n";
        assert!(super::crashed_in_log(opencl));
        assert_eq!(super::error_line(opencl).as_deref(), Some("ggml_opencl: clEnqueueNDRangeKernel error -5 at ggml-opencl.cpp:9120"));
        assert!(super::crashed_in_log("/ggml/src/ggml-backend.cpp:1234: GGML_ASSERT(x) failed"));
        assert!(!super::crashed_in_log("srv  log_server_r: request: POST /v1/chat/completions 127.0.0.1 200"));
        assert_eq!(super::backend_name("opencl-safe"), "Adreno GPU(OpenCL)");
    }

    #[test]
    fn gemma_4_e4b() {
        use super::super::run::Rules;
        use serde_json::{json, Value};
        assert!(super::is_gemma_4_e4b(&json!({ "id": "gemma-4-e4b" })));
        assert!(super::is_gemma_4_e4b(&json!({ "id": "custom-1", "file": "gemma-4-E4B-it-Q4_K_M.gguf" })));
        assert!(!super::is_gemma_4_e4b(&json!({ "id": "gemma-4-e2b" })));
        assert!(!super::is_gemma_4_e4b(&json!({ "id": "gemma-4-26b-a4b" })));
        let system = |rules: &Rules, model: Value| super::request("こんにちは", &[], "gemma", &[], &[], rules, super::gemma_4_rules(&model))["messages"][0]["content"].as_str().unwrap().to_string();
        let rules = Rules::default();
        assert!(system(&rules, json!({ "id": "gemma-4-e4b" })).starts_with(super::super::GEMMA_4_E4B_TRANSLATION_RULES));
        assert!(system(&rules, json!({ "id": "gemma-3-4b" })).starts_with("You translate Japanese anime subtitles"));
        let custom = Rules { custom: "내 규칙".into(), ..Rules::default() };
        assert!(system(&custom, json!({ "id": "gemma-4-e4b" })).starts_with("내 규칙"));
        // E2B gets its own short rules, with no name it could copy into lines that have none.
        let e2b = json!({ "id": "file:/x/gemma-4-E2B-it_qualcomm_sm8750.litertlm", "label": "gemma-4-E2B-it_qualcomm_sm8750.litertlm" });
        assert!(super::is_gemma_4_e2b(&e2b) && !super::is_gemma_4_e4b(&e2b));
        assert!(system(&rules, e2b).starts_with(super::super::GEMMA_4_E2B_TRANSLATION_RULES));
        assert!(!super::super::GEMMA_4_E2B_TRANSLATION_RULES.contains("소타"));
        // LiteRT-LM's Gemma 4 E4B gets the same rules and the Gemma prompt.
        assert!(super::is_gemma_4_e4b(&json!({ "id": "gemma-4-e4b-litert", "file": "gemma-4-E4B-it.litertlm" })));
        assert!(super::is_gemma_4_e4b(&json!({ "id": "file:/sdcard/gemma-4-E4B-it.litertlm", "label": "gemma-4-E4B-it.litertlm" })));
        assert!(!super::is_gemma_4_e4b(&json!({ "id": "gemma-4-e2b-litert", "file": "gemma-4-E2B-it.litertlm" })));
        assert_eq!(super::model_kind(&json!({ "id": "gemma-4-e4b-litert", "file": "gemma-4-E4B-it.litertlm" }), ""), "gemma");
    }

    #[test]
    fn litert_steps() {
        use serde_json::{json, Map, Value};
        let steps = |model: Value, hw: Value, guard: Value, accel: &str| {
            super::litert_steps(&model, &hw, guard.as_object().unwrap_or(&Map::new()), accel, "m.litertlm", &json!({})).map(|list| list.iter().map(|s| s.backend).collect::<Vec<_>>())
        };
        let plain = json!({ "id": "gemma-4-e2b-litert", "file": "gemma-4-E2B-it.litertlm" });
        let npu = json!({ "id": "gemma-4-e2b-litert-npu", "file": "gemma-4-E2B-it_NPU_Uncompiled.litertlm" });
        let snapdragon = json!({ "litert": true, "qualcommNpu": true, "qnnDir": "/q" });
        assert_eq!(steps(plain.clone(), snapdragon.clone(), json!({}), "auto").unwrap(), ["litert-gpu", "litert-cpu"]);
        assert_eq!(steps(plain.clone(), snapdragon.clone(), json!({}), "cpu").unwrap(), ["litert-cpu"]);
        assert_eq!(steps(plain.clone(), snapdragon.clone(), json!({ "gpu:m.litertlm": "trying" }), "auto").unwrap(), ["litert-cpu"]);
        assert_eq!(steps(npu.clone(), snapdragon.clone(), json!({}), "auto").unwrap(), ["litert-npu"]);
        assert!(steps(npu.clone(), snapdragon.clone(), json!({ "npu:m.litertlm": "failed" }), "auto").is_err());
        assert!(steps(npu.clone(), json!({ "litert": true }), json!({}), "auto").is_err());
        assert!(steps(npu.clone(), snapdragon.clone(), json!({}), "cpu").is_err());
        let tensor_g5 = json!({ "id": "gemma-4-e2b-litert-tensor-g5", "file": "gemma-4-E2B-it_Google_Tensor_G5.litertlm" });
        assert!(steps(tensor_g5.clone(), snapdragon.clone(), json!({}), "auto").is_err());
        let tensor_built = super::litert_steps(&tensor_g5, &json!({ "litert": true, "googleTensorNpu": true }), &Map::new(), "auto", "m", &json!({})).unwrap();
        assert_eq!(tensor_built[0].litert.as_ref().unwrap()["npuJit"], json!(false));
        assert_eq!(steps(tensor_g5, json!({ "litert": true, "googleTensorNpu": true }), json!({}), "auto").unwrap(), ["litert-npu"]);
        let mediatek_built = super::litert_steps(&npu, &json!({ "litert": true, "mediatekNpu": true }), &Map::new(), "auto", "m", &json!({})).unwrap();
        assert_eq!(mediatek_built[0].litert.as_ref().unwrap()["npuVendor"], json!("mediatek"));
        assert_eq!(mediatek_built[0].litert.as_ref().unwrap()["npuJit"], json!(true));
        // A model compiled for one Snapdragon runs only on that chip (SM8750-AC still counts as SM8750).
        let sm8750 = json!({ "file": "gemma-4-E2B-it_qualcomm_sm8750.litertlm" });
        let on_chip = |soc: &str| steps(sm8750.clone(), json!({ "litert": true, "qualcommNpu": true, "qualcommSoc": soc }), json!({}), "auto");
        assert_eq!(on_chip("SM8750").unwrap(), ["litert-npu"]);
        assert_eq!(on_chip("SM8750-AC").unwrap(), ["litert-npu"]);
        assert_eq!(on_chip("").unwrap(), ["litert-npu"]);
        assert!(on_chip("SM8650").unwrap_err().contains("SM8750 칩 전용"));
        let qcs = json!({ "file": "gemma-4-E2B-it_Qualcomm_QCS8275.litertlm" });
        assert!(steps(qcs, json!({ "litert": true, "qualcommNpu": true, "qualcommSoc": "SM8750" }), json!({}), "auto").is_err());
        let built = super::litert_steps(&json!({ "file": "x_NPU.litertlm" }), &json!({ "exynosNpu": true }), &Map::new(), "npu", "m", &json!({ "modelPath": "/m" })).unwrap();
        assert_eq!(built[0].litert.as_ref().unwrap()["npuVendor"], json!("samsung"));
        assert_eq!(built[0].litert.as_ref().unwrap()["modelPath"], json!("/m"));
    }
}
