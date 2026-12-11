//! Subtitle files the sites give (main.cjs' saveRemoteSubtitle, saveProviderSubtitle and subtitleResult): kept under
//! subtitles/provider, read in their own encoding (UTF-16, CP949) and given a WebVTT copy (SMI, SRT, ASS) for the
//! player's <track>; an ASS file is kept as well for libass. Also FlixCloud's track list and the Korean-track test.

use crate::files::file_url;
use crate::ipc::js_number_format;
use crate::ipc::sites::now_ms;
use crate::server::App;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

pub const LINKKF_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
pub const ANDROID_WEBVIEW_UA: &str = "Mozilla/5.0 (Linux; Android 13) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";

/// decodeSubtitle: (text, whether the bytes were UTF-8 already).
pub fn decode(data: &[u8]) -> (String, bool) {
    if data.len() >= 2 && data[0] == 0xff && data[1] == 0xfe {
        return (encoding_rs::UTF_16LE.decode_without_bom_handling(&data[2..]).0.into_owned(), false);
    }
    if data.len() >= 2 && data[0] == 0xfe && data[1] == 0xff {
        return (encoding_rs::UTF_16BE.decode_without_bom_handling(&data[2..]).0.into_owned(), false);
    }
    match std::str::from_utf8(data) {
        Ok(text) => {
            // TextDecoder takes one BOM off, the replace a second.
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            (text.strip_prefix('\u{feff}').unwrap_or(text).to_string(), true)
        }
        Err(_) => (encoding_rs::EUC_KR.decode_without_bom_handling(data).0.into_owned(), false),
    }
}

pub fn read_text(file: &Path) -> String {
    decode(&std::fs::read(file).unwrap_or_default()).0
}

/// vttCueText: plain text as a VTT cue (empty lines out, & < > escaped, "-->" made an arrow).
pub fn cue_text(text: &str) -> String {
    static BREAK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\r?\n|\r").unwrap());
    let joined = BREAK.split(text).map(crate::ipc::meta::titles::js_trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
    joined.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace("--&gt;", "→")
}

fn clock(ms: u64) -> String {
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

fn with_ext(file: &Path, pattern: &Regex) -> PathBuf {
    PathBuf::from(pattern.replace(&file.to_string_lossy(), ".vtt").into_owned())
}

/// smiToVtt: each <SYNC Start=ms> lasts until the next (5 s for the last); SAMI's own line breaks are spaces.
pub fn smi_to_vtt(file: &Path) -> PathBuf {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)<sync[\s\u{feff}]+start[\s\u{feff}]*=[\s\u{feff}]*["']?(\d+)["']?[^>]*>"#).unwrap());
    static NEXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<sync[\s\u{feff}]+start[\s\u{feff}]*=").unwrap());
    static LINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]*[\r\n]+[\s\u{feff}]*").unwrap());
    static BR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<br[\s\u{feff}]*/?>").unwrap());
    static P: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</p[\s\u{feff}]*>").unwrap());
    static TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
    static NBSP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)&nbsp;").unwrap());
    static LT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)&lt;").unwrap());
    static GT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)&gt;").unwrap());
    static QUOT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)&quot;").unwrap());
    static APOS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)&apos;").unwrap());
    static HEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)&#x([0-9a-f]+);").unwrap());
    static DEC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&#(\d+);").unwrap());
    static AMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)&amp;").unwrap());
    static EXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(smi|sami)$").unwrap());
    let source = read_text(file);
    let mut syncs: Vec<(u64, String)> = Vec::new();
    let mut at = 0;
    while let Some(m) = TAG.captures_at(&source, at) {
        let whole = m.get(0).unwrap();
        let end = NEXT.find_at(&source, whole.end()).map_or(source.len(), |n| n.start());
        syncs.push((m[1].parse().unwrap_or(u64::MAX), source[whole.end()..end].to_string()));
        at = if end > whole.start() { end } else { whole.end() };
        if at >= source.len() {
            break;
        }
    }
    let character = |code: u64| u32::try_from(code).ok().and_then(char::from_u32).map(String::from).unwrap_or_default();
    let clean = |raw: &str| {
        let t = LINES.replace_all(raw, " ");
        let t = BR.replace_all(&t, "\n");
        let t = P.replace_all(&t, "\n");
        let t = TAGS.replace_all(&t, "");
        let t = NBSP.replace_all(&t, " ");
        let t = LT.replace_all(&t, "<");
        let t = GT.replace_all(&t, ">");
        let t = QUOT.replace_all(&t, "\"");
        let t = APOS.replace_all(&t, "'");
        let t = HEX.replace_all(&t, |c: &regex::Captures| character(u64::from_str_radix(&c[1], 16).unwrap_or(u64::MAX)));
        let t = DEC.replace_all(&t, |c: &regex::Captures| character(c[1].parse().unwrap_or(u64::MAX)));
        cue_text(&AMP.replace_all(&t, "&"))
    };
    let cues: Vec<String> = syncs
        .iter()
        .enumerate()
        .filter_map(|(index, (start, raw))| {
            let end = syncs.get(index + 1).map_or(start.saturating_add(5000), |next| next.0);
            let text = clean(raw);
            (end > *start && !text.is_empty()).then(|| format!("{}\n{} --> {}\n{text}", index + 1, clock(*start), clock(end)))
        })
        .collect();
    let out = with_ext(file, &EXT);
    let _ = std::fs::write(&out, format!("WEBVTT\n\n{}\n", cues.join("\n\n")));
    out
}

/// srtToVtt: commas of the times made dots, <br>s line breaks, a "<" that opens no tag and a "-->" in the text escaped.
pub fn srt_to_vtt(file: &Path) -> PathBuf {
    static COMMA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d{2}:\d{2}:\d{2}),(\d{3})").unwrap());
    static BR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:\r?\n)?(?:[ \t]*<br[\s\u{feff}]*/?>[ \t]*)+(?:\r?\n)?").unwrap());
    static TIMING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s\u{feff}]*[\d:.,]+[\s\u{feff}]*-->[\s\u{feff}]*[\d:.,]+").unwrap());
    static OPENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^</?[a-z][^<>]*>").unwrap());
    static EXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.srt$").unwrap());
    let text = read_text(file);
    let text = COMMA.replace_all(&text, "$1.$2");
    let text = BR.replace_all(&text, "\n");
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            if TIMING.is_match(line) {
                return line.to_string();
            }
            let mut out = String::new();
            for (i, c) in line.char_indices() {
                if c == '<' && !OPENS.is_match(&line[i..]) {
                    out.push_str("&lt;");
                } else {
                    out.push(c);
                }
            }
            out.replace("-->", "→")
        })
        .collect();
    let out = with_ext(file, &EXT);
    let _ = std::fs::write(&out, format!("WEBVTT\n\n{}", lines.join("\n")));
    out
}

/// assText: an ASS file of the app's own (under userData) is kept as UTF-8.
pub(crate) fn ass_text(app: &App, file: &Path) -> String {
    let (text, utf8) = decode(&std::fs::read(file).unwrap_or_default());
    if !utf8 && file.starts_with(&app.config.user_data) {
        let _ = std::fs::write(file, &text);
    }
    text
}

/// A Dialogue line's text as its VTT cue: override tags and drawings off, \N a line break.
pub fn ass_cue_text(body: &str) -> String {
    cue_text(&ass_plain(body))
}

/// A Dialogue line's text, override tags and drawings off, untrimmed (empty for furigana).
fn ass_plain(body: &str) -> String {
    if is_ruby(body) {
        return String::new();
    }
    static DRAWING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\\p[1-9][^}]*\}[^{]*").unwrap());
    static OVERRIDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\}").unwrap());
    static NEWLINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\[Nn]").unwrap());
    let body = DRAWING.replace_all(body, "");
    let body = OVERRIDE.replace_all(&body, "");
    NEWLINE.replace_all(&body, "\n").replace("\\h", " ")
}

/// A TV caption's furigana (ARIB captions, e.g. Jimaku's NanakoRaws): kana alone in a line shrunk to half height
/// ({\pos(..)\fscx50\fscy50}とつじょ) above the line it reads. It is not a line of its own.
fn is_ruby(body: &str) -> bool {
    static LEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\{[^}]*\\fscy(\d+(?:\.\d+)?)[^}]*\}").unwrap());
    static OVERRIDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\}").unwrap());
    let Some(scale) = LEAD.captures(body).and_then(|c| c[1].parse::<f64>().ok()) else { return false };
    let text = OVERRIDE.replace_all(body, "");
    let text = text.trim();
    scale <= 60.0 && !text.is_empty() && text.chars().all(|c| ('\u{3041}'..='\u{30ff}').contains(&c) || c == '　' || c == ' ')
}

/// What a translation does to one Dialogue line of the source ASS.
pub enum AssLine {
    Keep,
    Drop,
    Text(String),
}

/// The source ASS with its Dialogue lines' text translated: each line's position, alignment, movement and fade (its
/// leading override tags, and \pos \move \an \org \clip \fad wherever they are) kept, so signs stay where they were.
/// pick gets the line's cue text (as assToVtt writes it). A line with a drawing is left as it is.
pub fn translated_ass(app: &App, source: &Path, out: &Path, pick: impl Fn(&str) -> AssLine) -> bool {
    rewrite_ass(&ass_text(app, source), pick).is_some_and(|body| std::fs::write(out, format!("\u{feff}{body}")).is_ok())
}

/// A TV caption (ARIB, e.g. Jimaku's NanakoRaws): every line set left-aligned at a \pos made for the Japanese text's
/// length, with furigana lines and half-width spaces ({\fscx50}　{\fscx100}). Its positions say nothing a translation
/// needs: it is shown as the plain VTT copy, no ASS made for it.
fn is_tv_caption(text: &str) -> bool {
    // Some set each piece of a row as a line of its own: a bracket or a stop alone at half width ({\pos(..)\fscx50}（).
    static PIECE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)\\fscx50\}[（）。、　！？・]+\s*$").unwrap());
    text.matches("{\\fscx50}　{\\fscx100}").count() >= 3 || PIECE.find_iter(text).count() >= 3
}

/// The ASS beside a subtitle's VTT copy when its translation is drawn as ASS too (not a TV caption).
pub fn translatable_ass_source(vtt: &Path) -> Option<PathBuf> {
    ass_source(vtt).filter(|source| !is_tv_caption(&read_text(source)))
}

fn rewrite_ass(text: &str, pick: impl Fn(&str) -> AssLine) -> Option<String> {
    if is_tv_caption(text) {
        return None;
    }
    static LINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\r?\n").unwrap());
    static LEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:\{[^}]*\})+").unwrap());
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\}").unwrap());
    static WIDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\(?:pos|move|an\d|a\d|org|i?clip|fade?)").unwrap());
    static DRAWING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^}]*\\p[1-9]").unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\(\d?[a-z]+)[^\\}]*").unwrap());
    let (lines, leading, block, wide, drawing) = (&*LINES, &*LEADING, &*BLOCK, &*WIDE, &*DRAWING);
    let (mut in_events, mut fields, mut changed) = (false, 0usize, false);
    let mut out = Vec::new();
    for line in lines.split(text.strip_prefix('\u{feff}').unwrap_or(text)) {
        let lower = line.to_ascii_lowercase();
        if line.starts_with('[') {
            in_events = lower.starts_with("[events]");
        } else if in_events && lower.starts_with("format:") {
            let names: Vec<String> = line[7..].split(',').map(|x| x.trim().to_lowercase()).collect();
            // Only the usual layout, Text the last field, is rewritten.
            fields = if names.len() > 1 && names.last().map(String::as_str) == Some("text") { names.len() } else { 0 };
        } else if in_events && fields > 0 && lower.starts_with("dialogue:") {
            if let Some(at) = line.match_indices(',').nth(fields - 2).map(|(i, _)| i + 1) {
                let body = &line[at..];
                if is_ruby(body) {
                    changed = true;
                    continue;
                }
                if !drawing.is_match(body) {
                    match pick(&ass_cue_text(body)) {
                        AssLine::Keep => {}
                        AssLine::Drop => {
                            changed = true;
                            continue;
                        }
                        AssLine::Text(t) => {
                            let lead_raw = leading.find(body).map(|m| m.as_str()).unwrap_or("");
                            let rest = &body[lead_raw.len()..];
                            let kept: String = block.find_iter(rest).filter(|m| wide.is_match(m.as_str())).map(|m| m.as_str()).collect();
                            // A tag the line sets again further on applied to part of it only ({\fscx50}（name）{\fscx100}…):
                            // the translation, one run of text, goes without it.
                            let later: std::collections::HashSet<String> = block.find_iter(rest).flat_map(|m| TAG.captures_iter(m.as_str()).map(|c| c[1].to_string()).collect::<Vec<_>>()).collect();
                            let lead: String = block
                                .find_iter(lead_raw)
                                .map(|m| TAG.replace_all(m.as_str(), |c: &regex::Captures| if later.contains(&c[1]) { String::new() } else { c[0].to_string() }).into_owned())
                                .filter(|b| b != "{}")
                                .collect();
                            let t = t.replace('{', "｛").replace('}', "｝").replace("\r\n", "\n").replace('\n', "\\N");
                            out.push(format!("{}{lead}{kept}{t}", &line[..at]));
                            changed = true;
                            continue;
                        }
                    }
                }
            }
        }
        out.push(line.to_string());
    }
    changed.then(|| out.join("\r\n"))
}

/// The ASS beside a subtitle's VTT copy (assToVtt's source), if there is one.
pub fn ass_source(vtt: &Path) -> Option<PathBuf> {
    ["ass", "ssa", "ASS", "SSA"].iter().map(|ext| vtt.with_extension(ext)).find(|p| p.is_file())
}

/// The font files beside an ASS, as file URLs.
pub fn ass_fonts(dir: &Path) -> Vec<Value> {
    static FONT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(ttf|otf|ttc|woff2?)$").unwrap());
    std::fs::read_dir(dir)
        .map(|entries| entries.flatten().filter(|e| FONT.is_match(&e.file_name().to_string_lossy())).map(|e| json!(file_url(&e.path().to_string_lossy()))).collect())
        .unwrap_or_default()
}

/// assToVtt: the Dialogue lines of [Events] as cues, without override tags and drawings.
pub fn ass_to_vtt(app: &App, file: &Path) -> PathBuf {
    static EXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(ass|ssa)$").unwrap());
    let out = with_ext(file, &EXT);
    let _ = std::fs::write(&out, ass_vtt_text(&ass_text(app, file)));
    out
}

fn ass_vtt_text(text: &str) -> String {
    static STAMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+):(\d{2}):(\d{2})[.](\d{1,3})").unwrap());
    static LINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\r?\n").unwrap());
    static EVENTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\[Events]").unwrap());
    static FORMAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^Format:").unwrap());
    static DIALOGUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^Dialogue:").unwrap());
    static POS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\pos\(\s*([\d.-]+)\s*,\s*([\d.-]+)\s*\)").unwrap());
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).to_string();
    let tv = is_tv_caption(&text);
    let mut pieces: Vec<(String, Vec<(f64, f64, String)>)> = Vec::new();
    let stamp = |value: &str| {
        STAMP.captures(crate::ipc::meta::titles::js_trim(value)).map(|c| {
            let mut fraction = c[4].to_string();
            while fraction.len() < 3 {
                fraction.push('0');
            }
            format!("{:0>2}:{}:{}.{}", &c[1], &c[2], &c[3], &fraction[..3])
        })
    };
    let (mut in_events, mut fields): (bool, Vec<String>) = (false, Vec::new());
    let mut cues = Vec::new();
    for line in LINES.split(&text) {
        if EVENTS.is_match(line) {
            in_events = true;
            continue;
        }
        if line.starts_with('[') {
            in_events = false;
            continue;
        }
        if !in_events {
            continue;
        }
        let after_colon = |line: &str| line.find(':').map_or(line.to_string(), |i| line[i + 1..].to_string());
        if FORMAT.is_match(line) {
            fields = after_colon(line).split(',').map(|x| crate::ipc::meta::titles::js_trim(x).to_lowercase()).collect();
            continue;
        }
        if !DIALOGUE.is_match(line) || fields.is_empty() {
            continue;
        }
        let raw = after_colon(line);
        let parts: Vec<&str> = raw.split(',').collect();
        let mut values: Vec<String> = parts.iter().take(fields.len() - 1).map(|s| s.to_string()).collect();
        values.push(parts.get(fields.len() - 1..).map(|rest| rest.join(",")).unwrap_or_default());
        let get = |name: &str| fields.iter().rposition(|f| f == name).and_then(|i| values.get(i)).cloned().unwrap_or_default();
        let (Some(start), Some(end)) = (stamp(&get("start")), stamp(&get("end"))) else { continue };
        let text = get("text");
        if tv {
            // A TV caption's pieces: one cue per time, its rows by height, each row's pieces left to right.
            let at = POS.captures(&text).map(|c| (c[1].parse::<f64>().unwrap_or(0.0), c[2].parse::<f64>().unwrap_or(0.0)));
            let timing = format!("{start} --> {end}");
            if pieces.last().is_none_or(|(t, _)| *t != timing) {
                pieces.push((timing, Vec::new()));
            }
            let row = pieces.last_mut().unwrap();
            let n = row.1.len() as f64;
            row.1.push((at.map_or(1e9 + n, |p| p.1), at.map_or(0.0, |p| p.0), ass_plain(&text)));
            continue;
        }
        let body = ass_cue_text(&text);
        if !body.is_empty() {
            cues.push(format!("{start} --> {end}\n{body}"));
        }
    }
    for (timing, mut items) in pieces {
        items.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let mut rows: Vec<(f64, String)> = Vec::new();
        for (y, _, piece) in items {
            match rows.last_mut() {
                Some((row_y, row)) if (*row_y - y).abs() < 1.0 => row.push_str(&piece),
                _ => rows.push((y, piece)),
            }
        }
        let body = cue_text(&rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>().join("\n"));
        if !body.is_empty() {
            cues.push(format!("{timing}\n{body}"));
        }
    }
    format!("WEBVTT\n\n{}\n", cues.join("\n\n"))
}

/// subtitleResult: {path, url, assPath, assUrl, fonts} of a subtitle file (its VTT copy made when it is not one).
pub fn result(app: &App, file: &Path) -> Map<String, Value> {
    static SRT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.srt$").unwrap());
    static SMI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(smi|sami)$").unwrap());
    static ASS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(ass|ssa)$").unwrap());
    let name = file.to_string_lossy();
    let is_ass = ASS.is_match(&name);
    let vtt = if SRT.is_match(&name) {
        srt_to_vtt(file)
    } else if SMI.is_match(&name) {
        smi_to_vtt(file)
    } else if is_ass {
        ass_to_vtt(app, file)
    } else {
        file.to_path_buf()
    };
    let fonts: Vec<Value> = if is_ass {
        ass_fonts(file.parent().unwrap_or(Path::new(".")))
    } else {
        Vec::new()
    };
    let vtt_text = vtt.to_string_lossy().into_owned();
    let mut out = Map::new();
    out.insert("path".into(), json!(vtt_text));
    out.insert("url".into(), json!(file_url(&vtt_text)));
    out.insert("assPath".into(), if is_ass { json!(name) } else { Value::Null });
    out.insert("assUrl".into(), if is_ass { json!(file_url(&name)) } else { Value::Null });
    out.insert("fonts".into(), Value::Array(fonts));
    out
}

fn provider_dir(app: &App) -> PathBuf {
    let dir = app.config.user_data.join("subtitles").join("provider");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    hasher.finish()
}

/// Math.random().toString(36).slice(2, 8)
pub fn random_tag() -> String {
    let mut n = random_u64();
    (0..6)
        .map(|_| {
            let d = (n % 36) as u32;
            n /= 36;
            std::char::from_digit(d, 36).unwrap()
        })
        .collect()
}

fn stamp_name(prefix: &str, ext: &str) -> String {
    format!("{prefix}_{}_{}{ext}", js_number_format(now_ms()), random_tag())
}

/// saveProviderSubtitle: a site's subtitle file kept as its bytes are.
pub fn save_provider(app: &App, prefix: &str, data: &[u8], ext: &str) -> Map<String, Value> {
    let file = provider_dir(app).join(stamp_name(prefix, ext));
    let _ = std::fs::write(&file, data);
    result(app, &file)
}

/// The options a subtitle file is asked with (remoteTrackOptions): Miruro's own headers when known.
pub struct TrackOptions {
    pub referer: String,
    pub user_agent: String,
    pub headers: Map<String, Value>,
}

/// saveRemoteSubtitle: a subtitle file downloaded, decoded and written as UTF-8 (its path).
pub async fn save_remote(app: &App, url: &str, options: &TrackOptions) -> Result<PathBuf, String> {
    static NUMBER_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[\s\u{feff}]*\d+[\s\u{feff}]*$").unwrap());
    static SCRIPT_INFO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\[script info\]").unwrap());
    let parsed = url::Url::parse(url).map_err(|_| "Invalid URL".to_string())?;
    let referer = if options.referer.is_empty() { format!("{}/", parsed.origin().ascii_serialization()) } else { options.referer.clone() };
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut set = |key: &str, value: String| {
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
        headers.push((key.to_string(), value));
    };
    for (key, value) in &options.headers {
        if let Some(text) = value.as_str() {
            set(key, text.to_string());
        }
    }
    set("User-Agent", options.user_agent.clone());
    set("Referer", referer);
    let target = crate::ipc::sites::test_target(url);
    let mut request = app.local_auth(app.web.get(&target).timeout(Duration::from_secs(20)), &target);
    for (key, value) in &headers {
        request = request.header(key.as_str(), value.as_str());
    }
    let response = request.send().await.map_err(|e| if e.is_timeout() { "The operation was aborted due to timeout".to_string() } else { "fetch failed".to_string() })?;
    if !response.status().is_success() {
        return Err(format!("자막 다운로드 HTTP {}", response.status().as_u16()));
    }
    let data = response.bytes().await.map_err(|_| "fetch failed".to_string())?;
    if data.is_empty() || data.len() >= 200 * 1024 * 1024 {
        return Err("자막 파일 크기가 올바르지 않습니다.".into());
    }
    let (text, _) = decode(&data);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
    let head: String = text.trim_start().chars().take(200).collect::<String>().to_lowercase();
    if head.starts_with("<!doctype html") || head.starts_with("<html") || head.starts_with("<head") {
        return Err("자막 대신 HTML 응답을 받았습니다.".into());
    }
    let ext = if text.trim_start().to_lowercase().starts_with("webvtt") {
        ".vtt"
    } else if SCRIPT_INFO.is_match(&text) {
        ".ass"
    } else if NUMBER_LINE.is_match(&text) && text.contains(" --> ") {
        ".srt"
    } else {
        ".vtt"
    };
    let file = provider_dir(app).join(stamp_name("subtitle", ext));
    std::fs::write(&file, text).map_err(|e| e.to_string())?;
    Ok(file)
}

/// decodeJsString: a JS string literal's inside, read.
fn decode_js_string(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    match serde_json::from_str::<String>(&format!("\"{value}\"")) {
        Ok(text) => crate::ipc::meta::titles::js_trim(&text).to_string(),
        Err(_) => crate::ipc::meta::titles::js_trim(&value.replace("\\\"", "\"").replace("\\\\", "\\").replace("\\/", "/")).to_string(),
    }
}

/// parseFlixSubtitleTracks: every track of the player's `subtitles:[…]` list.
pub fn flix_tracks(html: &str) -> Vec<Value> {
    static START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"subtitles:\[").unwrap());
    static ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\{([^{}]*?url:"[^"]+"[^{}]*?)\}"#).unwrap());
    static FIELD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?:^|,)[\s\u{feff}]*(url|language|label|format):"((?:\\.|[^"])*)""#).unwrap());
    static SRT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.srt(?:$|\?)").unwrap());
    static ASS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.ass(?:$|\?)").unwrap());
    static HTTP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^https?:").unwrap());
    let Some(start) = START.find(html).map(|m| m.start()) else { return Vec::new() };
    let open = html[start..].find('[').map(|i| start + i).unwrap_or(start);
    let bytes = html.as_bytes();
    let (mut end, mut depth, mut quote): (Option<usize>, i32, u8) = (None, 0, 0);
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        if quote != 0 {
            if c == b'\\' {
                i += 1;
            } else if c == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' | b'\'' => quote = c,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(i);
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let Some(end) = end.filter(|e| *e > 0) else { return Vec::new() };
    let block = &html[open + 1..end];
    let mut tracks: Vec<Value> = Vec::new();
    for item in ITEM.captures_iter(block) {
        let mut fields: Map<String, Value> = Map::new();
        // (?:^|,) as JS reads it: matches go on from where the last ended.
        for f in FIELD.captures_iter(&item[1]) {
            fields.insert(f[1].to_string(), json!(decode_js_string(&f[2])));
        }
        let text = |k: &str| fields.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let url = text("url").replace("\\u0026", "&");
        if !HTTP.is_match(&url) {
            continue;
        }
        let language = Some(text("language")).filter(|l| !l.is_empty()).unwrap_or_else(|| "und".into());
        let label = Some(text("label")).filter(|l| !l.is_empty()).unwrap_or_else(|| language.clone());
        let format = Some(text("format")).filter(|f| !f.is_empty()).unwrap_or_else(|| if SRT.is_match(&url) { "srt".into() } else if ASS.is_match(&url) { "ass".into() } else { "vtt".into() }).to_lowercase();
        if !tracks.iter().any(|t| t["url"] == json!(url)) {
            tracks.push(json!({ "url": url, "language": language, "label": label, "format": format }));
        }
    }
    tracks
}

/// isKoreanTrack
pub fn is_korean(track: &Value) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)kor|korean|한국").unwrap());
    static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^ko(?:[-_]|$)").unwrap());
    static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)_kor_").unwrap());
    let s = |k: &str| track.get(k).map(|v| crate::ipc::js_string(Some(v))).unwrap_or_else(|| "undefined".into());
    let language = track.get("language").filter(|v| crate::ipc::truthy(v)).map(|v| crate::ipc::js_string(Some(v))).unwrap_or_default();
    NAME.is_match(&format!("{} {}", s("language"), s("label"))) || CODE.is_match(&language) || URL.is_match(&s("url"))
}

/// isEnglishTrack
pub fn is_english(track: &Value) -> bool {
    static EN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^en").unwrap());
    static FORCED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)forced|sign").unwrap());
    let field = |k: &str| track.get(k).filter(|v| crate::ipc::truthy(v)).map(|v| crate::ipc::js_string(Some(v))).unwrap_or_default();
    EN.is_match(&field("language")) && !FORCED.is_match(&field("label"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoding() {
        assert_eq!(decode(&[0xff, 0xfe, b'a', 0]).0, "a");
        assert_eq!(decode("\u{feff}가".as_bytes()), ("가".to_string(), true));
        assert_eq!(decode(&[0xb0, 0xa1]).0, "가");
        assert_eq!(cue_text(" a \n\n<b> --> c "), "a\n&lt;b&gt; → c");
    }

    #[test]
    fn flix() {
        let html = r#"x subtitles:[{url:"https://a/ko.vtt",language:"ko",label:"Korean [x]"},{url:"https://a/en.srt",label:"English"}],y"#;
        let tracks = flix_tracks(html);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0]["label"], "Korean [x]");
        assert_eq!(tracks[1]["format"], "srt");
        assert_eq!(tracks[1]["language"], "und");
        assert!(is_korean(&tracks[0]));
    }

    #[test]
    fn translated_ass_keeps_positions() {
        let source = "[Script Info]\r\nPlayResX: 1920\r\n\r\n[Events]\r\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\nDialogue: 0,0:00:01.00,0:00:02.00,Sign,,0,0,0,,{\\an7\\pos(100,200)\\fs40}看板, です\r\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\i1}こんにちは{\\i0}\\N元気？\r\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\p1}m 0 0 l 10 10{\\p0}\r\nDialogue: 0,0:00:03.00,0:00:04.00,CN,,0,0,0,,你好\r\nComment: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,メモ";
        let out = rewrite_ass(source, |cue| match cue {
            "看板, です" => AssLine::Text("간판이다".into()),
            "こんにちは\n元気？" => AssLine::Text("안녕\n잘 지내?".into()),
            "你好" => AssLine::Drop,
            _ => AssLine::Keep,
        })
        .unwrap();
        let lines: Vec<&str> = out.split("\r\n").collect();
        assert_eq!(lines[5], "Dialogue: 0,0:00:01.00,0:00:02.00,Sign,,0,0,0,,{\\an7\\pos(100,200)\\fs40}간판이다");
        assert_eq!(lines[6], "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,안녕\\N잘 지내?");
        assert_eq!(lines[7], "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\p1}m 0 0 l 10 10{\\p0}");
        assert_eq!(lines[8], "Comment: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,メモ");
        assert_eq!(lines.len(), 9);
    }

    #[test]
    fn tv_caption_furigana_is_not_a_line() {
        assert!(is_ruby("{\\pos(212,353)\\fscx50\\fscy50}とつじょ"));
        assert_eq!(ass_cue_text("{\\pos(352,443)\\fscx50\\fscy50}ちきゅうがいせいめいたい"), "");
        assert!(!is_ruby("{\\pos(172,407)}＜突如{\\fscx50}　{\\fscx100}飛来した"));
        assert!(!is_ruby("{\\pos(252,377)\\fscy50}へぇ～。"));
        assert!(!is_ruby("{\\fscy50}今日"));
        let source = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:05.37,0:00:10.91,Default,,0000,0000,0000,,{\\pos(212,353)\\fscx50\\fscy50}とつじょ\nDialogue: 0,0:00:05.37,0:00:10.91,Default,,0000,0000,0000,,{\\pos(172,407)}＜突如飛来した";
        let out = rewrite_ass(source, |_| AssLine::Text("갑자기 날아온".into())).unwrap();
        assert_eq!(out.split("\r\n").collect::<Vec<_>>(), ["[Events]", "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text", "Dialogue: 0,0:00:05.37,0:00:10.91,Default,,0000,0000,0000,,{\\pos(172,407)}갑자기 날아온"]);
    }

    #[test]
    fn tv_caption_pieces_make_one_row() {
        let head = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
        let d = |t: &str, body: &str| format!("Dialogue: 0,{t},Default,,0000,0000,0000,,{body}\n");
        let (a, b) = ("0:00:03.10,0:00:05.61", "0:00:45.61,0:00:47.15");
        let source = [
            head.to_string(),
            d(a, "{\\pos(332,377)\\fscx50}（"),
            d(a, "{\\pos(352,377)}激しい風の音"),
            d(a, "{\\pos(592,377)\\fscx50}）"),
            d(a, "{\\pos(372,437)\\fscx50}（"),
            d(a, "{\\pos(392,437)}虫の羽音"),
            d(a, "{\\pos(552,437)\\fscx50}）"),
            d(b, "{\\pos(412,497)}あっ…"),
            d(b, "{\\pos(532,497)\\fscx50}。"),
        ]
        .concat();
        assert_eq!(ass_vtt_text(&source), "WEBVTT\n\n00:00:03.100 --> 00:00:05.610\n（激しい風の音）\n（虫の羽音）\n\n00:00:45.610 --> 00:00:47.150\nあっ…。\n");
    }

    #[test]
    fn tv_captions_get_no_ass_and_partial_tags_are_dropped() {
        let head = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
        let half = "{\\fscx50}　{\\fscx100}";
        let tv = format!("{head}Dialogue: 0,0:04:22.03,0:04:26.03,Default,,0000,0000,0000,,{{\\pos(252,497)\\fscx50}}（クリリン）{{\\fscx100}}悟飯{half}仙豆だ{half}食え{half}早く");
        assert!(rewrite_ass(&tv, |_| AssLine::Text("번역".into())).is_none());
        let source = format!("{head}Dialogue: 0,0:04:22.03,0:04:26.03,Default,,0000,0000,0000,,{{\\pos(252,497)\\fscx50\\c&H00FF00&}}（クリリン）{{\\fscx100}}悟飯");
        let out = rewrite_ass(&source, |_| AssLine::Text("번역".into())).unwrap();
        assert_eq!(out.split("\r\n").nth(2), Some("Dialogue: 0,0:04:22.03,0:04:26.03,Default,,0000,0000,0000,,{\\pos(252,497)\\c&H00FF00&}번역"));
    }

    #[test]
    fn smi_entities_and_tags() {
        let dir = std::env::temp_dir().join(format!("lilac-smi-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let smi = dir.join("sample.smi");
        let body = concat!(
            "<SAMI><BODY>\r\n",
            "<SYNC Start=1000><P Class=KRCC>Hello&NBSP;World<BR>&Lt;tag&GT; &QUOT;q&apos;</p>\r\n",
            "<SYNC Start=2500><P Class=KRCC>&amp;lt; &AMP;gt; &#x41;&#x62; &#65;&#98; --> ok</P>\r\n",
            "<SYNC Start=4000><P Class=KRCC>&nbsp;\r\n",
            "<SYNC Start=6000><P Class=KRCC>Last\r\nline",
            "</BODY></SAMI>"
        );
        std::fs::write(&smi, body).unwrap();
        let out = smi_to_vtt(&smi);
        let vtt = std::fs::read_to_string(&out).unwrap();
        assert_eq!(
            vtt,
            concat!(
                "WEBVTT\n\n",
                "1\n00:00:01.000 --> 00:00:02.500\nHello World\n&lt;tag&gt; \"q'\n\n",
                "2\n00:00:02.500 --> 00:00:04.000\n&amp;lt; &amp;gt; Ab Ab → ok\n\n",
                "4\n00:00:06.000 --> 00:00:11.000\nLast line\n"
            )
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore]
    fn smi_timing_2000_cues() {
        let dir = std::env::temp_dir().join(format!("lilac-smi-timing-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let smi = dir.join("bench.smi");
        let mut body = String::from("<SAMI><BODY>\r\n");
        for i in 0..2000u64 {
            body.push_str(&format!(
                "<SYNC Start={}><P Class=KRCC>대사&nbsp;{}<br>&lt;테스트&gt; &quot;인용&quot; &amp; &#65;\r\n",
                i * 1000,
                i
            ));
        }
        body.push_str("</BODY></SAMI>");
        std::fs::write(&smi, body).unwrap();
        let started = std::time::Instant::now();
        let out = smi_to_vtt(&smi);
        let elapsed = started.elapsed();
        let vtt = std::fs::read_to_string(&out).unwrap();
        assert!(vtt.starts_with("WEBVTT\n\n1\n"));
        assert!(vtt.contains("2000\n"));
        eprintln!("smi_timing_2000_cues: {:.2} ms", elapsed.as_secs_f64() * 1000.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
