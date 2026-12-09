//! NPU models compiled ahead for this phone's chip, found in litert-community's Gemma 4 repositories: the files there
//! now, and the ones uploaded and later deleted (still served at the commit that added them). 설정 > 로컬 AI lists what
//! it finds as models to download (local::models); a deleted one is marked as an experiment, since nobody said why it
//! went. Searched in the background when 로컬 AI 실행 환경 is asked for, at most once a day per chip.

use super::local;
use super::target;
use crate::ipc::{js_string, truthy};
use crate::server::App;
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const REPOS: [&str; 2] = ["litert-community/gemma-4-E2B-it-litert-lm", "litert-community/gemma-4-E4B-it-litert-lm"];
const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
/// Commit pages read per repository (newest first).
const PAGES: usize = 5;

static SEARCHING: AtomicBool = AtomicBool::new(false);

fn file(app: &App) -> PathBuf {
    app.config.user_data.join("local-ai").join("npu-found.json")
}

fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64)
}

/// The chip whose NPU LiteRT-LM can drive here, as the phone names it ("SM8750", "E9955", "MT6989", "G5"); none when
/// no NPU is usable.
pub fn chip(hw: &Value) -> Option<String> {
    let on = |key: &str| hw.get(key).is_some_and(truthy);
    let vendor = if on("litert") && on("snapdragon") && on("qualcommDispatch") {
        "qualcomm"
    } else if on("exynosNpu") {
        "samsung"
    } else if on("mediatekNpu") {
        "mediatek"
    } else if on("googleTensorNpu") {
        "google"
    } else {
        return None;
    };
    Some(local::device_soc(hw, vendor)).filter(|soc| !soc.is_empty())
}

/// A file built for `soc` (SM8750-AC and SM8750 are the same chip).
fn for_chip(name: &str, soc: &str) -> bool {
    local::npu_soc_of_model(&json!({ "file": name })).is_some_and(|built| soc.starts_with(&built) || built.starts_with(soc))
}

/// The models found for this phone's chip by the last search (none when it was for another chip).
pub fn found(app: &App, soc: &str) -> Vec<Map<String, Value>> {
    let Some(saved) = std::fs::read_to_string(file(app)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return Vec::new() };
    if saved.get("soc").and_then(Value::as_str) != Some(soc) {
        return Vec::new();
    }
    saved.get("found").and_then(Value::as_array).into_iter().flatten().filter_map(|f| preset(f, soc)).collect()
}

/// A found file as a model 설정 lists: id, label, note, repo, revision, file, size, SHA-256.
fn preset(found: &Value, soc: &str) -> Option<Map<String, Value>> {
    let name = found.get("file").and_then(Value::as_str)?;
    let size = found.get("size").and_then(Value::as_f64).unwrap_or(0.0);
    let deleted = found.get("deleted").is_some_and(truthy);
    let family = if name.to_ascii_lowercase().contains("e4b") { "E4B" } else { "E2B" };
    let gb = (size / 1e9 * 10.0).round() / 10.0;
    let note = if deleted {
        format!("{gb}GB · 이 기기 칩({soc}) 전용 · 미리 컴파일돼 바로 실행 · 공식 목록에서 내려간 파일이라 실험용")
    } else {
        format!("{gb}GB · 이 기기 칩({soc}) 전용 · 미리 컴파일돼 바로 실행 (시험 기능)")
    };
    let mut m = Map::new();
    m.insert("id".into(), json!(format!("npu-found:{name}")));
    m.insert("label".into(), json!(format!("Gemma 4 {family} {soc} NPU (LiteRT-LM)")));
    m.insert("note".into(), json!(note));
    m.insert("engine".into(), json!("litert"));
    for key in ["repo", "revision", "file", "sha256"] {
        if let Some(v) = found.get(key).filter(|v| truthy(v)) {
            m.insert(key.into(), v.clone());
        }
    }
    m.insert("size".into(), json!(size));
    Some(m)
}

/// Starts a search for this phone's chip unless one ran for it in the last day (or runs now).
pub fn refresh(app: &Arc<App>, hw: &Value) {
    let Some(soc) = chip(hw) else { return };
    let fresh = std::fs::read_to_string(file(app))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .is_some_and(|saved| saved.get("soc").and_then(Value::as_str) == Some(soc.as_str()) && saved.get("time").and_then(Value::as_f64).is_some_and(|t| now_ms() - t < DAY_MS));
    if fresh || SEARCHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        match search(&app, &soc).await {
            Ok(found) => {
                let saved = json!({ "soc": soc, "time": now_ms(), "found": found });
                if let Some(dir) = file(&app).parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(file(&app), saved.to_string());
            }
            Err(error) => log::warn!("[localai] NPU model search failed: {error}"),
        }
        SEARCHING.store(false, Ordering::SeqCst);
    });
}

async fn get(app: &App, url: &str) -> Result<Value, String> {
    let response = app.web.get(target(url)).header("User-Agent", "LilacAnime-Desktop").timeout(Duration::from_secs(20)).send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {} {url}", response.status().as_u16()));
    }
    let text = response.text().await.map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// The .litertlm files a tree listing holds for `soc`: (file, size, SHA-256).
fn files_for(tree: &Value, soc: &str) -> Vec<(String, f64, String)> {
    tree.as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let path = entry.get("path").and_then(Value::as_str)?;
            if !path.to_ascii_lowercase().ends_with(".litertlm") || !for_chip(path, soc) {
                return None;
            }
            let lfs = entry.get("lfs");
            let size = lfs.and_then(|l| l.get("size")).or_else(|| entry.get("size")).and_then(Value::as_f64).unwrap_or(0.0);
            let sha = lfs.and_then(|l| l.get("oid")).map(|v| js_string(Some(v))).unwrap_or_default();
            Some((path.to_string(), size, sha))
        })
        .collect()
}

/// Searches every repository: its files now, then each commit whose title names the chip (newest first), the files
/// there that are no longer in the repository.
async fn search(app: &App, soc: &str) -> Result<Vec<Value>, String> {
    let mut found: Vec<Value> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let needle = soc.to_ascii_lowercase();
    for repo in REPOS {
        let now = get(app, &format!("https://huggingface.co/api/models/{repo}/tree/main")).await?;
        let here: std::collections::HashSet<String> = now.as_array().into_iter().flatten().filter_map(|e| e.get("path").and_then(Value::as_str).map(String::from)).collect();
        for (name, size, sha) in files_for(&now, soc) {
            if seen.insert(name.clone()) {
                found.push(json!({ "repo": repo, "revision": "main", "file": name, "size": size, "sha256": sha, "deleted": false }));
            }
        }
        for page in 0..PAGES {
            let commits = get(app, &format!("https://huggingface.co/api/models/{repo}/commits/main?p={page}")).await?;
            let Some(list) = commits.as_array().filter(|l| !l.is_empty()) else { break };
            for commit in list {
                let title = js_string(commit.get("title")).to_ascii_lowercase();
                let id = js_string(commit.get("id"));
                if id.is_empty() || !title.contains(&needle) || title.starts_with("delete") {
                    continue;
                }
                let tree = get(app, &format!("https://huggingface.co/api/models/{repo}/tree/{id}")).await?;
                for (name, size, sha) in files_for(&tree, soc) {
                    if !here.contains(&name) && seen.insert(name.clone()) {
                        found.push(json!({ "repo": repo, "revision": id, "file": name, "size": size, "sha256": sha, "deleted": true }));
                    }
                }
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn npu_found() {
        let tree = json!([
            { "type": "file", "path": "gemma-4-E2B-it.litertlm", "size": 1 },
            { "type": "file", "path": "gemma-4-E2B-it_qualcomm_sm8750.litertlm", "size": 134, "lfs": { "oid": "248e73", "size": 2724793461u64 } },
            { "type": "file", "path": "gemma-4-E2B-it_Qualcomm_QCS8275.litertlm", "lfs": { "oid": "7943", "size": 2722352245u64 } }
        ]);
        let files = super::files_for(&tree, "SM8750");
        assert_eq!(files, vec![("gemma-4-E2B-it_qualcomm_sm8750.litertlm".to_string(), 2724793461.0, "248e73".to_string())]);
        assert_eq!(super::files_for(&tree, "SM8750-AC").len(), 1);
        assert!(super::files_for(&tree, "SM8650").is_empty());
        let hw = json!({ "litert": true, "snapdragon": true, "qualcommDispatch": true, "qualcommSoc": "SM8750" });
        assert_eq!(super::chip(&hw).as_deref(), Some("SM8750"));
        assert_eq!(super::chip(&json!({ "litert": true, "snapdragon": true })), None);
        let found = json!({ "repo": "r", "revision": "7a65ee7", "file": "gemma-4-E2B-it_qualcomm_sm8750.litertlm", "size": 2724793461u64, "sha256": "248e73", "deleted": true });
        let m = super::preset(&found, "SM8750").unwrap();
        assert_eq!(m["id"], json!("npu-found:gemma-4-E2B-it_qualcomm_sm8750.litertlm"));
        assert_eq!(m["label"], json!("Gemma 4 E2B SM8750 NPU (LiteRT-LM)"));
        assert!(m["note"].as_str().unwrap().contains("실험용"));
        assert_eq!(m["revision"], json!("7a65ee7"));
    }
}
