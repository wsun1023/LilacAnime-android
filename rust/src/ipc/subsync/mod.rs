//! 자막 자동 싱크 (android-subtitle-sync.cjs + subtitle-sync.cjs, main.cjs' subtitle-sync:* and subtitle:prepare-sync):
//! a subtitle's lines aligned with a site's dialogue track, or with the speech Android's MediaCodec finds in the
//! episode's audio (SpeechDetector.kt), judged by the PC's rules, and a retimed copy written.

pub mod align;
pub mod audio;

use crate::ipc::{js_number, js_string, truthy, Answer};
use crate::server::App;
use align::{Cue, Move, Segment};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};

pub const CANCELED: &str = "취소했습니다.";

pub fn canceled() -> String {
    CANCELED.to_string()
}

/// The running sync's stop switch.
#[derive(Default)]
pub struct Abort {
    flag: AtomicBool,
    notify: tokio::sync::Notify,
}

impl Abort {
    pub fn abort(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
    pub fn is(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
    pub async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is() {
                return;
            }
            notified.await;
        }
    }
}

#[derive(Default)]
struct Queue {
    running: Option<Arc<Abort>>,
    waiting: VecDeque<(tokio::sync::oneshot::Sender<()>, bool)>,
}

#[derive(Default)]
pub struct State {
    queue: Mutex<Queue>,
}

fn state(app: &App) -> &State {
    &app.ipc.subsync
}

pub async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Option<Answer> {
    let request = args.first().filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
    Some(match channel {
        "subtitle-sync:run" => {
            let status = |message: &str, progress: Option<f64>| app.send("subtitle-sync:status", &json!({ "message": message, "progress": progress.map_or(Value::Null, crate::ipc::json_number) }));
            match sync(app, &request, &status).await {
                Err(error) if error == CANCELED => Ok(json!({ "canceled": true })),
                other => other.map(Value::Object),
            }
        }
        "subtitle-sync:prepare" => Ok(json!(true)),
        "subtitle-sync:cancel" => {
            cancel(app);
            Ok(json!(true))
        }
        "subtitle-sync:retime" => {
            let segments = request.get("segments").and_then(Value::as_array).map(|list| list.iter().map(|s| Segment { from: js_number(s.get("from")), shift: js_number(s.get("shift")) }).collect::<Vec<_>>());
            let scale = js_number(request.get("scale"));
            let scale = if scale == 0.0 || scale.is_nan() { 1.0 } else { scale };
            let ass = request.get("assPath").filter(|v| truthy(v)).map(|v| js_string(Some(v)));
            let subtitle = request.get("subtitlePath").filter(|v| truthy(v)).map(|v| js_string(Some(v))).unwrap_or_default();
            retime(app, &subtitle, ass.as_deref(), js_number(request.get("offset")), scale, segments).map(Value::Object)
        }
        "subtitle:prepare-sync" => Ok(prepare_sync(app, &request).await),
        _ => return None,
    })
}

pub fn cancel(app: &App) {
    if let Some(abort) = &state(app).queue.lock().running {
        abort.abort();
    }
}

// --- Retimed copies ------------------------------------------------------------------------------------------------

fn managed_root(app: &App) -> PathBuf {
    app.config.user_data.join("subtitles")
}

/// A new name for a retimed copy: beside the file when it is the app's own, else under subtitles/synced.
fn synced_name(app: &App, file: &str) -> PathBuf {
    static OLD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.sync-[a-z0-9]+$").unwrap());
    let root = managed_root(app);
    let path = Path::new(file);
    let own = path.starts_with(&root) && path != root;
    let dir = if own { path.parent().map(Path::to_path_buf).unwrap_or_default() } else { root.join("synced") };
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let stem = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = stem.strip_suffix(&ext).unwrap_or(&stem).to_string();
    let base = OLD.replace(&stem, "").into_owned();
    let _ = std::fs::create_dir_all(&dir);
    dir.join(format!("{base}.sync-{}{ext}", radix36(crate::ipc::sites::now_ms() as u64)))
}

fn radix36(mut n: u64) -> String {
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(digits[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

/// The file's bytes kept: UTF-16 LE read as such, anything else byte for byte (the times are ASCII).
fn rewrite(source: &str, target: &Path, change: impl Fn(&str) -> String) -> Result<(), String> {
    let raw = std::fs::read(source).map_err(|e| e.to_string())?;
    let out: Vec<u8> = if raw.len() >= 2 && raw[0] == 0xff && raw[1] == 0xfe {
        let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        change(&String::from_utf16_lossy(&units)).encode_utf16().flat_map(u16::to_le_bytes).collect()
    } else {
        let text: String = raw.iter().map(|&b| b as char).collect();
        change(&text).chars().map(|c| c as u32 as u8).collect()
    };
    std::fs::write(target, out).map_err(|e| e.to_string())
}

/// A retimed copy of a subtitle (and its ASS): {path, url, assPath, assUrl}.
pub fn retime(app: &App, subtitle: &str, ass: Option<&str>, offset: f64, scale: f64, segments: Option<Vec<Segment>>) -> Result<Map<String, Value>, String> {
    if subtitle.is_empty() || !Path::new(subtitle).exists() || !offset.is_finite() || !(scale > 0.0) {
        return Err("자막 파일이 없습니다.".into());
    }
    let parts = segments.filter(|s| s.len() > 1 && s.iter().all(|p| p.from.is_finite() && p.shift.is_finite()));
    let how = Move::new(offset, scale, parts);
    let vtt = synced_name(app, subtitle);
    rewrite(subtitle, &vtt, |text| align::retime_vtt(text, &how))?;
    let mut out_ass = None;
    if let Some(ass) = ass.filter(|a| Path::new(a).exists()) {
        let target = synced_name(app, ass);
        rewrite(ass, &target, |text| align::retime_ass(text, &how))?;
        out_ass = Some(target.to_string_lossy().into_owned());
    }
    let vtt = vtt.to_string_lossy().into_owned();
    let mut result = Map::new();
    result.insert("url".into(), json!(crate::files::file_url(&vtt)));
    result.insert("path".into(), json!(vtt));
    result.insert("assPath".into(), out_ass.as_ref().map_or(Value::Null, |a| json!(a)));
    result.insert("assUrl".into(), out_ass.as_ref().map_or(Value::Null, |a| json!(crate::files::file_url(a))));
    // {path, url, assPath, assUrl}, in Node's order.
    let mut ordered = Map::new();
    for key in ["path", "url", "assPath", "assUrl"] {
        ordered.insert(key.into(), result.remove(key).unwrap());
    }
    Ok(ordered)
}

// --- The sync ------------------------------------------------------------------------------------------------------

/// The sync's turn: one at a time, the player's before the background ones.
struct Turn<'a> {
    app: &'a App,
    work: PathBuf,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut queue = state(self.app).queue.lock();
        queue.running = None;
        let next = queue.waiting.iter().position(|(_, background)| !background).or(if queue.waiting.is_empty() { None } else { Some(0) });
        if let Some(index) = next {
            if let Some((waker, _)) = queue.waiting.remove(index) {
                let _ = waker.send(());
            }
        }
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

#[derive(Clone)]
struct Candidate {
    kind: &'static str,
    offset: f64,
    scale: f64,
    segments: Option<Vec<Segment>>,
    score: f64,
    gain: Option<f64>,
}

impl Candidate {
    fn new(kind: &'static str, offset: f64, scale: f64, segments: Option<Vec<Segment>>) -> Self {
        Self { kind, offset, scale, segments, score: 0.0, gain: None }
    }
    fn how(&self) -> Move {
        Move::new(self.offset, self.scale, self.segments.clone())
    }
}

fn thousandths(x: f64) -> Value {
    crate::ipc::json_number(align::js_round(x * 1000.0) / 1000.0)
}

fn uncertain(message: &str) -> String {
    message.to_string()
}

fn path_text(value: Option<&Value>) -> Option<String> {
    value.filter(|v| truthy(v)).map(|v| js_string(Some(v)))
}

/// sync(): the best fit of a subtitle against the episode, and its retimed copy (or unchanged).
async fn sync(app: &Arc<App>, request: &Value, status: &(dyn Fn(&str, Option<f64>) + Sync)) -> Result<Map<String, Value>, String> {
    let subtitle = path_text(request.get("subtitlePath")).unwrap_or_default();
    if subtitle.is_empty() || !Path::new(&subtitle).exists() {
        return Err("자막 파일이 없습니다.".into());
    }
    let ass = path_text(request.get("assPath"));
    let video = request.get("videoUrl").map(|v| js_string(Some(v))).unwrap_or_default();
    let mut tracks: Vec<(String, Option<String>)> = request
        .get("references")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| path_text(t.get("path")).map(|p| (p, path_text(t.get("assPath")))))
        .collect();
    if let Some(path) = path_text(request.get("referencePath")) {
        tracks.push((path, path_text(request.get("referenceAssPath"))));
    }
    tracks.retain(|(p, _)| Path::new(p).exists());
    let mut spoken: Vec<(String, usize)> = tracks.iter().map(|(p, a)| align::spoken_vtt(p, a.as_deref())).map(|vtt| {
        let lines = align::vtt_cues(&vtt).len();
        (vtt, lines)
    }).collect();
    spoken.sort_by_key(|a| std::cmp::Reverse(a.1));
    let best = spoken.into_iter().next();
    let by_track = best.as_ref().is_some_and(|b| b.1 >= 20);
    static PLAYABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(https?|file):").unwrap());
    if !by_track && !PLAYABLE.is_match(&video) {
        return Err("이 영상은 자동 싱크를 쓸 수 없습니다.".into());
    }
    let background = request.get("background").is_some_and(truthy);
    let abort = Arc::new(Abort::default());
    loop {
        let wait = {
            let mut queue = state(app).queue.lock();
            if queue.running.is_none() {
                queue.running = Some(abort.clone());
                None
            } else {
                let (tx, rx) = tokio::sync::oneshot::channel();
                queue.waiting.push_back((tx, background));
                Some(rx)
            }
        };
        match wait {
            None => break,
            Some(rx) => {
                let _ = rx.await;
            }
        }
    }
    let root = app.config.temp.clone().unwrap_or_else(|| app.config.user_data.join("tmp")).join("subtitle-sync");
    let _ = std::fs::create_dir_all(&root);
    let work = root.join(format!("run-{}", crate::ipc::subfile::random_tag()));
    let _ = std::fs::create_dir_all(&work);
    let _turn = Turn { app, work: work.clone() };
    let stopped = || if abort.is() { Err(canceled()) } else { Ok(()) };
    let timing = path_text(request.get("timingPath")).filter(|t| Path::new(t).exists());
    let cues = align::vtt_cues(&match &timing {
        Some(t) => align::spoken_vtt(t, None),
        None => align::spoken_vtt(&subtitle, ass.as_deref()),
    });
    if cues.len() < 5 {
        return Err("자막에 대사가 너무 적어 싱크를 맞출 수 없습니다.".into());
    }
    let all_cues = align::vtt_cues(&String::from_utf8_lossy(&std::fs::read(&subtitle).unwrap_or_default()));
    let duration = js_number(request.get("duration"));
    let duration = if duration.is_nan() { 0.0 } else { duration };
    let headers = request.get("headers").and_then(Value::as_object).cloned().unwrap_or_default();
    let (speech, probs): (Vec<Cue>, Option<align::ProbCurve>) = if by_track {
        status("사이트 자막 트랙에 맞추는 중", None);
        (align::merged(&align::vtt_cues(&best.as_ref().unwrap().0)), None)
    } else {
        if let Some((fast_offset, fast_score, fast_none)) = audio::fast_hls_probe(app, &video, &headers, &cues, &work, status, &abort).await? {
            let summary = json!({
                "none": thousandths(fast_none),
                "chosen": thousandths(fast_score),
                "tried": [{ "kind": "fast-sample", "offset": crate::ipc::json_number(fast_offset), "scale": 1, "segments": Value::Null, "score": thousandths(fast_score) }],
            });
            if fast_score < fast_none + 0.03 || fast_offset.abs() <= 0.05 {
                let mut out = Map::new();
                out.insert("offset".into(), json!(0));
                out.insert("scale".into(), json!(1));
                out.insert("segments".into(), Value::Null);
                out.insert("method".into(), json!("audio"));
                out.insert("scores".into(), summary);
                out.insert("unchanged".into(), json!(true));
                return Ok(out);
            }
            let mut result = Map::new();
            result.insert("offset".into(), crate::ipc::json_number(fast_offset));
            result.insert("scale".into(), json!(1));
            result.insert("segments".into(), Value::Null);
            result.insert("method".into(), json!("audio"));
            result.insert("scores".into(), summary);
            let files = retime(app, &subtitle, ass.as_deref(), fast_offset, 1.0, None)?;
            result.extend(files);
            return Ok(result);
        }
        let data = audio::speech_of(app, &video, &headers, duration, &work, status, &abort).await?;
        (data.intervals, data.probs)
    };
    stopped()?;
    if speech.len() < 10 {
        return Err(uncertain("영상에서 대사를 충분히 찾지 못해 그대로 뒀어요."));
    }
    let length = speech.iter().map(|s| s.1).chain(cues.iter().map(|c| c.1)).fold(duration, f64::max).ceil() + 30.0;
    status(&format!("{}에 맞추는 중", if by_track { "사이트 자막 트랙" } else { "음성" }), Some(0.9));
    tokio::task::yield_now().await;

    // The heavy part runs off the async threads.
    let chapters: Vec<Value> = request.get("chapters").and_then(Value::as_array).cloned().unwrap_or_default();
    let reference_starts: Option<Vec<f64>> = by_track.then(|| {
        let mut starts: Vec<f64> = align::vtt_cues(&best.as_ref().unwrap().0).iter().map(|c| c.0).collect();
        starts.sort_by(|a, b| a.partial_cmp(b).unwrap());
        starts.dedup();
        starts
    });
    let abort_flag = abort.clone();
    let judged = tokio::task::spawn_blocking(move || judge(&cues, &all_cues, &speech, probs.as_ref(), length, by_track, &chapters, reference_starts.as_deref(), &abort_flag))
        .await
        .map_err(|e| e.to_string())??;
    let (none, ranked, chosen) = judged;
    let method = if by_track { "track" } else { "audio" };
    let (floor, margin) = if by_track { (0.6, 0.03) } else { (0.3, 0.03) };
    let summary = json!({
        "none": thousandths(none.score),
        "chosen": chosen.as_ref().map_or(Value::Null, |c| thousandths(c.score)),
        "tried": std::iter::once(&none).chain(ranked.iter()).map(|c| {
            let mut item = json!({ "kind": c.kind, "offset": crate::ipc::json_number(c.offset), "scale": crate::ipc::json_number(c.scale), "segments": align::segments_json(&c.segments), "score": thousandths(c.score) });
            if let Some(gain) = c.gain { item["gain"] = thousandths(gain); }
            item
        }).collect::<Vec<_>>(),
    });
    let unchanged = || {
        let mut out = Map::new();
        out.insert("offset".into(), json!(0));
        out.insert("scale".into(), json!(1));
        out.insert("segments".into(), Value::Null);
        out.insert("method".into(), json!(method));
        out.insert("scores".into(), summary.clone());
        out.insert("unchanged".into(), json!(true));
        out
    };
    let Some(chosen) = chosen.filter(|c| c.score >= floor) else {
        if none.score >= floor {
            return Ok(unchanged());
        }
        return Err(uncertain("이 자막이 영상과 맞는 위치를 찾지 못해 그대로 뒀어요 (다른 판본이나 다른 회차의 자막일 수 있어요)."));
    };
    if chosen.score < none.score + margin {
        return Ok(unchanged());
    }
    let segments: Option<Vec<Segment>> = chosen.segments.as_ref().map(|list| list.iter().map(|s| Segment { from: align::cents(s.from), shift: s.shift }).collect());
    // The offset most lines take (for the record).
    let mut count: indexmap::IndexMap<u64, (f64, usize)> = indexmap::IndexMap::new();
    for &(start, _) in &cues_for_count(&subtitle, &timing, ass.as_deref()) {
        let shift = segments.as_ref().map_or(chosen.offset, |s| align::shift_at(s, start));
        count.entry(shift.to_bits()).or_insert((shift, 0)).1 += 1;
    }
    let offset = if segments.is_some() {
        let mut list: Vec<(f64, usize)> = count.values().copied().collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.1));
        list.first().map_or(chosen.offset, |x| x.0)
    } else {
        chosen.offset
    };
    let scale = if segments.is_some() { 1.0 } else { chosen.scale };
    let mut result = Map::new();
    result.insert("offset".into(), crate::ipc::json_number(offset));
    result.insert("scale".into(), crate::ipc::json_number(scale));
    result.insert("segments".into(), align::segments_json(&segments));
    result.insert("method".into(), json!(method));
    result.insert("scores".into(), summary);
    let files = retime(app, &subtitle, ass.as_deref(), offset, scale, segments)?;
    result.extend(files);
    Ok(result)
}

/// The dialogue cues again (cheap), for counting the shifts after the judging thread took its own.
fn cues_for_count(subtitle: &str, timing: &Option<String>, ass: Option<&str>) -> Vec<Cue> {
    align::vtt_cues(&match timing {
        Some(t) => align::spoken_vtt(t, None),
        None => align::spoken_vtt(subtitle, ass),
    })
}

type Judged = (Candidate, Vec<Candidate>, Option<Candidate>);

/// The candidates (none, shifts, frame rates, aligned parts, two parts), scored and ranked, and the one chosen.
#[allow(clippy::too_many_arguments)]
fn judge(cues: &[Cue], all_cues: &[Cue], speech: &[Cue], probs: Option<&align::ProbCurve>, length: f64, by_track: bool, chapters: &[Value], starts: Option<&[f64]>, abort: &Abort) -> Result<Judged, String> {
    let stopped = || if abort.is() { Err(canceled()) } else { Ok(()) };
    let mut candidates = vec![Candidate::new("none", 0.0, 1.0, None)];
    let mut reaches: Vec<f64> = Vec::new();
    for reach in [60.0, 300.0, length] {
        if reach <= length && !reaches.contains(&reach) {
            reaches.push(reach);
        }
    }
    for (index, lines) in [cues, all_cues].into_iter().enumerate() {
        if lines.len() < 5 {
            continue;
        }
        let correlation = align::correlate_with_probs(lines, speech, probs, length, 1.0);
        let list = if index == 0 { reaches.clone() } else { vec![300f64.min(length)] };
        for reach in list {
            if let Some(found) = align::best_offset(&correlation, reach) {
                candidates.push(Candidate::new("shift", align::refine(cues, speech, found, 1.0), 1.0, None));
            }
        }
        stopped()?;
    }
    let best_plain_shift = candidates[1..].iter().map(|c| align::fit_score(cues, speech, &c.how())).fold(0.0_f64, f64::max);
    if by_track || best_plain_shift < 0.55 {
        for scale in [25.0 / 23.976, 23.976 / 25.0] {
            if let Some(found) = align::best_offset(&align::correlate_with_probs(cues, speech, probs, length, scale), 150f64.min(length)) {
                candidates.push(Candidate::new("frame-rate", align::refine(cues, speech, found, scale), scale, None));
            }
            stopped()?;
        }
    }
    let edges = if by_track { None } else { Some(chapters) };
    for parts in align::aligned_parts(cues, speech, 300f64.min(length)) {
        if parts.len() == 1 {
            candidates.push(Candidate::new("aligned", parts[0].shift, 1.0, None));
            continue;
        }
        let score = |option: &[Segment]| align::fit_score(cues, speech, &Move::new(0.0, 1.0, Some(option.to_vec())));
        match align::kept_segments(&parts, cues, edges, &score) {
            Some(kept) if kept.len() > 1 => candidates.push(Candidate::new("aligned", kept[0].shift, 1.0, Some(kept))),
            Some(kept) if kept.len() == 1 => candidates.push(Candidate::new("aligned", kept[0].shift, 1.0, None)),
            _ => {}
        }
    }
    stopped()?;
    let mut shifts: Vec<f64> = Vec::new();
    for c in candidates.iter().filter(|c| c.segments.is_none() && c.scale == 1.0) {
        if !shifts.contains(&c.offset) {
            shifts.push(c.offset);
        }
    }
    for &a in &shifts {
        for &b in &shifts {
            if a == b {
                continue;
            }
            if let Some(parts) = align::two_parts(cues, speech, a, b) {
                if let Some(kept) = align::kept_segments(&parts, cues, edges, &|_| 0.0).filter(|k| k.len() > 1) {
                    candidates.push(Candidate::new("two-part", b, 1.0, Some(kept)));
                }
            }
        }
    }
    for candidate in &mut candidates {
        candidate.score = align::fit_score(cues, speech, &candidate.how());
    }
    let none = candidates[0].clone();
    let mut ranked: Vec<Candidate> = candidates[1..].to_vec();
    ranked.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    let single = ranked.iter().find(|c| c.segments.is_none() && (by_track || c.kind != "frame-rate")).cloned();
    if let Some(single) = &single {
        let one = single.how();
        for candidate in ranked.iter_mut().filter(|c| c.segments.is_some()) {
            let how = candidate.how();
            let segments = candidate.segments.clone().unwrap();
            let gains: Vec<f64> = segments
                .iter()
                .enumerate()
                .filter_map(|(i, part)| {
                    let lines: Vec<Cue> = cues.iter().copied().filter(|&(start, _)| start >= (if i > 0 { part.from } else { f64::NEG_INFINITY }) && (i + 1 >= segments.len() || start < segments[i + 1].from)).collect();
                    if lines.is_empty() || lines.iter().all(|&(start, _)| (how.at(start, start) - one.at(start, start)).abs() <= 0.3) {
                        return None;
                    }
                    let overlap = align::fit_score(&lines, speech, &how) - align::fit_score(&lines, speech, &one);
                    Some(match starts {
                        Some(starts) => overlap.min(align::start_score(&lines, starts, &how) - align::start_score(&lines, starts, &one)),
                        None => overlap,
                    })
                })
                .collect();
            candidate.gain = Some(if gains.is_empty() { 0.0 } else { gains.iter().copied().fold(f64::INFINITY, f64::min) });
        }
    }
    let split = if !by_track && chapters.is_empty() { 0.08 } else { 0.06 };
    let plain_score = single.as_ref().map_or(0.0, |s| s.score);
    let chosen = ranked
        .iter()
        .find(|c| {
            if c.segments.is_some() {
                c.gain.is_some_and(|g| g >= split)
            } else if !by_track && c.kind == "frame-rate" {
                c.score >= plain_score + 0.05
            } else {
                true
            }
        })
        .cloned();
    // The record lists the candidates in the order they were tried.
    let mut tried = candidates[1..].to_vec();
    for c in &mut tried {
        if let Some(r) = ranked.iter().find(|r| r.kind == c.kind && r.offset == c.offset && r.scale == c.scale && r.segments == c.segments) {
            c.gain = r.gain;
        }
    }
    Ok((none, tried, chosen))
}

// --- 다음 화 자막 미리 싱크 ------------------------------------------------------------------------------------------

/// subtitle:prepare-sync: a subtitle made ready for another episode, synced with that episode's site tracks and kept for
/// it ("<label> (<name>) · 자동 싱크"); null when there is no track or the sync finds nothing better.
async fn prepare_sync(app: &Arc<App>, request: &Value) -> Value {
    static SKIP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)signs|songs|s&s|forced|dubtitle|\(ai\)|\bai\b|commentary").unwrap());
    static FULL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)full|dialog").unwrap());
    let text = |v: Option<&Value>| v.filter(|x| truthy(x)).map(|x| js_string(Some(x))).unwrap_or_default();
    let mut usable: Vec<&Value> = request
        .get("tracks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|t| !t.get("crossSite").is_some_and(truthy) && !SKIP.is_match(&format!("{} {}", text(t.get("label")), text(t.get("language")))))
        .collect();
    usable.sort_by_key(|t| std::cmp::Reverse(FULL.is_match(&js_string(t.get("label"))) as u8));
    usable.truncate(4);
    let referer = request.get("referer").cloned();
    let mut references = Vec::new();
    for track in usable {
        if let Ok(saved) = crate::ipc::play::remote_subtitle(app, &js_string(track.get("url")), referer.as_ref()).await {
            if saved.get("path").is_some_and(truthy) {
                references.push(json!({ "path": saved["path"], "assPath": saved.get("assPath").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null) }));
            }
        }
    }
    let file = text(request.get("file"));
    if references.is_empty() || file.is_empty() || !Path::new(&file).exists() {
        return Value::Null;
    }
    let from = request.get("from").filter(|v| truthy(v)).cloned();
    let sync_request = json!({ "subtitlePath": file, "assPath": request.get("assPath").cloned().unwrap_or(Value::Null), "timingPath": from.clone().unwrap_or(Value::Null), "references": references, "background": true });
    let Ok(synced) = sync(app, &sync_request, &|_, _| {}).await else { return Value::Null };
    if synced.get("method").and_then(Value::as_str) != Some("track") || synced.get("unchanged").is_some_and(truthy) || !synced.get("path").is_some_and(truthy) {
        return Value::Null;
    }
    let item = request.get("item").cloned().unwrap_or(Value::Null);
    let id = ["url", "token", "id", "number"].iter().find_map(|k| item.get(*k).filter(|v| truthy(v))).map(|v| js_string(Some(v))).unwrap_or_default();
    let key = crate::ipc::sites::enc(&id);
    let name = text(request.get("name"));
    let label = js_string(request.get("label"));
    let mut entry = Map::new();
    entry.insert("source".into(), request.get("source").cloned().unwrap_or(Value::Null));
    entry.insert("label".into(), json!(format!("{} · 자동 싱크", if name.is_empty() { label } else { format!("{label} ({name})") })));
    entry.insert("path".into(), synced["path"].clone());
    entry.insert("assPath".into(), synced.get("assPath").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null));
    entry.insert("fonts".into(), request.get("fonts").filter(|f| f.is_array()).cloned().unwrap_or(json!([])));
    if let Some(from) = from {
        entry.insert("from".into(), from);
        entry.insert("fromName".into(), json!(name));
    }
    crate::ipc::subtitles::save(app, &key, Some(&Value::Object(entry))).unwrap_or(Value::Null)
}
