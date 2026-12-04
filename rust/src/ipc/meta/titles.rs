//! main.cjs' title helpers that TMDB and AniList are searched with: simpleTitle, titleCompareKey, tmdbQueries,
//! koreanTmdbQueries, communitySeason and titleSeason. JavaScript's regular expressions with lookarounds are written
//! out by hand; `\d` and `\b` are ASCII as in JavaScript.

use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

pub fn is_hangul(c: char) -> bool {
    ('가'..='힣').contains(&c)
}

/// /[가-힣]/.test(String(value||''))
pub fn has_hangul(value: &str) -> bool {
    value.chars().any(is_hangul)
}

/// JavaScript's \s.
pub fn js_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// String.prototype.trim().
pub fn js_trim(value: &str) -> &str {
    value.trim_matches(js_space)
}

/// The length JavaScript gives a string (UTF-16 units).
pub fn js_len(value: &str) -> usize {
    value.encode_utf16().count()
}

pub fn nfkc(value: &str) -> String {
    value.nfkc().collect()
}

/// simpleTitle: lower case, NFKC, without bracketed parts and "자막" marks, only letters, digits and Hangul.
pub fn simple_title(value: &str) -> String {
    static BRACKETS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]*\]|\([^)]*\)").unwrap());
    static SUBTITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)(?:subtitle|sub)(?-u:\b)|(?:한글|한국어)?[\s\u{feff}]*자막").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-z0-9가-힣]+").unwrap());
    let text = nfkc(&value.to_lowercase());
    let text = BRACKETS.replace_all(&text, " ");
    let text = SUBTITLE.replace_all(&text, " ");
    let text = OTHER.replace_all(&text, " ");
    js_trim(&text).to_string()
}

/// titleCompareKey: NFKC, lower case, without spaces and punctuation.
pub fn compare_key(value: &str) -> String {
    nfkc(value)
        .to_lowercase()
        .replace('…', "...")
        .chars()
        .filter(|&c| !js_space(c) && !":：'’\"“”!！?？.,·・-–—~〜()（）".contains(c))
        .collect()
}

/// cross-site-tracks' titleKey: NFKC, lower case, seasons written one way ("2nd Season", "Season 2", "第2期", "2期" → s2),
/// "uncensored", spaces, punctuation and symbols left out.
pub fn work_key(value: &str) -> String {
    static SEASON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\b)([0-9]+)(?:st|nd|rd|th)[\s\u{feff}]+season(?-u:\b)|(?-u:\b)season[\s\u{feff}]+([0-9]+)(?-u:\b)").unwrap());
    static JAPANESE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"第?[\s\u{feff}]*([0-9]+|[一二三四五六七八九])[\s\u{feff}]*(?:期|シーズン)").unwrap());
    static UNCENSORED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(?(?-u:\b)uncensored(?-u:\b)\)?").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{P}\p{S}]").unwrap());
    let text = nfkc(value).to_lowercase();
    let text = SEASON.replace_all(&text, |c: &regex::Captures| format!(" s{} ", c.get(1).or(c.get(2)).map_or("", |m| m.as_str())));
    let text = JAPANESE.replace_all(&text, |c: &regex::Captures| {
        let n = &c[1];
        let number = match "一二三四五六七八九".chars().position(|k| n.starts_with(k)) {
            Some(at) => (at + 1).to_string(),
            None => super::super::js_number_format(n.parse::<f64>().unwrap_or(f64::NAN)),
        };
        format!(" s{number} ")
    });
    let text = UNCENSORED.replace_all(&text, " ");
    OTHER.replace_all(&text, "").chars().filter(|c| !js_space(*c)).collect()
}

/// titleCompareKey(value) for a field: undefined is '' (the default), anything else as String() makes it.
pub fn compare_key_of(value: Option<&Value>) -> String {
    match value {
        None => String::new(),
        Some(v) => compare_key(&super::super::js_string(Some(v))),
    }
}

/// tmdbQueries: what TMDB is searched for, from a work's names (never a Korean one).
pub fn tmdb_queries(titles: &[Option<&Value>]) -> Vec<String> {
    static MARKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[◎○●☆★]+").unwrap());
    static SPECIAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s\u{feff}]*(?:OVA|OAD|ONA|specials?|recap)[\s\u{feff}]*[0-9]*[\s\u{feff}]*$").unwrap());
    static SEASON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)[\s\u{feff}]*(?:season[\s\u{feff}]*[0-9]+|[0-9]+(?:st|nd|rd|th)[\s\u{feff}]*season|part[\s\u{feff}]*[0-9]+|第?[0-9]+期|シーズン[\s\u{feff}]*[0-9]+)[\s\u{feff}]*$").unwrap()
    });
    static COLON_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[:：][\s\u{feff}]*$").unwrap());
    static SUBTITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]*[:：][\s\u{feff}]+|[\s\u{feff}]+-[\s\u{feff}]+").unwrap());
    let mut queries: Vec<String> = Vec::new();
    for title in titles {
        let text = title.map(super::super::text).unwrap_or_default().replace('…', "...");
        let text = MARKS.replace_all(&text, " ");
        let text = SPECIAL.replacen(&text, 1, "");
        let text = SEASON.replacen(&text, 1, "");
        let text = COLON_END.replacen(&text, 1, "");
        let base = js_trim(&text).to_string();
        let first = match SUBTITLE.find(&base) {
            Some(m) => base[..m.start()].to_string(),
            None => base.clone(),
        };
        for query in [base, first] {
            if !query.is_empty() && !has_hangul(&query) && !queries.contains(&query) {
                queries.push(query);
            }
        }
    }
    queries
}

fn line_end(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// koreanTmdbQueries: a Korean title as TMDB is searched for it, without the site's marks and the season, then the
/// part before a subtitle.
pub fn korean_tmdb_queries(title: Option<&Value>) -> Vec<String> {
    static MARKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\((?:자막|더빙|무삭제)\)|\[[^\]]*\]|ORIGINAL").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
    static SUBTITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]*[:：][\s\u{feff}]*|[\s\u{feff}]+-[\s\u{feff}]*|[\s\u{feff}]*[~〜～]").unwrap());
    let text = nfkc(&title.map(super::super::text).unwrap_or_default());
    if !has_hangul(&text) {
        return Vec::new();
    }
    // (?<![A-Za-z])ORIGINAL(?![A-Za-z]) among the marks.
    let mut marked = String::new();
    let mut last = 0;
    for m in MARKS.find_iter(&text) {
        if m.as_str().eq_ignore_ascii_case("original") {
            let before = text[..m.start()].chars().next_back().is_some_and(|c| c.is_ascii_alphabetic());
            let after = text[m.end()..].chars().next().is_some_and(|c| c.is_ascii_alphabetic());
            if before || after {
                continue;
            }
        }
        marked.push_str(&text[last..m.start()]);
        marked.push(' ');
        last = m.end();
    }
    marked.push_str(&text[last..]);
    let base = cut_season(&marked);
    let base = cut_trailing_number(&base);
    let base = SPACES.replace_all(&base, " ");
    let base = js_trim(&base).to_string();
    let first = match SUBTITLE.find(&base) {
        Some(m) => &base[..m.start()],
        None => &base,
    };
    let first = js_trim(first).to_string();
    let mut queries = vec![base];
    if !queries.contains(&first) {
        queries.push(first);
    }
    queries.retain(|query| js_len(query) >= 2);
    queries
}

/// .replace(/\s*(?:\d+\s*(?:기|부)|시즌\s*\d+)(?![가-힣]).*$/,'')
fn cut_season(text: &str) -> String {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let at = |i: usize| chars.get(i).map(|&(_, c)| c);
    for start in 0..chars.len() {
        let mut i = start;
        while at(i).is_some_and(js_space) {
            i += 1;
        }
        let end = if at(i).is_some_and(|c| c.is_ascii_digit()) {
            // \d+\s*(?:기|부)(?![가-힣])
            let mut j = i;
            while at(j).is_some_and(|c| c.is_ascii_digit()) {
                j += 1;
            }
            while at(j).is_some_and(js_space) {
                j += 1;
            }
            (matches!(at(j), Some('기' | '부')) && !at(j + 1).is_some_and(is_hangul)).then_some(j + 1)
        } else if at(i) == Some('시') && at(i + 1) == Some('즌') {
            // 시즌\s*\d+(?![가-힣]): fewer digits are tried when the last one is followed by Hangul.
            let mut j = i + 2;
            while at(j).is_some_and(js_space) {
                j += 1;
            }
            let digits = (j..).take_while(|&k| at(k).is_some_and(|c| c.is_ascii_digit())).count();
            if digits >= 2 {
                Some(j + digits - usize::from(at(j + digits).is_some_and(is_hangul)))
            } else if digits == 1 && !at(j + 1).is_some_and(is_hangul) {
                Some(j + 1)
            } else {
                None
            }
        } else {
            None
        };
        // .*$ : the rest has no line break.
        if let Some(end) = end {
            if !chars[end.min(chars.len())..].iter().any(|&(_, c)| line_end(c)) {
                return text[..chars[start].0].to_string();
            }
        }
    }
    text.to_string()
}

/// .replace(/(?<=[가-힣A-Za-z])\s+\d{1,2}$/,'')
fn cut_trailing_number(text: &str) -> String {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let digits = chars.iter().rev().take_while(|&&(_, c)| c.is_ascii_digit()).count();
    if !(1..=2).contains(&digits) {
        return text.to_string();
    }
    let spaces = chars[..chars.len() - digits].iter().rev().take_while(|&&(_, c)| js_space(c)).count();
    if spaces == 0 {
        return text.to_string();
    }
    let start = chars.len() - digits - spaces;
    match start.checked_sub(1).map(|i| chars[i].1) {
        Some(c) if is_hangul(c) || c.is_ascii_alphabetic() => text[..chars[start].0].to_string(),
        _ => text.to_string(),
    }
}

fn roman(token: &str) -> Option<u32> {
    match token.to_ascii_uppercase().as_str() {
        "II" => Some(2),
        "III" => Some(3),
        "IV" => Some(4),
        "V" => Some(5),
        "VI" => Some(6),
        _ => None,
    }
}

fn starts_ci(chars: &[char], at: usize, word: &str) -> bool {
    let word: Vec<char> = word.chars().collect();
    chars.len() >= at + word.len() && chars[at..at + word.len()].iter().zip(&word).all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// communitySeason: the season a title names ("2기", "Season 3", "3rd", "클레바테스Ⅱ ~…~"), or None.
pub fn community_season(text: &str) -> Option<u32> {
    let value = nfkc(text);
    let c: Vec<char> = value.chars().collect();
    let at = |i: usize| c.get(i).copied();
    let digit = |i: usize| at(i).is_some_and(|ch| ch.is_ascii_digit());
    let number = |from: usize, to: usize| c[from..to].iter().collect::<String>().parse::<f64>().ok().map(|n| n.min(u32::MAX as f64) as u32);
    let word_char = |i: usize| at(i).is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_');
    for i in 0..c.len() {
        // (?:season|시즌)\s*(\d+)
        let word = if starts_ci(&c, i, "season") { Some(6) } else if starts_ci(&c, i, "시즌") { Some(2) } else { None };
        if let Some(len) = word {
            let mut j = i + len;
            while at(j).is_some_and(js_space) {
                j += 1;
            }
            let k = (j..).take_while(|&k| digit(k)).last().map(|k| k + 1);
            if let Some(k) = k {
                return number(j, k);
            }
        }
        if digit(i) {
            let end = (i..).take_while(|&k| digit(k)).last().unwrap() + 1;
            // (\d+)\s*기(?![가-힣])
            let mut j = end;
            while at(j).is_some_and(js_space) {
                j += 1;
            }
            if at(j) == Some('기') && !at(j + 1).is_some_and(is_hangul) {
                return number(i, end);
            }
            // (?<![a-z\d])(\d+)(?:st|nd|rd|th)(?:\s*season\b|(?=\s*(?:$|[~\-(:!])))
            let free = i == 0 || !at(i - 1).is_some_and(|ch| ch.is_ascii_alphanumeric());
            if free && ["st", "nd", "rd", "th"].iter().any(|s| starts_ci(&c, end, s)) {
                let mut j = end + 2;
                while at(j).is_some_and(js_space) {
                    j += 1;
                }
                let season = starts_ci(&c, j, "season") && !word_char(j + 6);
                let ends = at(j).is_none_or(|ch| "~-(:!".contains(ch));
                if season || ends {
                    return number(i, end);
                }
            }
        }
        // [가-힣](\d)(?=\s|$)
        if at(i).is_some_and(is_hangul) && digit(i + 1) && at(i + 2).is_none_or(js_space) {
            return number(i + 1, i + 2);
        }
    }
    // A roman numeral at the end, or before a subtitle.
    let trimmed = js_trim(&value);
    if let Some(n) = trimmed.rsplit(js_space).next().and_then(roman) {
        return Some(n);
    }
    for i in 0..=c.len() {
        let starts: &[usize] = if i == 0 { &[0, 1] } else { &[i + 1] };
        for &start in starts {
            if start == i + 1 && !at(i).is_some_and(|ch| js_space(ch) || is_hangul(ch)) {
                continue;
            }
            for token in ["II", "III", "IV", "VI", "V"] {
                let t: Vec<char> = token.chars().collect();
                if c.len() >= start + t.len() && c[start..start + t.len()] == t[..] {
                    let mut j = start + t.len();
                    while at(j).is_some_and(js_space) {
                        j += 1;
                    }
                    if at(j).is_some_and(|ch| "~-(:".contains(ch)) {
                        return roman(token);
                    }
                }
            }
        }
    }
    None
}

/// titleSeason: the season a provider's (English) title names, also by a bare digit or roman numeral at its end.
pub fn title_season(text: &str) -> Option<u32> {
    let cleaned: String = text.chars().filter(|c| !"¹²³⁴⁵⁶⁷⁸⁹".contains(*c)).collect();
    let normalized = nfkc(&cleaned);
    let value = js_trim(&normalized);
    if let Some(season) = community_season(value) {
        return Some(season);
    }
    // ([a-z]+)[!?'’)]*\s*([2-9])$ (i)
    let c: Vec<char> = value.chars().collect();
    if let Some(&last) = c.last() {
        if ('2'..='9').contains(&last) {
            let mut j = c.len() - 1;
            while j > 0 && js_space(c[j - 1]) {
                j -= 1;
            }
            while j > 0 && "!?'’)".contains(c[j - 1]) {
                j -= 1;
            }
            let letters_end = j;
            while j > 0 && c[j - 1].is_ascii_alphabetic() {
                j -= 1;
            }
            if j < letters_end {
                let word: String = c[j..letters_end].iter().collect::<String>().to_ascii_lowercase();
                const NOT_SEASONS: [&str; 20] = [
                    "no", "vol", "part", "cour", "lv", "level", "ep", "episode", "chapter", "chapters", "act", "phase", "movie", "film", "special", "specials", "ova", "oad", "recap", "arc",
                ];
                if !NOT_SEASONS.contains(&word.as_str()) {
                    return last.to_digit(10);
                }
            }
        }
    }
    if value.contains('◎') {
        return Some(2);
    }
    for (token, n) in [("III", 3), ("II", 2), ("IV", 4)] {
        if let Some(rest) = value.strip_suffix(token) {
            if rest.chars().next_back().is_some_and(js_space) {
                return Some(n);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn simple_titles() {
        assert_eq!(simple_title("Frieren [1080p] (자막) - 01 한글 자막"), "frieren 01");
        assert_eq!(simple_title("ＡＢＣ sub, Subtitle!"), "abc");
        assert_eq!(compare_key("Re:Zero − Starting…"), "rezero−starting");
        assert_eq!(compare_key("Bocchi the Rock!"), "bocchitherock");
    }

    #[test]
    fn queries() {
        let a = json!("Attack on Titan Season 3 Part 2");
        let b = json!("Kamisama Kiss◎ OVA");
        let c = json!("Ascendance of a Bookworm: Adopted Daughter");
        let k = json!("귀멸의 칼날");
        assert_eq!(tmdb_queries(&[Some(&a), None, Some(&k)]), ["Attack on Titan Season 3"]);
        assert_eq!(tmdb_queries(&[Some(&b)]), ["Kamisama Kiss"]);
        assert_eq!(tmdb_queries(&[Some(&c)]), ["Ascendance of a Bookworm: Adopted Daughter", "Ascendance of a Bookworm"]);
    }

    #[test]
    fn korean_queries() {
        let q = |s: &str| korean_tmdb_queries(Some(&json!(s)));
        assert_eq!(q("진격의 거인 3기 Part.2 (자막)"), ["진격의 거인"]);
        assert_eq!(q("죠죠의 기묘한 모험 5부: 황금의 바람"), ["죠죠의 기묘한 모험"]);
        assert_eq!(q("나 혼자만 레벨업 시즌 2 -Arise from the Shadow-"), ["나 혼자만 레벨업"]);
        assert_eq!(q("나 혼자만 레벨업 시즌 12화"), ["나 혼자만 레벨업"]);
        assert_eq!(q("[ORIGINAL] 봇치 더 록 2"), ["봇치 더 록"]);
        assert_eq!(q("봇치 더 록! 2"), ["봇치 더 록! 2"]);
        assert_eq!(q("이세계 ORIGINALS 농가 ~ 부제 ~"), ["이세계 ORIGINALS 농가 ~ 부제 ~", "이세계 ORIGINALS 농가"]);
        assert_eq!(q("Frieren"), Vec::<String>::new());
        assert_eq!(q("가"), Vec::<String>::new());
    }

    #[test]
    fn seasons() {
        assert_eq!(community_season("귀멸의 칼날 2기"), Some(2));
        assert_eq!(community_season("Season 3"), Some(3));
        assert_eq!(community_season("Overlord 4th Season"), Some(4));
        assert_eq!(community_season("the 7th Prince"), None);
        assert_eq!(community_season("JMAF23th"), None);
        assert_eq!(community_season("Mushoku 2nd"), Some(2));
        assert_eq!(community_season("농가 2"), None);
        assert_eq!(community_season("농가2 ~x~"), Some(2));
        assert_eq!(community_season("클레바테스 II ~마수왕~"), Some(2));
        assert_eq!(community_season("Overlord IV"), Some(4));
        assert_eq!(title_season("The Angel Next Door Spoils Me Rotten 2"), Some(2));
        assert_eq!(title_season("Rotten2"), Some(2));
        assert_eq!(title_season("Kaiju No. 8"), None);
        assert_eq!(title_season("Mob Psycho 100"), None);
        assert_eq!(title_season("DNA²"), None);
        assert_eq!(title_season("Kamisama Kiss◎"), Some(2));
        assert_eq!(title_season("Part 2"), None);
    }
}
