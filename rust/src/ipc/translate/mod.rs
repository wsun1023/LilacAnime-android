//! subtitle-translator.cjs' settings (설정 > 자막 자동 번역): translation.json (each API's key, checked by listing the
//! models it can use, and model), the app's translation rules, and the local AI's models (local.rs). Translating itself
//! is run.rs (cloud.rs: the APIs, llama.rs: the local AI).

pub mod cloud;
pub mod glossary;
pub mod llama;
pub mod local;
pub mod prepare;
pub mod run;

use super::{text, truthy, Answer};
use crate::server::App;
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use regex::Regex;

#[derive(Default)]
pub struct State {
    pub local: local::State,
    pub llama: llama::State,
    pub cloud: cloud::State,
    pub run: run::State,
    pub prepare: prepare::State,
}

/// TRANSLATION_RULES: the TRANSLATION part of the APIs' system prompt (번역 프롬프트 > 기본 규칙 불러오기).
const TRANSLATION_RULES: &str = "- Read the lines as a scene: work out from the flow who is speaking to whom, and translate each line for that speaker and listener.
- Translate the meaning faithfully. Do not add, explain, soften or censor anything, and do not invent what is not said.
- Write natural spoken Korean, as short as a subtitle should be. Avoid translationese (needless 그녀/그, 당신, ~하는 것이다, literal idioms).
- Choose 반말 or 존댓말 from the relationship (friends, family, classmates: 반말; strangers, superiors, polite characters: 존댓말) and keep each character's voice the same throughout: rough or gentle, old-fashioned or childish speech, verbal tics and catchphrases.
- Words for people follow the speaker: お兄ちゃん / 兄さん → 오빠 from a girl, 형 from a boy; お姉ちゃん / 姉さん → 언니 from a girl, 누나 from a boy; 先輩 → 선배, 先生 → 선생님.
- Other Japanese names in Hangul by the usual Korean fan spelling (e.g. 마히루, 아마네, 츠카사, 쇼타; つ is 츠, not 쓰). Keep the original name order.
- Honorifics: -san → 씨 or nothing, -kun / -chan → nothing (or 군 / 짱 where it matters), -sama → 님.
- Set phrases as Koreans say them: いただきます → 잘 먹겠습니다, ごちそうさま → 잘 먹었습니다, ただいま → 다녀왔어, おかえり → 어서 와, いってきます → 다녀올게, お疲れ様 → 수고했어, よろしく → 잘 부탁해.
- Stammers and cut-off words stay stammers (べ、別に → 벼, 별로); interjections become Korean ones (えっ → 어?, はぁ? → 하아?, よし → 좋아, まあ → 뭐).
- Jokes and wordplay: keep the effect in Korean rather than the literal words. Song lyrics: translate as lyrics. Attack and spell names: as the fandom would say them, usually translated.
- Lines that are only sounds, music marks or symbols stay as they are. Keep caption labels in their brackets, translated: (男の子) → (남자아이), [ため息] → [한숨].
- Keep a line break (\\n) where the original has one if it still reads well.";

/// CLOUDS: each API, its name and the particle its name takes with 로.
const CLOUDS: [(&str, &str, &str); 7] = [("gemini", "Gemini", "로"), ("openai", "OpenAI", "로"), ("deepl", "DeepL", "로"), ("qwen", "Qwen", "으로"), ("claude", "Claude", "로"), ("raon", "Raon", "으로"), ("exaone", "K-EXAONE", "으로")];
const GEMINI_API: &str = "https://generativelanguage.googleapis.com/v1beta";
const RAON_API: &str = "https://raon-api.krafton.ai/v1";
const ANTHROPIC_API: &str = "https://api.anthropic.com";

fn qwen_api(region: &str) -> &'static str {
    if region == "china" { "https://dashscope.aliyuncs.com/compatible-mode/v1" } else { "https://dashscope-intl.aliyuncs.com/compatible-mode/v1" }
}

/// Free DeepL keys end in ":fx" and have their own server.
fn deepl_api(key: &str) -> &'static str {
    if key.to_ascii_lowercase().ends_with(":fx") { "https://api-free.deepl.com/v2" } else { "https://api.deepl.com/v2" }
}

/// A stand-in for the APIs in tests (LILAC_AI_TEST): https://<host>/<path> becomes <base>/<host>/<path>.
pub(crate) fn target(url: &str) -> String {
    match (std::env::var("LILAC_AI_TEST").ok().filter(|v| !v.is_empty()), url.strip_prefix("https://")) {
        (Some(base), Some(rest)) => format!("{base}/{rest}"),
        _ => url.to_string(),
    }
}

/// JavaScript's trim (its whitespace includes U+FEFF).
pub(crate) fn js_trim(value: &str) -> String {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}').to_string()
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    if channel == "subtitle:prepare" {
        return Some(prepare::prepare(app, args.first().unwrap_or(&Value::Null)));
    }
    if let Some(answer) = run::call(app, channel, args).await {
        return Some(answer);
    }
    let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
    Some(match channel {
        "gemini:get" => Ok(settings(app)),
        "gemini:set" => save_settings(app, &arg(0).as_object().cloned().unwrap_or_default()).await,
        "translation:default-rules" => Ok(json!(TRANSLATION_RULES)),
        "localai:install" => {
            let id = text(arg(0));
            let send = |value: Value| {
                let mut event = Map::new();
                if let Some(id) = args.first() {
                    event.insert("id".into(), id.clone());
                }
                if let Value::Object(fields) = value {
                    event.extend(fields);
                }
                app.send("localai:progress", &Value::Object(event));
            };
            match local::install_model(app, &id, &|done, total| send(json!({ "done": super::json_number(done), "total": super::json_number(total) }))).await {
                Ok(()) => {
                    send(json!({ "finished": true }));
                    Ok(settings(app))
                }
                Err(error) => {
                    send(json!({ "error": error }));
                    Err(error)
                }
            }
        }
        "localai:runtime-status" => Ok(local::runtime_status(app).await),
        "localai:runtime-install" => local::install_runtimes(app).await,
        "localai:add-file" => match crate::ipc::files::pick(app, "GGUF 모델 파일 선택", "GGUF", &["gguf"]).await {
            None => Ok(Value::Null),
            Some(file) => match local::add_file(app, &file) {
                Ok(id) => save_settings(app, &Map::from_iter([("localModel".to_string(), json!(id))])).await,
                Err(error) => Err(error),
            },
        },
        "localai:cancel-install" => {
            local::cancel_install(app, &text(arg(0)));
            Ok(json!(true))
        }
        "localai:model-options" => local::set_model_options(app, &text(arg(0)), args.get(1)).map(|()| settings(app)),
        "localai:remove" => {
            local::remove_model(app, &text(arg(0))).await;
            Ok(settings(app))
        }
        _ => return None,
    })
}

// --- translation.json ----------------------------------------------------------------------------------------------

/// read(): the settings with their defaults, in subtitle-translator.cjs' order.
pub(crate) fn read(app: &App) -> Map<String, Value> {
    let file = app.config.user_data.join("translation.json");
    let old = app.config.user_data.join("gemini.json");
    // Kept as gemini.json while Gemini was the only API: moved once.
    if !file.exists() && old.exists() {
        let _ = std::fs::rename(&old, &file);
    }
    let source = if file.exists() { file } else { old };
    let value = std::fs::read_to_string(&source).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default();
    let get = |name: &str| value.get(name).unwrap_or(&Value::Null);
    let text = |name: &str| json!(js_trim(&text(get(name))));
    let list = |name: &str| if get(name).is_array() { get(name).clone() } else { json!([]) };
    let mut out = Map::new();
    out.insert("key".into(), text("key"));
    out.insert("model".into(), text("model"));
    out.insert("models".into(), list("models"));
    out.insert("translateDownloads".into(), json!(if truthy(get("translateDownloadsChosen")) { get("translateDownloads") == &json!(true) } else { true }));
    out.insert("translateDownloadsChosen".into(), json!(truthy(get("translateDownloadsChosen"))));
    let cloud = get("cloud").as_str().filter(|c| CLOUDS.iter().any(|(id, ..)| id == c)).unwrap_or("gemini");
    out.insert("cloud".into(), json!(cloud));
    out.insert("openaiKey".into(), text("openaiKey"));
    out.insert("openaiModel".into(), text("openaiModel"));
    out.insert("openaiModels".into(), list("openaiModels"));
    out.insert("deeplKey".into(), text("deeplKey"));
    out.insert("qwenKey".into(), text("qwenKey"));
    out.insert("qwenModel".into(), text("qwenModel"));
    out.insert("qwenModels".into(), list("qwenModels"));
    out.insert("qwenRegion".into(), json!(if get("qwenRegion") == &json!("china") { "china" } else { "international" }));
    out.insert("claudeKey".into(), text("claudeKey"));
    out.insert("claudeModel".into(), text("claudeModel"));
    out.insert("claudeModels".into(), list("claudeModels"));
    out.insert("raonKey".into(), text("raonKey"));
    out.insert("raonModel".into(), text("raonModel"));
    out.insert("raonModels".into(), list("raonModels"));
    out.insert("exaoneKey".into(), text("exaoneKey"));
    out.insert("exaoneModel".into(), text("exaoneModel"));
    out.insert("exaoneModels".into(), list("exaoneModels"));
    let local_model = if truthy(get("localModel")) { super::js_string(Some(get("localModel"))) } else { "gemma-4-e4b".into() };
    out.insert("localModel".into(), json!(local::installed_model(app, &local_model)));
    out.insert("prepareNextCloud".into(), json!(get("prepareNextCloud") == &json!(true)));
    out.insert("dropCaptions".into(), json!(get("dropCaptions") == &json!(true)));
    out.insert("promptExtra".into(), text("promptExtra"));
    out.insert("promptRules".into(), text("promptRules"));
    let jimaku = get("jimakuTranslate");
    let jimaku = if jimaku == &json!("gemini") {
        "cloud"
    } else if let Some(choice) = jimaku.as_str().filter(|v| ["off", "cloud", "local"].contains(v)) {
        choice
    } else if get("autoJimaku") == &json!(false) {
        "off"
    } else {
        "cloud"
    };
    out.insert("jimakuTranslate".into(), json!(jimaku));
    out
}

pub(crate) fn key_of(value: &Map<String, Value>, api: &str) -> String {
    let name = match api {
        "gemini" => "key",
        "openai" => "openaiKey",
        "deepl" => "deeplKey",
        "qwen" => "qwenKey",
        "claude" => "claudeKey",
        "exaone" => "exaoneKey",
        _ => "raonKey",
    };
    value.get(name).and_then(Value::as_str).unwrap_or("").to_string()
}

/// settings(): what the page shows, with whether an API has its key (the picked one asked first) and the local models.
pub fn settings(app: &App) -> Value {
    let mut value = read(app);
    let cloud = value["cloud"].as_str().unwrap_or("gemini").to_string();
    let ready = !key_of(&value, &cloud).is_empty() || CLOUDS.iter().any(|(id, ..)| !key_of(&value, id).is_empty());
    let (_, name, ro) = CLOUDS.iter().find(|(id, ..)| *id == cloud).copied().unwrap_or(CLOUDS[0]);
    value.insert("cloudReady".into(), json!(ready));
    value.insert("cloudName".into(), json!(name));
    value.insert("cloudRo".into(), json!(ro));
    value.insert("localModels".into(), Value::Array(local::models(app)));
    Value::Object(value)
}

struct HttpError {
    message: String,
    status: u16,
}

impl From<String> for HttpError {
    fn from(message: String) -> Self {
        Self { message, status: 0 }
    }
}

/// A GET as fetch with a 20 s timeout: the status and the JSON body ({} when it is not JSON).
async fn get(app: &App, url: &str, headers: &[(&str, String)], timeout: Duration, failed: &str) -> Result<(u16, Value), String> {
    let mut request = app.web.get(target(url));
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let response = tokio::time::timeout(timeout, async {
        let response = request.send().await.map_err(|_| failed.to_string())?;
        let status = response.status().as_u16();
        let body = response.bytes().await.map_err(|_| failed.to_string())?;
        Ok::<_, String>((status, serde_json::from_slice::<Value>(&body).unwrap_or(json!({}))))
    })
    .await
    .map_err(|_| "The operation was aborted due to timeout".to_string())??;
    Ok(response)
}

fn message_of(root: &Value, path: &[&str]) -> String {
    let mut value = root;
    for key in path {
        match value.get(key) {
            Some(v) => value = v,
            None => return String::new(),
        }
    }
    text(value)
}

/// http(): an API's own error message and status on a failed answer.
async fn http(app: &App, name: &str, url: &str, headers: &[(&str, String)]) -> Result<Value, HttpError> {
    let (status, root) = get(app, url, headers, Duration::from_secs(20), "fetch failed").await?;
    if !(200..300).contains(&status) {
        let mut message = message_of(&root, &["error", "message"]);
        if message.is_empty() {
            message = message_of(&root, &["message"]);
        }
        return Err(HttpError { message: format!("{name} HTTP {status}{}", if message.is_empty() { String::new() } else { format!(": {message}") }), status });
    }
    Ok(root)
}

fn ids(root: &Value) -> Vec<String> {
    root.get("data").and_then(Value::as_array).map(|items| items.iter().map(|item| super::js_string(item.get("id"))).collect()).unwrap_or_default()
}

/// JavaScript's localeCompare on Android (no Intl): UTF-16 code units.
fn code_units(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn version_of(name: &str, pattern: &Regex) -> f64 {
    pattern.captures(name).and_then(|c| c[1].parse::<f64>().ok()).unwrap_or(0.0)
}

fn newest_first(list: &mut [String], pattern: &Regex) {
    list.sort_by(|a, b| {
        version_of(b, pattern)
            .partial_cmp(&version_of(a, pattern))
            .unwrap_or(Ordering::Equal)
            .then(a.encode_utf16().count().cmp(&b.encode_utf16().count()))
            .then(code_units(a, b))
    });
}

static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)").unwrap());

async fn openai_models(app: &App, key: &str) -> Result<Vec<String>, HttpError> {
    static CHAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(gpt-\d|o\d)").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)audio|realtime|image|tts|transcribe|search|embedding|moderation|codex|instruct|oss|-\d{4}-\d{2}-\d{2}$").unwrap());
    let root = http(app, "OpenAI", "https://api.openai.com/v1/models", &[("Authorization", format!("Bearer {key}"))]).await?;
    let mut list: Vec<String> = ids(&root).into_iter().filter(|id| CHAT.is_match(id) && !OTHER.is_match(id)).collect();
    newest_first(&mut list, &VERSION);
    Ok(list)
}

async fn qwen_models(app: &App, key: &str, region: &str) -> Result<Vec<String>, HttpError> {
    static QW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^qw").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)vl|audio|omni|tts|asr|coder|math|embedding|image|-mt-|ocr|realtime|deep-research").unwrap());
    let root = http(app, "Qwen", &format!("{}/models", qwen_api(region)), &[("Authorization", format!("Bearer {key}"))]).await?;
    let mut list: Vec<String> = ids(&root).into_iter().filter(|id| QW.is_match(id) && !OTHER.is_match(id)).collect();
    list.sort_by(|a, b| code_units(a, b));
    Ok(list)
}

async fn raon_models(app: &App, key: &str) -> Result<Vec<String>, HttpError> {
    let root = http(app, "Raon", &format!("{RAON_API}/models"), &[("Authorization", format!("Bearer {key}"))]).await?;
    let mut list: Vec<String> = Vec::new();
    for item in root.get("data").and_then(Value::as_array).into_iter().flatten() {
        let id = js_trim(&text(item.get("id").unwrap_or(&Value::Null)));
        if !id.is_empty() && !list.contains(&id) {
            list.push(id);
        }
    }
    Ok(list)
}

/// anthropic-api.cjs' listModels (the SDK's GET /v1/models, a page of 100 at a time) and its errors.
async fn claude_models(app: &App, key: &str) -> Result<Vec<String>, String> {
    let headers = [("x-api-key", key.to_string()), ("anthropic-version", "2023-06-01".to_string())];
    let mut list: Vec<String> = Vec::new();
    let mut after = String::new();
    loop {
        let url = format!("{ANTHROPIC_API}/v1/models?limit=100{}", if after.is_empty() { String::new() } else { format!("&after_id={}", crate::files::encode_component(&after)) });
        let (status, root) = match get(app, &url, &headers, Duration::from_secs(180), "Connection error.").await {
            Err(error) if error.starts_with("The operation") => return Err("Claude가 제때 답하지 않았습니다.".into()),
            other => other?,
        };
        if !(200..300).contains(&status) {
            let message = message_of(&root, &["error", "message"]);
            return Err(format!("Claude HTTP {status}{}", if message.is_empty() { String::new() } else { format!(": {message}") }));
        }
        let page = root.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
        for model in &page {
            if let Some(id) = model.get("id").filter(|v| truthy(v)) {
                let id = super::js_string(Some(id));
                if !list.contains(&id) {
                    list.push(id);
                }
            }
        }
        let last = root.get("last_id").and_then(Value::as_str).unwrap_or("");
        if root.get("has_more") == Some(&json!(false)) || page.is_empty() || last.is_empty() {
            return Ok(list);
        }
        after = last.to_string();
    }
}

/// Gemini's text models that can generate content, newest first.
async fn gemini_models(app: &App, key: &str) -> Result<Vec<String>, String> {
    static GEMINI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^gemini-\d").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)image|tts|audio|live|embedding|robotics|computer-use|native|exp").unwrap());
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^gemini-(\d+(?:\.\d+)?)").unwrap());
    let mut names: Vec<String> = Vec::new();
    let mut token = String::new();
    loop {
        let url = format!("{GEMINI_API}/models?pageSize=1000{}", if token.is_empty() { String::new() } else { format!("&pageToken={}", crate::files::encode_component(&token)) });
        let (status, root) = get(app, &url, &[("x-goog-api-key", key.to_string())], Duration::from_secs(20), "fetch failed").await?;
        if !(200..300).contains(&status) {
            let message = message_of(&root, &["error", "message"]);
            return Err(if message.is_empty() { format!("Gemini HTTP {status}") } else { message });
        }
        for model in root.get("models").and_then(Value::as_array).into_iter().flatten() {
            let methods = model.get("supportedGenerationMethods").and_then(Value::as_array).cloned().unwrap_or_default();
            if methods.contains(&json!("generateContent")) {
                let name = super::js_string(model.get("name"));
                let name = name.strip_prefix("models/").unwrap_or(&name).to_string();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        token = root.get("nextPageToken").filter(|v| truthy(v)).map(|v| super::js_string(Some(v))).unwrap_or_default();
        if token.is_empty() {
            break;
        }
    }
    let mut list: Vec<String> = names.into_iter().filter(|n| GEMINI.is_match(n) && !OTHER.is_match(n)).collect();
    newest_first(&mut list, &NUMBER);
    Ok(list)
}

/// The newest stable Flash model.
fn gemini_default(models: &[String]) -> String {
    models
        .iter()
        .find(|n| n.contains("flash") && !n.contains("lite") && !n.contains("preview"))
        .or_else(|| models.iter().find(|n| n.contains("flash")))
        .or(models.first())
        .cloned()
        .unwrap_or_default()
}

/// saveSettings(): only the fields given change; a new key is checked (its models listed) before it is kept.
pub async fn save_settings(app: &App, change: &Map<String, Value>) -> Answer {
    let current = read(app);
    let mut next = current.clone();
    let has = |name: &str| change.contains_key(name);
    let given = |name: &str| change.get(name).unwrap_or(&Value::Null);
    let trimmed = |name: &str| js_trim(&text(given(name)));
    let listed = |next: &Map<String, Value>, list: &str, name: &str| next.get(list).and_then(Value::as_array).is_some_and(|l| l.contains(given(name)));
    let string_list = |list: &[String]| json!(list);
    if has("translateDownloads") {
        next.insert("translateDownloads".into(), json!(given("translateDownloads") == &json!(true)));
        next.insert("translateDownloadsChosen".into(), json!(true));
    }
    if given("jimakuTranslate").as_str().is_some_and(|v| ["off", "cloud", "local"].contains(&v)) {
        next.insert("jimakuTranslate".into(), given("jimakuTranslate").clone());
    }
    for name in ["prepareNextCloud", "dropCaptions"] {
        if has(name) {
            next.insert(name.into(), json!(given(name) == &json!(true)));
        }
    }
    for name in ["promptExtra", "promptRules"] {
        if has(name) {
            let value = trimmed(name);
            if value.encode_utf16().count() > 4000 {
                return Err("번역 프롬프트는 4000자까지 쓸 수 있습니다.".into());
            }
            next.insert(name.into(), json!(value));
        }
    }
    if given("cloud").as_str().is_some_and(|c| CLOUDS.iter().any(|(id, ..)| *id == c)) {
        next.insert("cloud".into(), given("cloud").clone());
    }
    if given("qwenRegion").as_str().is_some_and(|r| ["international", "china"].contains(&r)) {
        next.insert("qwenRegion".into(), given("qwenRegion").clone());
    }
    if has("openaiModel") && listed(&next, "openaiModels", "openaiModel") {
        next.insert("openaiModel".into(), given("openaiModel").clone());
    }
    if has("qwenModel") && (listed(&next, "qwenModels", "qwenModel") || next["qwenModels"].as_array().is_none_or(Vec::is_empty)) {
        next.insert("qwenModel".into(), json!(trimmed("qwenModel")));
    }
    for (name, list) in [("claudeModel", "claudeModels"), ("raonModel", "raonModels"), ("exaoneModel", "exaoneModels")] {
        if has(name) && listed(&next, list, name) {
            next.insert(name.into(), given(name).clone());
        }
    }
    let changed = |name: &str| has(name) && trimmed(name) != current[name].as_str().unwrap_or("");
    if changed("openaiKey") {
        let key = trimmed("openaiKey");
        next.insert("openaiKey".into(), json!(key));
        next.insert("openaiModels".into(), json!([]));
        next.insert("openaiModel".into(), json!(""));
        if !key.is_empty() {
            let models = openai_models(app, &key).await.map_err(|e| e.message)?;
            if models.is_empty() {
                return Err("이 키로 쓸 수 있는 OpenAI 모델이 없습니다.".into());
            }
            let model = models.iter().find(|id| id.ends_with("mini")).unwrap_or(&models[0]).clone();
            next.insert("openaiModels".into(), string_list(&models));
            next.insert("openaiModel".into(), json!(model));
        }
    }
    if changed("claudeKey") {
        let key = trimmed("claudeKey");
        next.insert("claudeKey".into(), json!(key));
        next.insert("claudeModels".into(), json!([]));
        next.insert("claudeModel".into(), json!(""));
        if !key.is_empty() {
            let models = claude_models(app, &key).await?;
            if models.is_empty() {
                return Err("이 키로 쓸 수 있는 Claude 모델이 없습니다.".into());
            }
            let model = if models.iter().any(|m| given("claudeModel") == &json!(m)) {
                given("claudeModel").clone()
            } else {
                json!(if models.iter().any(|m| m == "claude-opus-5-5") { "claude-opus-5-5".to_string() } else { models[0].clone() })
            };
            next.insert("claudeModels".into(), string_list(&models));
            next.insert("claudeModel".into(), model);
        }
    }
    if changed("raonKey") {
        let key = trimmed("raonKey");
        next.insert("raonKey".into(), json!(key));
        next.insert("raonModels".into(), json!([]));
        next.insert("raonModel".into(), json!(""));
        if !key.is_empty() {
            let models = raon_models(app, &key).await.map_err(|e| e.message)?;
            if models.is_empty() {
                return Err("이 키로 쓸 수 있는 Raon 모델이 없습니다.".into());
            }
            let model = if models.iter().any(|m| given("raonModel") == &json!(m)) {
                given("raonModel").clone()
            } else {
                json!(if models.iter().any(|m| m == "raon-1-mini") { "raon-1-mini".to_string() } else { models[0].clone() })
            };
            next.insert("raonModels".into(), string_list(&models));
            next.insert("raonModel".into(), model);
        }
    }
    if changed("exaoneKey") {
        let key = trimmed("exaoneKey");
        next.insert("exaoneKey".into(), json!(key));
        next.insert("exaoneModels".into(), json!([]));
        next.insert("exaoneModel".into(), json!(""));
        if !key.is_empty() {
            let models = cloud::exaone_models(app, &key).await?;
            let model = if models.iter().any(|m| given("exaoneModel") == &json!(m)) {
                given("exaoneModel").clone()
            } else {
                json!(if models.iter().any(|m| m == cloud::EXAONE_MODEL) { cloud::EXAONE_MODEL.to_string() } else { models[0].clone() })
            };
            next.insert("exaoneModels".into(), string_list(&models));
            next.insert("exaoneModel".into(), model);
        }
    }
    if changed("deeplKey") {
        let key = trimmed("deeplKey");
        next.insert("deeplKey".into(), json!(key));
        if !key.is_empty() {
            http(app, "DeepL", &format!("{}/usage", deepl_api(&key)), &[("Authorization", format!("DeepL-Auth-Key {key}"))]).await.map_err(|e| e.message)?;
        }
    }
    let region_changed = has("qwenRegion") && next["qwenRegion"] != current["qwenRegion"] && next["qwenKey"].as_str().is_some_and(|k| !k.is_empty());
    if changed("qwenKey") || region_changed {
        if has("qwenKey") {
            next.insert("qwenKey".into(), json!(trimmed("qwenKey")));
        }
        next.insert("qwenModels".into(), json!([]));
        next.insert("qwenModel".into(), json!(""));
        let key = next["qwenKey"].as_str().unwrap_or("").to_string();
        if !key.is_empty() {
            let region = next["qwenRegion"].as_str().unwrap_or("international").to_string();
            let models = match qwen_models(app, &key, &region).await {
                Ok(models) => models,
                Err(error) if error.status == 401 || error.status == 403 => {
                    return Err(format!("Qwen API 키를 확인하지 못했습니다. 키와 지역({})을 확인해 주세요.", if region == "china" { "중국" } else { "국제" }))
                }
                Err(error) => return Err(error.message),
            };
            if models.is_empty() {
                return Err("이 키로 쓸 수 있는 Qwen 모델이 없습니다.".into());
            }
            let model = if models.iter().any(|m| m == "qwen-plus") { "qwen-plus".to_string() } else { models.iter().find(|m| m.contains("plus")).unwrap_or(&models[0]).clone() };
            next.insert("qwenModels".into(), string_list(&models));
            next.insert("qwenModel".into(), json!(model));
        }
    }
    if has("localModel") {
        let model = if truthy(given("localModel")) { super::js_string(Some(given("localModel"))) } else { current["localModel"].as_str().unwrap_or("").to_string() };
        next.insert("localModel".into(), json!(model));
    }
    if has("model") && listed(&next, "models", "model") {
        next.insert("model".into(), given("model").clone());
    }
    if changed("key") {
        let key = trimmed("key");
        next.insert("key".into(), json!(key));
        if key.is_empty() {
            next.insert("model".into(), json!(""));
            next.insert("models".into(), json!([]));
        } else {
            let models = gemini_models(app, &key).await?;
            if models.is_empty() {
                return Err("이 키로 쓸 수 있는 Gemini 모델이 없습니다.".into());
            }
            let model = if models.iter().any(|m| given("model") == &json!(m)) { given("model").clone() } else { json!(gemini_default(&models)) };
            next.insert("models".into(), string_list(&models));
            next.insert("model".into(), model);
        }
    }
    let file = app.config.user_data.join("translation.json");
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&file, Value::Object(next).to_string()).map_err(|e| e.to_string())?;
    Ok(settings(app))
}
