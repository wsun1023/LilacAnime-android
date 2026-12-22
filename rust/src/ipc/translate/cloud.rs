//! subtitle-translator.cjs' translation APIs: the picked API batch by batch (numbered lines as JSON, the answer read
//! back by id), with retries, another of its models taking over when one's allowance is used up, and a jump of the
//! player sending a small batch from the new place at once. K-EXAONE (LG AI Research, OpenAI-style chat completions)
//! is asked the way Raon is.

use super::glossary::character_terms;
use super::run::{Line, Rules};
use crate::ipc::subsync::Abort;
use crate::ipc::{js_string, text, truthy};
use crate::server::App;
use futures_util::stream::{FuturesUnordered, StreamExt};
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use parking_lot::Mutex;
use std::sync::{LazyLock, OnceLock};
use std::time::Duration;

pub struct Cloud {
    pub id: &'static str,
    pub name: &'static str,
    pub eul: &'static str,
    pub ro: &'static str,
    lines: usize,
    chars: usize,
    parallel: usize,
}

/// CLOUDS, in the order they take over.
pub const CLOUDS: [Cloud; 7] = [
    Cloud { id: "gemini", name: "Gemini", eul: "를", ro: "로", lines: 600, chars: 30000, parallel: 2 },
    Cloud { id: "openai", name: "OpenAI", eul: "를", ro: "로", lines: 150, chars: 9000, parallel: 4 },
    Cloud { id: "deepl", name: "DeepL", eul: "을", ro: "로", lines: 50, chars: 20000, parallel: 2 },
    Cloud { id: "qwen", name: "Qwen", eul: "을", ro: "으로", lines: 100, chars: 6000, parallel: 4 },
    Cloud { id: "claude", name: "Claude", eul: "를", ro: "로", lines: 200, chars: 12000, parallel: 3 },
    Cloud { id: "raon", name: "Raon", eul: "을", ro: "으로", lines: 150, chars: 9000, parallel: 3 },
    Cloud { id: "exaone", name: "K-EXAONE", eul: "을", ro: "으로", lines: 150, chars: 9000, parallel: 1 },
];

pub fn cloud(id: &str) -> &'static Cloud {
    CLOUDS.iter().find(|c| c.id == id).unwrap_or(&CLOUDS[0])
}

pub const EXAONE_API: &str = "https://api.exaone.ai/v1";
pub const EXAONE_MODEL: &str = "k-exaone_v2.5";
const GEMINI_API: &str = "https://generativelanguage.googleapis.com/v1beta";
const RAON_API: &str = "https://raon-api.krafton.ai/v1";
pub const CLAUDE_DEFAULT: &str = "claude-opus-5-5";
const CLAUDE_FALLBACK: [&str; 4] = ["claude-fable-5-1", "claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5"];

#[derive(Default)]
pub struct State {
    /// `${api}:${model}` -> until (ms): a used-up or busy model passed over.
    spent: Mutex<HashMap<String, f64>>,
    /// The request shape (or Gemini config) that worked for a model.
    working: Mutex<HashMap<String, usize>>,
}

/// An API's error as subtitle-translator.cjs looks at it.
#[derive(Clone, Debug, Default)]
pub struct ApiErr {
    pub message: String,
    pub status: u16,
    pub abort: bool,
    pub timeout: bool,
    pub code: String,
    pub retry_after: f64,
    pub billing: bool,
    pub daily: bool,
    details: Value,
}

impl ApiErr {
    pub fn plain(message: impl Into<String>) -> Self {
        Self { message: message.into(), ..Default::default() }
    }
    pub fn canceled() -> Self {
        Self { message: "번역을 취소했습니다.".into(), abort: true, ..Default::default() }
    }
}

/// Requests to the APIs wait as long as an answer takes (the shared client gives up on a 30 s silence).
pub fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .proxy(crate::dpi_proxy::global_reqwest_proxy())
            .connect_timeout(Duration::from_secs(15))
            .build()
            .expect("http client")
    })
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64)
}

pub async fn sleep(ms: f64, abort: &Abort) -> Result<(), ApiErr> {
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_millis(ms.max(0.0) as u64)) => Ok(()),
        _ = abort.wait() => Err(ApiErr::canceled()),
    }
}

fn message_at(root: &Value, path: &str) -> String {
    root.pointer(path).map(text).unwrap_or_default()
}

/// POST as fetch with a 180 s timeout: the JSON answer, or the API's message and status.
async fn post(name: &str, url: &str, headers: &[(&str, String)], body: &Value, abort: &Abort) -> Result<Value, ApiErr> {
    let mut request = client().post(super::target(url)).json(body);
    for (k, v) in headers {
        request = request.header(*k, v);
    }
    let answer = async {
        let response = request.send().await.map_err(|_| ApiErr::plain("fetch failed"))?;
        let status = response.status().as_u16();
        let retry = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| *v > 0.0)
            .or_else(|| {
                response
                    .headers()
                    .get("retry-after-ms")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .map(|ms| ms / 1000.0)
            })
            .unwrap_or(0.0);
        let bytes = response.bytes().await.map_err(|_| ApiErr::plain("terminated"))?;
        let root = serde_json::from_slice::<Value>(&bytes).unwrap_or(json!({}));
        if !(200..300).contains(&status) {
            let mut message = message_at(&root, "/error/message");
            if message.is_empty() {
                message = message_at(&root, "/message");
            }
            if message.is_empty() {
                message = message_at(&root, "/description");
            }
            let mut code = message_at(&root, "/error/code");
            if code.is_empty() {
                code = message_at(&root, "/result_code");
            }
            return Err(ApiErr {
                message: format!("{name} HTTP {status}{}", if message.is_empty() { String::new() } else { format!(": {message}") }),
                status,
                code,
                retry_after: retry,
                details: root.pointer("/error/details").cloned().unwrap_or(json!([])),
                ..Default::default()
            });
        }
        Ok(root)
    };
    tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(180), answer) => result.unwrap_or_else(|_| Err(ApiErr { message: "The operation was aborted due to timeout".into(), timeout: true, ..Default::default() })),
        _ = abort.wait() => Err(ApiErr::canceled()),
    }
}

/// retried(): busy (429 without the quota gone, 5xx) and timed-out requests tried again a few times.
async fn retried<F, Fut, T>(run: F, abort: &Abort) -> Result<T, ApiErr>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<T, ApiErr>>,
{
    static QUOTA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)quota|billing|insufficient|exceeded your current").unwrap());
    for attempt in 0.. {
        if abort.is() {
            return Err(ApiErr::canceled());
        }
        match run().await {
            Ok(v) => return Ok(v),
            Err(error) => {
                if error.abort {
                    return Err(error);
                }
                let busy = (error.status == 429 && !QUOTA.is_match(&error.message)) || error.status >= 500 || error.timeout;
                if !busy || attempt >= 3 {
                    return Err(error);
                }
                let wait = if error.retry_after != 0.0 { error.retry_after } else { 2.5 * 2f64.powi(attempt) };
                sleep((wait * 1000.0).min(60000.0), abort).await?;
            }
        }
    }
    unreachable!()
}

/// The system prompt: the work, the answer's format, the translation rules.
pub(crate) fn system(context: &Value, rules: &Rules, wrapped: bool, kind: super::PromptKind) -> String {
    let characters: Vec<Value> = context.get("characters").and_then(Value::as_array).into_iter().flatten().filter(|c| c.get("name").is_some_and(truthy) || c.get("native").is_some_and(truthy)).take(30).cloned().collect();
    let korean: HashMap<String, String> = character_terms(&characters).into_iter().map(|t| (t.ja, t.ko)).collect();
    let field = |c: &Value, k: &str| c.get(k).map(text).unwrap_or_default();
    let line = |c: &Value| {
        let native = field(c, "native");
        let names: Vec<String> = [native.clone(), field(c, "name")].into_iter().filter(|s| !s.is_empty()).collect();
        let gender = match c.get("gender").and_then(Value::as_str) {
            Some("Female") => "female",
            Some("Male") => "male",
            _ => "",
        };
        let ko = c.get("native").and_then(|_| korean.get(&js_string(c.get("native"))));
        format!("- {}{}{}", names.join(" / "), ko.map(|k| format!(" → {k}")).unwrap_or_default(), if gender.is_empty() { String::new() } else { format!(" ({gender})") })
    };
    let title = field(context, "title");
    let original = field(context, "originalTitle");
    let genres: Vec<String> = context.get("genres").and_then(Value::as_array).map(|g| g.iter().map(|x| js_string(Some(x))).collect()).unwrap_or_default();
    let synopsis = field(context, "synopsis");
    let novel = super::run::is_novel(context);
    let mut parts: Vec<String> = vec![
        if novel { "You are an experienced translator of web novels and light novels into Korean, working to the standard of a published translation." } else { "You are an experienced Korean subtitle translator for anime, working to the standard of a good Korean fansub team." }.into(),
        if title.is_empty() && original.is_empty() { String::new() } else { format!("{}: {}", if novel { "Novel" } else { "Anime" }, [title, original].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" / ")) },
        if genres.is_empty() { String::new() } else { format!("Genres: {}", genres.join(", ")) },
        if synopsis.is_empty() { String::new() } else { format!("Story: {synopsis}") },
        if characters.is_empty() { String::new() } else { format!("Main characters (original / romanized → Korean spelling, gender). Use these spellings every time; family name first, and a given name used alone is the last part:\n{}", characters.iter().map(line).collect::<Vec<_>>().join("\n")) },
        String::new(),
        "FORMAT".into(),
        if wrapped { "- Input: a JSON object {\"lines\": [{i, t}, …]}, one subtitle line each, in playback order. The source is usually Japanese, sometimes English." } else { "- Input: a JSON array of {i, t}, one subtitle line each, in playback order. The source is usually Japanese, sometimes English." }.into(),
        if wrapped { "- Output: only a JSON object {\"lines\": [...]} with exactly one {i, t} for every input item, the same i, t = the Korean subtitle. Never merge, split, skip or reorder lines; no notes or explanations." } else { "- Output: only a JSON array with exactly one {i, t} for every input item, the same i, t = the Korean subtitle. Never merge, split, skip or reorder lines; no notes or explanations." }.into(),
        "- A sentence can run over several lines: translate it so the lines read naturally one after another, but keep each part on its own line.".into(),
        String::new(),
        "TRANSLATION".into(),
        if !rules.custom.is_empty() {
            rules.custom.clone()
        } else {
            kind.rules().to_string()
        },
    ];
    if novel {
        // The lines are paragraphs, in the order they are read.
        for part in &mut parts[..11] {
            *part = part.replace("one subtitle line each, in playback order. The source is usually Japanese, sometimes English.", "one paragraph each, in reading order. The source is a novel in English, Japanese, Chinese or another language.").replace("t = the Korean subtitle", "t = the Korean paragraph").replace("A sentence can run over several lines: translate it so the lines read naturally one after another, but keep each part on its own line.", "The paragraphs follow one another: translate each with the ones around it in mind.");
        }
    }
    if !rules.extra.is_empty() {
        parts.extend([String::new(), "ADDITIONAL RULES FROM THE USER (follow these first where they differ from the rules above)".into(), rules.extra.clone()]);
    }
    static GAPS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").unwrap());
    super::js_trim(&GAPS.replace_all(&parts.join("\n"), "\n\n"))
}

/// The {i, t} items of an answer, as a bare array or in {"lines": […]}, maybe in a code fence.
fn answer_items(text: &str) -> Result<Vec<Value>, ApiErr> {
    static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^```(?:json)?\s*|\s*```$").unwrap());
    let cleaned = FENCE.replace_all(text.trim(), "");
    let answer: Value = serde_json::from_str(cleaned.trim()).map_err(|e| ApiErr::plain(format!("Unexpected token in JSON ({e})")))?;
    Ok(match answer {
        Value::Array(items) => items,
        Value::Object(mut o) => match o.remove("lines") {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    })
}

fn line_schema() -> Value {
    json!({ "type": "object", "properties": { "lines": { "type": "array", "items": { "type": "object", "properties": { "i": { "type": "integer" }, "t": { "type": "string" } }, "required": ["i", "t"], "additionalProperties": false } } }, "required": ["lines"], "additionalProperties": false })
}

/// askWithShapes(): the shapes of request tried in turn (a 400 drops to the next), the working one remembered.
async fn with_shapes<F, Fut>(app: &App, id: String, shapes: &[Value], run: F, abort: &Abort) -> Result<String, ApiErr>
where
    F: Fn(Value) -> Fut,
    Fut: std::future::Future<Output = Result<String, ApiErr>>,
{
    let state = &app.ipc.translate.cloud;
    let first = state.working.lock().get(&id).copied().unwrap_or(0);
    let mut last = ApiErr::plain("API가 빈 응답을 보냈습니다.");
    for (index, shape) in shapes.iter().enumerate().skip(first) {
        match retried(|| run(shape.clone()), abort).await {
            Ok(text) if !text.is_empty() => {
                state.working.lock().insert(id, index);
                return Ok(text);
            }
            Ok(_) => last = ApiErr::plain("API가 빈 응답을 보냈습니다."),
            Err(error) => {
                if error.abort || !matches!(error.status, 400 | 422) || error.billing || error.code == "token_limit_exceeded" || error.code == "context_length_exceeded" {
                    return Err(error);
                }
                last = error;
            }
        }
    }
    Err(last)
}

fn merged(base: Value, shape: &Value) -> Value {
    let mut base = base;
    if let (Some(b), Some(s)) = (base.as_object_mut(), shape.as_object()) {
        b.extend(s.clone());
    }
    base
}

fn bearer(key: &str) -> Vec<(&'static str, String)> {
    vec![("Authorization", format!("Bearer {key}"))]
}

async fn ask_openai(app: &App, settings: &Map<String, Value>, model: &str, instructions: &str, input: &str, abort: &Abort) -> Result<String, ApiErr> {
    let reasoning = if Regex::new(r"^(o\d|gpt-5)").unwrap().is_match(model) { json!({ "reasoning": { "effort": "low" } }) } else { json!({}) };
    let shapes = [merged(json!({ "text": { "format": { "type": "json_schema", "name": "subtitles", "strict": true, "schema": line_schema() } } }), &reasoning), json!({ "text": { "format": { "type": "json_object" } } }), json!({})];
    let key = js_string(settings.get("openaiKey"));
    with_shapes(app, format!("openai:{model}"), &shapes, |shape| {
        let body = merged(json!({ "model": model, "store": false, "instructions": instructions, "input": input }), &shape);
        let key = key.clone();
        async move {
            let root = post("OpenAI", "https://api.openai.com/v1/responses", &bearer(&key), &body, abort).await?;
            Ok(root
                .get("output")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .flat_map(|item| item.get("content").and_then(Value::as_array).cloned().unwrap_or_default())
                .filter(|part| part.get("type") == Some(&json!("output_text")))
                .map(|part| js_string(part.get("text")))
                .collect::<String>())
        }
    }, abort)
    .await
}

/// Qwen, Raon and K-EXAONE: OpenAI-style chat completions.
async fn ask_chat(app: &App, api: &str, name: &str, url: String, key: String, model: &str, instructions: &str, input: &str, shapes: &[Value], extra: Value, abort: &Abort) -> Result<String, ApiErr> {
    with_shapes(app, format!("{api}:{model}"), shapes, |shape| {
        let body = merged(merged(json!({ "model": model, "messages": [{ "role": "system", "content": instructions }, { "role": "user", "content": input }] }), &extra), &shape);
        let (url, key) = (url.clone(), key.clone());
        async move {
            let root = post(name, &url, &bearer(&key), &body, abort).await?;
            let choice = root.pointer("/choices/0").cloned().unwrap_or(Value::Null);
            if api != "qwen" && choice.get("finish_reason") == Some(&json!("length")) {
                return Err(ApiErr::plain(format!("{name}의 답이 길이 제한에서 끊겼습니다.")));
            }
            Ok(choice.pointer("/message/content").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default())
        }
    }, abort)
    .await
}

/// anthropic-api.cjs translate(): one streamed Messages request (the SDK's messages.stream), its text blocks.
async fn claude_once(key: &str, model: &str, instructions: &str, input: &str, shape: &Value, abort: &Abort) -> Result<String, ApiErr> {
    let mut output = Map::new();
    if let Some(effort) = shape.get("effort") {
        output.insert("effort".into(), effort.clone());
    }
    if let Some(schema) = shape.get("schema") {
        output.insert("format".into(), json!({ "type": "json_schema", "schema": schema }));
    }
    let mut body = json!({ "model": model, "max_tokens": 32000, "system": [{ "type": "text", "text": instructions, "cache_control": { "type": "ephemeral" } }], "messages": [{ "role": "user", "content": input }], "stream": true });
    if !output.is_empty() {
        body["output_config"] = Value::Object(output);
    }
    // The fallback is a beta: the SDK's beta.messages asks /v1/messages?beta=true with its header.
    let beta = shape.get("fallback").is_some_and(truthy) && CLAUDE_FALLBACK.contains(&model);
    let url = if beta { "https://api.anthropic.com/v1/messages?beta=true" } else { "https://api.anthropic.com/v1/messages" };
    let mut request = client().post(super::target(url)).header("x-api-key", key).header("anthropic-version", "2023-06-01");
    if beta {
        body["fallbacks"] = json!("default");
        request = request.header("anthropic-beta", "server-side-fallback-2026-07-01");
    }
    let run = async {
        let response = tokio::time::timeout(Duration::from_secs(180), request.json(&body).send())
            .await
            .map_err(|_| ApiErr { message: "Claude가 제때 답하지 않았습니다.".into(), timeout: true, ..Default::default() })?
            .map_err(|_| ApiErr::plain("Connection error."))?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let retry = response.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
            let root: Value = response.json().await.unwrap_or(json!({}));
            let message = message_at(&root, "/error/message");
            static BILLING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)credit balance|billing").unwrap());
            return Err(ApiErr { message: format!("Claude HTTP {status}{}", if message.is_empty() { String::new() } else { format!(": {message}") }), status, retry_after: retry, billing: BILLING.is_match(&message), ..Default::default() });
        }
        let mut response = response;
        let (mut buffer, mut texts, mut stop, mut category) = (String::new(), IndexMap::<u64, String>::new(), String::new(), String::new());
        let mut kinds: HashMap<u64, String> = HashMap::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| ApiErr::plain("Connection error."))? {
            buffer.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(end) = buffer.find("\n\n") {
                let event: String = buffer.drain(..end + 2).collect();
                let data: String = event.lines().filter_map(|l| l.strip_prefix("data:")).map(str::trim_start).collect::<Vec<_>>().join("\n");
                let Ok(data) = serde_json::from_str::<Value>(&data) else { continue };
                let index = data.get("index").and_then(Value::as_u64).unwrap_or(0);
                match data.get("type").and_then(Value::as_str).unwrap_or("") {
                    "content_block_start" => {
                        kinds.insert(index, js_string(data.pointer("/content_block/type")));
                        if let Some(t) = data.pointer("/content_block/text").and_then(Value::as_str) {
                            texts.entry(index).or_default().push_str(t);
                        }
                    }
                    "content_block_delta" if data.pointer("/delta/type") == Some(&json!("text_delta")) => texts.entry(index).or_default().push_str(data.pointer("/delta/text").and_then(Value::as_str).unwrap_or("")),
                    "message_delta" => {
                        stop = data.pointer("/delta/stop_reason").and_then(Value::as_str).unwrap_or("").to_string();
                        category = data.pointer("/delta/stop_details/category").and_then(Value::as_str).unwrap_or("").to_string();
                    }
                    "error" => return Err(ApiErr::plain(message_at(&data, "/error/message"))),
                    _ => {}
                }
            }
        }
        if stop == "refusal" {
            return Err(ApiErr::plain(format!("Claude가 이 부분의 번역을 거절했습니다{}.", if category.is_empty() { String::new() } else { format!(" ({category})") })));
        }
        if stop == "max_tokens" {
            return Err(ApiErr::plain("Claude의 답이 길이 제한에서 끊겼습니다."));
        }
        Ok(texts.into_iter().filter(|(i, _)| kinds.get(i).is_some_and(|k| k == "text")).map(|(_, t)| t).collect::<String>())
    };
    tokio::select! {
        result = run => result,
        _ = abort.wait() => Err(ApiErr::canceled()),
    }
}

async fn ask_claude(app: &App, settings: &Map<String, Value>, model: &str, instructions: &str, input: &str, abort: &Abort) -> Result<String, ApiErr> {
    let schema = line_schema();
    let shapes = [json!({ "effort": "low", "schema": schema, "fallback": true }), json!({ "schema": schema }), json!({})];
    let key = js_string(settings.get("claudeKey"));
    with_shapes(app, format!("claude:{model}"), &shapes, |shape| {
        let key = key.clone();
        async move { claude_once(&key, model, instructions, input, &shape, abort).await }
    }, abort)
    .await
}

async fn ask_deepl(settings: &Map<String, Value>, texts: &[String], context: &Value, abort: &Abort) -> Result<Vec<String>, ApiErr> {
    let key = js_string(settings.get("deeplKey"));
    let mut body = json!({ "text": texts, "target_lang": "KO", "preserve_formatting": true });
    let title = context.get("title").map(text).unwrap_or_default();
    if !title.is_empty() {
        body["context"] = json!(format!("Anime subtitles: {title}"));
    }
    let api = if key.to_ascii_lowercase().ends_with(":fx") { "https://api-free.deepl.com/v2" } else { "https://api.deepl.com/v2" };
    let (url, headers) = (format!("{api}/translate"), [("Authorization", format!("DeepL-Auth-Key {key}"))]);
    let root = retried(|| post("DeepL", &url, &headers, &body, abort), abort).await?;
    let list = root.get("translations").and_then(Value::as_array).cloned().unwrap_or_default();
    if list.len() != texts.len() {
        return Err(ApiErr::plain(format!("DeepL 응답 줄 수가 맞지 않습니다 ({}줄 중 {}줄).", texts.len(), list.len())));
    }
    Ok(list.iter().map(|item| super::js_trim(&item.get("text").map(text).unwrap_or_default())).collect())
}

/// generate(): Gemini with a thinking budget or level, simpler configurations tried when a model rejects one.
async fn generate(app: &App, key: &str, model: &str, system: &str, input: &str, abort: &Abort) -> Result<String, ApiErr> {
    static RETRY_IN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)retry in ([\d.]+)\s*s").unwrap());
    let schema = json!({ "type": "ARRAY", "items": { "type": "OBJECT", "properties": { "i": { "type": "INTEGER" }, "t": { "type": "STRING" } }, "required": ["i", "t"] } });
    let kind = super::prompt_kind("gemini", model);
    let temperature = if kind == super::PromptKind::Flash38 { 0.25 } else { 0.3 };
    let thinking = if model.starts_with("gemini-2.5") {
        json!({ "thinkingBudget": if model.contains("pro") { 128 } else { 0 } })
    } else if kind == super::PromptKind::Hydrogen {
        json!({ "thinkingLevel": "low" }) // 캐해·문맥 품질 우선 시 "medium"으로 변경 가능
    } else {
        // 3.8 Flash는 minimal 미지원(400 오류) + 600줄 배치 지연 방지를 위해 "low" 고정
        json!({ "thinkingLevel": "low" })
    };
    let configs = [
        json!({ "responseMimeType": "application/json", "responseSchema": schema, "temperature": temperature, "thinkingConfig": thinking }),
        json!({ "responseMimeType": "application/json", "responseSchema": schema, "temperature": temperature }),
        json!({ "responseMimeType": "application/json" }),
    ];
    let state = &app.ipc.translate.cloud;
    let first = state.working.lock().get(&format!("gemini:{model}")).copied().unwrap_or(0);
    let url = format!("{GEMINI_API}/models/{}:generateContent", crate::files::encode_component(model));
    let mut last: Option<ApiErr> = None;
    for (index, config) in configs.iter().enumerate().skip(first) {
        let body = json!({ "systemInstruction": { "parts": [{ "text": system }] }, "contents": [{ "role": "user", "parts": [{ "text": input }] }], "generationConfig": config });
        for attempt in 0..4 {
            match post("Gemini", &url, &[("x-goog-api-key", key.to_string())], &body, abort).await {
                Ok(root) => {
                    let output: String = root.pointer("/candidates/0/content/parts").and_then(Value::as_array).into_iter().flatten().filter(|p| !p.get("thought").is_some_and(truthy)).map(|p| p.get("text").map(text).unwrap_or_default()).collect();
                    if !output.is_empty() {
                        state.working.lock().insert(format!("gemini:{model}"), index);
                        return Ok(output);
                    }
                    let why = [root.pointer("/candidates/0/finishReason"), root.pointer("/promptFeedback/blockReason")].into_iter().flatten().find(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_else(|| "unknown".into());
                    last = Some(ApiErr::plain(format!("Gemini가 빈 응답을 보냈습니다 ({why}).")));
                    break;
                }
                Err(mut error) => {
                    // Gemini's own message without "Gemini HTTP n: " (api() throws the message alone).
                    if error.status != 0 {
                        if let Some(rest) = error.message.split_once(": ").map(|(_, m)| m.to_string()) {
                            error.message = rest;
                        }
                    }
                    if error.abort || matches!(error.status, 401 | 403 | 404) || error.message.to_lowercase().contains("api key") {
                        return Err(error);
                    }
                    if error.status == 429 {
                        let quotas: Vec<String> = error.details.as_array().into_iter().flatten().flat_map(|d| d.get("violations").and_then(Value::as_array).cloned().unwrap_or_default()).map(|v| js_string(v.get("quotaId").filter(|q| truthy(q)).or(Some(&json!(""))))).collect();
                        if quotas.iter().any(|q| q.to_lowercase().contains("perday")) {
                            return Err(ApiErr { message: format!("Gemini 무료 사용량을 오늘 다 썼습니다 ({model}). 내일 다시 번역하거나 로컬 AI 번역을 쓰세요."), status: 429, daily: true, ..Default::default() });
                        }
                        let delay = error.details.as_array().into_iter().flatten().find_map(|d| d.get("retryDelay").map(|v| js_string(Some(v)))).map(|d| d.trim_end_matches('s').parse::<f64>().unwrap_or(0.0)).unwrap_or(0.0);
                        let wait = if delay != 0.0 { delay } else { RETRY_IN.captures(&error.message).and_then(|c| c[1].parse::<f64>().ok()).unwrap_or(2.5 * 2f64.powi(attempt)) };
                        if wait > 120.0 {
                            return Err(error);
                        }
                        last = Some(error);
                        sleep((wait + 1.0) * 1000.0, abort).await?;
                        continue;
                    }
                    if error.status >= 500 || error.timeout {
                        if attempt > 0 {
                            return Err(error);
                        }
                        last = Some(error);
                        sleep(2500.0, abort).await?;
                        continue;
                    }
                    last = Some(error);
                    break;
                }
            }
        }
        if last.as_ref().is_some_and(|l| l.status == 429 || l.status >= 500) {
            return Err(last.unwrap());
        }
    }
    Err(last.unwrap_or_else(|| ApiErr::plain("Gemini 번역에 실패했습니다.")))
}

// --- models taking over ------------------------------------------------------------------------------------------

fn used_up(api: &str, error: &ApiErr) -> bool {
    static OPENAI_BILLING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)insufficient_quota|billing|exceeded your current quota").unwrap());
    static QWEN_FREE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)quota|free ?tier").unwrap());
    error.status == 404 || (error.status == 429 && !(api == "openai" && OPENAI_BILLING.is_match(&error.message))) || (api == "qwen" && error.status == 403 && QWEN_FREE.is_match(&error.message))
}

fn busy(error: &ApiErr) -> bool {
    error.status >= 500 || error.timeout
}

/// Milliseconds since the epoch of the next midnight in Los Angeles (Pacific time, with its daylight saving time).
fn pacific_midnight(now_ms: f64) -> f64 {
    let days_from_civil = |y: i64, m: i64, d: i64| {
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
        era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
    };
    let year_of = |days: i64| {
        let z = days + 719468;
        let era = z.div_euclid(146097);
        let doe = z - era * 146097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        yoe + era * 400 + i64::from(mp >= 10)
    };
    // The nth Sunday of a month, in days since the epoch.
    let sunday = |y: i64, m: i64, n: i64| {
        let first = days_from_civil(y, m, 1);
        let weekday = (first + 4).rem_euclid(7);
        first + (7 - weekday) % 7 + 7 * (n - 1)
    };
    let utc = (now_ms / 1000.0).floor() as i64;
    let year = year_of(utc.div_euclid(86400));
    let dst = utc >= sunday(year, 3, 2) * 86400 + 10 * 3600 && utc < sunday(year, 11, 1) * 86400 + 9 * 3600;
    let local = utc - if dst { 7 } else { 8 } * 3600;
    let into_day = local.rem_euclid(86400);
    now_ms + ((86400 - into_day) * 1000) as f64
}

fn spent_until(api: &str, error: &ApiErr) -> f64 {
    if busy(error) || (api == "gemini" && error.status == 429 && !error.daily) || (matches!(api, "claude" | "raon" | "exaone") && error.status == 429) {
        return now() + 300_000.0;
    }
    if api != "gemini" {
        return now() + 3_600_000.0;
    }
    pacific_midnight(now())
}

fn strings(settings: &Map<String, Value>, name: &str) -> Vec<String> {
    settings.get(name).and_then(Value::as_array).map(|l| l.iter().map(|v| js_string(Some(v))).collect()).unwrap_or_default()
}

pub fn family_of(model: &str) -> String {
    static FAMILY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^claude-(?:\d+(?:-\d+)*-)?([a-z]+)").unwrap());
    FAMILY.captures(model).map(|c| c[1].to_string()).unwrap_or_default()
}

/// modelChain(): the picked model, then the API's others of its price class, the used-up ones passed over.
fn model_chain(app: &App, settings: &Map<String, Value>, api: &str, model: &str) -> Vec<String> {
    static DATED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{4}-?\d{2}-?\d{2}|\d{4}$").unwrap());
    static GEMINI_OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"transcribe|customtools|image|tts|live|audio").unwrap());
    let ranked = |list: Vec<String>, rank: &dyn Fn(&str) -> i32| {
        let mut items: Vec<(i32, usize, String)> = list.into_iter().enumerate().map(|(i, n)| (rank(&n), i, n)).filter(|x| x.0 >= 0).collect();
        items.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        items.into_iter().map(|x| x.2).collect::<Vec<_>>()
    };
    let family = family_of(model);
    let others = match api {
        "gemini" => ranked(strings(settings, "models"), &|n| if !(n.contains("flash") || super::is_hydrogen(n)) || GEMINI_OTHER.is_match(n) { -1 } else { (if n.contains("lite") { 2 } else { 0 }) + i32::from(n.contains("preview")) }),
        "openai" => ranked(strings(settings, "openaiModels"), &|n| if n.contains("mini") { 0 } else if n.contains("nano") { 1 } else { -1 }),
        "qwen" => ranked(strings(settings, "qwenModels"), &|n| {
            let kind = if n.contains("plus") { 0 } else if n.contains("flash") { 2 } else if n.contains("turbo") { 4 } else { -1 };
            if kind < 0 { -1 } else { kind + i32::from(DATED.is_match(n)) }
        }),
        "claude" => ranked(strings(settings, "claudeModels"), &|n| if family_of(n) == family { 0 } else { -1 }),
        "raon" => ranked(strings(settings, "raonModels"), &|_| 0),
        "exaone" => ranked(strings(settings, "exaoneModels"), &|_| 0),
        _ => Vec::new(),
    };
    let spent = app.ipc.translate.cloud.spent.lock();
    let is_spent = |m: &str| spent.get(&format!("{api}:{m}")).copied().unwrap_or(0.0) > now();
    let chain: Vec<String> = std::iter::once(model.to_string()).chain(others.into_iter().filter(|n| n != model)).filter(|n| !is_spent(n)).collect();
    if chain.is_empty() { vec![model.to_string()] } else { chain }
}

// --- one API's run -----------------------------------------------------------------------------------------------

pub struct CloudJob<'a> {
    pub settings: &'a Map<String, Value>,
    pub api: &'a str,
    pub model: String,
    pub lines: Vec<&'a Line>,
    /// The run's translations by line id.
    pub translated: &'a Mutex<IndexMap<usize, String>>,
    pub context: &'a Value,
    pub rules: &'a Rules,
    pub abort: &'a Abort,
    pub progress: &'a (dyn Fn(usize, usize) + Sync),
    /// (model, ids) after each batch.
    pub saved: &'a (dyn Fn(&str, &[usize]) + Sync),
    /// (from, to, busy) when another model takes over.
    pub on_switch: &'a (dyn Fn(&str, &str, bool) + Sync),
    /// Lines in the order to translate them (from where the episode plays).
    pub order: &'a (dyn Fn(Vec<&'a Line>) -> Vec<&'a Line> + Sync),
    pub near: &'a (dyn Fn(&Line) -> bool + Sync),
    /// The player jumped.
    pub jumps: tokio::sync::mpsc::UnboundedReceiver<()>,
}

#[derive(Default)]
struct Batches {
    left: indexmap::IndexSet<usize>,
    sent: indexmap::IndexSet<usize>,
    batch: HashMap<usize, usize>,
    at: usize,
    small: usize,
    rush: bool,
    fatal: Option<ApiErr>,
    active: usize,
}

/// translateCloud(): the picked API batch by batch into `translated`; an error every batch would hit is thrown.
pub async fn translate_cloud<'a>(app: &App, job: CloudJob<'a>) -> Result<(), ApiErr> {
    let CloudJob { settings, api, model, lines, translated, context, rules, abort, progress, saved, on_switch, order, near, mut jumps } = job;
    let cloud = cloud(api);
    let chain = model_chain(app, settings, api, &model);
    let by_i: HashMap<usize, &Line> = lines.iter().map(|l| (l.i, *l)).collect();
    let state = Mutex::new(Batches { left: lines.iter().map(|l| l.i).collect(), ..Default::default() });
    let done = |i: usize| translated.lock().contains_key(&i);
    let take = || {
        let mut s = state.lock();
        let pool: Vec<&Line> = if s.rush { s.sent.iter().filter(|i| !done(**i)).map(|i| by_i[i]).collect() } else { s.left.iter().map(|i| by_i[i]).collect() };
        // A novel's lines are whole paragraphs: fewer at once, so a request does not run long.
        let (most, chars) = if super::run::is_novel(context) { (cloud.lines.min(25), cloud.chars.min(3500)) } else { (if s.small > 0 { cloud.lines } else { cloud.lines.min(40) }, cloud.chars) };
        let (mut group, mut size) = (Vec::new(), 0usize);
        for line in order(pool) {
            let length = line.text.encode_utf16().count();
            if !group.is_empty() && (group.len() >= most || size + length > chars) {
                break;
            }
            group.push(line);
            size += length;
        }
        let count = group.len();
        for line in &group {
            s.left.shift_remove(&line.i);
            s.sent.insert(line.i);
            s.batch.insert(line.i, count);
        }
        if count > 0 {
            s.small += 1;
        }
        s.rush = false;
        group
    };
    if chain[0] != model {
        on_switch(&model, &chain[0], false);
    }
    let ask = move |group: Vec<&'a Line>, model: String| async move {
        let items = |list: &[&Line]| list.iter().map(|l| json!({ "i": l.i, "t": l.text })).collect::<Vec<_>>();
        if api == "deepl" {
            let texts: Vec<String> = group.iter().map(|l| l.text.clone()).collect();
            let out = ask_deepl(settings, &texts, context, abort).await?;
            return Ok(group.iter().zip(out).map(|(l, t)| json!({ "i": l.i, "t": t })).collect::<Vec<_>>());
        }
        if api == "gemini" {
            let input = Value::Array(items(&group)).to_string();
            let kind = super::prompt_kind("gemini", &model);
            return answer_items(&generate(app, &js_string(settings.get("key")), &model, &system(context, rules, false, kind), &input, abort).await?);
        }
        let input = json!({ "lines": items(&group) }).to_string();
        let instructions = system(context, rules, true, super::PromptKind::Default);
        let key = |name: &str| js_string(settings.get(name));
        let schema = line_schema();
        let answer = match api {
            "openai" => ask_openai(app, settings, &model, &instructions, &input, abort).await?,
            "claude" => ask_claude(app, settings, &model, &instructions, &input, abort).await?,
            "raon" => {
                let shapes = [json!({ "response_format": { "type": "json_schema", "json_schema": { "name": "subtitles", "strict": true, "schema": schema } }, "reasoning_effort": "low" }), json!({ "response_format": { "type": "json_object" }, "reasoning_effort": "low" }), json!({ "response_format": { "type": "json_object" } }), json!({})];
                ask_chat(app, "raon", "Raon", format!("{RAON_API}/chat/completions"), key("raonKey"), &model, &instructions, &input, &shapes, json!({}), abort).await?
            }
            "exaone" => {
                let shapes = [json!({ "response_format": { "type": "json_schema", "json_schema": { "name": "subtitles", "strict": true, "schema": schema } }, "reasoning_effort": "low" }), json!({ "response_format": { "type": "json_object" }, "reasoning_effort": "low" }), json!({ "reasoning_effort": "low" }), json!({})];
                ask_chat(app, "exaone", "K-EXAONE", format!("{EXAONE_API}/chat/completions"), key("exaoneKey"), &model, &instructions, &input, &shapes, json!({ "stream": false }), abort).await?
            }
            _ => {
                let shapes = [json!({ "response_format": { "type": "json_object" }, "enable_thinking": false }), json!({ "response_format": { "type": "json_object" } }), json!({})];
                let region = js_string(settings.get("qwenRegion"));
                ask_chat(app, "qwen", "Qwen", format!("{}/chat/completions", super::qwen_api(&region)), key("qwenKey"), &model, &instructions, &input, &shapes, json!({ "temperature": 0.3 }), abort).await?
            }
        };
        answer_items(&answer)
    };
    let total = lines.len();
    progress(0, total);
    let (state, chain, take, done, ask, lines) = (&state, &chain, &take, &done, &ask, &lines);
    let worker = move || async move {
        state.lock().active += 1;
        loop {
            let go = {
                let s = state.lock();
                (!s.left.is_empty() || s.rush) && s.fatal.is_none() && !abort.is()
            };
            if !go {
                break;
            }
            let group = take();
            if group.is_empty() {
                break;
            }
            let ids: HashSet<usize> = group.iter().map(|l| l.i).collect();
            let mut attempt = 0;
            loop {
                let asked = {
                    let s = state.lock();
                    if attempt >= 2 || s.fatal.is_some() {
                        break;
                    }
                    chain[s.at].clone()
                };
                match ask(group.clone(), asked.clone()).await {
                    Ok(answer) => {
                        let mut got = Vec::new();
                        {
                            let mut translated = translated.lock();
                            for item in &answer {
                                let Some(i) = item.get("i").and_then(Value::as_f64).filter(|i| i.fract() == 0.0 && *i >= 0.0).map(|i| i as usize) else { continue };
                                let Some(t) = item.get("t").and_then(Value::as_str) else { continue };
                                let t = super::js_trim(t);
                                if ids.contains(&i) && !translated.contains_key(&i) && !t.is_empty() {
                                    translated.insert(i, t);
                                    got.push(i);
                                }
                            }
                        }
                        saved(&asked, &got);
                        if group.iter().all(|l| done(l.i)) || attempt > 0 {
                            break;
                        }
                        attempt += 1;
                    }
                    Err(error) => {
                        if !error.abort && api != "deepl" && (used_up(api, &error) || busy(&error)) {
                            app.ipc.translate.cloud.spent.lock().insert(format!("{api}:{asked}"), spent_until(api, &error));
                            let (moved, now_at) = {
                                let mut s = state.lock();
                                let moved = if chain[s.at] == asked && s.at + 1 < chain.len() {
                                    s.at += 1;
                                    Some(chain[s.at].clone())
                                } else {
                                    None
                                };
                                (moved, chain[s.at].clone())
                            };
                            if let Some(to) = moved {
                                on_switch(&asked, &to, busy(&error));
                            }
                            if now_at != asked {
                                continue;
                            }
                        }
                        if error.abort || matches!(error.status, 400 | 401 | 402 | 403 | 404 | 429) {
                            state.lock().fatal = Some(error);
                            break;
                        }
                        if attempt > 0 {
                            break;
                        }
                        attempt += 1;
                    }
                }
            }
            {
                let mut s = state.lock();
                for line in &group {
                    s.sent.shift_remove(&line.i);
                }
            }
            progress(lines.iter().filter(|l| done(l.i)).count(), total);
        }
        state.lock().active -= 1;
    };
    let mut workers = FuturesUnordered::new();
    for _ in 0..cloud.parallel {
        workers.push(worker());
    }
    loop {
        tokio::select! {
            next = workers.next() => if next.is_none() { break },
            Some(()) = jumps.recv() => {
                // A jump asks for more only when the new place would wait.
                let more = {
                    let mut s = state.lock();
                    let pending: Vec<&Line> = lines.iter().copied().filter(|l| !done(l.i)).collect();
                    match order(pending).first().copied() {
                        Some(first) if s.fatal.is_none() && near(first) && (s.left.contains(&first.i) || (s.sent.contains(&first.i) && s.batch.get(&first.i).copied().unwrap_or(0) > 40)) => {
                            s.small = 0;
                            s.rush = !s.left.contains(&first.i);
                            s.active <= cloud.parallel
                        }
                        _ => false,
                    }
                };
                if more {
                    workers.push(worker());
                }
            }
        }
    }
    let fatal = state.lock().fatal.take();
    if let Some(error) = fatal {
        return Err(error);
    }
    if abort.is() {
        return Err(ApiErr::canceled());
    }
    if !lines.iter().any(|l| done(l.i)) {
        return Err(ApiErr::plain(format!("{} 번역 결과를 받지 못했습니다.", cloud.name)));
    }
    Ok(())
}

/// K-EXAONE's models for a key: its model list when it has one, else the one model, the key checked by a tiny request.
pub async fn exaone_models(app: &App, key: &str) -> Result<Vec<String>, String> {
    let _ = app;
    let headers = bearer(key);
    let abort = Abort::default();
    let listed = async {
        let mut request = client().get(super::target(&format!("{EXAONE_API}/models"))).timeout(Duration::from_secs(20));
        for (k, v) in &headers {
            request = request.header(*k, v);
        }
        let response = request.send().await.map_err(|_| "fetch failed".to_string())?;
        let status = response.status().as_u16();
        let root: Value = response.json().await.unwrap_or(json!({}));
        Ok::<_, String>((status, root))
    }
    .await?;
    let ids: Vec<String> = listed.1.get("data").and_then(Value::as_array).into_iter().flatten().map(|m| super::js_trim(&m.get("id").map(text).unwrap_or_default())).filter(|id| !id.is_empty()).collect::<indexmap::IndexSet<_>>().into_iter().collect();
    if (200..300).contains(&listed.0) && !ids.is_empty() {
        return Ok(ids);
    }
    if listed.0 == 401 || listed.0 == 403 {
        let mut message = message_at(&listed.1, "/error/message");
        if message.is_empty() {
            message = message_at(&listed.1, "/description");
        }
        return Err(format!("K-EXAONE HTTP {}{}", listed.0, if message.is_empty() { String::new() } else { format!(": {message}") }));
    }
    // No model list: one small request checks the key.
    let body = json!({ "model": EXAONE_MODEL, "messages": [{ "role": "user", "content": "안녕" }], "max_tokens": 1, "reasoning_effort": "low", "stream": false });
    match post("K-EXAONE", &format!("{EXAONE_API}/chat/completions"), &headers, &body, &abort).await {
        Ok(_) => Ok(vec![EXAONE_MODEL.to_string()]),
        Err(error) if matches!(error.status, 400 | 422) => Ok(vec![EXAONE_MODEL.to_string()]),
        Err(error) => Err(error.message),
    }
}

// --- one-off answers (작품 상세 > 리뷰 · 평점: 리뷰 번역, AI 3줄 요약) ---------------------------------------------------

/// The message when no translation API has a key: these answers need one (the local AI runs subtitle lines only).
pub const NO_CLOUD_KEY: &str = "번역 API 키가 없습니다. 설정 > 자막 자동 번역에서 Gemini 등 번역 API 키를 넣어 주세요.";

/// The JSON in a model's answer: as it is, else inside a ``` fence, else from its first { or [ to its last } or ].
pub fn json_answer(answer: &str) -> Option<Value> {
    let trimmed = answer.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Some(value);
    }
    let start = trimmed.find(['{', '['])?;
    let end = trimmed.rfind(['}', ']'])?;
    (end > start).then(|| serde_json::from_str::<Value>(&trimmed[start..=end]).ok()).flatten()
}

/// Gemini asked once for JSON, without the subtitle schema.
async fn gemini_once(key: &str, model: &str, instructions: &str, input: &str, abort: &Abort) -> Result<String, ApiErr> {
    let url = format!("{GEMINI_API}/models/{}:generateContent", crate::files::encode_component(model));
    let body = json!({ "systemInstruction": { "parts": [{ "text": instructions }] }, "contents": [{ "role": "user", "parts": [{ "text": input }] }], "generationConfig": { "responseMimeType": "application/json", "temperature": 0.4 } });
    let headers = [("x-goog-api-key", key.to_string())];
    let root = retried(|| post("Gemini", &url, &headers, &body, abort), abort).await?;
    Ok(root.pointer("/candidates/0/content/parts").and_then(Value::as_array).into_iter().flatten().filter(|p| !p.get("thought").is_some_and(truthy)).map(|p| p.get("text").map(text).unwrap_or_default()).collect())
}

async fn openai_once(key: &str, model: &str, instructions: &str, input: &str, abort: &Abort) -> Result<String, ApiErr> {
    let body = json!({ "model": model, "store": false, "instructions": instructions, "input": input, "text": { "format": { "type": "json_object" } } });
    let headers = bearer(key);
    let root = retried(|| post("OpenAI", "https://api.openai.com/v1/responses", &headers, &body, abort), abort).await?;
    Ok(root
        .get("output")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|item| item.get("content").and_then(Value::as_array).cloned().unwrap_or_default())
        .filter(|part| part.get("type") == Some(&json!("output_text")))
        .map(|part| js_string(part.get("text")))
        .collect())
}

/// Qwen, Raon and K-EXAONE: JSON asked for, then (an API that refuses the format) the plain request.
async fn chat_once(name: &str, url: &str, key: &str, model: &str, instructions: &str, input: &str, extra: &Value, abort: &Abort) -> Result<String, ApiErr> {
    let base = merged(json!({ "model": model, "messages": [{ "role": "system", "content": instructions }, { "role": "user", "content": input }] }), extra);
    let (mut last, headers) = (None, bearer(key));
    for body in [merged(base.clone(), &json!({ "response_format": { "type": "json_object" } })), base] {
        match retried(|| post(name, url, &headers, &body, abort), abort).await {
            Ok(root) => return Ok(root.pointer("/choices/0/message/content").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default()),
            Err(error) if error.status == 400 => last = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| ApiErr::plain(format!("{name}에 실패했습니다."))))
}

/// One answer (the instructions ask for JSON) from the API picked in 설정 > 자막 자동 번역, else from the next one with a
/// key. DeepL is passed over: it only translates.
pub async fn ask_once(app: &App, instructions: &str, input: &str) -> Result<String, ApiErr> {
    let settings = super::read(app);
    let picked = js_string(settings.get("cloud"));
    let mut order: Vec<&str> = CLOUDS.iter().map(|c| c.id).filter(|id| *id != "deepl").collect();
    if let Some(at) = order.iter().position(|id| *id == picked) {
        let first = order.remove(at);
        order.insert(0, first);
    }
    let abort = Abort::default();
    let mut last: Option<ApiErr> = None;
    for api in order {
        let key = super::key_of(&settings, api);
        if key.is_empty() {
            continue;
        }
        let model = super::run::model_for(&settings, api);
        let model = if model.is_empty() { "gpt-5-mini".to_string() } else { model };
        let answer = match api {
            "gemini" => gemini_once(&key, &model, instructions, input, &abort).await,
            "openai" => openai_once(&key, &model, instructions, input, &abort).await,
            "claude" => claude_once(&key, &model, instructions, input, &json!({}), &abort).await,
            "raon" => chat_once("Raon", &format!("{RAON_API}/chat/completions"), &key, &model, instructions, input, &json!({}), &abort).await,
            "exaone" => chat_once("K-EXAONE", &format!("{EXAONE_API}/chat/completions"), &key, &model, instructions, input, &json!({ "stream": false }), &abort).await,
            _ => {
                let url = format!("{}/chat/completions", super::qwen_api(&js_string(settings.get("qwenRegion"))));
                chat_once("Qwen", &url, &key, &model, instructions, input, &json!({ "temperature": 0.3, "enable_thinking": false }), &abort).await
            }
        };
        match answer {
            Ok(answer) if !answer.trim().is_empty() => return Ok(answer),
            Ok(_) => last = Some(ApiErr::plain(format!("{}가 빈 답을 보냈습니다.", cloud(api).name))),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| ApiErr::plain(NO_CLOUD_KEY)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn json_answers() {
        use super::json_answer;
        use serde_json::json;
        assert_eq!(json_answer(" {\"a\": 1} ").unwrap()["a"], 1);
        assert_eq!(json_answer("```json\n{\"texts\": [\"가\"]}\n```").unwrap()["texts"][0], "가");
        assert_eq!(json_answer("Here: [1, 2]").unwrap(), json!([1, 2]));
        assert!(json_answer("no json").is_none());
    }

    #[test]
    fn prompt_kinds() {
        use super::super::{prompt_kind, PromptKind, FLASH_38_TRANSLATION_RULES, HYDROGEN_TRANSLATION_RULES, TRANSLATION_RULES};
        use super::super::run::Rules;
        assert_eq!(prompt_kind("gemini", "gemini-4-hydrogen"), PromptKind::Hydrogen);
        assert_eq!(prompt_kind("gemini", "gemini-hydrogen-latest"), PromptKind::Hydrogen);
        assert_eq!(prompt_kind("gemini", "gemini-3.8-flash"), PromptKind::Flash38);
        assert_eq!(prompt_kind("gemini", "gemini-3.8-flash-lite"), PromptKind::Flash38);
        assert_eq!(prompt_kind("gemini", "gemini-2.5-flash"), PromptKind::Default);
        assert_eq!(prompt_kind("openai", "gemini-4-hydrogen"), PromptKind::Default);
        let context = serde_json::json!({});
        let rules = Rules::default();
        assert!(super::system(&context, &rules, false, PromptKind::Hydrogen).contains(HYDROGEN_TRANSLATION_RULES.trim()));
        assert!(super::system(&context, &rules, false, PromptKind::Flash38).contains(FLASH_38_TRANSLATION_RULES.trim()));
        assert!(super::system(&context, &rules, true, PromptKind::Default).contains(TRANSLATION_RULES));
        let novel = super::system(&serde_json::json!({ "kind": "novel", "title": "책" }), &Rules { custom: "규칙".into(), ..Default::default() }, true, PromptKind::Default);
        assert!(novel.contains("Novel: 책") && novel.contains("one paragraph each") && novel.contains("규칙") && !novel.to_lowercase().contains("subtitle"), "{novel}");
        let custom = Rules { custom: "내 규칙".into(), ..Rules::default() };
        let prompt = super::system(&context, &custom, false, PromptKind::Hydrogen);
        assert!(prompt.contains("내 규칙") && !prompt.contains("[화자·관계·말투 고정]"));
    }

    #[test]
    fn midnight() {
        // 2026-07-01 12:00 UTC is 05:00 PDT: 19 hours to midnight.
        let noon = 1_782_907_200_000.0;
        assert_eq!(super::pacific_midnight(noon) - noon, 19.0 * 3_600_000.0);
        // 2026-12-04 12:00 UTC is 04:00 PST: 20 hours.
        let winter = 1_796_385_600_000.0;
        assert_eq!(super::pacific_midnight(winter) - winter, 20.0 * 3_600_000.0);
        assert_eq!(super::family_of("claude-opus-5-5"), "opus");
        assert_eq!(super::family_of("claude-3-5-sonnet-20241022"), "sonnet");
    }

    #[test]
    fn exaone_leading_newline_answer() {
        let raw = "\n\n```json\n{\"lines\":[{\"i\":0,\"t\":\"안녕\"}]}\n```\n";
        let items = super::answer_items(raw).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["t"], "안녕");
    }
}
