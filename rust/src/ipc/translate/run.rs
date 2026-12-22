//! subtitle-translator.cjs' translate(): a subtitle translated by the picked API or the local AI (the other taking over
//! when one stops), one run per file and provider that later callers join, the lines kept as they come so a stopped run
//! goes on from where it was, the finished translation cached by what made it. main.cjs' subtitle:translate,
//! subtitle:cancel and subtitle:jump, the work's context from AniList, and the downloads' translations come here too
//! (translator:ready and translator:translate for Node's subtitle:prepare).

use super::cloud::{self, CloudJob};
use super::{key_of, local, read};
use crate::ipc::subsync::Abort;
use crate::ipc::{js_number, js_string, text, truthy, Answer};
use crate::server::App;
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

const PROMPT_VERSION: &str = "prompt-3";
const HYDROGEN_PROMPT_VERSION: &str = "prompt-hydrogen-1";
const FLASH_38_PROMPT_VERSION: &str = "prompt-flash38-1";
const LOCAL_PROMPT_VERSION: &str = "local-4";
const CANCELED: &str = "번역을 취소했습니다.";
/// A novel's paragraphs (read/translate.rs) in place of the subtitle rules.
const NOVEL_RULES: &str = "- Translate the novel's paragraphs into natural literary Korean: narration in the plain past form (-었다), dialogue in the speech level (반말 or 존댓말) the speakers' relationship calls for.
- Keep every sentence and its nuance: do not summarize, shorten, explain or add anything.
- Spell names, places and terms the same way throughout, transliterated into Hangul the Korean way; never leave kana, Chinese characters or romanized names in the text.
- Keep quotation marks, ellipses and line breaks as the paragraph has them. A chapter heading stays a heading.";

/// Whether the text is a novel's rather than a subtitle's.
pub(super) fn is_novel(context: &Value) -> bool {
    context.get("kind").and_then(Value::as_str) == Some("novel")
}

/// The user's 번역 프롬프트: `custom` in place of the app's rules, `extra` after them.
#[derive(Clone, Default)]
pub struct Rules {
    pub extra: String,
    pub custom: String,
}

/// One distinct line: its id, the cue's text as it is (raw) and what the engines get.
pub struct Line {
    pub i: usize,
    pub raw: String,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ListenerKind {
    Player,
    Prepare,
    Download,
}

#[derive(Default)]
pub struct State {
    running: Mutex<HashMap<String, Arc<Job>>>,
    /// Player-initiated cancel IDs received before the request entered `running` (e.g. while fetching AniList context).
    canceled_ids: Mutex<HashSet<i64>>,
    /// Bumped whenever the player closes (`cancel_player_runs`): aborts in-flight player/prepare setups before they start.
    player_epoch: AtomicU64,
    /// anilistStory's answers (only the ones that came).
    stories: Mutex<HashMap<i64, Value>>,
}

struct Listener {
    id: Option<f64>,
    kind: ListenerKind,
    /// The id translate:progress events carry (None: nobody hears them).
    event: Option<Value>,
    left: Abort,
}

#[derive(Default)]
struct Control {
    jump: Mutex<Option<Box<dyn Fn(f64) + Send + Sync>>>,
    done: Mutex<Option<Box<dyn Fn() -> Vec<Value> + Send + Sync>>>,
}

struct Job {
    listeners: Mutex<Vec<Arc<Listener>>>,
    abort: Arc<Abort>,
    control: Control,
    result: tokio::sync::watch::Receiver<Option<Result<Value, String>>>,
}

/// A run's news to the one who asked: the player's event, or a novel's ("read:…"), which its reader hears its own way.
fn tell(app: &App, id: &Value, fields: &Map<String, Value>) {
    if let Some(novel) = id.as_str().and_then(|i| i.strip_prefix("read:")) {
        return crate::read::translate::progress(app, novel, fields);
    }
    let mut out = Map::new();
    out.insert("id".into(), id.clone());
    out.extend(fields.clone());
    app.send("translate:progress", &Value::Object(out));
}

/// A translated file's lines: [(the start of its cue in seconds, its text)].
pub(crate) fn cue_lines(file: &Path) -> Vec<(f64, String)> {
    parse_vtt(&std::fs::read_to_string(file).unwrap_or_default()).iter().map(|c| (seconds(&c.timing), plain(&c.text))).collect()
}

/// A text as a cue that reads back as the same (cue_lines).
pub(crate) fn cue_text(text: &str) -> String {
    escape_cue(text)
}

impl Job {
    fn emit(&self, app: &App, value: Value) {
        let listeners = self.listeners.lock().clone();
        for listener in listeners {
            if let (Some(id), Value::Object(fields)) = (&listener.event, &value) {
                tell(app, id, fields);
            }
        }
    }
}

pub struct Options {
    pub file: PathBuf,
    pub title: String,
    pub provider: String,
    pub context: Value,
    pub playing: f64,
    pub fresh: bool,
    pub only: bool,
    pub any_side: bool,
    pub lines_key: String,
    pub partial: bool,
}

impl Options {
    pub fn new(file: PathBuf, title: String, provider: String, context: Value) -> Self {
        Self { file, title, provider, context, playing: 0.0, fresh: false, only: false, any_side: false, lines_key: String::new(), partial: false }
    }
}

// --- SHA-1 (the cache's file names are Node's crypto sha1) -------------------------------------------------------

pub fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut message = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bits.to_be_bytes());
    for chunk in message.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (t, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[t] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for t in 16..80 {
            w[t] = (w[t - 3] ^ w[t - 8] ^ w[t - 14] ^ w[t - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (t, word) in w.iter().enumerate() {
            let (f, k) = match t {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let next = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

// --- the subtitle's text ------------------------------------------------------------------------------------------

struct Cue {
    timing: String,
    text: String,
}

fn parse_vtt(text: &str) -> Vec<Cue> {
    static GAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{2,}").unwrap());
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace('\r', "");
    GAP.split(&text)
        .filter_map(|block| {
            let lines: Vec<&str> = block.split('\n').collect();
            let at = lines.iter().position(|l| l.contains("-->"))?;
            Some(Cue { timing: lines[at].to_string(), text: lines[at + 1..].join("\n") })
        })
        .collect()
}

fn plain(text: &str) -> String {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    super::js_trim(&TAG.replace_all(text, "").replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&"))
}

fn untagged(text: &str) -> String {
    static ASS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\\[^}]*\}").unwrap());
    static EDGES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[ \t]+|[ \t]+$").unwrap());
    super::js_trim(&EDGES.replace_all(&ASS.replace_all(text, ""), ""))
}

fn position_tag(text: &str) -> String {
    static AN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\\an[1-9]\}").unwrap());
    AN.find(text).map(|m| m.as_str().to_string()).unwrap_or_default()
}

fn escape_cue(text: &str) -> String {
    static GAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{2,}").unwrap());
    GAP.replace_all(&text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"), "\n").replace("-->", "→")
}

/// The start of a cue's timing in seconds (NaN when it is not a time).
fn seconds(timing: &str) -> f64 {
    let first = super::js_trim(timing).split(char::is_whitespace).next().unwrap_or("").replace(',', ".");
    first.split(':').fold(0.0, |sum, part| sum * 60.0 + if part.trim().is_empty() { 0.0 } else { part.trim().parse::<f64>().unwrap_or(f64::NAN) })
}

/// NOTE translated-by in a cached file: the models that did its lines.
fn models_in(file: &Path) -> Map<String, Value> {
    use std::io::Read;
    static LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^translated-by: (.+)$").unwrap());
    static ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.+)=(\d+)$").unwrap());
    let mut head = vec![0u8; 1024];
    let read = std::fs::File::open(file).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    let head = String::from_utf8_lossy(&head[..read]).into_owned();
    let list = LINE.captures(&head).map(|c| c[1].to_string()).unwrap_or_default();
    list.split("; ").filter_map(|item| ITEM.captures(item)).map(|c| (c[1].to_string(), json!(c[2].parse::<f64>().unwrap_or(0.0)))).collect()
}

// --- settings -----------------------------------------------------------------------------------------------------

fn provider_of(provider: &str) -> &str {
    if provider == "gemini" { "cloud" } else { provider }
}

fn cloud_key(settings: &Map<String, Value>) -> bool {
    let picked = settings.get("cloud").and_then(Value::as_str).unwrap_or("gemini");
    !key_of(settings, picked).is_empty() || cloud::CLOUDS.iter().any(|c| !key_of(settings, c.id).is_empty())
}

fn local_ready(app: &App, settings: &Map<String, Value>) -> bool {
    let id = js_string(settings.get("localModel"));
    local::models(app).iter().any(|m| m.get("id") == Some(&json!(id)) && m.get("installed").is_some_and(truthy))
}

/// ready(provider): 'local', 'cloud' (or 'gemini'), or '' for either.
pub fn ready(app: &App, provider: &str) -> bool {
    let settings = read(app);
    match provider_of(provider) {
        "local" => local_ready(app, &settings),
        "cloud" => cloud_key(&settings),
        _ => auto_provider(app, &settings).is_some(),
    }
}

fn auto_provider(app: &App, settings: &Map<String, Value>) -> Option<&'static str> {
    if cloud_key(settings) {
        Some("cloud")
    } else if local_ready(app, settings) {
        Some("local")
    } else {
        None
    }
}

fn strings(settings: &Map<String, Value>, name: &str) -> Vec<String> {
    settings.get(name).and_then(Value::as_array).map(|l| l.iter().map(|v| js_string(Some(v))).collect()).unwrap_or_default()
}

pub(crate) fn model_for(settings: &Map<String, Value>, api: &str) -> String {
    let field = |name: &str| text(settings.get(name).unwrap_or(&Value::Null));
    let or = |value: String, fallback: &dyn Fn() -> String| if value.is_empty() { fallback() } else { value };
    match api {
        "gemini" => or(field("model"), &|| or(super::gemini_default(&strings(settings, "models")), &|| "gemini-flash-latest".into())),
        "openai" => field("openaiModel"),
        "deepl" => String::new(),
        "qwen" => or(field("qwenModel"), &|| "qwen-plus".into()),
        "claude" => or(field("claudeModel"), &|| {
            let models = strings(settings, "claudeModels");
            if models.iter().any(|m| m == cloud::CLAUDE_DEFAULT) { cloud::CLAUDE_DEFAULT.into() } else { models.first().cloned().filter(|m| !m.is_empty()).unwrap_or_else(|| cloud::CLAUDE_DEFAULT.into()) }
        }),
        "raon" => or(field("raonModel"), &|| strings(settings, "raonModels").first().cloned().filter(|m| !m.is_empty()).unwrap_or_else(|| "raon-1-mini".into())),
        _ => or(field("exaoneModel"), &|| strings(settings, "exaoneModels").first().cloned().filter(|m| !m.is_empty()).unwrap_or_else(|| cloud::EXAONE_MODEL.into())),
    }
}

/// local-ai.cjs' promptVersion(model).
fn local_prompt_version(model: Option<&Value>) -> String {
    let Some(model) = model else { return String::new() };
    let field = |name: &str, fallback: &str| {
        let value = text(model.get(name).unwrap_or(&Value::Null));
        if value.is_empty() { fallback.to_string() } else { value }
    };
    let list = json!([field("path", ""), field("inputMode", "auto"), field("sourceLanguage", "auto"), field("customPrompt", "")]);
    let kind = super::llama::model_kind(model, "");
    let tag = if super::llama::is_gemma_4_e4b(model) {
        "+gemma4-e4b-1"
    } else if super::llama::is_gemma_4_e2b(model) {
        "+gemma4-e2b-1"
    } else if kind == "hy-mt2" {
        "+context-1"
    } else if kind == "gemma" {
        "+gemma-3"
    } else {
        ""
    };
    format!("+input-1:{list}{tag}")
}

struct Engine {
    name: &'static str,
    eul: &'static str,
    ro: &'static str,
}

fn engine_of(name: &str) -> Engine {
    if name == "local" {
        return Engine { name: "로컬 AI", eul: "를", ro: "로" };
    }
    let c = cloud::cloud(name);
    Engine { name: c.name, eul: c.eul, ro: c.ro }
}

// --- one run ------------------------------------------------------------------------------------------------------

/// What the lines' engines share with the timers that show and keep them.
#[derive(Default)]
struct Kept {
    by: HashMap<usize, String>,
    line_model: HashMap<usize, String>,
    pending: IndexSet<usize>,
    flush_at: Option<u64>,
    save_at: Option<u64>,
    timers: u64,
    blanks_sent: bool,
}

struct Shared {
    app: Arc<App>,
    job: Arc<Job>,
    unique: Vec<Line>,
    silent: HashSet<usize>,
    blanks: Vec<Value>,
    translated: Mutex<IndexMap<usize, String>>,
    kept: Mutex<Kept>,
    cache_dir: PathBuf,
    kept_names: HashMap<String, String>,
}

impl Shared {
    fn item(&self, i: usize, translated: &IndexMap<usize, String>) -> Value {
        let line = &self.unique[i];
        let text = if self.silent.contains(&i) { String::new() } else { escape_cue(&format!("{}{}", position_tag(&line.raw), translated.get(&i).map(String::as_str).unwrap_or("undefined"))) };
        json!({ "raw": line.raw, "text": text })
    }
    fn flush(&self) {
        let mut kept = self.kept.lock();
        kept.flush_at = None;
        if kept.pending.is_empty() {
            return;
        }
        let translated = self.translated.lock();
        let mut items: Vec<Value> = if kept.blanks_sent { Vec::new() } else { self.blanks.clone() };
        items.extend(kept.pending.iter().map(|i| self.item(*i, &translated)));
        drop(translated);
        kept.blanks_sent = true;
        kept.pending.clear();
        drop(kept);
        self.job.emit(&self.app, json!({ "lines": items }));
    }
    fn shown(self: &Arc<Self>, ids: impl IntoIterator<Item = usize>) {
        let mut kept = self.kept.lock();
        kept.pending.extend(ids);
        if kept.flush_at.is_none() {
            kept.timers += 1;
            let timer = kept.timers;
            kept.flush_at = Some(timer);
            let shared = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(700)).await;
                if shared.kept.lock().flush_at == Some(timer) {
                    shared.flush();
                }
            });
        }
    }
    fn lines_file(&self, name: &str) -> PathBuf {
        self.cache_dir.join(format!("{}.lines.json", self.kept_names.get(name).map(String::as_str).unwrap_or("")))
    }
    fn keep(&self, name: &str) {
        let translated = self.translated.lock();
        let mut kept = self.kept.lock();
        for i in translated.keys() {
            if !kept.by.contains_key(i) && !self.silent.contains(i) {
                kept.by.insert(*i, name.to_string());
            }
        }
        let lines: Map<String, Value> = self.unique.iter().filter(|l| kept.by.get(&l.i).is_some_and(|b| b == name)).map(|l| (l.text.clone(), json!(translated.get(&l.i).cloned().unwrap_or_default()))).collect();
        drop(kept);
        drop(translated);
        if lines.is_empty() {
            return;
        }
        let _ = std::fs::create_dir_all(&self.cache_dir);
        let _ = std::fs::write(self.lines_file(name), Value::Object(lines).to_string());
    }
    fn keep_soon(self: &Arc<Self>, name: &str) {
        let mut kept = self.kept.lock();
        if kept.save_at.is_some() {
            return;
        }
        kept.timers += 1;
        let timer = kept.timers;
        kept.save_at = Some(timer);
        let (shared, name) = (self.clone(), name.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(5000)).await;
            let mine = {
                let mut kept = shared.kept.lock();
                let mine = kept.save_at == Some(timer);
                if mine {
                    kept.save_at = None;
                }
                mine
            };
            if mine {
                shared.keep(&name);
            }
        });
    }
}

/// Where the episode is playing, and the order to translate the lines in from there.
struct Playing {
    from: Mutex<f64>,
    start: HashMap<String, f64>,
}

impl Playing {
    fn at(&self, line: &Line) -> f64 {
        self.start.get(&line.raw).copied().unwrap_or(0.0)
    }
    fn passed(&self, line: &Line) -> bool {
        self.at(line) < *self.from.lock()
    }
    fn near(&self, line: &Line) -> bool {
        let from = *self.from.lock();
        !(self.at(line) < from) && self.at(line) < from + 65.0
    }
    fn first<'a>(&self, lines: Vec<&'a Line>) -> Vec<&'a Line> {
        let (ahead, behind): (Vec<&Line>, Vec<&Line>) = lines.into_iter().partition(|l| !self.passed(l));
        ahead.into_iter().chain(behind).collect()
    }
    fn sooner(&self, a: &Line, b: &Line) -> bool {
        if self.passed(a) != self.passed(b) { !self.passed(a) } else { self.at(a) < self.at(b) }
    }
}

fn play_from(seconds: f64) -> f64 {
    (if seconds.is_nan() { 0.0 } else { seconds }).max(0.0) - 5.0
}

async fn translate_once(app: &Arc<App>, o: Options, job: &Arc<Job>) -> Result<Value, String> {
    let settings = read(app);
    let emit = |value: Value| job.emit(app, value);
    let progress = |done: usize, total: usize| emit(json!({ "done": done, "total": total }));
    let status = |text: String| emit(json!({ "status": text }));
    let wanted = if o.provider.is_empty() { auto_provider(app, &settings).unwrap_or("cloud").to_string() } else { o.provider.clone() };
    let picked = settings.get("cloud").and_then(Value::as_str).unwrap_or("gemini").to_string();
    let apis: Vec<String> = std::iter::once(picked.clone()).chain(cloud::CLOUDS.iter().map(|c| c.id.to_string()).filter(|id| *id != picked)).filter(|api| !key_of(&settings, api).is_empty()).collect();
    let local_ok = local_ready(app, &settings);
    let order: Vec<String> = if wanted == "local" { std::iter::once("local".to_string()).chain(if o.only { Vec::new() } else { apis.clone() }).collect() } else { apis.iter().cloned().chain(std::iter::once("local".to_string())).collect() };
    let order: Vec<String> = order.into_iter().filter(|name| name != "local" || local_ok).collect();
    if order.is_empty() {
        return Err(if wanted == "local" { "설정 > 자막 자동 번역에서 로컬 AI 모델을 먼저 받아 주세요.".into() } else { format!("설정 > 자막 자동 번역에서 {} API 키를 넣어 주세요.", cloud::cloud(&picked).name) });
    }
    let local_model = local::models(app).into_iter().find(|m| m.get("id") == settings.get("localModel"));
    let model_of = |name: &str| -> String {
        if name == "local" {
            let model = local_model.as_ref();
            let file = model.and_then(|m| m.get("file")).map(text).unwrap_or_default();
            return format!("local:{}", if file.is_empty() { model.map(|m| js_string(m.get("label"))).unwrap_or_else(|| "undefined".into()) } else { file });
        }
        let model = model_for(&settings, name);
        if name == "gemini" { model } else if model.is_empty() { name.to_string() } else { format!("{name}:{model}") }
    };
    let version = |name: &str| {
        if name == "local" {
            format!("{LOCAL_PROMPT_VERSION}{}", local_prompt_version(local_model.as_ref()))
        } else {
            match super::prompt_kind(name, &model_for(&settings, name)) {
                super::PromptKind::Hydrogen => HYDROGEN_PROMPT_VERSION.to_string(),
                super::PromptKind::Flash38 => FLASH_38_PROMPT_VERSION.to_string(),
                super::PromptKind::Default => PROMPT_VERSION.to_string(),
            }
        }
    };
    // A VTT copy of an ASS is made again first: one made by an older converter keeps what it got wrong.
    if let Some(ass) = crate::ipc::subfile::ass_source(&o.file) {
        crate::ipc::subfile::ass_to_vtt(app, &ass);
    }
    let source = String::from_utf8_lossy(&std::fs::read(&o.file).map_err(|e| e.to_string())?).into_owned();
    let novel = is_novel(&o.context);
    let mut rules = Rules { extra: js_string(settings.get("promptExtra")), custom: js_string(settings.get("promptRules")) };
    if novel && rules.custom.is_empty() {
        rules.custom = NOVEL_RULES.into();
    }
    // (A novel has no captions; what stands in brackets is its text.)
    let drop_captions = !novel && settings.get("dropCaptions") == Some(&json!(true));
    let hash_of = |name: &str| {
        let rules_part = if name != "deepl" && (!rules.extra.is_empty() || !rules.custom.is_empty()) { format!("+rules:{}", json!([rules.extra, rules.custom])) } else { String::new() };
        sha1_hex(format!("{}\n{}{}{rules_part}\n{source}", model_of(name), version(name), if drop_captions { "+drop-captions-1" } else { "" }).as_bytes())[..20].to_string()
    };
    let cache_dir = app.config.user_data.join("subtitles").join("translated");
    let side = order[0] == "local";
    let same_side = |name: &str| (name == "local") == side;
    if !o.fresh && !o.partial {
        let names: Vec<&String> = order.iter().filter(|n| same_side(n)).chain(if o.any_side { order.iter().filter(|n| !same_side(n)).collect() } else { Vec::new() }).collect();
        for name in names {
            let out = cache_dir.join(format!("{}.vtt", hash_of(name)));
            // One made before its ASS was kept is made again (the ASS needs its lines).
            if !out.exists() || (crate::ipc::subfile::translatable_ass_source(&o.file).is_some() && !out.with_extension("ass").exists()) {
                continue;
            }
            let models = models_in(&out);
            progress(1, 1);
            let model = models.keys().next().cloned().unwrap_or_else(|| model_of(name));
            return Ok(json!({ "path": out.to_string_lossy(), "model": model, "models": models, "engine": engine_of(name).name, "failed": 0, "cached": true }));
        }
    }

    let parsed = parse_vtt(&source);
    if parsed.is_empty() {
        return Err("번역할 자막 줄이 없습니다.".into());
    }
    // A bilingual file (a Chinese line beside each Japanese one) is translated from its Japanese lines.
    let kana = |t: &str| t.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c));
    let chinese = |t: &str| t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) && !kana(t);
    struct Span {
        cue: usize,
        from: f64,
        to: f64,
        text: String,
    }
    let spans: Vec<Span> = parsed
        .iter()
        .enumerate()
        .map(|(cue, c)| {
            let (from, to) = c.timing.split_once("-->").map(|(a, b)| (seconds(a), seconds(b))).unwrap_or((seconds(&c.timing), f64::NAN));
            Span { cue, from, to, text: plain(&c.text) }
        })
        .collect();
    let japanese: Vec<&Span> = spans.iter().filter(|s| kana(&s.text)).collect();
    let paired: Vec<&Span> = spans.iter().filter(|s| chinese(&s.text) && japanese.iter().any(|o| o.from < s.to && s.from < o.to)).collect();
    let bilingual = paired.len() >= 20 && paired.len() as f64 >= japanese.len() as f64 / 3.0;
    let dropped: HashSet<usize> = if bilingual { paired.iter().map(|s| s.cue).collect() } else { HashSet::new() };
    let cues: Vec<&Cue> = parsed.iter().enumerate().filter(|(i, _)| !dropped.contains(i)).map(|(_, c)| c).collect();
    let cue_plain: Vec<String> = cues.iter().map(|c| plain(&c.text)).collect();
    let blanks: Vec<Value> = paired.iter().filter(|s| dropped.contains(&s.cue)).map(|s| s.text.clone()).collect::<IndexSet<_>>().into_iter().filter(|raw| !cue_plain.contains(raw)).map(|raw| json!({ "raw": raw, "text": "" })).collect();
    static LETTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{L}").unwrap());
    let mut unique: Vec<Line> = cue_plain.iter().filter(|t| LETTER.is_match(&untagged(t))).cloned().collect::<IndexSet<_>>().into_iter().enumerate().map(|(i, raw)| Line { i, text: untagged(&raw), raw }).collect();
    let mut silent = HashSet::new();
    if drop_captions {
        for line in &mut unique {
            line.text = crate::ipc::subsync::align::drop_captions(&line.text);
            if line.text.is_empty() {
                silent.insert(line.i);
            }
        }
    }
    let mut start = HashMap::new();
    for (cue, raw) in cues.iter().zip(&cue_plain) {
        start.entry(raw.clone()).or_insert_with(|| seconds(&cue.timing));
    }
    let playing = Arc::new(Playing { from: Mutex::new(play_from(o.playing)), start });
    let engine_jump: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<()>>>> = Arc::default();
    {
        let (playing, engine_jump) = (playing.clone(), engine_jump.clone());
        *job.control.jump.lock() = Some(Box::new(move |seconds: f64| {
            *playing.from.lock() = play_from(seconds);
            if let Some(tx) = engine_jump.lock().as_ref() {
                let _ = tx.send(());
            }
        }));
    }
    let kept_name = |name: &str| if o.lines_key.is_empty() { hash_of(name) } else { sha1_hex(format!("{}\n{}\nlines:{}", model_of(name), version(name), o.lines_key).as_bytes())[..20].to_string() };
    let shared = Arc::new(Shared {
        app: app.clone(),
        job: job.clone(),
        silent,
        blanks,
        translated: Mutex::default(),
        kept: Mutex::new(Kept::default()),
        kept_names: order.iter().map(|n| (n.clone(), kept_name(n))).collect(),
        cache_dir: cache_dir.clone(),
        unique,
    });
    shared.kept.lock().blanks_sent = shared.blanks.is_empty();
    if !o.fresh {
        for name in order.iter().filter(|n| same_side(n)) {
            let Some(kept) = std::fs::read_to_string(shared.lines_file(name)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { continue };
            let mut translated = shared.translated.lock();
            let mut state = shared.kept.lock();
            for line in &shared.unique {
                if !translated.contains_key(&line.i) {
                    if let Some(Value::String(t)) = kept.get(&line.text) {
                        translated.insert(line.i, t.clone());
                        state.by.insert(line.i, name.clone());
                        state.line_model.insert(line.i, model_of(name));
                    }
                }
            }
        }
    }
    {
        let shared2 = shared.clone();
        *job.control.done.lock() = Some(Box::new(move || {
            let translated = shared2.translated.lock();
            shared2.blanks.iter().cloned().chain(translated.keys().map(|i| shared2.item(*i, &translated))).collect()
        }));
    }
    let silent_ids: Vec<usize> = shared.silent.iter().copied().collect();
    for i in silent_ids {
        shared.translated.lock().insert(i, String::new());
    }
    let first: Vec<usize> = shared.translated.lock().keys().copied().collect();
    shared.shown(first);

    let (mut last_error, mut fallback_reason, mut tried): (Option<String>, String, Option<String>) = (None, String::new(), None);
    let switched: Mutex<Option<(String, String, String)>> = Mutex::new(None);
    let on_switch = |from: &str, to: &str, busy: bool| {
        let why = if busy { "서버가 바빠" } else { "사용량을 다 써서" };
        let mut s = switched.lock();
        let next = (s.as_ref().map(|x| x.0.clone()).unwrap_or_else(|| from.to_string()), to.to_string(), s.as_ref().map(|x| x.2.clone()).unwrap_or_else(|| why.to_string()));
        *s = Some(next);
        drop(s);
        status(format!("{from} {why} {to} 모델로 번역하는 중"));
    };
    let context_title = {
        let mut c = Map::new();
        c.insert("title".into(), json!(o.title));
        if let Value::Object(fields) = &o.context {
            c.extend(fields.clone());
        }
        Value::Object(c)
    };
    let abort = job.abort.clone();
    for name in &order {
        let lines: Vec<&Line> = {
            let translated = shared.translated.lock();
            shared.unique.iter().filter(|l| !translated.contains_key(&l.i)).collect()
        };
        if lines.is_empty() || abort.is() {
            break;
        }
        if let Some(before) = &tried {
            fallback_reason = last_error.clone().unwrap_or_default();
            let (a, b) = (engine_of(before), engine_of(name));
            status(format!("{}{} 쓸 수 없어 {}{} 번역하는 중", a.name, a.eul, b.name, b.ro));
        }
        tried = Some(name.clone());
        let outcome = if name == "local" {
            let left: Mutex<Vec<usize>> = Mutex::new((0..lines.len()).collect());
            let pick = || {
                let mut left = left.lock();
                let mut best: Option<usize> = None;
                for (k, index) in left.iter().enumerate() {
                    if best.is_none_or(|b| playing.sooner(lines[*index], lines[left[b]])) {
                        best = Some(k);
                    }
                }
                best.map(|k| left.remove(k))
            };
            *engine_jump.lock() = None;
            let local_name = model_of("local");
            let on_line = |index: usize, text: String| {
                let i = lines[index].i;
                shared.translated.lock().insert(i, text);
                shared.kept.lock().line_model.insert(i, local_name.clone());
                shared.shown([i]);
                shared.keep_soon("local");
            };
            let status_line = |text: String| status(text);
            super::llama::translate_lines(
                app,
                super::llama::Lines {
                    texts: lines.iter().map(|l| l.text.clone()).collect(),
                    model_id: local_model.as_ref().map(|m| js_string(m.get("id"))).unwrap_or_default(),
                    context: &o.context,
                    rules: &rules,
                    abort: &abort,
                    progress: &progress,
                    status: &status_line,
                    on_line: &on_line,
                    pick: &pick,
                },
            )
            .await
            .map(|_| ())
        } else {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            *engine_jump.lock() = Some(tx);
            let api = name.clone();
            let saved = |model: &str, ids: &[usize]| {
                {
                    let mut kept = shared.kept.lock();
                    for i in ids {
                        kept.line_model.insert(*i, if api == "gemini" { model.to_string() } else if model.is_empty() { api.clone() } else { format!("{api}:{model}") });
                    }
                }
                shared.shown(ids.iter().copied());
                shared.keep_soon(&api);
            };
            let first = |list| playing.first(list);
            let near = |line: &Line| playing.near(line);
            let result = cloud::translate_cloud(
                app,
                CloudJob {
                    settings: &settings,
                    api: name,
                    model: model_for(&settings, name),
                    lines: lines.clone(),
                    translated: &shared.translated,
                    context: &context_title,
                    rules: &rules,
                    abort: &abort,
                    progress: &progress,
                    saved: &saved,
                    on_switch: &on_switch,
                    order: &first,
                    near: &near,
                    jumps: rx,
                },
            )
            .await
            .map_err(|e| e.message);
            *engine_jump.lock() = None;
            result
        };
        last_error = outcome.err();
        shared.kept.lock().save_at = None;
        shared.keep(name);
        shared.flush();
        if abort.is() {
            return Err(CANCELED.into());
        }
        let all = {
            let translated = shared.translated.lock();
            shared.unique.iter().all(|l| translated.contains_key(&l.i))
        };
        if last_error.is_none() && all {
            break;
        }
    }
    *job.control.jump.lock() = None;

    let translated = shared.translated.lock().clone();
    let kept = shared.kept.lock();
    let count = |name: &str| kept.by.values().filter(|v| *v == name).count();
    let used: Vec<String> = order.iter().filter(|n| count(n) > 0).cloned().collect();
    if used.is_empty() && (last_error.is_some() || shared.silent.len() < shared.unique.len()) {
        return Err(last_error.unwrap_or_else(|| "번역 결과를 받지 못했습니다.".into()));
    }
    let mut by_count = used.clone();
    by_count.sort_by_key(|n| std::cmp::Reverse(count(n)));
    let main = by_count.first().cloned().unwrap_or_else(|| order[0].clone());
    let mut models: IndexMap<String, usize> = IndexMap::new();
    for i in translated.keys() {
        if shared.silent.contains(i) {
            continue;
        }
        let model = kept.line_model.get(i).cloned().unwrap_or_else(|| model_of(kept.by.get(i).unwrap_or(&main)));
        *models.entry(model).or_default() += 1;
    }
    drop(kept);
    let mut ranked: Vec<(String, usize)> = models.into_iter().collect();
    ranked.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let engine = engine_of(&main);
    if o.partial {
        return Ok(json!({ "partial": true, "engine": engine.name, "failed": shared.unique.len() - translated.len(), "lines": translated.len() }));
    }
    let left: HashSet<&str> = shared.silent.iter().map(|i| shared.unique[*i].raw.as_str()).collect();
    let mut result = write_result(&cache_dir, &cues, &shared.unique, &translated, &hash_of(&main), &ranked, &left)?;
    // An ASS source: its translation as ASS too, every line where the source put it (the VTT copy has no positions).
    if let Some(source_ass) = crate::ipc::subfile::translatable_ass_source(&o.file) {
        use crate::ipc::subfile::AssLine;
        let by_raw: HashMap<&str, &String> = shared.unique.iter().filter_map(|l| translated.get(&l.i).filter(|t| !t.is_empty()).map(|t| (l.raw.as_str(), t))).collect();
        let kept: HashSet<String> = cues.iter().map(|c| plain(&c.text)).collect();
        let out = PathBuf::from(js_string(result.get("path"))).with_extension("ass");
        crate::ipc::subfile::translated_ass(app, &source_ass, &out, |cue| {
            let raw = plain(cue);
            if raw.is_empty() {
                AssLine::Keep
            } else if left.contains(raw.as_str()) || !kept.contains(&raw) {
                AssLine::Drop
            } else {
                by_raw.get(raw.as_str()).map_or(AssLine::Keep, |t| AssLine::Text(t.to_string()))
            }
        });
    }
    if result.get("failed") == Some(&json!(0)) {
        for name in &used {
            let _ = std::fs::remove_file(shared.lines_file(name));
        }
    }
    result.insert("engine".into(), json!(engine.name));
    let intended = if wanted == "local" { "local".to_string() } else { picked.clone() };
    let from = engine_of(&intended);
    let others: Vec<&String> = used.iter().filter(|n| **n != intended).collect();
    if others.is_empty() {
        if let Some((a, b, why)) = switched.lock().clone() {
            result.insert("fallbackNote".into(), json!(format!("{a} {why} {b} 모델로 번역했습니다")));
        }
        return Ok(Value::Object(result));
    }
    let to = engine_of(others[others.len() - 1]);
    if used.contains(&intended) {
        let lines: usize = others.iter().map(|n| count_by(&shared, n)).sum();
        result.insert("fallbackNote".into(), json!(format!("{lines}줄은 {}{} 번역했습니다", to.name, to.ro)));
        result.insert("fallbackReason".into(), json!(fallback_reason));
        return Ok(Value::Object(result));
    }
    result.insert("fallbackNote".into(), json!(format!("{}{} 쓸 수 없어 {}{} 번역했습니다", from.name, from.eul, to.name, to.ro)));
    let reason = if !fallback_reason.is_empty() {
        fallback_reason
    } else if !order.contains(&intended) {
        if intended == "local" { "로컬 AI 모델이 없습니다.".into() } else { format!("{} API 키가 없습니다.", from.name) }
    } else {
        String::new()
    };
    result.insert("fallbackReason".into(), json!(reason));
    Ok(Value::Object(result))
}

fn count_by(shared: &Shared, name: &str) -> usize {
    shared.kept.lock().by.values().filter(|v| *v == name).count()
}

/// writeResult(): the translated file (cues of the same timing merged, a top line kept apart), cached under `hash`
/// when every line came, else kept for this time only.
fn write_result(cache_dir: &Path, cues: &[&Cue], unique: &[Line], translated: &IndexMap<usize, String>, hash: &str, models: &[(String, usize)], left: &HashSet<&str>) -> Result<Map<String, Value>, String> {
    static TOP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\\an[789]\}").unwrap());
    if translated.is_empty() {
        return Err("번역 결과를 받지 못했습니다.".into());
    }
    let failed = unique.len() - translated.len();
    let by_text: HashMap<&str, String> = unique.iter().filter_map(|l| translated.get(&l.i).map(|t| (l.raw.as_str(), format!("{}{t}", position_tag(&l.raw))))).collect();
    let mut merged: IndexMap<String, String> = IndexMap::new();
    for cue in cues {
        let raw = plain(&cue.text);
        if left.contains(raw.as_str()) {
            continue;
        }
        let shown = by_text.get(raw.as_str()).filter(|t| !t.is_empty()).cloned().unwrap_or_else(|| raw.clone());
        let text = escape_cue(&shown);
        let key = format!("{}\n{}", cue.timing, if TOP.is_match(&raw) { "top" } else { "" });
        merged.entry(key).and_modify(|v| *v = format!("{v}\n{text}")).or_insert(text);
    }
    let body: Vec<String> = merged.iter().map(|(key, text)| format!("{}\n{text}", key.split('\n').next().unwrap_or(""))).collect();
    let _ = std::fs::create_dir_all(cache_dir);
    let target = if failed > 0 { cache_dir.join(format!("{hash}-partial-{}.vtt", crate::ipc::sites::now_ms() as u64)) } else { cache_dir.join(format!("{hash}.vtt")) };
    let note = models.iter().map(|(m, n)| format!("{m}={n}")).collect::<Vec<_>>().join("; ");
    std::fs::write(&target, format!("WEBVTT\n\n{}{}\n", if note.is_empty() { String::new() } else { format!("NOTE\ntranslated-by: {note}\n\n") }, body.join("\n\n"))).map_err(|e| e.to_string())?;
    let mut out = Map::new();
    out.insert("path".into(), json!(target.to_string_lossy()));
    out.insert("model".into(), json!(models.first().map(|m| m.0.clone()).unwrap_or_default()));
    out.insert("models".into(), Value::Object(models.iter().map(|(m, n)| (m.clone(), json!(n))).collect()));
    out.insert("failed".into(), json!(failed));
    out.insert("cached".into(), json!(false));
    Ok(out)
}

// --- runs and their callers ---------------------------------------------------------------------------------------

fn state(app: &App) -> &State {
    &app.ipc.translate.run
}

/// translate(): the run for this file and provider, joined when one is going.
pub async fn translate(app: &Arc<App>, o: Options, id: Option<f64>, event: Option<Value>) -> Result<Value, String> {
    let kind = if id.is_some() { ListenerKind::Player } else { ListenerKind::Download };
    translate_with_kind(app, o, id, event, kind).await
}

pub async fn translate_with_kind(app: &Arc<App>, mut o: Options, id: Option<f64>, event: Option<Value>, kind: ListenerKind) -> Result<Value, String> {
    if let Some(key_id) = id.map(|v| v as i64) {
        if state(app).canceled_ids.lock().remove(&key_id) {
            return Err(CANCELED.to_string());
        }
    }
    o.provider = provider_of(&o.provider).to_string();
    let content = std::fs::read(&o.file).map(|bytes| sha1_hex(&bytes)).unwrap_or_else(|_| o.file.to_string_lossy().into_owned());
    let key = format!("{content}\n{}{}", o.provider, if o.only { "\nonly" } else { "" });
    let playing = o.playing;
    let (job, joined) = {
        let mut running = state(app).running.lock();
        match running.get(&key).filter(|j| !j.abort.is()) {
            Some(job) => (job.clone(), true),
            None => {
                let (tx, rx) = tokio::sync::watch::channel(None);
                let job = Arc::new(Job { listeners: Mutex::default(), abort: Arc::default(), control: Control::default(), result: rx });
                running.insert(key.clone(), job.clone());
                let (app2, job2, key2) = (app.clone(), job.clone(), key.clone());
                tokio::spawn(async move {
                    let result = translate_once(&app2, o, &job2).await;
                    // (The run's closures hold it: let go of them, or each run would be kept.)
                    *job2.control.done.lock() = None;
                    *job2.control.jump.lock() = None;
                    {
                        let mut running = state(&app2).running.lock();
                        if running.get(&key2).is_some_and(|j| Arc::ptr_eq(j, &job2)) {
                            running.remove(&key2);
                        }
                    }
                    let _ = tx.send(Some(result));
                });
                (job, false)
            }
        }
    };
    let listener = Arc::new(Listener { id, kind, event, left: Abort::default() });
    job.listeners.lock().push(listener.clone());
    let done = job.control.done.lock().as_ref().map(|f| f()).unwrap_or_default();
    if !done.is_empty() && listener.event.is_some() {
        tell(app, listener.event.as_ref().unwrap_or(&Value::Null), &Map::from_iter([("lines".to_string(), Value::Array(done))]));
    }
    if joined && playing != 0.0 && !playing.is_nan() {
        if let Some(jump) = job.control.jump.lock().as_ref() {
            jump(playing);
        }
    }
    let mut rx = job.result.clone();
    let outcome = tokio::select! {
        result = async {
            loop {
                let current = rx.borrow().clone();
                if let Some(result) = current {
                    break result;
                }
                if rx.changed().await.is_err() {
                    break Err(CANCELED.to_string());
                }
            }
        } => result,
        _ = listener.left.wait() => Err(CANCELED.to_string()),
    };
    job.listeners.lock().retain(|l| !Arc::ptr_eq(l, &listener));
    outcome
}

/// Whether a translation is still going on (one nobody canceled: a download's, or one another screen listens to).
pub fn any_running(app: &App) -> bool {
    state(app).running.lock().values().any(|job| !job.abort.is())
}

pub fn player_epoch(app: &App) -> u64 {
    state(app).player_epoch.load(Ordering::SeqCst)
}

/// Cancels all player-owned translations (current episode, Whisper live, and next-episode pre-translation) while
/// keeping background download translations intact.
pub fn cancel_player_runs(app: &App) {
    state(app).player_epoch.fetch_add(1, Ordering::SeqCst);
    let jobs: Vec<Arc<Job>> = state(app).running.lock().values().cloned().collect();
    for job in jobs {
        let mut listeners = job.listeners.lock();
        let leaving: Vec<Arc<Listener>> = listeners.iter().filter(|l| l.kind != ListenerKind::Download).cloned().collect();
        for listener in leaving {
            listeners.retain(|l| !Arc::ptr_eq(l, &listener));
            listener.left.abort();
        }
        if listeners.is_empty() {
            job.abort.abort();
        }
    }
}

fn jump(app: &App, id: Option<f64>, seconds: f64) {
    let jobs: Vec<Arc<Job>> = state(app).running.lock().values().cloned().collect();
    for job in jobs {
        if id.is_some() && job.listeners.lock().iter().any(|l| l.id == id) {
            if let Some(jump) = job.control.jump.lock().as_ref() {
                jump(seconds);
            }
        }
    }
}

pub(crate) fn cancel(app: &App, id: Option<f64>) {
    let mut matched = false;
    let jobs: Vec<Arc<Job>> = state(app).running.lock().values().cloned().collect();
    for job in jobs {
        let mut listeners = job.listeners.lock();
        let leaving: Vec<Arc<Listener>> = listeners.iter().filter(|l| id.is_some() && l.id == id).cloned().collect();
        for listener in leaving {
            matched = true;
            listeners.retain(|l| !Arc::ptr_eq(l, &listener));
            listener.left.abort();
            if listeners.is_empty() {
                job.abort.abort();
            }
        }
    }
    if !matched {
        if let Some(key_id) = id.map(|v| v as i64) {
            let mut canceled = state(app).canceled_ids.lock();
            if canceled.len() > 256 {
                canceled.clear();
            }
            canceled.insert(key_id);
        }
    }
}

// --- the work's context -------------------------------------------------------------------------------------------

async fn anilist_story(app: &App, id: i64) -> Option<Value> {
    if let Some(story) = state(app).stories.lock().get(&id) {
        return Some(story.clone());
    }
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    static SOURCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\(Source:[^)]*\)").unwrap());
    static SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
    let query = "query($id:Int){Media(id:$id,type:ANIME){genres description(asHtml:false) characters(perPage:25,sort:[ROLE,RELEVANCE]){nodes{name{full native first last} gender}}}}";
    let data = crate::ipc::meta::anilist(app, query, json!({ "id": id })).await.ok()?;
    let media = data.get("Media").filter(|m| truthy(m))?;
    let field = |v: Option<&Value>| text(v.unwrap_or(&Value::Null));
    let characters: Vec<Value> = media
        .pointer("/characters/nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|node| json!({ "name": field(node.pointer("/name/full")), "native": field(node.pointer("/name/native")), "first": field(node.pointer("/name/first")), "last": field(node.pointer("/name/last")), "gender": field(node.get("gender")) }))
        .filter(|c| truthy(&c["name"]) || truthy(&c["native"]))
        .collect();
    let description = field(media.get("description"));
    let synopsis = super::js_trim(&SPACE.replace_all(&SOURCE.replace_all(&TAG.replace_all(&description, " "), " "), " "));
    let units: Vec<u16> = synopsis.encode_utf16().take(700).collect();
    let synopsis = String::from_utf16_lossy(&units);
    let genres = media.get("genres").filter(|g| g.is_array()).cloned().unwrap_or(json!([]));
    let story = json!({ "characters": characters, "genres": genres, "synopsis": synopsis });
    state(app).stories.lock().insert(id, story.clone());
    Some(story)
}

/// translationContext(): the work's original title, characters, genres and story.
pub async fn translation_context(app: &App, anime: &Value, title: &str) -> Value {
    let map = anime.as_object().cloned().unwrap_or_default();
    let id = crate::ipc::subfind::jimaku::jimaku_anilist_id(app, &map).await.map(|(id, _)| id);
    let story = match id {
        Some(id) => anilist_story(app, id).await,
        None => None,
    };
    let original = map.get("title").filter(|t| truthy(t)).map(|t| js_string(Some(t))).filter(|t| t != title).unwrap_or_default();
    let get = |name: &str, fallback: Value| story.as_ref().and_then(|s| s.get(name)).cloned().unwrap_or(fallback);
    json!({ "originalTitle": original, "characters": get("characters", json!([])), "genres": get("genres", json!([])), "synopsis": get("synopsis", json!("")) })
}

// --- the doors ----------------------------------------------------------------------------------------------------

fn listener_id(value: Option<&Value>) -> Option<f64> {
    let n = js_number(value);
    if n == 0.0 || n.is_nan() { None } else { Some(n) }
}

fn download_root(app: &App) -> Option<PathBuf> {
    crate::ipc::downloads::current_root(app).map(PathBuf::from)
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

/// subtitle:translate: the app's subtitle files and the downloads' tracks only.
async fn subtitle_translate(app: &Arc<App>, request: &Value) -> Answer {
    let get = |name: &str| request.get(name).unwrap_or(&Value::Null);
    let resolved = resolve(&text(get("path")));
    let saved_by_user = crate::ipc::subtitles::data(app).ok().and_then(|d| d.as_object().cloned()).unwrap_or_default().values().any(|items| {
        items.as_array().into_iter().flatten().any(|item| item.get("source") == Some(&json!("user")) && resolve(&js_string(item.get("path"))) == resolved)
    });
    let roots: Vec<PathBuf> = [Some(app.config.user_data.join("subtitles")), download_root(app)].into_iter().flatten().collect();
    let inside = roots.iter().any(|root| resolved != *root && resolved.starts_with(root));
    let vtt = resolved.to_string_lossy().to_lowercase().ends_with(".vtt");
    if (!saved_by_user && !inside) || !vtt || !resolved.exists() {
        return Err("번역할 자막 파일이 없습니다.".into());
    }
    let title = text(get("title"));
    let lid = listener_id(request.get("id"));
    let epoch = player_epoch(app);
    let context = translation_context(app, get("anime"), &title).await;
    if player_epoch(app) != epoch {
        return Err(CANCELED.to_string());
    }
    if let Some(key_id) = lid.map(|v| v as i64) {
        if state(app).canceled_ids.lock().remove(&key_id) {
            return Err(CANCELED.to_string());
        }
    }
    let provider = get("provider").as_str().filter(|p| ["cloud", "gemini", "local"].contains(p)).unwrap_or("").to_string();
    let mut o = Options::new(resolved.clone(), title, provider, context);
    o.playing = { let n = js_number(Some(get("playing"))); if n.is_nan() { 0.0 } else { n } };
    o.fresh = get("fresh") == &json!(true);
    o.only = get("only") == &json!(true);
    o.any_side = get("anySide") == &json!(true);
    o.lines_key = text(get("linesKey"));
    o.partial = get("partial") == &json!(true);
    let event = request.get("id").cloned().unwrap_or(json!(0));
    let result = translate_with_kind(app, o, lid, Some(event), ListenerKind::Player).await?;
    let field = |name: &str| result.get(name).cloned().unwrap_or(Value::Null);
    if result.get("partial").is_some_and(truthy) {
        return Ok(json!({ "partial": true, "engine": text(&field("engine")), "failed": field("failed"), "lines": field("lines") }));
    }
    let mut out = Map::new();
    out.insert("model".into(), field("model"));
    out.insert("engine".into(), json!(text(&field("engine"))));
    out.insert("failed".into(), field("failed"));
    out.insert("cached".into(), field("cached"));
    out.insert("fallbackNote".into(), json!(text(&field("fallbackNote"))));
    out.insert("fallbackReason".into(), json!(text(&field("fallbackReason"))));
    let path = PathBuf::from(js_string(result.get("path")));
    out.extend(crate::ipc::subfile::result(app, &path));
    // The translation of an ASS: drawn as ASS where the source's lines were (fonts the source's).
    let ass = path.with_extension("ass");
    if let (true, Some(source_ass)) = (ass.is_file(), crate::ipc::subfile::translatable_ass_source(&resolved)) {
        out.insert("assPath".into(), json!(ass.to_string_lossy()));
        out.insert("assUrl".into(), json!(crate::files::file_url(&ass.to_string_lossy())));
        out.insert("fonts".into(), Value::Array(crate::ipc::subfile::ass_fonts(source_ass.parent().unwrap_or(Path::new(".")))));
    }
    Ok(Value::Object(out))
}


/// jimakuTranslation(): 설정's Jimaku translation ('cloud' or 'local') when it is on and either side is set up.
pub fn jimaku_translation(app: &App) -> Option<String> {
    let setting = js_string(read(app).get("jimakuTranslate"));
    (setting != "off" && ready(app, "")).then_some(setting)
}

/// translateDownloadJimaku(): a download's Jimaku file translated, saved for the episode when it is whole.
pub async fn translate_download_jimaku(app: &Arc<App>, job: &Value, file: &str, primary: bool) -> Result<Value, String> {
    let Some(provider) = jimaku_translation(app) else { return Ok(Value::Null) };
    let title = [job.pointer("/displayTitles/ko"), job.get("title")].into_iter().flatten().find(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
    let context = translation_context(app, job.get("anime").unwrap_or(&Value::Null), &title).await;
    let result = translate(app, Options::new(PathBuf::from(file), title, provider, context), None, None).await?;
    let engine = text(result.get("engine").unwrap_or(&Value::Null));
    let label = format!("{} 번역 (Jimaku)", if engine.is_empty() { "AI" } else { &engine });
    let key = crate::ipc::subfind::download_subtitle_key(job);
    if !key.is_empty() && !result.get("failed").is_some_and(truthy) {
        let entry = json!({ "source": "gemini", "label": label, "path": result.get("path"), "behind": !primary, "from": file, "fromName": "Jimaku" });
        let _ = crate::ipc::subtitles::save(app, &key, Some(&entry));
    }
    Ok(json!({ "path": result.get("path"), "label": label }))
}

/// translateTrack(): a download's own track translated when 설정 > 다운로드 자막 번역 is on.
pub async fn translate_track(app: &Arc<App>, file: &str, title: &str, anime: &Value) -> Result<Value, String> {
    let settings = read(app);
    if !(ready(app, "") && settings.get("translateDownloads") == Some(&json!(true))) {
        return Ok(Value::Null);
    }
    let context = translation_context(app, anime, title).await;
    translate(app, Options::new(PathBuf::from(file), title.to_string(), String::new(), context), None, None).await
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
    Some(match channel {
        "subtitle:translate" => subtitle_translate(app, arg(0)).await,
        "subtitle:cancel" => {
            cancel(app, listener_id(args.first()));
            Ok(json!(true))
        }
        "subtitle:jump" => {
            let seconds = js_number(args.get(1));
            jump(app, listener_id(args.first()), if seconds.is_nan() { 0.0 } else { seconds });
            Ok(json!(true))
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(sha1_hex("The quick brown fox jumps over the lazy dog".as_bytes()), "2fd4e1c67a2d28fced849ee1bb76e7391b93eb12");
        assert_eq!(sha1_hex(&[b'a'; 1000]), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
    }

    #[test]
    fn text_helpers() {
        assert_eq!(plain("<i>a&amp;b</i>&nbsp;"), "a&b");
        assert_eq!(untagged("{\\an8} あ \n い "), "あ\nい");
        assert_eq!(position_tag("{\\an8}x"), "{\\an8}");
        assert_eq!(escape_cue("a<b>\n\nc"), "a&lt;b&gt;\nc");
        assert_eq!(seconds("00:01:02.500 --> 00:01:03.000"), 62.5);
        assert_eq!(seconds("01:02,5"), 62.5);
        let cues = parse_vtt("\u{feff}WEBVTT\r\n\r\n00:00.000 --> 00:01.000\r\nあ\r\nい\r\n\r\nNOTE x");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "あ\nい");
    }
}
