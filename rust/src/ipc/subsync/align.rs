//! The aligner of 자막 자동 싱크 (subtitle-sync.cjs' shared parts and android-subtitle-sync.cjs' FFT): a subtitle's
//! dialogue lines against a reference (a site's dialogue track, or the speech found in the audio), as one shift, a
//! shift and another frame rate, or shifts along the episode; and the retimed copies.

use crate::ipc::js_number;
use regex::{Captures, Regex};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

/// Math.round: halves up.
pub fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Math.round(x * 100) / 100
pub fn cents(x: f64) -> f64 {
    js_round(x * 100.0) / 100.0
}

/// "00:01:02,345" → 62.345 (each part as Number()).
pub fn seconds(stamp: &str) -> f64 {
    let text = stamp.trim().replacen(',', ".", 1);
    text.split(':').fold(0.0, |sum, part| sum * 60.0 + js_number(Some(&Value::String(part.to_string()))))
}

pub fn vtt_stamp(value: f64) -> String {
    let ms = js_round(value * 1000.0).max(0.0) as i64;
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

pub fn ass_stamp(value: f64) -> String {
    let cs = js_round(value * 100.0).max(0.0) as i64;
    format!("{}:{:02}:{:02}.{:02}", cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100)
}

pub type Cue = (f64, f64);

/// The cues' [start, end] of a VTT, in seconds.
pub fn vtt_cues(text: &str) -> Vec<Cue> {
    static CUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^\s*((?:\d+:)?\d{1,2}:\d{2}[.,]\d{1,3})\s*-->\s*((?:\d+:)?\d{1,2}:\d{2}[.,]\d{1,3})").unwrap());
    CUE.captures_iter(text).map(|c| (seconds(&c[1]), seconds(&c[2]))).filter(|(s, e)| e > s).collect()
}

// --- Captions (subtitle-translator.cjs dropCaptions) ---------------------------------------------------------------

fn caption_label(inside: &str) -> bool {
    static END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[。、！？!?…]").unwrap());
    static PICTURE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\p{Han}\p{Katakana}ー・々\s]+$").unwrap());
    static SOUND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:音|声|息|笑い|笑|泣き|悲鳴|咳|咳払い|拍手|歓声|鼻歌|舌打ち|いびき|あくび|くしゃみ|うめき|叫び|ノック|チャイム|ベル|着信|振動|鳴る|鳴く|音楽|BGM)$").unwrap());
    static JAPANESE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{Hiragana}\p{Han}\p{Katakana}]").unwrap());
    let value = inside.trim();
    if value.is_empty() || END.is_match(value) {
        return false;
    }
    if PICTURE.is_match(value) || SOUND.is_match(value) {
        return true;
    }
    !JAPANESE.is_match(value) && value.split_whitespace().count() <= 3
}

/// A line's words without sound captions and speaker labels; '' when nothing spoken is left.
pub fn drop_captions(text: &str) -> String {
    static SPEAKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[（(［\[]([^（）()［］\[\]\n]{1,12})[）)］\]]\s*").unwrap());
    static END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[。、！？!?…]").unwrap());
    static LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[（(［\[]([^（）()［］\[\]\n]{1,20})[）)］\]]").unwrap());
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\p{Han}\p{Katakana}ー・々]{1,10}[：:]\s*").unwrap());
    static LATIN_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Z][A-Z0-9 .'-]{0,20}:\s+").unwrap());
    static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s、。，,.!！?？…‥~～〜・-]+").unwrap());
    static LONG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ーっッ]").unwrap());
    static VOCAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:[あぁアァ]+|[うぅウゥ]+|[くク]+|[ぐグ]+|[んン]+|[ひヒ]+|[へヘ]+|[ほホ]+|[ふフ]+|[はハ][あぁアァ]*|(?:[あぁアァ]?[はハ])+|(?:[うぅウゥ]?[ふフ])+|(?:[えぇエェ]?[へヘ])+|(?:[いぃイィ]?[ひヒ])+|a+h*|o+h+|u+g*h+|h+m+|m+|(?:h[aeio]){2,}|gr+|a+r+g+h+|o+w+)$").unwrap()
    });
    static LETTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{L}").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s{2,}").unwrap());
    text.split('\n')
        .map(|line| {
            let mut value = line.trim().to_string();
            // A short label before the words is the speaker's (it must be followed by something).
            if let Some(c) = SPEAKER.captures(&value) {
                let whole = c.get(0).unwrap();
                if whole.end() < value.len() && !END.is_match(&c[1]) {
                    value = value[whole.end()..].to_string();
                }
            }
            value = LABEL.replace_all(&value, |c: &Captures| if caption_label(&c[1]) { " ".to_string() } else { c[0].to_string() }).trim().to_string();
            value = NAME.replace(&value, "").into_owned();
            value = LATIN_NAME.replace(&value, "").trim().to_string();
            let words: Vec<String> = SPLIT.split(&value).map(|w| LONG.replace_all(w, "").into_owned()).filter(|w| !w.is_empty()).collect();
            if (!words.is_empty() && words.iter().all(|w| VOCAL.is_match(w))) || !LETTER.is_match(&value) {
                String::new()
            } else {
                SPACES.replace_all(&value, " ").into_owned()
            }
        })
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The cues to match with: dialogue only (sound captions, lyrics, signs at the top left out, unless that leaves fewer
/// than 20 or under a third).
pub fn dialogue_vtt(text: &str) -> String {
    static BLOCKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{2,}").unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    static ASS_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\\[^}]*\}").unwrap());
    static TOP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\\an[789]\}").unwrap());
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace('\r', "");
    let mut cues = Vec::new();
    for block in BLOCKS.split(&text) {
        let lines: Vec<&str> = block.split('\n').collect();
        let Some(at) = lines.iter().position(|l| l.contains("-->")) else { continue };
        let body = lines[at + 1..].join("\n");
        let plain = ASS_TAG.replace_all(&TAG.replace_all(&body, ""), "").into_owned();
        let dialogue = !TOP.is_match(&body) && !plain.contains(['♪', '♫']) && !drop_captions(&plain).is_empty();
        cues.push((lines[at].to_string(), body, dialogue));
    }
    let dialogue = cues.iter().filter(|c| c.2).count();
    let use_dialogue = dialogue >= 20 && dialogue as f64 >= cues.len() as f64 / 3.0;
    let out: Vec<String> = cues.iter().filter(|c| !use_dialogue || c.2).map(|c| format!("{}\n{}\n", c.0, if c.1.is_empty() { "x" } else { &c.1 })).collect();
    format!("WEBVTT\n\n{}", out.join("\n"))
}

struct Row {
    style: String,
    start: f64,
    end: f64,
    text: String,
    words: String,
}

static PLACED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\(pos|move|an[789]|p[1-9]|i?clip|org|k[fo]?\d|K\d)").unwrap());

fn ass_lines(text: &str) -> Vec<Row> {
    static EVENTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\[events\]").unwrap());
    static FORMAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^format:").unwrap());
    static DIALOGUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^dialogue:").unwrap());
    static CENTI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":(\d+)$").unwrap());
    static BRACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\}").unwrap());
    static BREAK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\[Nn]").unwrap());
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (mut fields, mut events, mut rows): (Option<Vec<String>>, bool, Vec<Row>) = (None, false, Vec::new());
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if EVENTS.is_match(line) {
            events = true;
            continue;
        }
        if line.starts_with('[') {
            events = false;
            continue;
        }
        if !events {
            continue;
        }
        if FORMAT.is_match(line) {
            fields = Some(line[line.find(':').unwrap() + 1..].split(',').map(|f| f.trim().to_lowercase()).collect());
            continue;
        }
        let Some(fields) = fields.as_ref().filter(|_| DIALOGUE.is_match(line)) else { continue };
        let parts: Vec<&str> = line[line.find(':').unwrap() + 1..].split(',').collect();
        let mut row: HashMap<&str, String> = HashMap::new();
        for (i, field) in fields.iter().enumerate() {
            let value = if i == fields.len() - 1 { parts.get(i..).map(|p| p.join(",")).unwrap_or_default() } else { parts.get(i).unwrap_or(&"").trim().to_string() };
            row.insert(field.as_str(), value);
        }
        let get = |k: &str| row.get(k).cloned().unwrap_or_default();
        let start = seconds(&CENTI.replace(&get("start"), ".$1"));
        let end = seconds(&CENTI.replace(&get("end"), ".$1"));
        let full = get("text");
        let words = BREAK.replace_all(&BRACES.replace_all(&full, ""), " ").replace("\\h", " ").trim().to_string();
        if end > start {
            rows.push(Row { style: get("style"), start, end, text: full, words });
        }
    }
    rows
}

fn speech_styles(rows: &[Row]) -> HashSet<String> {
    static NOT_SPEECH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(^|[^a-z])(op|ed)([^a-z]|$)|opening|ending|sign|song|karaoke|kara([^a-z]|$)|lyric|title|insert|logo|eyecatch|preview|note|kfx").unwrap());
    let mut styles: indexmap::IndexMap<&str, (usize, usize, f64, f64)> = indexmap::IndexMap::new();
    for row in rows {
        let s = styles.entry(row.style.as_str()).or_insert((0, 0, f64::INFINITY, f64::NEG_INFINITY));
        s.0 += 1;
        if PLACED.is_match(&row.text) {
            s.1 += 1;
        }
        s.2 = s.2.min(row.start);
        s.3 = s.3.max(row.start);
    }
    let span = rows.iter().map(|r| r.start).fold(f64::NEG_INFINITY, f64::max) - rows.iter().map(|r| r.start).fold(f64::INFINITY, f64::min);
    let speech: HashSet<String> = styles
        .iter()
        .filter(|(name, s)| !NOT_SPEECH.is_match(name) && s.0 >= 5 && (s.1 as f64 / s.0 as f64) < 0.3 && s.3 - s.2 >= span / 3.0)
        .map(|(name, _)| name.to_string())
        .collect();
    if !speech.is_empty() {
        return speech;
    }
    let mut all: Vec<(&&str, &(usize, usize, f64, f64))> = styles.iter().collect();
    all.sort_by_key(|a| std::cmp::Reverse(a.1 .0 as i64 - a.1 .1 as i64));
    all.first().map(|(name, _)| [name.to_string()].into_iter().collect()).unwrap_or_default()
}

/// An ASS file's spoken lines as (start, end, words), each once.
pub fn ass_speech(text: &str) -> Vec<(f64, f64, String)> {
    let rows = ass_lines(text);
    if rows.is_empty() {
        return Vec::new();
    }
    let styles = speech_styles(&rows);
    let mut seen = HashSet::new();
    let mut cues = Vec::new();
    for row in rows {
        let key = format!("{}|{}|{}", row.start.to_bits(), row.end.to_bits(), row.words);
        if !styles.contains(&row.style) || PLACED.is_match(&row.text) || row.words.is_empty() || seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        cues.push((row.start, row.end, row.words));
    }
    cues.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    cues
}

pub fn ass_dialogue_vtt(text: &str) -> Option<String> {
    let cues = ass_speech(text);
    (cues.len() >= 20).then(|| format!("WEBVTT\n\n{}", cues.iter().map(|(s, e, w)| format!("{} --> {}\n{}\n", vtt_stamp(*s), vtt_stamp(*e), w)).collect::<Vec<_>>().join("\n")))
}

fn read_utf8(path: &Path) -> String {
    String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
}

/// The spoken lines of a subtitle: from the ASS beside it when there is one, else from the VTT.
pub fn spoken_vtt(vtt: &str, ass: Option<&str>) -> String {
    static VTT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.vtt$").unwrap());
    let ass = match ass.filter(|a| !a.is_empty() && Path::new(a).exists()) {
        Some(a) => a.to_string(),
        None => VTT.replace(vtt, ".ass").into_owned(),
    };
    if ass != vtt && Path::new(&ass).exists() {
        if let Some(found) = ass_dialogue_vtt(&read_utf8(Path::new(&ass))) {
            return found;
        }
    }
    dialogue_vtt(&read_utf8(Path::new(vtt)))
}

// --- Moving lines --------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Segment {
    pub from: f64,
    pub shift: f64,
}

pub fn shift_at(segments: &[Segment], time: f64) -> f64 {
    let mut shift = segments[0].shift;
    for segment in segments {
        if segment.from <= time + 1e-6 {
            shift = segment.shift;
        } else {
            break;
        }
    }
    shift
}

/// How a line moves: by segments (its start's), or time * scale + offset.
#[derive(Clone, Debug)]
pub struct Move {
    pub offset: f64,
    pub scale: f64,
    pub segments: Option<Vec<Segment>>,
}

impl Move {
    pub fn new(offset: f64, scale: f64, segments: Option<Vec<Segment>>) -> Self {
        Self { offset, scale, segments }
    }
    pub fn shift(offset: f64) -> Self {
        Self::new(offset, 1.0, None)
    }
    pub fn at(&self, time: f64, start: f64) -> f64 {
        match &self.segments {
            Some(segments) if segments.len() > 1 => time + shift_at(segments, start),
            _ => time * self.scale + self.offset,
        }
    }
}

pub fn retime_vtt(text: &str, how: &Move) -> String {
    static STAMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"((?:\d+:)?\d{1,2}:\d{2}[.,]\d{1,3})").unwrap());
    text.split('\n')
        .map(|line| {
            if !line.contains("-->") {
                return line.to_string();
            }
            let start = seconds(STAMP.find(line).map_or("0", |m| m.as_str()));
            STAMP.replace_all(line, |c: &Captures| vtt_stamp(how.at(seconds(&c[0]), start))).into_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn retime_ass(text: &str, how: &Move) -> String {
    static LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?im)^((?:Dialogue|Comment):\s*[^,\r\n]*,)(\d+:\d{2}:\d{2}[.:]\d{1,3}),(\d+:\d{2}:\d{2}[.:]\d{1,3})").unwrap());
    static CENTI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":(\d+)$").unwrap());
    let time = |value: &str| seconds(&CENTI.replace(value, ".$1"));
    LINE.replace_all(text, |c: &Captures| {
        let start = time(&c[2]);
        format!("{}{},{}", &c[1], ass_stamp(how.at(start, start)), ass_stamp(how.at(time(&c[3]), start)))
    })
    .into_owned()
}

/// Speech intervals, sorted and merged.
pub fn merged(intervals: &[Cue]) -> Vec<Cue> {
    let mut list: Vec<Cue> = intervals.iter().copied().filter(|(s, e)| e > s).collect();
    list.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut out: Vec<Cue> = Vec::new();
    for (start, end) in list {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

fn first_after(speech: &[Cue], from: f64) -> usize {
    let (mut low, mut high) = (0, speech.len());
    while low < high {
        let mid = (low + high) >> 1;
        if speech[mid].1 <= from {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    low
}

/// The seconds of speech within from..to.
pub fn speech_hit(speech: &[Cue], from: f64, to: f64) -> f64 {
    let mut hit = 0.0;
    let mut i = first_after(speech, from);
    while i < speech.len() && speech[i].0 < to {
        hit += (to.min(speech[i].1) - from.max(speech[i].0)).max(0.0);
        i += 1;
    }
    hit
}

/// The share of the lines' time that falls on speech, the lines moved as `how` says.
pub fn fit_score(cues: &[Cue], speech: &[Cue], how: &Move) -> f64 {
    let (mut total, mut hit) = (0.0, 0.0);
    for &(start, end) in cues {
        let (from, to) = (how.at(start, start), how.at(end, start));
        if to <= from {
            continue;
        }
        total += to - from;
        hit += speech_hit(speech, from, to);
    }
    if total != 0.0 {
        hit / total
    } else {
        0.0
    }
}

fn sorted(lines: &[Cue]) -> Vec<Cue> {
    let mut cues = lines.to_vec();
    cues.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    cues
}

/// Two parts from two shifts already found, split at the line where the fit is best; None when no split beats
/// either shift alone.
pub fn two_parts(lines: &[Cue], speech: &[Cue], a: f64, b: f64) -> Option<Vec<Segment>> {
    let cues = sorted(lines);
    let hits = |shift: f64| cues.iter().map(|&cue| fit_score(&[cue], speech, &Move::shift(shift)) * (cue.1 - cue.0)).collect::<Vec<f64>>();
    let (before, after) = (hits(a), hits(b));
    let (mut head, mut tail, mut end) = (0.0, after.iter().sum::<f64>(), f64::NEG_INFINITY);
    let mut best: Option<(f64, usize)> = None;
    let floor = before.iter().sum::<f64>().max(after.iter().sum::<f64>());
    for k in 1..cues.len() {
        head += before[k - 1];
        tail -= after[k - 1];
        end = end.max(cues[k - 1].1);
        if cues[k].0 + b < end + a - 1.0 {
            continue;
        }
        if head + tail > best.map_or(floor, |(hit, _)| hit) {
            best = Some((head + tail, k));
        }
    }
    best.map(|(_, k)| vec![Segment { from: cues[0].0, shift: a }, Segment { from: cues[k].0, shift: b }])
}

/// The share of the lines whose start, moved, falls within `tol` seconds of a start in the reference (sorted).
pub fn start_score_within(lines: &[Cue], starts: &[f64], how: &Move, tol: f64) -> f64 {
    let mut hit = 0;
    for &(start, _) in lines {
        let time = how.at(start, start);
        let (mut low, mut high) = (0, starts.len());
        while low < high {
            let mid = (low + high) >> 1;
            if starts[mid] < time - tol {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if low < starts.len() && starts[low] <= time + tol {
            hit += 1;
        }
    }
    if lines.is_empty() {
        0.0
    } else {
        hit as f64 / lines.len() as f64
    }
}

/// The share of the lines whose start, moved, falls within 0.3 s of a start in the reference (sorted).
pub fn start_score(lines: &[Cue], starts: &[f64], how: &Move) -> f64 {
    start_score_within(lines, starts, how, 0.3)
}

/// The shifts along a whole episode, by dynamic programming over the lines: one result per penalty.
pub fn aligned_parts(lines: &[Cue], speech: &[Cue], reach: f64) -> Vec<Vec<Segment>> {
    let cues: Vec<Cue> = sorted(lines).into_iter().filter(|(s, e)| e > s).collect();
    let n = cues.len();
    let step = 0.1;
    if n < 2 || speech.is_empty() {
        return Vec::new();
    }
    let count = js_round(2.0 * reach / step) as usize + 1;
    let shift_of = |j: usize| cents(j as f64 * step - reach);
    let mut hits = vec![0f32; n * count];
    for i in 0..n {
        for j in 0..count {
            hits[i * count + j] = speech_hit(speech, cues[i].0 + shift_of(j), cues[i].1 + shift_of(j)) as f32;
        }
    }
    let lines_hit = |from: usize, to: usize, shift: f64| (from..to).map(|i| speech_hit(speech, cues[i].0 + shift, cues[i].1 + shift)).sum::<f64>();
    [3.0, 6.0, 12.0]
        .iter()
        .map(|&penalty| {
            let mut prev = vec![0f64; count];
            let mut next = vec![0f64; count];
            let mut switched = vec![false; n * count];
            let mut source = vec![0u16; n * count];
            let mut best = vec![0f64; count];
            let mut arg = vec![0u16; count];
            for j in 0..count {
                prev[j] = f64::from(hits[j]);
            }
            let mut end = cues[0].1;
            for i in 1..n {
                for j in 0..count {
                    if j == 0 || prev[j] > best[j - 1] {
                        best[j] = prev[j];
                        arg[j] = j as u16;
                    } else {
                        best[j] = best[j - 1];
                        arg[j] = arg[j - 1];
                    }
                }
                let gap = cues[i].0 - end;
                for j in 0..count {
                    let limit = (((shift_of(j) + gap + 1.0 + reach) / step + 1e-6).floor() as i64).min(count as i64 - 1);
                    let mut value = prev[j];
                    if limit >= 0 && best[limit as usize] - penalty > value {
                        value = best[limit as usize] - penalty;
                        switched[i * count + j] = true;
                        source[i * count + j] = arg[limit as usize];
                    }
                    next[j] = value + f64::from(hits[i * count + j]);
                }
                end = end.max(cues[i].1);
                std::mem::swap(&mut prev, &mut next);
            }
            let mut j = 0;
            for k in 1..count {
                if prev[k] > prev[j] {
                    j = k;
                }
            }
            let mut taken = vec![0usize; n];
            for i in (0..n).rev() {
                taken[i] = j;
                if i > 0 && switched[i * count + j] {
                    j = source[i * count + j] as usize;
                }
            }
            let mut parts: Vec<(usize, f64)> = Vec::new();
            for i in 0..n {
                if i == 0 || taken[i] != taken[i - 1] {
                    parts.push((i, shift_of(taken[i])));
                }
            }
            let starts: Vec<f64> = speech.iter().map(|s| s.0).collect();
            parts
                .iter()
                .enumerate()
                .map(|(k, &(index, shift))| {
                    let to = parts.get(k + 1).map_or(n, |p| p.0);
                    let seg_cues = &cues[index..to];
                    let seg_dur: f64 = seg_cues.iter().map(|&(s, e)| (e - s).max(0.0)).sum();
                    let (mut chosen, mut top) = (shift, -1.0);
                    for d in -10..=10 {
                        let value = cents(shift + f64::from(d) / 100.0);
                        let overlap = if seg_dur > 0.0 { lines_hit(index, to, value) / seg_dur } else { 0.0 };
                        let onset = start_score_within(seg_cues, &starts, &Move::shift(value), 0.15);
                        let combined = 0.75 * overlap + 0.25 * onset;
                        if combined > top {
                            top = combined;
                            chosen = value;
                        }
                    }
                    Segment { from: cues[index].0, shift: chosen }
                })
                .collect()
        })
        .collect()
}

/// The segments a candidate may keep (see subtitle-sync.cjs keptSegments); None when nothing is left to split.
pub fn kept_segments(segments: &[Segment], cues: &[Cue], chapters: Option<&[Value]>, score: &dyn Fn(&[Segment]) -> f64) -> Option<Vec<Segment>> {
    let edges: Option<Vec<f64>> = chapters.map(|list| list.iter().flat_map(|c| [js_number(c.get("startTime")), js_number(c.get("endTime"))]).filter(|v| v.is_finite()).collect());
    let join = |parts: Vec<Segment>| {
        let mut out: Vec<Segment> = Vec::new();
        for segment in parts {
            if out.last().is_none_or(|last| (last.shift - segment.shift).abs() > 0.3) {
                out.push(segment);
            }
        }
        out
    };
    let lines_of = |parts: &[Segment], i: usize| -> Vec<Cue> {
        cues.iter().copied().filter(|&(start, _)| start >= (if i > 0 { parts[i].from } else { f64::NEG_INFINITY }) && (i + 1 >= parts.len() || start < parts[i + 1].from)).collect()
    };
    let broken = |parts: &[Segment]| {
        (0..parts.len()).any(|i| {
            let lines = lines_of(parts, i);
            if lines.len() < 8 || (edges.is_some() && lines[lines.len() - 1].0 - lines[0].0 < 45.0) {
                return true;
            }
            if i == 0 {
                return false;
            }
            let before = lines_of(parts, i - 1);
            let end_before_raw = before.iter().map(|c| c.1).fold(f64::NEG_INFINITY, f64::max);
            let end_before = end_before_raw + parts[i - 1].shift;
            let start_here = lines[0].0 + parts[i].shift;
            if start_here < end_before - 1.0 {
                return true;
            }
            edges.as_ref().is_some_and(|edges| {
                if !edges.is_empty() {
                    !edges.iter().any(|edge| (edge - start_here).abs() <= 20.0 || (edge - end_before).abs() <= 20.0)
                } else {
                    // Chapterless stream (e.g. HLS): allow splits only at natural breaks (>= 4s silence/eyecatch gap).
                    (start_here - end_before) < 4.0 && (lines[0].0 - end_before_raw) < 4.0
                }
            })
        })
    };
    let mut parts = join(segments.to_vec());
    let mut guard = 0;
    while parts.len() > 1 && broken(&parts) && guard < 30 {
        let options: Vec<Vec<Segment>> = (0..parts.len())
            .map(|i| {
                if i > 0 {
                    join(parts.iter().enumerate().filter(|(k, _)| *k != i).map(|(_, s)| *s).collect())
                } else {
                    let mut first = vec![Segment { from: parts[0].from, shift: parts[1].shift }];
                    first.extend_from_slice(&parts[2..]);
                    join(first)
                }
            })
            .collect();
        let mut scored: Vec<(Vec<Segment>, f64)> = options.into_iter().map(|o| {
            let fit = score(&o);
            (o, fit)
        }).collect();
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        parts = scored.into_iter().next().unwrap().0;
        guard += 1;
    }
    (parts.len() > 1 && !broken(&parts)).then_some(parts)
}

// --- FFT cross-correlation (android-subtitle-sync.cjs) -------------------------------------------------------------

pub const RATE: f64 = 100.0;

fn fft(re: &mut [f64], im: &mut [f64], inverse: bool) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let angle = (if inverse { 2.0 } else { -2.0 }) * std::f64::consts::PI / len as f64;
        let (wr, wi, half) = (angle.cos(), angle.sin(), len >> 1);
        let mut i = 0;
        while i < n {
            let (mut cr, mut ci) = (1.0, 0.0);
            for k in 0..half {
                let (a, b) = (i + k, i + k + half);
                let tr = re[b] * cr - im[b] * ci;
                let ti = re[b] * ci + im[b] * cr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                let next = cr * wr - ci * wi;
                ci = cr * wi + ci * wr;
                cr = next;
            }
            i += len;
        }
        len <<= 1;
    }
    if inverse {
        for i in 0..n {
            re[i] /= n as f64;
            im[i] /= n as f64;
        }
    }
}

pub struct Correlation {
    values: Vec<f64>,
}

impl Correlation {
    pub fn at(&self, k: i64) -> f64 {
        let size = self.values.len() as i64;
        self.values[(k % size + size) as usize % size as usize]
    }
}

/// Continuous per-frame speech probability curve (0..=255 -> 0.0..=1.0) from Silero VAD.
#[derive(Clone)]
pub struct ProbCurve {
    pub fps: f64,
    pub start_sec: f64,
    pub values: Vec<u8>,
}

/// The subtitle's lines (1 where a line is on) correlated with the speech (+1 speech, -1 silence, 0 past the audio).
pub fn correlate(cues: &[Cue], speech: &[Cue], length: f64, scale: f64) -> Correlation {
    correlate_with_probs(cues, speech, None, length, scale)
}

/// FFT cross-correlation using continuous VAD probabilities when available, falling back to binary speech intervals.
pub fn correlate_with_probs(cues: &[Cue], speech: &[Cue], probs: Option<&ProbCurve>, length: f64, scale: f64) -> Correlation {
    correlate_window(cues, speech, probs, None, length, scale)
}

/// FFT cross-correlation restricted to an optional sampled audio window `(win_start, win_end)`.
/// Frames outside the sampled window stay `0.0` (neutral) so partial HLS probes have no directional edge bias.
pub fn correlate_window(cues: &[Cue], speech: &[Cue], probs: Option<&ProbCurve>, window: Option<(f64, f64)>, length: f64, scale: f64) -> Correlation {
    let frames = (length * RATE).ceil() as i64;
    let mut size = 1usize;
    while (size as i64) < frames * 2 {
        size <<= 1;
    }
    let (mut sub_re, mut sub_im, mut ref_re, mut ref_im) = (vec![0.0; size], vec![0.0; size], vec![0.0; size], vec![0.0; size]);
    for &(start, end) in cues {
        let (from, to) = (js_round(start * scale * RATE).max(0.0) as i64, (js_round(end * scale * RATE) as i64).min(frames));
        for i in from..to {
            sub_re[i as usize] = 1.0;
        }
    }
    let use_probs = probs.filter(|p| p.fps > 0.0 && !p.values.is_empty());
    if let Some(curve) = use_probs {
        let curve_end = curve.start_sec + (curve.values.len() as f64 / curve.fps);
        let (audio_start, audio_end) = match window {
            Some((ws, we)) => (
                js_round(ws.max(curve.start_sec) * RATE).max(0.0) as i64,
                (js_round(we.min(curve_end) * RATE) as i64).min(frames),
            ),
            None => (
                js_round(curve.start_sec * RATE).max(0.0) as i64,
                (js_round(curve_end * RATE) as i64).min(frames),
            ),
        };
        for i in audio_start.max(0)..audio_end.max(0) {
            let rel_t = (i as f64 / RATE) - curve.start_sec;
            if rel_t >= 0.0 {
                let idx = (rel_t * curve.fps).floor() as usize;
                if let Some(&byte) = curve.values.get(idx) {
                    ref_re[i as usize] = 2.0 * (f64::from(byte) / 255.0) - 1.0;
                }
            }
        }
    } else {
        let last = speech.iter().map(|s| s.1).fold(0.0, f64::max);
        let (audio_start, audio_end) = match window {
            Some((ws, we)) => (js_round(ws * RATE).max(0.0) as i64, (js_round(we * RATE) as i64).min(frames)),
            None => (0, frames.min((last * RATE).ceil() as i64 + 30 * RATE as i64)),
        };
        for i in audio_start.max(0)..audio_end.max(0) {
            ref_re[i as usize] = -1.0;
        }
        for &(start, end) in speech {
            let from = (js_round(start * RATE) as i64).max(audio_start.max(0));
            let to = (js_round(end * RATE) as i64).min(audio_end);
            for i in from..to {
                ref_re[i as usize] = 1.0;
            }
        }
    }
    fft(&mut sub_re, &mut sub_im, false);
    fft(&mut ref_re, &mut ref_im, false);
    for i in 0..size {
        let (ar, ai, br, bi) = (sub_re[i], -sub_im[i], ref_re[i], ref_im[i]);
        sub_re[i] = ar * br - ai * bi;
        sub_im[i] = ar * bi + ai * br;
    }
    fft(&mut sub_re, &mut sub_im, true);
    Correlation { values: sub_re }
}

/// The best offset within ±reach seconds; None at its edge.
pub fn best_offset(correlation: &Correlation, reach: f64) -> Option<f64> {
    let limit = js_round(reach * RATE) as i64;
    let (mut best, mut at) = (f64::NEG_INFINITY, 0i64);
    for k in -limit..=limit {
        let value = correlation.at(k);
        if value > best {
            best = value;
            at = k;
        }
    }
    if (at.abs() as f64) >= limit as f64 - RATE {
        return None;
    }
    Some(at as f64 / RATE)
}

/// An offset refined to 0.01 s using both overlap ratio and speech onset alignment.
pub fn refine(cues: &[Cue], speech: &[Cue], offset: f64, scale: f64) -> f64 {
    let starts: Vec<f64> = speech.iter().map(|s| s.0).collect();
    let (mut best, mut top) = (offset, -1.0);
    for d in -15..=15 {
        let value = cents(offset + f64::from(d) / 100.0);
        let how = Move::new(value, scale, None);
        let overlap = fit_score(cues, speech, &how);
        let onset = start_score_within(cues, &starts, &how, 0.15);
        let score = 0.75 * overlap + 0.25 * onset;
        if score > top {
            top = score;
            best = value;
        }
    }
    best
}

pub fn segments_json(segments: &Option<Vec<Segment>>) -> Value {
    match segments {
        Some(list) => Value::Array(list.iter().map(|s| json!({ "from": crate::ipc::json_number(s.from), "shift": crate::ipc::json_number(s.shift) })).collect()),
        None => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps() {
        assert_eq!(seconds("01:02,500"), 62.5);
        assert_eq!(vtt_stamp(3725.0045), "01:02:05.005");
        assert_eq!(ass_stamp(62.505), "0:01:02.51");
        assert_eq!(vtt_cues("WEBVTT\n\n00:00:01.000 --> 00:00:02.500\nhi\n\n1:00.0 --> 0:59.0\nx"), vec![(1.0, 2.5)]);
    }

    #[test]
    fn captions() {
        assert_eq!(drop_captions("（男の子）こんにちは"), "こんにちは");
        assert_eq!(drop_captions("(拍手)"), "");
        assert_eq!(drop_captions("あああ"), "");
        assert_eq!(drop_captions("JOHN: hello there"), "hello there");
    }

    #[test]
    fn retime() {
        let how = Move::shift(1.5);
        assert_eq!(retime_vtt("00:00:01.000 --> 00:00:02.000\nhi", &how), "00:00:02.500 --> 00:00:03.500\nhi");
        assert_eq!(retime_ass("Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,hi", &how), "Dialogue: 0,0:00:02.50,0:00:03.50,Default,,0,0,0,,hi");
    }

    #[test]
    fn finds_a_shift() {
        // Lines every 4 s, 2 s long; the speech is the same 3.2 s later.
        let cues: Vec<Cue> = (0..60).map(|i| (i as f64 * 4.0 + (i % 3) as f64 * 0.7, i as f64 * 4.0 + 2.0 + (i % 3) as f64 * 0.7)).collect();
        let speech = merged(&cues.iter().map(|&(s, e)| (s + 3.2, e + 3.2)).collect::<Vec<_>>());
        let correlation = correlate(&cues, &speech, 300.0, 1.0);
        let found = best_offset(&correlation, 60.0).unwrap();
        assert!((refine(&cues, &speech, found, 1.0) - 3.2).abs() < 0.011);
        let parts = aligned_parts(&cues, &speech, 30.0);
        assert!((parts[0][0].shift - 3.2).abs() < 0.011);
    }

    #[test]
    fn chapterless_split_at_eyecatch_and_prob_curve() {
        // Part 1: 0..200s shifted +2.0s; 10s eyecatch gap; Part 2: 215..415s shifted +6.0s.
        let mut cues: Vec<Cue> = (0..25).map(|i| (10.0 + i as f64 * 7.0, 12.2 + i as f64 * 7.0)).collect();
        cues.extend((0..25).map(|i| (215.0 + i as f64 * 7.0, 217.2 + i as f64 * 7.0)));
        let speech: Vec<Cue> = cues
            .iter()
            .map(|&(s, e)| if s < 200.0 { (s + 2.0, e + 2.0) } else { (s + 6.0, e + 6.0) })
            .collect();
        let parts = aligned_parts(&cues, &speech, 20.0);
        let kept = parts.iter().find_map(|p| kept_segments(p, &cues, Some(&[]), &|s| fit_score(&cues, &speech, &Move::new(0.0, 1.0, Some(s.to_vec()))))).expect("chapterless split kept");
        assert_eq!(kept.len(), 2);
        assert!((kept[0].shift - 2.0).abs() < 0.05);
        assert!((kept[1].shift - 6.0).abs() < 0.05);

        // Continuous ProbCurve with BGM floor (0.20 -> byte 51) + speech (0.95 -> byte 242)
        let fps = 31.25;
        let n_frames = (300.0 * fps) as usize;
        let mut vals = vec![51u8; n_frames];
        let sub_cues: Vec<Cue> = (0..40).map(|i| (10.0 + i as f64 * 5.0 + (i % 3) as f64 * 0.6, 12.0 + i as f64 * 5.0 + (i % 3) as f64 * 0.6)).collect();
        for &(s, e) in &sub_cues {
            let f0 = ((s + 4.3) * fps) as usize;
            let f1 = (((e + 4.3) * fps) as usize).min(n_frames);
            for v in &mut vals[f0..f1] {
                *v = 242;
            }
        }
        let curve = ProbCurve { fps, start_sec: 0.0, values: vals };
        let corr = correlate_with_probs(&sub_cues, &[], Some(&curve), 300.0, 1.0);
        let found = best_offset(&corr, 30.0).expect("prob curve peak");
        assert!((found - 4.3).abs() < 0.08);
    }
}
