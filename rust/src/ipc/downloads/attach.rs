//! What a finished episode keeps beside its video so it plays offline as it did online: its subtitle (Korean when one
//! is found, else Jimaku's Japanese file and its translation), every subtitle track of its site (and the other sites'),
//! one of them translated, its OP/ED times, its Korean and English titles, and the series poster.

use super::{dirname, exists, exists_str, extname, field, ftext, ftruthy, hls_folder, join, manager, now_ms, or, safe_name, stem, track_dir};
use crate::files::{file_url, file_url_path};
use crate::ipc::{js_string, truthy};
use crate::server::App;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// Saved and found subtitle sources whose file is Korean (a fansub, a machine translation, Linkkf's, the user's own).
const KOREAN_SOURCES: [&str; 8] = ["kairan", "csora", "anissia", "aniall", "blog", "gemini", "linkkf", "user"];

/// The series folder (an HLS episode's folder is inside it).
fn series_dir(file_path: &str) -> String {
    if hls_folder(file_path).is_some() {
        dirname(&stem(file_path))
    } else {
        dirname(file_path)
    }
}

fn is_korean_track(track: &Value) -> bool {
    let language = ftext(track, "language");
    let both = format!("{language} {}", ftext(track, "label")).to_lowercase();
    let lower = language.to_lowercase();
    both.contains("kor") || both.contains("한국") || lower == "ko" || lower.starts_with("ko-") || lower.starts_with("ko_")
}

/// subtitle-source.js' track(): the best track of a language, dialogue before others, AI transcripts last, signs left
/// out; the site's own tracks before another site's. Its index in `tracks`.
pub fn best_track(tracks: &[Value], language: &str) -> Option<usize> {
    let code = |value: &str| {
        let lower = value.to_lowercase();
        let prefixes: &[&str] = if language == "ja" { &["ja", "jpn"] } else { &["en", "eng"] };
        prefixes.iter().any(|p| lower == *p || lower.starts_with(&format!("{p}-")) || lower.starts_with(&format!("{p}_")))
    };
    let name = |value: &str| {
        let lower = value.to_lowercase();
        if language == "ja" { lower.contains("japanese") || value.contains("日本") || value.contains("일본") } else { lower.contains("english") || value.contains("영어") }
    };
    let words = |label: &str, word: &str| {
        // \bai\b
        let lower = label.to_lowercase();
        lower.match_indices(word).any(|(i, _)| {
            let before = lower[..i].chars().next_back();
            let after = lower[i + word.len()..].chars().next();
            let edge = |c: Option<char>| c.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
            edge(before) && edge(after)
        })
    };
    let rank = |track: &Value| {
        let label = ftext(track, "label");
        let lower = label.to_lowercase();
        let quality = if lower.contains("dubtitle") || lower.contains("(ai)") || words(&label, "ai") {
            2
        } else if lower.contains("dialogue") || lower.contains("full") {
            0
        } else {
            1
        };
        (if ftruthy(track, "crossSite") { 10 } else { 0 }) + quality
    };
    let mut found: Vec<usize> = (0..tracks.len())
        .filter(|&i| {
            let track = &tracks[i];
            let label = ftext(track, "label").to_lowercase();
            let language = ftext(track, "language");
            !(label.contains("signs") || label.contains("songs") || label.contains("forced"))
                && (code(&language) || name(&format!("{} {}", ftext(track, "label"), language)))
        })
        .collect();
    found.sort_by_key(|&i| rank(&tracks[i]));
    found.first().copied()
}

/// The episode's subtitle, right after its video.
pub async fn subtitle(app: &Arc<App>, id: &str, stream: &Value) {
    let manager = manager(app);
    let Some(job) = manager.job(id) else { return };
    let provider = field(&job, "episode").map(|e| ftext(e, "provider")).unwrap_or_default();
    // 애니24: the Korean subtitle is in the video itself, unless the player put it over a raw video from a file.
    // burnedKorean: the other sites' tracks are still kept with it (see tracks), but none is translated.
    if ftruthy(stream, "burnedKorean") || (provider == "ohli24" && !ftruthy(stream, "subtitleUrl")) {
        manager.update(app, id, false, |job| {
            job.insert("subtitleChecked".into(), json!(true));
            job.insert("burnedKorean".into(), json!(true));
        });
        return;
    }
    let found = crate::ipc::subfind::community::find_download_subtitle(app, &job, Some(stream)).await.unwrap_or(Value::Null);
    if !manager.has(id) {
        return;
    }
    // Korean subtitles are final. Without one, a Japanese site track takes priority over Jimaku.
    let site_korean = ftruthy(stream, "subtitleUrl") && (ftext(&job, "resolveKind") == "linkkf" || ["reanime", "miruro", "linkani", "ohli24", "moeni"].contains(&provider.as_str()));
    let korean = site_korean || (truthy(&found) && !ftruthy(&found, "stream") && (ftruthy(&found, "korean") || field(&found, "source").and_then(Value::as_str).is_some_and(|s| KOREAN_SOURCES.contains(&s))));
    manager.update(app, id, false, |job| {
        job.insert("subtitleChecked".into(), json!(true));
        job.insert("siteKorean".into(), json!(site_korean));
        job.insert("koreanSubtitle".into(), json!(korean));
    });
    let site_tracks: Vec<Value> = field(stream, "subtitleTracks").and_then(Value::as_array).cloned().unwrap_or_default();
    let japanese_track = best_track(&site_tracks, "ja").is_some();
    if !truthy(&found) || ftruthy(&found, "stream") {
        save_subtitle(app, id, field(stream, "subtitleUrl")).await;
        save_ass_subtitle(app, id, field(stream, "subtitleAss").and_then(|a| field(a, "path")));
        let has_subtitle = manager.job(id).is_some_and(|job| ftruthy(&job, "subtitlePath"));
        if !korean && !japanese_track {
            jimaku(app, id, stream, !truthy(&found) && !has_subtitle).await;
        }
        return;
    }
    copy_subtitle(app, id, &found);
    if !korean && !japanese_track {
        jimaku(app, id, stream, false).await;
    }
}

/// A found subtitle copied beside the video (<episode>.vtt / .ass, its fonts in the series' fonts folder).
fn copy_subtitle(app: &App, id: &str, found: &Value) {
    let manager = manager(app);
    let Some(job) = manager.job(id) else { return };
    let file_path = ftext(&job, "filePath");
    let base = stem(&file_path);
    let _ = (|| -> Result<(), ()> {
        if let Some(path) = field(found, "path").and_then(Value::as_str).filter(|p| exists_str(p)) {
            let out = format!("{base}{}", extname(path));
            manager.update(app, id, false, |job| {
                job.insert("subtitlePath".into(), json!(out));
            });
            std::fs::copy(path, &out).map_err(|_| ())?;
        }
        if let Some(path) = field(found, "assPath").and_then(Value::as_str).filter(|p| exists_str(p)) {
            let out = format!("{base}{}", extname(path));
            manager.update(app, id, false, |job| {
                job.insert("subtitleAssPath".into(), json!(out));
            });
            std::fs::copy(path, &out).map_err(|_| ())?;
        }
        // ASS styles name their fonts; they are shared by every episode of the series.
        let fonts: Vec<String> = field(found, "fonts")
            .and_then(Value::as_array)
            .map(|fonts| fonts.iter().filter_map(|f| f.as_str().and_then(file_url_path)).filter(|f| exists_str(f)).collect())
            .unwrap_or_default();
        if !fonts.is_empty() {
            let dir = join(&series_dir(&file_path), "fonts");
            std::fs::create_dir_all(&dir).map_err(|_| ())?;
            let mut copied = Vec::new();
            for file in fonts {
                let out = join(&dir, super::basename(&file));
                if !exists_str(&out) {
                    std::fs::copy(&file, &out).map_err(|_| ())?;
                }
                copied.push(json!(out));
            }
            manager.update(app, id, false, |job| {
                job.insert("subtitleFonts".into(), Value::Array(copied));
            });
        }
        let label = field(found, "label").filter(|v| truthy(v)).cloned().unwrap_or(json!(""));
        manager.update(app, id, false, |job| {
            job.insert("subtitleLabel".into(), label);
        });
        Ok(())
    })();
}

fn save_ass_subtitle(app: &App, id: &str, file: Option<&Value>) {
    let Some(file) = file.and_then(Value::as_str).filter(|f| exists_str(f)) else { return };
    let manager = manager(app);
    let Some(job) = manager.job(id) else { return };
    let out = format!("{}{}", stem(&ftext(&job, "filePath")), extname(file));
    manager.update(app, id, false, |job| {
        job.insert("subtitleAssPath".into(), json!(out));
    });
    let _ = std::fs::copy(file, &out);
}

/// The stream's own subtitle (a site's address, or a file:// one).
async fn save_subtitle(app: &App, id: &str, url: Option<&Value>) {
    let Some(url) = url.filter(|u| truthy(u)).and_then(Value::as_str) else { return };
    let manager = manager(app);
    let (data, ext) = if url.starts_with("file:") {
        let Some(source) = file_url_path(url) else { return };
        let ext = Some(extname(&source)).filter(|e| !e.is_empty()).unwrap_or(".vtt".into());
        match std::fs::read(&source) {
            Ok(data) => (data, ext),
            Err(_) => return,
        }
    } else {
        let Ok(response) = manager.client().get(url).send().await else { return };
        if !response.status().is_success() {
            return;
        }
        let Ok(data) = response.bytes().await else { return };
        (data.to_vec(), ".vtt".to_string())
    };
    let Some(job) = manager.job(id) else { return };
    let out = format!("{}{ext}", stem(&ftext(&job, "filePath")));
    manager.update(app, id, false, |job| {
        job.insert("subtitlePath".into(), json!(out));
    });
    let _ = std::fs::write(&out, data);
}

/// The episode's Japanese file from Jimaku and its Korean translation (설정 > Jimaku 자막 자동 번역), which follows
/// in the track queue so a long translation holds no download slot. primary: nothing Korean was found, so the file
/// becomes the episode's subtitle (not over English burned into the video) and then its translation does.
async fn jimaku(app: &Arc<App>, id: &str, stream: &Value, primary: bool) {
    let manager = manager(app);
    let Some(job) = manager.job(id) else { return };
    let file = crate::ipc::subfind::jimaku::find_download_jimaku(app, &job).await.unwrap_or(Value::Null);
    if !truthy(&file) {
        return;
    }
    manager.update(app, id, true, |job| {
        job.insert("jimakuFound".into(), json!(true));
    });
    let server = field(stream, "server");
    let burned = field(stream, "servers")
        .and_then(Value::as_array)
        .and_then(|servers| servers.iter().find(|s| field(s, "label") == server))
        .is_some_and(|s| field(s, "kind").and_then(Value::as_str) == Some("sub"));
    if primary && !burned {
        copy_subtitle(app, id, &file);
    }
    let (app, id) = (app.clone(), id.to_string());
    manager.queue_track_work(Box::pin(async move { translate_jimaku(&app, &id, file, primary && !burned).await }));
}

async fn translate_jimaku(app: &Arc<App>, id: &str, file: Value, primary: bool) {
    let manager = manager(app);
    let Some(job) = manager.job(id) else { return };
    if ftruthy(&job, "koreanSubtitle") {
        return;
    }
    manager.update(app, id, true, |job| {
        job.insert("stage".into(), json!("translate"));
        job.insert("translateProgress".into(), json!("Jimaku 자막"));
    });
    // Not beside a Korean subtitle: the episode's own file is the Japanese one, or none (English burned into the video).
    let own = primary || !ftruthy(&job, "subtitlePath");
    let result = crate::ipc::translate::run::translate_download_jimaku(app, &job, &crate::ipc::text(field(&file, "path").unwrap_or(&Value::Null)), own).await;
    if let Ok(result) = result {
        let file_path = manager.job(id).map(|job| ftext(&job, "filePath"));
        if primary && truthy(&result) && file_path.as_deref().is_some_and(exists_str) {
            let out = format!("{}.ko.vtt", stem(file_path.as_deref().unwrap_or("")));
            if std::fs::copy(ftext(&result, "path"), &out).is_ok() {
                manager.update(app, id, false, |job| use_translation(job, &out, field(&result, "label").cloned()));
            }
        }
    }
    manager.update(app, id, true, |job| {
        job.insert("stage".into(), json!(""));
        job.shift_remove("translateProgress");
        job.insert("updated".into(), json!(now_ms()));
    });
}

/// The translation becomes the episode's subtitle; the files it replaces are kept (subtitleOriginals) for removal.
fn use_translation(job: &mut super::Job, out: &str, label: Option<Value>) {
    let mut originals: Vec<Value> = job.get("subtitleOriginals").and_then(Value::as_array).cloned().unwrap_or_default();
    originals.extend([job.get("subtitlePath").cloned().unwrap_or(Value::Null), job.get("subtitleAssPath").cloned().unwrap_or(Value::Null)]);
    originals.retain(|item| truthy(item) && item.as_str() != Some(out));
    job.insert("subtitleOriginals".into(), Value::Array(originals));
    job.insert("subtitlePath".into(), json!(out));
    job.insert("subtitleAssPath".into(), Value::Null);
    job.insert("subtitleFonts".into(), json!([]));
    match label {
        Some(label) => {
            job.insert("subtitleLabel".into(), label);
        }
        None => {
            job.shift_remove("subtitleLabel");
        }
    }
}

/// The anime's poster, kept once in its series folder so the list and the player show it offline.
pub async fn poster(app: &Arc<App>, id: &str) {
    let manager = manager(app);
    manager.update(app, id, false, |job| {
        job.insert("posterChecked".into(), json!(true));
    });
    let Some(job) = manager.job(id) else { return };
    if exists(field(&job, "posterPath")) {
        return;
    }
    let image = ftext(&job, "image");
    let lower = image.to_ascii_lowercase();
    let file_path = ftext(&job, "filePath");
    if !(lower.starts_with("http://") || lower.starts_with("https://")) || file_path.is_empty() {
        return;
    }
    let dir = series_dir(&file_path);
    let mut file = [".jpg", ".png", ".webp"].iter().map(|ext| join(&dir, &format!("poster{ext}"))).find(|f| exists_str(f));
    if file.is_none() {
        let request = manager.client().get(&image).header("User-Agent", "Mozilla/5.0").header("Accept", "image/*").timeout(Duration::from_secs(20)).send();
        let Ok(response) = request.await else { return };
        let kind = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
        if !response.status().is_success() || !kind.starts_with("image/") {
            return;
        }
        let out = join(&dir, &format!("poster{}", if kind.contains("png") { ".png" } else if kind.contains("webp") { ".webp" } else { ".jpg" }));
        let Ok(data) = response.bytes().await else { return };
        if !manager.has(id) || std::fs::write(&out, data).is_err() {
            return;
        }
        file = Some(out);
    }
    let file = file.unwrap_or_default();
    manager.update(app, id, true, |job| {
        job.insert("posterPath".into(), json!(file));
        job.insert("posterUrl".into(), json!(file_url(&file)));
    });
}

/// Korean and English titles, kept with the job so the download is labelled correctly offline.
pub async fn titles(app: &Arc<App>, id: &str) {
    let manager = manager(app);
    let Some(job) = manager.job(id) else { return };
    let Some(anime) = field(&job, "anime").filter(|a| truthy(a)) else { return };
    let shown = field(&job, "displayTitles").cloned().unwrap_or(Value::Null);
    if ftruthy(&shown, "ko") && ftruthy(&shown, "en") {
        return;
    }
    let mut request = anime.as_object().cloned().unwrap_or_default();
    let title = or(&[field(anime, "title"), field(&job, "title")]).cloned().unwrap_or(Value::Null);
    request.insert("title".into(), title);
    let found = crate::ipc::meta::display::resolve(app, &request).await;
    if truthy(&found) && (ftruthy(&found, "ko") || ftruthy(&found, "en")) {
        let titles = json!({ "ko": field(&found, "ko").filter(|v| truthy(v)).cloned().unwrap_or(json!("")), "en": field(&found, "en").filter(|v| truthy(v)).cloned().unwrap_or(json!("")) });
        manager.update(app, id, true, |job| {
            job.insert("displayTitles".into(), titles);
        });
    }
}

/// OP/ED times for offline playback: AniSkip first, then background audio-fingerprint analysis when AniSkip has no data.
pub async fn skips(app: &Arc<App>, id: &str) {
    let manager = manager(app);
    let Some(job) = manager.job(id) else { return };
    let segments = Value::Array(crate::ipc::play::download_skips(app, &job).await);
    manager.update(app, id, false, |job| {
        job.insert("skipChecked".into(), json!(true));
    });
    if segments.as_array().is_some_and(|s| !s.is_empty()) {
        manager.update(app, id, true, |job| {
            job.insert("skipSegments".into(), segments);
            job.insert("updated".into(), json!(now_ms()));
        });
        return;
    }
    manager.save(app);
    let enabled = field(&job, "opedAnalysis") != Some(&json!(false));
    let special = field(&job, "episode").and_then(|e| e.get("special")).is_some_and(truthy);
    if enabled && !special && app.bridge.present() {
        let task_app = app.clone();
        let task_job = job;
        tokio::spawn(async move {
            crate::ipc::oped::analyze_offline_job(&task_app, &task_job, 0.0, false).await;
        });
    }
}

/// The site's subtitle tracks (and the other sites') kept with the episode, one translated, after its download.
pub fn queue_tracks(app: &Arc<App>, id: &str, stream: Value) {
    let (task_app, id) = (app.clone(), id.to_string());
    manager(app).queue_track_work(Box::pin(async move {
        let own: Vec<Value> = field(&stream, "subtitleTracks").and_then(Value::as_array).cloned().unwrap_or_default();
        let Some(tracks) = with_other_site_tracks(&task_app, &id, own).await else { return };
        if !tracks.is_empty() {
            let mut stream = stream.as_object().cloned().unwrap_or_default();
            stream.insert("subtitleTracks".into(), Value::Array(tracks));
            attach_tracks(&task_app, &id, &Value::Object(stream)).await;
        }
    }));
}

/// Every site's episode also keeps the other sites' tracks of it: all of them when the site has none, else the Korean
/// ones (not when 다른 사이트 자막 트랙도 찾기 was off as the episode was queued).
async fn with_other_site_tracks(app: &Arc<App>, id: &str, own: Vec<Value>) -> Option<Vec<Value>> {
    let job = manager(app).job(id)?;
    if field(&job, "otherSiteTracks") == Some(&json!(false)) {
        return Some(own);
    }
    let anime = field(&job, "anime").and_then(Value::as_object).cloned().unwrap_or_default();
    let episode = field(&job, "episode").and_then(Value::as_object).cloned().unwrap_or_default();
    let found = crate::ipc::subfind::tracks::all_other_site_tracks_for(app, &anime, &episode).await;
    Some(if own.is_empty() { found } else { own.into_iter().chain(found.into_iter().filter(is_korean_track)).collect() })
}

async fn attach_tracks(app: &Arc<App>, id: &str, stream: &Value) {
    let manager = manager(app);
    let Some(job) = manager.job(id) else { return };
    let file_path = ftext(&job, "filePath");
    if !exists_str(&file_path) {
        return;
    }
    let dir = track_dir(&file_path);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let tracks: Vec<Value> = field(stream, "subtitleTracks").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut saved: Vec<Value> = Vec::new();
    for (index, track) in tracks.iter().enumerate() {
        let file = match field(track, "path").and_then(Value::as_str).filter(|p| exists_str(p)) {
            Some(path) => json!({ "path": path, "assPath": field(track, "assPath").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null) }),
            None => {
                let referer = or(&[field(track, "referer"), field(stream, "referer")]).cloned().unwrap_or(Value::Null);
                let url = js_string(field(track, "url"));
                let referer = referer.as_str().unwrap_or("").to_string();
                let save = async {
                    let file = crate::ipc::subfile::save_remote(app, &url, &crate::ipc::play::track_options(app, &url, &referer)).await?;
                    Ok::<_, String>(Value::Object(crate::ipc::subfile::result(app, &file)))
                };
                match save.await {
                    Ok(file) => file,
                    Err(_) => continue,
                }
            }
        };
        let label = field(track, "label").filter(|v| truthy(v)).map(|v| js_string(Some(v)));
        let name = format!("{:02}_{}", index + 1, safe_name(label.as_deref().unwrap_or("track")));
        if !manager.has(id) {
            return;
        }
        let source = ftext(&file, "path");
        let mut entry = serde_json::Map::new();
        entry.insert("label".into(), field(track, "label").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!(format!("트랙 {}", index + 1))));
        entry.insert("format".into(), field(track, "format").filter(|v| truthy(v)).cloned().unwrap_or(json!("vtt")));
        entry.insert("language".into(), field(track, "language").filter(|v| truthy(v)).cloned().unwrap_or(json!("")));
        if let Some(url) = field(track, "url") {
            entry.insert("url".into(), url.clone());
        }
        let path = join(&dir, &format!("{name}{}", extname(&source)));
        entry.insert("path".into(), json!(path));
        if ftruthy(track, "crossSite") {
            entry.insert("crossSite".into(), json!(true));
            entry.insert("origin".into(), field(track, "origin").filter(|v| truthy(v)).cloned().unwrap_or(json!("")));
        }
        if std::fs::copy(&source, &path).is_err() {
            continue;
        }
        if let Some(ass) = field(&file, "assPath").and_then(Value::as_str).filter(|p| exists_str(p)) {
            let out = join(&dir, &format!("{name}{}", extname(ass)));
            entry.insert("assPath".into(), json!(out));
            if std::fs::copy(ass, &out).is_err() {
                continue;
            }
        }
        saved.push(Value::Object(entry));
    }
    if saved.is_empty() || !manager.has(id) {
        return;
    }
    manager.update(app, id, true, |job| {
        job.insert("subtitleTracks".into(), Value::Array(saved.clone()));
        job.insert("updated".into(), json!(now_ms()));
    });
    // No translation beside Korean subtitles (Korean in the video included). Otherwise as in the player: the site's
    // Japanese, Jimaku, another site's Japanese, the site's English, another site's English.
    let Some(job) = manager.job(id) else { return };
    if ftruthy(&job, "koreanSubtitle") || ftruthy(&job, "burnedKorean") {
        return;
    }
    let own: Vec<usize> = (0..saved.len()).filter(|&i| !ftruthy(&saved[i], "crossSite")).collect();
    let other: Vec<usize> = (0..saved.len()).filter(|&i| ftruthy(&saved[i], "crossSite")).collect();
    let best = |indexes: &[usize], language: &str| {
        let picked: Vec<Value> = indexes.iter().map(|&i| saved[i].clone()).collect();
        best_track(&picked, language).map(|i| indexes[i])
    };
    let japanese = best(&own, "ja");
    let jimaku_translates = || async { crate::ipc::translate::run::jimaku_translation(app).is_some() };
    if japanese.is_none() && ftruthy(&job, "jimakuFound") && jimaku_translates().await {
        return;
    }
    let site_own: Vec<Value> = tracks.iter().filter(|t| !ftruthy(t, "crossSite")).cloned().collect();
    if japanese.is_none() && !ftruthy(&job, "jimakuFound") && best_track(&site_own, "ja").is_some() {
        jimaku(app, id, stream, !ftruthy(&job, "subtitlePath")).await;
        if manager.job(id).is_some_and(|job| ftruthy(&job, "jimakuFound")) && jimaku_translates().await {
            return;
        }
    }
    let Some(index) = japanese.or_else(|| best(&other, "ja")).or_else(|| best(&own, "en")).or_else(|| best(&other, "en")) else { return };
    let track = saved[index].clone();
    let job = manager.job(id).unwrap_or(job);
    let shown = field(&job, "displayTitles").cloned().unwrap_or(Value::Null);
    let title = or(&[field(&shown, "ko"), field(&job, "title")]).cloned().unwrap_or(Value::Null);
    manager.update(app, id, true, |job| {
        job.insert("stage".into(), json!("translate"));
        job.insert("translateProgress".into(), field(&track, "label").cloned().unwrap_or(Value::Null));
    });
    let anime = field(&job, "anime").cloned().unwrap_or(Value::Null);
    let file = crate::ipc::text(field(&track, "path").unwrap_or(&Value::Null));
    let result = crate::ipc::translate::run::translate_track(app, &file, &crate::ipc::text(&title), &anime).await.unwrap_or(Value::Null);
    if truthy(&result) && manager.has(id) {
        let job = manager.job(id).unwrap_or(job);
        let file_path = ftext(&job, "filePath");
        let set_track = |key: &str, value: Value| {
            manager.update(app, id, false, |job| {
                if let Some(entry) = job.get_mut("subtitleTracks").and_then(Value::as_array_mut).and_then(|t| t.get_mut(index)).and_then(Value::as_object_mut) {
                    entry.insert(key.into(), value);
                }
            });
        };
        // Nothing Korean for the episode: the translation is its subtitle, beside the video ("<episode>.ko.vtt") as a
        // translated Jimaku file is, not only in the track folder. Beside a Korean one it is kept with the tracks.
        let copied = if !ftruthy(&job, "koreanSubtitle") && exists_str(&file_path) {
            let out = format!("{}.ko.vtt", stem(&file_path));
            let copied = std::fs::copy(ftext(&result, "path"), &out).is_ok();
            if copied {
                set_track("translatedPath", json!(out));
                let engine = field(&result, "engine").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or("AI".into());
                let label = format!("{engine} 번역 ({})", ftext(&track, "label"));
                manager.update(app, id, false, |job| use_translation(job, &out, Some(json!(label))));
            }
            copied
        } else {
            let path = ftext(&track, "path");
            let out = match path.rfind('.') {
                Some(i) if i + 1 < path.len() => format!("{}.ko.vtt", &path[..i]),
                _ => path.clone(),
            };
            set_track("translatedPath", json!(out));
            std::fs::copy(ftext(&result, "path"), &out).is_ok()
        };
        if copied {
            set_track("translatedFailed", field(&result, "failed").filter(|v| truthy(v)).cloned().unwrap_or(json!(0)));
            manager.save(app);
        }
    }
    manager.update(app, id, true, |job| {
        job.insert("stage".into(), json!(""));
        job.shift_remove("translateProgress");
        job.insert("updated".into(), json!(now_ms()));
    });
}

/// Episodes saved before a part was kept with downloads get one lookup each.
pub async fn backfill(app: &Arc<App>) {
    let manager = manager(app);
    {
        let mut inner = manager.inner.lock();
        if inner.backfilling {
            return;
        }
        inner.backfilling = true;
    }
    let completed = |filter: &dyn Fn(&Value) -> bool| -> Vec<String> {
        manager.all().into_iter().filter(|job| ftext(job, "status") == "completed" && filter(job)).map(|job| ftext(&job, "id")).collect()
    };
    for id in completed(&|job| !ftruthy(job, "subtitlePath") && !ftruthy(job, "subtitleChecked") && exists(field(job, "filePath"))) {
        if !manager.has(&id) {
            continue;
        }
        manager.update(app, &id, true, |job| {
            job.insert("stage".into(), json!("subtitle"));
        });
        subtitle(app, &id, &Value::Null).await;
        manager.update(app, &id, true, |job| {
            job.insert("stage".into(), json!(""));
            job.insert("updated".into(), json!(now_ms()));
        });
    }
    for id in completed(&|job| !ftruthy(job, "skipChecked") && exists(field(job, "filePath"))) {
        skips(app, &id).await;
    }
    for id in completed(&|job| {
        let shown = field(job, "displayTitles").cloned().unwrap_or(Value::Null);
        ftruthy(job, "anime") && !(ftruthy(&shown, "ko") && ftruthy(&shown, "en"))
    }) {
        titles(app, &id).await;
    }
    for id in completed(&|job| ftruthy(job, "image") && !ftruthy(job, "posterChecked") && exists(field(job, "filePath"))) {
        poster(app, &id).await;
    }
    manager.inner.lock().backfilling = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks() {
        let tracks = vec![
            json!({ "label": "Japanese (AI)", "language": "ja" }),
            json!({ "label": "Signs", "language": "ja" }),
            json!({ "label": "日本語 Full", "language": "" }),
            json!({ "label": "English", "language": "en", "crossSite": true }),
            json!({ "label": "English", "language": "eng" }),
        ];
        assert_eq!(best_track(&tracks, "ja"), Some(2));
        assert_eq!(best_track(&tracks, "en"), Some(4));
        assert!(is_korean_track(&json!({ "label": "한국어" })));
        assert!(is_korean_track(&json!({ "language": "ko-KR" })));
        assert!(!is_korean_track(&json!({ "language": "ja", "label": "Japanese" })));
    }
}
