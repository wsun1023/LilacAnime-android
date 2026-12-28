//! Community subtitle episode/post/file matching (electron/community-matching.cjs and main.cjs' titleScore /
//! hangulEditSimilarity / communityScore / communityPostTitle / communitySeasons / searchSeason / rankCommunityPosts).

use crate::ipc::meta::titles::{community_season, has_hangul, is_hangul, js_len, js_space, js_trim, nfkc, simple_title, title_season};
use crate::ipc::sites::by;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

fn prev_char(s: &str, byte_idx: usize) -> Option<char> {
    s[..byte_idx].chars().next_back()
}

fn next_char(s: &str, byte_idx: usize) -> Option<char> {
    s[byte_idx..].chars().next()
}

fn is_digit_or_dot(c: char) -> bool {
    c.is_ascii_digit() || c == '.'
}

fn is_alnum_ascii(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

// --- Title scoring (main.cjs) --------------------------------------------------------------------------------------

pub fn title_key(value: &str) -> String {
    let clean = simple_title(value);
    let hangul: String = clean.chars().filter(|&c| is_hangul(c)).collect();
    if js_len(&hangul) >= 2 {
        hangul
    } else {
        clean.chars().filter(|c| !js_space(*c)).collect()
    }
}

pub fn title_score(target: &str, candidate: &str) -> f64 {
    let (ka, kb) = (title_key(target), title_key(candidate));
    if ka.is_empty() || kb.is_empty() {
        return 0.0;
    }
    if ka == kb {
        return 1.0;
    }
    if ka.contains(&kb) || kb.contains(&ka) {
        let (la, lb) = (js_len(&ka) as f64, js_len(&kb) as f64);
        return la.min(lb) / la.max(lb);
    }
    let uniq_words = |t: &str| -> Vec<String> {
        let mut out = Vec::new();
        for w in simple_title(t).split(' ').filter(|w| !w.is_empty()) {
            if !out.iter().any(|x| x == w) {
                out.push(w.to_string());
            }
        }
        out
    };
    let (a, b) = (uniq_words(target), uniq_words(candidate));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let found = |x: &str, list: &[String]| {
        list.iter().any(|y| js_len(x).min(js_len(y)) >= 2 && (y.contains(x) || x.contains(y.as_str())))
    };
    let missing_a = a.iter().filter(|x| js_len(x) >= 2 && !found(x, &b)).count();
    let missing_b = b.iter().filter(|y| js_len(y) >= 2 && !found(y, &a)).count();
    if missing_a > 0 && missing_b > 0 {
        return 0.0;
    }
    ((a.len() - missing_a) as f64 / a.len() as f64).min((b.len() - missing_b) as f64 / b.len() as f64)
}

pub fn hangul_edit_similarity(first: &str, second: &str) -> (f64, f64) {
    static KEEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^가-힣a-z0-9\p{Han}\p{Hiragana}\p{Katakana}]").unwrap());
    let clean = |v: &str| -> Vec<char> {
        let nfc: String = v.to_lowercase().nfc().collect();
        KEEP.replace_all(&nfc, "").chars().collect()
    };
    let (a, b) = (clean(first), clean(second));
    if a.is_empty() || b.is_empty() {
        return (0.0, f64::INFINITY);
    }
    if a == b {
        return (1.0, 0.0);
    }
    let jamo = |c: char| -> Option<(u32, u32, u32)> {
        let code = (c as u32).checked_sub(0xac00)?;
        (code < 11172).then_some((code / 588, (code / 28) % 21, code % 28))
    };
    let cost = |x: char, y: char| -> f64 {
        if x == y {
            return 0.0;
        }
        match (jamo(x), jamo(y)) {
            (Some(p), Some(q)) => (if p.0 != q.0 { 0.4 } else { 0.0 }) + (if p.1 != q.1 { 0.3 } else { 0.0 }) + (if p.2 != q.2 { 0.3 } else { 0.0 }),
            _ => 1.0,
        }
    };
    let mut prev: Vec<f64> = (0..=b.len()).map(|i| i as f64).collect();
    for (i, &ac) in a.iter().enumerate() {
        let mut curr = vec![0.0; b.len() + 1];
        curr[0] = (i + 1) as f64;
        for (j, &bc) in b.iter().enumerate() {
            curr[j + 1] = (prev[j + 1] + 1.0).min(curr[j] + 1.0).min(prev[j] + cost(ac, bc));
        }
        prev = curr;
    }
    let dist = prev[b.len()];
    let sim = (1.0 - dist / (a.len().max(b.len()) as f64)).max(0.0);
    (sim, dist)
}

/// Transliterates Hangul syllables to Revised Romanization while preserving ASCII alphanumerics,
/// for mixed-script titles like "BanG Dream! YUME∞MITA" vs "BanG Dream! 유메∞미타".
fn romanize_mixed(value: &str) -> String {
    const CHO: [&str; 19] = ["g", "kk", "n", "d", "tt", "r", "m", "b", "pp", "s", "ss", "", "j", "jj", "ch", "k", "t", "p", "h"];
    const JUNG: [&str; 21] = ["a", "ae", "ya", "yae", "eo", "e", "yeo", "ye", "o", "wa", "wae", "oe", "yo", "u", "wo", "we", "wi", "yu", "eu", "ui", "i"];
    const JONG: [&str; 28] = ["", "k", "k", "k", "n", "n", "n", "t", "l", "l", "l", "l", "l", "l", "l", "l", "m", "p", "p", "t", "t", "ng", "t", "t", "k", "t", "p", "t"];
    let clean = simple_title(value);
    let mut out = String::with_capacity(clean.len() * 2);
    for c in clean.chars() {
        if let Some(code) = (c as u32).checked_sub(0xac00).filter(|&n| n < 11172) {
            out.push_str(CHO[(code / 588) as usize]);
            out.push_str(JUNG[((code / 28) % 21) as usize]);
            out.push_str(JONG[(code % 28) as usize]);
        } else if c.is_ascii_alphanumeric() {
            out.push(c);
        }
    }
    out
}

pub fn community_score(target: &str, candidate: &str) -> f64 {
    static TILDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[~〜～][^~〜～]*[~〜～]").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
    let bare = |v: &str| {
        let t = TILDE.replace_all(v, " ");
        js_trim(&SPACES.replace_all(&t, " ")).to_string()
    };
    let (bt, bc) = (bare(target), bare(candidate));
    let score = title_score(target, candidate).max(title_score(&bt, &bc));
    let (a, b) = (title_key(&bt), title_key(&bc));
    let (short, long) = if js_len(&a) < js_len(&b) { (&a, &b) } else { (&b, &a) };
    let mut best = if js_len(short) >= 4 && short.chars().all(is_hangul) && long.starts_with(short.as_str()) {
        score.max(0.6)
    } else {
        score
    };
    let va = a.replace("카구야", "가구야");
    let vb = b.replace("카구야", "가구야");
    let (sim, dist) = hangul_edit_similarity(&va, &vb);
    if sim >= 0.75 && dist <= 1.5 {
        best = best.max(sim);
    }
    if best < 0.52 && has_hangul(&bt) != has_hangul(&bc) {
        let (ra, rb) = (romanize_mixed(&bt), romanize_mixed(&bc));
        if ra.len() >= 4 && rb.len() >= 4 {
            if ra == rb {
                best = 1.0;
            } else {
                let (rsim, rdist) = hangul_edit_similarity(&ra, &rb);
                if rsim >= 0.85 && rdist <= 2.0 {
                    best = best.max(rsim);
                }
            }
        }
    }
    if spin_off(target, candidate) {
        best = best.min(0.5);
    }
    best
}

/// `candidate` is `target` followed by two or more Hangul letters of its own, and matches it only by that start
/// ("주술회전 사멸회유 전편" for "주술회전").
pub fn extends_title(target: &str, candidate: &str) -> bool {
    let (kt, kc) = (title_key(target), title_key(candidate));
    js_len(&kt) >= 2 && kc.starts_with(kt.as_str()) && kc[kt.len()..].chars().filter(|&c| is_hangul(c)).count() >= 2 && title_score(target, candidate) < 0.52
}

/// One title holds the other after two or more Hangul letters of its own ("비질랜티~나의 히어로 아카데미아 ILLEGALS~"
/// holds "나의 히어로 아카데미아"): another work of the series, not the same one.
fn spin_off(a: &str, b: &str) -> bool {
    let (ka, kb) = (title_key(a), title_key(b));
    let (short, long) = if js_len(&ka) < js_len(&kb) { (&ka, &kb) } else { (&kb, &ka) };
    if js_len(short) < 4 || !short.chars().all(is_hangul) {
        return false;
    }
    long.find(short.as_str()).is_some_and(|at| long[..at].chars().filter(|&c| is_hangul(c)).count() >= 2)
}

pub fn community_seasons(text: &str) -> HashSet<u32> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+)[\s\u{feff}]*기").unwrap());
    let value = nfkc(text);
    let mut listed = HashSet::new();
    for c in RE.captures_iter(&value) {
        let end = c.get(0).unwrap().end();
        if next_char(&value, end).is_some_and(is_hangul) {
            continue;
        }
        if let Ok(n) = c[1].parse::<u32>() {
            listed.insert(n);
        }
    }
    if listed.len() > 1 {
        listed
    } else {
        let mut one = HashSet::new();
        one.insert(community_season(text).unwrap_or(1));
        one
    }
}

pub fn search_season(title: &str, original_title: &str) -> Option<u32> {
    if let Some(own) = community_season(title) {
        return Some(own);
    }
    let season = title_season(original_title)?;
    if has_hangul(title) {
        let norm = nfkc(title);
        let trimmed = norm.trim_end_matches(js_space);
        let s_str = season.to_string();
        if let Some(prefix) = trimmed.strip_suffix(&s_str) {
            if prefix.chars().next_back().is_none_or(|c| !c.is_ascii_digit()) {
                return None;
            }
        }
    }
    Some(season)
}

// --- Episode parsing (community-matching.cjs) ----------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct Episodes {
    pub list: Vec<f64>,
    pub ranges: Vec<(f64, f64)>,
}

impl Episodes {
    pub fn has(&self, episode: f64) -> bool {
        self.list.contains(&episode) || self.ranges.iter().any(|&(a, b)| episode >= a && episode <= b)
    }
    pub fn any(&self) -> bool {
        !self.list.is_empty() || !self.ranges.is_empty()
    }
}

pub fn community_episodes(text: &str) -> Episodes {
    static RANGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)[\s\u{feff}]*(?:화|회|편)?[\s\u{feff}]*[~∼〜～–—-][\s\u{feff}]*(\d+(?:\.\d+)?)[\s\u{feff}]*(?:화|회|편)").unwrap());
    static LIST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"((?:\d+(?:\.\d+)?[\s\u{feff}]*[,、&/+·・][\s\u{feff}]*)*\d+(?:\.\d+)?)[\s\u{feff}]*(?:화|회|편)").unwrap());
    static CHAPTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)[\s\u{feff}]*장").unwrap());
    static EP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)ep(?:isode)?[\s\u{feff}]*\.?[\s\u{feff}]*(\d+(?:\.\d+)?)").unwrap());
    static SEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[,、&/+·・]").unwrap());

    let value = nfkc(text);
    let mut ranges = Vec::new();
    let mut remaining = String::with_capacity(value.len());
    let mut last = 0;
    for c in RANGE.captures_iter(&value) {
        let m = c.get(0).unwrap();
        if prev_char(&value, m.start()).is_some_and(is_digit_or_dot) {
            continue;
        }
        let a: f64 = c[1].parse().unwrap_or(f64::NAN);
        let b: f64 = c[2].parse().unwrap_or(f64::NAN);
        if a <= b {
            ranges.push((a, b));
        }
        remaining.push_str(&value[last..m.start()]);
        remaining.push(' ');
        last = m.end();
    }
    remaining.push_str(&value[last..]);

    let mut list: Vec<f64> = Vec::new();
    let mut push_uniq = |n: f64| {
        if !n.is_nan() && !list.contains(&n) {
            list.push(n);
        }
    };
    for c in LIST.captures_iter(&remaining) {
        let m = c.get(0).unwrap();
        if prev_char(&remaining, m.start()).is_some_and(is_digit_or_dot) {
            continue;
        }
        for part in SEP.split(&c[1]) {
            if let Ok(n) = js_trim(part).parse::<f64>() {
                push_uniq(n);
            }
        }
    }
    for c in EP.captures_iter(&value) {
        let m = c.get(0).unwrap();
        if next_char(&value, m.end()).is_some_and(is_digit_or_dot) {
            continue;
        }
        if let Ok(n) = c[1].parse::<f64>() {
            push_uniq(n);
        }
    }
    drop(push_uniq);
    if list.is_empty() && ranges.is_empty() {
        for c in CHAPTER.captures_iter(&remaining) {
            let m = c.get(0).unwrap();
            if prev_char(&remaining, m.start()).is_some_and(is_digit_or_dot) || next_char(&remaining, m.end()).is_some_and(is_hangul) {
                continue;
            }
            if let Ok(n) = c[1].parse::<f64>() {
                if !n.is_nan() && !list.contains(&n) {
                    list.push(n);
                }
            }
        }
    }
    Episodes { list, ranges }
}

fn match_trailing_episode(norm: &str) -> Option<(usize, String)> {
    static TRAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s\u{feff}]+(\d{1,3}(?:\.\d+)?)[\s\u{feff}]*(?:\((?:끝|완|完)\))?[\s\u{feff}]*(?:자막)?[\s\u{feff}]*$").unwrap());
    static TRAIL_PAREN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)[\s\u{feff}]*\([\s\u{feff}]*(\d{1,3}(?:\.\d+)?(?:[\s\u{feff}]*[~∼〜～–—-][\s\u{feff}]*\d{1,3}(?:\.\d+)?)?)[\s\u{feff}]*\)[\s\u{feff}]*(?:\((?:끝|완|完)\))?[\s\u{feff}]*(?:자막)?[\s\u{feff}]*$").unwrap()
    });
    if let Some(cap) = TRAIL.captures(norm) {
        let start = cap.get(0)?.start();
        let before = norm[..start].to_lowercase();
        for bad in ["season", "시즌", "part", "파트", "vol.", "vol", "제"] {
            if before.ends_with(bad) {
                return None;
            }
        }
        return Some((start, cap[1].to_string()));
    }
    let cap = TRAIL_PAREN.captures(norm)?;
    let start = cap.get(0)?.start();
    Some((start, cap[1].to_string()))
}

pub fn community_post_episodes(title: &str) -> Episodes {
    let episodes = community_episodes(title);
    if episodes.any() {
        return episodes;
    }
    let norm = nfkc(title);
    if let Some((_, num)) = match_trailing_episode(&norm) {
        community_episodes(&format!("{num}화"))
    } else {
        episodes
    }
}

pub fn community_title(text: &str) -> String {
    static RANGE_HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(?:\.\d+)?[\s\u{feff}]*(?:화|회|편)?[\s\u{feff}]*[~∼〜～–—\-,、&/+·・][\s\u{feff}]*").unwrap());
    static MARKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\d+(?:\.\d+)?[\s\u{feff}]*(?:화|회|편)|(?-u:\b)ep(?:isode)?[\s\u{feff}]*\.?[\s\u{feff}]*\d+(?:\.\d+)?|\((?:끝|완|完)\)|작업[\s\u{feff}]*중|블루레이판|자막").unwrap());
    static CHAPTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(?:\.\d+)?[\s\u{feff}]*장").unwrap());
    let norm = nfkc(text);
    // Remove range/list heads only when followed by a digit: `(?=\d)`
    let mut stripped = String::with_capacity(norm.len());
    let mut last = 0;
    for m in RANGE_HEAD.find_iter(&norm) {
        if next_char(&norm, m.end()).is_some_and(|c| c.is_ascii_digit()) {
            stripped.push_str(&norm[last..m.start()]);
            last = m.end();
        }
    }
    stripped.push_str(&norm[last..]);
    let cleaned = MARKS.replace_all(&stripped, " ");
    let mut no_ch = String::with_capacity(cleaned.len());
    let mut last_ch = 0;
    for m in CHAPTER.find_iter(&cleaned) {
        if !prev_char(&cleaned, m.start()).is_some_and(is_digit_or_dot) && !next_char(&cleaned, m.end()).is_some_and(is_hangul) {
            no_ch.push_str(&cleaned[last_ch..m.start()]);
            no_ch.push(' ');
            last_ch = m.end();
        }
    }
    no_ch.push_str(&cleaned[last_ch..]);
    js_trim(&no_ch).to_string()
}

pub fn community_post_title(title: &str) -> String {
    let norm = nfkc(title);
    let without_trail = match match_trailing_episode(&norm) {
        Some((start, _)) => format!("{} ", &norm[..start]),
        None => norm,
    };
    community_title(&without_trail)
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileEpisode {
    pub episode: Option<f64>,
    pub season: Option<u32>,
}

pub fn community_file_episode(file: &str) -> FileEpisode {
    static EXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.[a-z0-9]+$").unwrap());
    static CRC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\[[0-9a-f]{8}\]").unwrap());
    static TECH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\d{3,4}[pi]|[xh]\.?26[45]|(?:19|20)\d{2}").unwrap());
    static KI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+[\s\u{feff}]*기").unwrap());
    static TRAIL_SEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ ._-]+$").unwrap());
    static SEASON_EP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z0-9])s(\d{1,2})(?:[ ._-]*e|[\s\u{feff}]+-[\s\u{feff}]+)(\d+(?:\.\d+)?)").unwrap());
    static EXPLICIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z])(?:episode|ep|e|chapter|ch)[ ._-]*(\d+(?:\.\d+)?)").unwrap());
    static END_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\((?:끝|완|完|end|fin)\)").unwrap());
    static BRACKET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]*\]|\([^)]*\)").unwrap());
    static BARE_NUM_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[\[(][\s\u{feff}]*\d+(?:\.\d+)?(?:v\d+)?[\s\u{feff}]*[\])]$").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
    static NON_EP_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)(?:no|vol|volume|part|cour|season|movie|level|lv)[\s\u{feff}.]*\d+$").unwrap());
    static BARE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[\s\u{feff}_.\-\[\](])(\d+(?:\.\d+)?)(?:v\d+)?[\s\u{feff}\])]*$").unwrap());
    static GLUED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[\s\u{feff}_.-])(\d+(?:\.\d+)?)(?:v\d+)?_?[A-Z][A-Za-z0-9-]*$").unwrap());
    static HANGUL_NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[가-힣](\d{2,3})$").unwrap());

    let normalized = file.replace('\\', "/");
    let base = normalized.rsplit('/').next().unwrap_or(&normalized);
    let step = nfkc(base);
    let step = EXT.replace(&step, "");
    let step = CRC.replace_all(&step, " ");
    // TECH with lookaround (?<![a-z0-9])...(?![a-z0-9])
    let mut no_tech = String::with_capacity(step.len());
    let mut last = 0;
    for m in TECH.find_iter(&step) {
        if !prev_char(&step, m.start()).is_some_and(is_alnum_ascii) && !next_char(&step, m.end()).is_some_and(is_alnum_ascii) {
            no_tech.push_str(&step[last..m.start()]);
            no_tech.push(' ');
            last = m.end();
        }
    }
    no_tech.push_str(&step[last..]);
    let step = KI.replace_all(&no_tech, " ");
    let step = TRAIL_SEP.replace(&step, "");
    let name = js_trim(&step);

    if let Some(c) = SEASON_EP.captures(name) {
        return FileEpisode { episode: c[2].parse().ok(), season: c[1].parse().ok() };
    }
    for c in EXPLICIT.captures_iter(name) {
        let end = c.get(0).unwrap().end();
        if !next_char(name, end).is_some_and(is_digit_or_dot) {
            return FileEpisode { episode: c[1].parse().ok(), season: None };
        }
    }
    let korean = community_episodes(name);
    if korean.list.len() == 1 {
        return FileEpisode { episode: Some(korean.list[0]), season: None };
    }
    let tail = END_TAG.replace_all(name, "");
    let tail = BRACKET.replace_all(&tail, |c: &regex::Captures| {
        let tag = &c[0];
        if BARE_NUM_TAG.is_match(tag) { tag.to_string() } else { " ".to_string() }
    });
    let tail = SPACES.replace_all(&tail, " ");
    let tail = js_trim(&tail);
    if NON_EP_PREFIX.is_match(tail) {
        return FileEpisode { episode: None, season: None };
    }
    if let Some(c) = BARE.captures(tail) {
        return FileEpisode { episode: c[1].parse().ok(), season: None };
    }
    if let Some(c) = GLUED.captures(tail) {
        return FileEpisode { episode: c[1].parse().ok(), season: None };
    }
    if let Some(c) = HANGUL_NUM.captures(tail) {
        return FileEpisode { episode: c[1].parse().ok(), season: None };
    }
    FileEpisode { episode: None, season: None }
}

pub fn community_link_episodes(label: &str) -> Episodes {
    static SIZE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\d+(?:\.\d+)?[\s\u{feff}]*[KMG]B(?-u:\b)").unwrap());
    static EXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(?:zip|7z|rar|ass|ssa|srt|vtt|smi)$").unwrap());
    static RANGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d{1,3})[\s\u{feff}]*[~∼〜～–—-][\s\u{feff}]*(\d{1,3})").unwrap());
    // "S2", "시즌 2", "Season 2" before the episodes ("작품 S2 02 SubsPlease"): a season, read by link_season.
    static SEASON_MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)s\d{1,2}(?-u:\b)|(?:시즌|season)[\s\u{feff}]*\d{1,2}").unwrap());

    let norm = nfkc(label);
    let step = SIZE.replace_all(&norm, " ");
    let trimmed = js_trim(&step);
    let text = EXT.replace(trimmed, "");
    let text = SEASON_MARK.replace_all(&text, " ");
    // One episode then the release ("작품 04 SubsPlease", "작품 2기 05 ToonsHub(DSNP)").
    static EPISODE_THEN_RELEASE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[\s\u{feff}])(\d{1,3}(?:\.\d)?)(?:v\d+)?[\s\u{feff}]+[A-Za-z][A-Za-z0-9().\-]*$").unwrap());
    let marked = community_episodes(&text);
    if marked.any() {
        return marked;
    }
    for c in RANGE.captures_iter(&text) {
        let m = c.get(0).unwrap();
        if prev_char(&text, m.start()).is_some_and(is_digit_or_dot) || next_char(&text, m.end()).is_some_and(is_digit_or_dot) {
            continue;
        }
        // Negative lookbehind for `(?:^|[^a-z])[se]` (case-insensitive)
        if let Some(p1) = prev_char(&text, m.start()) {
            if matches!(p1, 's' | 'S' | 'e' | 'E') {
                let p1_start = m.start() - p1.len_utf8();
                if prev_char(&text, p1_start).is_none_or(|p2| !p2.is_ascii_alphabetic()) {
                    continue;
                }
            }
        }
        let a: f64 = c[1].parse().unwrap_or(f64::NAN);
        let b: f64 = c[2].parse().unwrap_or(f64::NAN);
        if a < b {
            return community_episodes(&format!("{}~{}화", crate::ipc::js_number_format(a), crate::ipc::js_number_format(b)));
        }
    }
    if let Some(c) = EPISODE_THEN_RELEASE.captures(js_trim(&text)) {
        return community_episodes(&format!("{}화", &c[1]));
    }
    match community_file_episode(&text).episode {
        Some(ep) => community_episodes(&format!("{}화", crate::ipc::js_number_format(ep))),
        None => Episodes::default(),
    }
}

pub fn is_community_font(label: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)폰트|font").unwrap());
    RE.is_match(label)
}

pub fn is_community_final(title: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)完|終|끝|완결|전체|통합|\([\s\u{feff}]*완[!~]*[\s\u{feff}]*\)|(?-u:\b)(?:end|fin|complete)(?-u:\b)").unwrap());
    RE.is_match(title)
}

pub fn is_community_cumulative(label: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"포함|누적|전체|통합|모음").unwrap());
    RE.is_match(label)
}

fn declared_size(label: &str) -> f64 {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(\d+(?:\.\d+)?)[\s\u{feff}]*([KMG])B(?-u:\b)").unwrap());
    let Some(c) = RE.captures(label) else { return 0.0 };
    let val: f64 = c[1].parse().unwrap_or(0.0);
    let mul = match c[2].to_ascii_uppercase().as_str() {
        "K" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        _ => 1.0,
    };
    val * mul
}

pub fn link_season(label: &str) -> Option<u32> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(\d+)[\s\u{feff}]*기|(?:^|[^a-z0-9])s(\d{1,2})|(?:season|시즌)[\s\u{feff}]*(\d+)").unwrap());
    static DASH_NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s\u{feff}]*[~∼〜～–—-][\s\u{feff}]*\d").unwrap());
    let norm = nfkc(label);
    for c in RE.captures_iter(&norm) {
        let end = c.get(0).unwrap().end();
        if let Some(m) = c.get(1) {
            if next_char(&norm, end).is_some_and(is_hangul) {
                continue;
            }
            if let Ok(n) = m.as_str().parse::<u32>() {
                return Some(n);
            }
        } else if let Some(m) = c.get(2) {
            if next_char(&norm, end).is_some_and(is_digit_or_dot) || DASH_NUM.is_match(&norm[end..]) {
                continue;
            }
            if let Ok(n) = m.as_str().parse::<u32>() {
                return Some(n);
            }
        } else if let Some(m) = c.get(3) {
            if let Ok(n) = m.as_str().parse::<u32>() {
                return Some(n);
            }
        }
    }
    None
}

#[derive(Clone, Debug)]
pub struct Anchor {
    pub href: String,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct PlannedLink {
    pub href: String,
    pub label: String,
    pub exact: bool,
    pub tier: usize,
    pub font: bool,
}

#[derive(Clone, Debug)]
pub struct LinkPlan {
    pub tiers: Vec<Vec<PlannedLink>>,
    pub fonts: Vec<Anchor>,
}

pub fn plan_community_links(title: &str, title_episodes: &Episodes, anchors_in: &[Anchor], episode: f64, season: Option<u32>) -> LinkPlan {
    let mut anchors: Vec<Anchor> = anchors_in.to_vec();
    if let Some(s) = season {
        let own: Vec<Anchor> = anchors.iter().filter(|a| link_season(&a.label) == Some(s)).cloned().collect();
        if !own.is_empty() && own.len() < anchors.len() {
            let named = plan_community_links(title, title_episodes, &own, episode, None);
            if s > 1 {
                return named;
            }
            let rest_in: Vec<Anchor> = anchors.iter().filter(|a| link_season(&a.label).is_none()).cloned().collect();
            let rest = plan_community_links(title, title_episodes, &rest_in, episode, None);
            let mut tiers = named.tiers;
            tiers.extend(rest.tiers);
            let mut fonts = named.fonts;
            fonts.extend(rest.fonts);
            return LinkPlan { tiers, fonts };
        }
        anchors.retain(|a| link_season(&a.label).unwrap_or(s) == s);
    }

    let fonts: Vec<Anchor> = anchors.iter().filter(|a| is_community_font(&a.label)).cloned().collect();
    let title_names = title_episodes.any();
    let title_has = title_episodes.has(episode);
    let title_only = title_has && title_episodes.list.len() == 1 && title_episodes.ranges.is_empty();
    let max_ep = title_episodes
        .list
        .iter()
        .copied()
        .chain(title_episodes.ranges.iter().map(|r| r.1))
        .fold(f64::NEG_INFINITY, f64::max);
    let last_post = title_names && !title_has && is_community_final(title) && episode <= max_ep;
    let later_post = title_names && !title_has && title_episodes.list.len() == 1 && title_episodes.ranges.is_empty() && episode < title_episodes.list[0];
    let cumulative = |a: &Anchor| later_post && (declared_size(&a.label) >= 90e3 || is_community_cumulative(&a.label));

    let mut tiers: [Vec<PlannedLink>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for anchor in anchors.iter().filter(|a| !is_community_font(&a.label)) {
        let named = community_link_episodes(&anchor.label);
        if named.any() {
            if !named.has(episode) {
                if title_only {
                    tiers[1].push(PlannedLink {
                        href: anchor.href.clone(),
                        label: anchor.label.clone(),
                        exact: named.list.len() == 1 && named.ranges.is_empty(),
                        tier: 1,
                        font: false,
                    });
                } else if cumulative(anchor) && named.list.len() == 1 && named.list[0] == title_episodes.list[0] {
                    tiers[2].push(PlannedLink { href: anchor.href.clone(), label: anchor.label.clone(), exact: false, tier: 2, font: false });
                }
                continue;
            }
            let alone = named.list.len() == 1 && named.ranges.is_empty();
            let t = if alone { 0 } else { 1 };
            tiers[t].push(PlannedLink { href: anchor.href.clone(), label: anchor.label.clone(), exact: alone, tier: t, font: false });
        } else if !title_names || title_has || last_post {
            let t = if title_only { 0 } else { 2 };
            tiers[t].push(PlannedLink { href: anchor.href.clone(), label: anchor.label.clone(), exact: title_only, tier: t, font: false });
        } else if cumulative(anchor) {
            tiers[2].push(PlannedLink { href: anchor.href.clone(), label: anchor.label.clone(), exact: false, tier: 2, font: false });
        }
    }
    let tiers: Vec<Vec<PlannedLink>> = tiers.into_iter().filter(|t| !t.is_empty()).collect();
    LinkPlan { tiers, fonts }
}

// --- File selection (pickCommunityFile / selectCommunityFile) ------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CandidateFile {
    pub file: String,
    pub name: String,
    pub size: u64,
}

fn is_community_extra(name: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)non-?telop|textless|tokuten|preview|trailer|논텔롭|예고편|특전").unwrap());
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)NC(?:OP|ED)|PV|CM").unwrap());
    if RE.is_match(name) {
        return true;
    }
    for m in WORD.find_iter(name) {
        if !prev_char(name, m.start()).is_some_and(is_alnum_ascii) && !next_char(name, m.end()).is_some_and(is_alnum_ascii) {
            return true;
        }
    }
    false
}

/// OAD/OVA, specials and side stories: after a regular episode of the same number ("OAD 01화" after "01화 자막").
fn is_community_special(name: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z])(?:oad|ova|sp|special|specials)(?:[^a-z]|$)|스페셜|특별편|번외").unwrap());
    RE.is_match(&nfkc(name))
}

fn series_episodes(items: &[(usize, &CandidateFile)]) -> HashMap<usize, f64> {
    static EXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.[a-z0-9]+$").unwrap());
    static NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(?:\.\d+)?").unwrap());
    let mut groups: HashMap<String, Vec<(usize, Vec<f64>)>> = HashMap::new();
    for &(idx, item) in items {
        let base = EXT.replace(&nfkc(&item.name), "").into_owned();
        let key = NUM.replace_all(&base, "#").to_lowercase();
        let nums: Vec<f64> = NUM.find_iter(&base).filter_map(|m| m.as_str().parse::<f64>().ok()).collect();
        groups.entry(key).or_default().push((idx, nums));
    }
    let mut found = HashMap::new();
    for list in groups.values() {
        if list.len() < 2 {
            continue;
        }
        let n_len = list[0].1.len();
        let varying: Vec<usize> = (0..n_len)
            .filter(|&col| {
                let mut distinct: Vec<f64> = Vec::new();
                for (_, nums) in list {
                    let v = nums.get(col).copied().unwrap_or(f64::NAN);
                    if !distinct.iter().any(|&x| x == v || (x.is_nan() && v.is_nan())) {
                        distinct.push(v);
                    }
                }
                distinct.len() > 1
            })
            .collect();
        if varying.len() == 1 {
            let col = varying[0];
            for (idx, nums) in list {
                if let Some(&n) = nums.get(col) {
                    found.insert(*idx, n);
                }
            }
        }
    }
    found
}

fn numbered_pool(files: &[CandidateFile], season: Option<u32>) -> Vec<(CandidateFile, FileEpisode)> {
    let mut pool: Vec<(CandidateFile, FileEpisode)> = files
        .iter()
        .filter(|item| !is_community_extra(&item.name))
        .map(|item| (item.clone(), community_file_episode(&item.name)))
        .filter(|(_, parsed)| match (season, parsed.season) {
            (Some(s), Some(ps)) => ps == s,
            _ => true,
        })
        .collect();
    let unnumbered: Vec<(usize, &CandidateFile)> = pool.iter().enumerate().filter(|(_, (_, p))| p.episode.is_none()).map(|(i, (f, _))| (i, f)).collect();
    let inferred = series_episodes(&unnumbered);
    for (idx, ep) in inferred {
        pool[idx].1.episode = Some(ep);
    }
    pool
}

fn file_quality(name: &str) -> i64 {
    static REV: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:\d|[ _.-])v(\d+)").unwrap());
    let ext = match name.rfind('.') {
        Some(i) if i > 0 => name[i + 1..].to_ascii_lowercase(),
        _ => String::new(),
    };
    let base = match ext.as_str() {
        "ass" => 50,
        "ssa" => 40,
        "srt" => 30,
        "vtt" => 20,
        "smi" => 10,
        _ => 0,
    };
    let rev = REV
        .captures_iter(name)
        .find(|c| next_char(name, c.get(0).unwrap().end()).is_none_or(|ch| matches!(ch, ' ' | '.' | '_' | ']' | '-')))
        .and_then(|c| c[1].parse::<i64>().ok())
        .unwrap_or(0)
        .min(9);
    base + rev
}

pub fn select_community_file(files: &[CandidateFile], episode: f64, strict: bool, bundle: bool, season: Option<u32>) -> Option<CandidateFile> {
    let pool = numbered_pool(files, season);
    let rank = |mut list: Vec<(CandidateFile, FileEpisode)>| -> Option<CandidateFile> {
        list.sort_by(|(af, ap), (bf, bp)| {
            let marked = |p: &FileEpisode| -> i32 {
                match season {
                    Some(s) => i32::from(p.season == Some(s)),
                    None => -i32::from(p.season.unwrap_or(1) > 1),
                }
            };
            marked(bp)
                .cmp(&marked(ap))
                .then_with(|| is_community_special(&af.name).cmp(&is_community_special(&bf.name)))
                .then_with(|| file_quality(&bf.name).cmp(&file_quality(&af.name)))
                .then_with(|| bf.size.cmp(&af.size))
        });
        list.into_iter().next().map(|(f, _)| f)
    };
    let exact: Vec<(CandidateFile, FileEpisode)> = pool.iter().filter(|(_, p)| p.episode == Some(episode)).cloned().collect();
    if !exact.is_empty() {
        return rank(exact);
    }
    let unnumbered: Vec<(CandidateFile, FileEpisode)> = pool.iter().filter(|(_, p)| p.episode.is_none()).cloned().collect();
    if !strict || (!bundle && episode == 1.0 && unnumbered.len() == pool.len()) {
        return rank(unnumbered);
    }
    None
}

pub fn pick_community_file(files: &[CandidateFile], episode: f64, exact: bool, strict: bool, bundle: bool, season: Option<u32>) -> Option<CandidateFile> {
    if let Some(found) = select_community_file(files, episode, true, true, season) {
        return Some(found);
    }
    if exact {
        let pool = numbered_pool(files, season);
        let mut numbers: Vec<Option<f64>> = Vec::new();
        for (_, p) in &pool {
            if !numbers.contains(&p.episode) {
                numbers.push(p.episode);
            }
        }
        if numbers.len() == 1 {
            let only = numbers[0].unwrap_or(episode);
            return select_community_file(files, only, false, false, season);
        }
    }
    select_community_file(files, episode, strict, bundle, season)
}

/// Round score diff as JS `Math.round((b - a) * 20)`.
pub fn round_score_diff(b: f64, a: f64) -> std::cmp::Ordering {
    let v = ((b - a) * 20.0 + 0.5).floor();
    by(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episodes_and_files() {
        let eps = community_episodes("1~3화, 5화");
        assert!(eps.has(2.0));
        assert!(eps.has(5.0));
        assert!(!eps.has(4.0));
        assert_eq!(community_file_episode("[SubsPlease] Show - 02 (1080p) [ABCDEF12].ass"), FileEpisode { episode: Some(2.0), season: None });
        assert_eq!(community_file_episode("Show.S02E05.1080p.srt"), FileEpisode { episode: Some(5.0), season: Some(2) });
        assert_eq!(community_file_episode("약사의 혼잣말03.smi"), FileEpisode { episode: Some(3.0), season: None });
        assert_eq!(community_file_episode("Show - 01SubsPlease.ass"), FileEpisode { episode: Some(1.0), season: None });
        assert_eq!(community_file_episode("Princess Principal Crown Handler Ch4.ass"), FileEpisode { episode: Some(4.0), season: None });
        assert_eq!(community_episodes("프린세스 프린서플 Crown Handler 4장 자막").list, vec![4.0]);
        assert!(!community_episodes("100장의 사진").any());
        assert_eq!(community_post_episodes("히로아카7 20").list, vec![20.0]);
        assert_eq!(community_post_episodes("전생 귀족, 감정 스킬로 성공하다 제3기 자막 (1)").list, vec![1.0]);
        assert_eq!(community_post_episodes("[完] 전생 귀족, 감정 스킬로 성공하다 제3기 자막 (12)").list, vec![12.0]);
        assert!(!community_post_episodes("마도구사 달리아는 고개 숙이지 않아 (2024)").any());
        assert!(community_score(&community_title("전생 귀족, 감정 스킬로 성공하다 3기"), &community_post_title("전생 귀족, 감정 스킬로 성공하다 제3기 자막 (1)")) >= 0.75);
        assert!(community_score(&community_title("BanG Dream! YUME∞MITA"), &community_post_title("BanG Dream! 유메∞미타 13화(끝) 자막")) >= 0.9);
        assert!(community_score(&community_title("BanG Dream! YUME∞MITA"), &community_post_title("BanG Dream! Ave Mujica 13화 자막")) < 0.52);
        assert!(community_score("카구야 님은 고백받고 싶어", "가구야 님은 고백받고 싶어") >= 0.75);
    }

    #[test]
    fn spin_offs_are_other_works() {
        let wanted = community_title("나의 히어로 아카데미아");
        assert!(community_score(&wanted, &community_post_title("비질랜티~나의 히어로 아카데미아 ILLEGALS~ 2화 자막")) < 0.52);
        assert!(community_score(&wanted, &community_post_title("나의 히어로 아카데미아 2기 3화 자막")) >= 0.52);
        assert!(community_score(&wanted, &community_post_title("[자막] 나의 히어로 아카데미아 3화")) >= 0.52);
    }

    #[test]
    fn named_later_parts_extend_the_title() {
        let wanted = community_title("주술회전");
        assert!(extends_title(&wanted, &community_post_title("주술회전 사멸회유 전편 1, 2화 자막")));
        assert!(!extends_title(&wanted, &community_post_title("주술회전 3화 자막")));
        assert!(!extends_title(&community_title("나의 히어로 아카데미아"), &community_post_title("나의 히어로 아카데미아 2기 3화 자막")));
        let eps = community_post_episodes("주술회전 사멸회유 전편 12화(끝) 자막");
        assert!(eps.any() && !eps.has(1.0));
    }

    #[test]
    fn regular_episode_before_oad() {
        let f = |name: &str, size: u64| CandidateFile { file: name.into(), name: name.into(), size };
        let files = vec![f("나의 히어로 아카데미아 01화 자막.smi", 100), f("나의 히어로 아카데미아 OAD 01화.smi", 500), f("나의 히어로 아카데미아 02화 자막.smi", 100)];
        assert_eq!(pick_community_file(&files, 1.0, false, true, true, Some(1)).unwrap().name, "나의 히어로 아카데미아 01화 자막.smi");
    }
}
