//! What Mangayomi's sources call besides pages and ciphers: Dean Edwards' packed scripts opened (unpackJs), JSFuck-like
//! number strings (deobfuscateJsPassword) and the dates of chapter lists (parseDates), which become epoch milliseconds.

use regex::Regex;
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

// --- packed scripts -------------------------------------------------------------------------------------------------

fn unbase(word: &str, radix: u32) -> Option<usize> {
    if (2..=36).contains(&radix) {
        return usize::from_str_radix(&word.to_ascii_lowercase(), radix).ok();
    }
    const DIGITS: &str = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    if radix > 62 {
        return None;
    }
    word.chars().try_fold(0usize, |sum, c| {
        let digit = DIGITS[..radix as usize].find(c)?;
        sum.checked_mul(radix as usize)?.checked_add(digit)
    })
}

/// The scripts packed in `source` (eval(function(p,a,c,k,e,d)...)), opened.
pub fn unpack(source: &str) -> Vec<String> {
    static PACKED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)\}\s*\(\s*'(.*?)'\s*,\s*(\d+)\s*,\s*(\d+)\s*,\s*'([^']*)'\s*\.split\(\s*'\|'\s*\)").unwrap());
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\w+\b").unwrap());
    if !source.contains("p,a,c,k,e,") {
        return Vec::new();
    }
    PACKED
        .captures_iter(source)
        .filter_map(|found| {
            let radix: u32 = found[2].parse().ok()?;
            let table: Vec<&str> = found[4].split('|').collect();
            let payload = found[1].replace("\\'", "'").replace("\\\\", "\\");
            Some(
                WORD.replace_all(&payload, |word: &regex::Captures| match unbase(&word[0], radix).and_then(|i| table.get(i)) {
                    Some(name) if !name.is_empty() => name.to_string(),
                    _ => word[0].to_string(),
                })
                .into_owned(),
            )
        })
        .collect()
}

/// A string written with brackets and signs ("(!+[]+!![])+..."): each group is a digit, as each `!+[]` and `!![]` in it
/// is one.
pub fn deobfuscate_password(source: &str) -> String {
    let mut out = String::new();
    let (mut depth, mut ones, mut inside) = (0i32, 0u32, false);
    let chars: Vec<char> = source.chars().collect();
    let mut at = 0;
    while at < chars.len() {
        let rest: String = chars[at..(at + 4).min(chars.len())].iter().collect();
        if rest == "!![]" || rest == "!+[]" {
            ones += 1;
            inside = true;
            at += 4;
            continue;
        }
        match chars[at] {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth <= 0 && inside {
                    out.push_str(&ones.to_string());
                    ones = 0;
                    inside = false;
                }
            }
            '[' if chars.get(at + 1) == Some(&'+') && chars.get(at + 2) == Some(&'[') => inside = true,
            '\'' | '"' => {
                // A literal piece ("." between the digits).
                if let Some(end) = chars[at + 1..].iter().position(|c| *c == chars[at]) {
                    out.extend(&chars[at + 1..at + 1 + end]);
                    at += end + 1;
                }
            }
            _ => {}
        }
        at += 1;
    }
    out
}

// --- dates ----------------------------------------------------------------------------------------------------------

/// Days from 1970-01-01 (the civil calendar).
fn days(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

#[derive(Clone, Copy, Default)]
struct Parts {
    year: Option<i64>,
    month: Option<i64>,
    day: Option<i64>,
    hour: i64,
    minute: i64,
    second: i64,
    ms: i64,
    pm: Option<bool>,
    /// Minutes east of UTC, when the text says.
    zone: Option<i64>,
}

impl Parts {
    fn epoch(self, local: i64, now: i64) -> Option<i64> {
        let year = match self.year {
            Some(y) => y,
            // "MMM d": the year is this one.
            None => year_of(now + local * 60_000),
        };
        let (month, day) = (self.month.unwrap_or(1), self.day.unwrap_or(1));
        let hour = match self.pm {
            Some(pm) if (1..=12).contains(&self.hour) => self.hour % 12 + if pm { 12 } else { 0 },
            _ => self.hour,
        };
        let valid = (1..=12).contains(&month) && (1..=31).contains(&day) && (0..=23).contains(&hour) && (0..=59).contains(&self.minute) && (0..=60).contains(&self.second) && (1..=9999).contains(&year);
        valid.then(|| ((days(year, month, day) * 24 + hour) * 60 + self.minute - self.zone.unwrap_or(local)) * 60_000 + self.second * 1000 + self.ms)
    }
}

fn year_of(ms: i64) -> i64 {
    let mut year = 1970 + ms / 31_556_952_000;
    while days(year + 1, 1, 1) * 86_400_000 <= ms {
        year += 1;
    }
    while days(year, 1, 1) * 86_400_000 > ms {
        year -= 1;
    }
    year
}

/// Month names by their first letters, in the languages the sources' sites use (accents taken off, lower case).
const MONTHS: [&[&str]; 12] = [
    &["january", "enero", "janvier", "janeiro", "januari", "gennaio", "januar", "ocak", "янв", "stycz", "thang 1", "ene", "gen"],
    &["february", "febrero", "fevrier", "fevereiro", "februari", "pebruari", "febbraio", "februar", "subat", "фев", "luty", "lut", "thang 2"],
    &["march", "marzo", "mars", "marco", "maret", "marz", "maerz", "mart", "мар", "marzec", "marca", "thang 3"],
    &["april", "abril", "avril", "aprile", "nisan", "апр", "kwiecien", "kwietnia", "thang 4", "avr", "abr"],
    &["may", "mayo", "mai", "maio", "mei", "maggio", "mayis", "мая", "май", "maj", "maja", "thang 5", "mag"],
    &["june", "junio", "juin", "junho", "juni", "giugno", "haziran", "июн", "czerwiec", "czerwca", "thang 6", "giu"],
    &["july", "julio", "juillet", "julho", "juli", "luglio", "temmuz", "июл", "lipiec", "lipca", "thang 7", "lug"],
    &["august", "agosto", "aout", "agustus", "agustos", "авг", "sierpien", "sierpnia", "thang 8", "ago", "agu"],
    &["september", "septiembre", "septembre", "setembro", "settembre", "eylul", "сен", "wrzesien", "wrzesnia", "thang 9", "set"],
    &["october", "octubre", "octobre", "outubro", "oktober", "ottobre", "ekim", "окт", "pazdziernik", "pazdziernika", "thang 10", "out", "ott", "okt"],
    &["november", "noviembre", "novembre", "novembro", "kasim", "ноя", "listopad", "listopada", "thang 11", "nop"],
    &["december", "diciembre", "decembre", "dezembro", "desember", "dicembre", "dezember", "aralik", "дек", "grudzien", "grudnia", "thang 12", "dic", "dez", "des"],
];

fn plain(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    text.to_lowercase().replace('ı', "i").nfd().filter(|c| !unicode_normalization::char::is_combining_mark(*c)).collect()
}

/// The month a word names: the whole name, or its beginning (3 letters or more).
fn month_of(word: &str) -> Option<i64> {
    let word = plain(word.trim_end_matches('.'));
    if word.chars().count() < 3 {
        return None;
    }
    let find = |test: &dyn Fn(&str) -> bool| MONTHS.iter().position(|names| names.iter().any(|n| test(&plain(n)))).map(|i| i as i64 + 1);
    find(&|n| n == word).or_else(|| find(&|n| n.starts_with(&word))).or_else(|| find(&|n| n.chars().count() <= 3 && word.starts_with(n)))
}

/// `text` read by a SimpleDateFormat pattern ("MMMM dd, yyyy"), leniently about spaces.
fn parse_pattern(text: &str, pattern: &str) -> Option<Parts> {
    let input: Vec<char> = text.trim().chars().collect();
    let pattern: Vec<char> = pattern.trim().chars().collect();
    let mut parts = Parts::default();
    let (mut at, mut p) = (0, 0);
    let skip_space = |at: &mut usize| {
        while input.get(*at).is_some_and(|c| c.is_whitespace()) {
            *at += 1;
        }
    };
    let number = |at: &mut usize, max: usize| -> Option<i64> {
        let from = *at;
        while *at < input.len() && *at - from < max && input[*at].is_ascii_digit() {
            *at += 1;
        }
        input[from..*at].iter().collect::<String>().parse().ok()
    };
    while p < pattern.len() {
        let c = pattern[p];
        if c == '\'' {
            p += 1;
            if pattern.get(p) == Some(&'\'') {
                if input.get(at) == Some(&'\'') {
                    at += 1;
                }
                p += 1;
                continue;
            }
            while p < pattern.len() && pattern[p] != '\'' {
                if input.get(at)?.to_lowercase().ne(pattern[p].to_lowercase()) {
                    return None;
                }
                at += 1;
                p += 1;
            }
            p += 1;
            continue;
        }
        if !c.is_ascii_alphabetic() {
            if c.is_whitespace() {
                skip_space(&mut at);
            } else {
                skip_space(&mut at);
                if input.get(at) != Some(&c) {
                    return None;
                }
                at += 1;
            }
            p += 1;
            continue;
        }
        let mut count = 0;
        while pattern.get(p + count) == Some(&c) {
            count += 1;
        }
        p += count;
        // Fields written together ("yyyyMMdd") take only their own digits.
        let tight = pattern.get(p).is_some_and(|n| n.is_ascii_alphabetic());
        let wide = |loose: usize| if tight { count } else { loose };
        skip_space(&mut at);
        let word = |at: &mut usize| -> String {
            let from = *at;
            while *at < input.len() && (input[*at].is_alphabetic() || (input[*at] == '.' && *at > from)) {
                *at += 1;
            }
            input[from..*at].iter().collect()
        };
        match c {
            'y' | 'u' => {
                let from = at;
                let year = number(&mut at, wide(4))?;
                parts.year = Some(if at - from <= 2 && count <= 2 { if year < 70 { 2000 + year } else { 1900 + year } } else { year });
            }
            'M' | 'L' if count >= 3 && !input.get(at).is_some_and(|c| c.is_ascii_digit()) => {
                let from = at;
                let mut month = month_of(&word(&mut at));
                if month.is_none() {
                    // "tháng 5"
                    at = from;
                    let _ = word(&mut at);
                    skip_space(&mut at);
                    month = number(&mut at, 2);
                }
                parts.month = Some(month?);
            }
            'M' | 'L' => parts.month = Some(number(&mut at, wide(2))?),
            'd' => {
                parts.day = Some(number(&mut at, wide(2))?);
                // 1st, 2nd, 3rd, 4th
                let suffix: String = input[at..(at + 2).min(input.len())].iter().collect::<String>().to_lowercase();
                if matches!(suffix.as_str(), "st" | "nd" | "rd" | "th") {
                    at += 2;
                }
            }
            'H' | 'k' | 'h' | 'K' => parts.hour = number(&mut at, wide(2))?,
            'm' => parts.minute = number(&mut at, wide(2))?,
            's' => parts.second = number(&mut at, wide(2))?,
            'S' => {
                let from = at;
                let value = number(&mut at, 9)?;
                let digits = (at - from) as i32;
                parts.ms = (value as f64 * 10f64.powi(3 - digits)) as i64;
            }
            'a' => {
                let word = word(&mut at).to_lowercase();
                parts.pm = Some(match word.as_str() {
                    "am" | "a.m." | "오전" | "午前" | "上午" => false,
                    "pm" | "p.m." | "오후" | "午後" | "下午" => true,
                    _ => return None,
                });
            }
            'E' | 'c' => {
                if word(&mut at).is_empty() {
                    return None;
                }
            }
            'z' | 'Z' | 'X' | 'x' => parts.zone = Some(zone(&input, &mut at)?),
            _ => return None,
        }
    }
    skip_space(&mut at);
    (at == input.len() || parts.day.is_some() && input[at..].iter().all(|c| !c.is_alphanumeric())).then_some(parts)
}

fn zone(input: &[char], at: &mut usize) -> Option<i64> {
    let rest: String = input[*at..].iter().collect::<String>().to_uppercase();
    for name in ["UTC", "GMT", "Z"] {
        if let Some(after) = rest.strip_prefix(name) {
            *at += name.len();
            if !after.starts_with(['+', '-']) {
                return Some(0);
            }
            break;
        }
    }
    let sign = match input.get(*at)? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let digits: String = input[*at + 1..].iter().take_while(|c| c.is_ascii_digit() || **c == ':').collect();
    *at += 1 + digits.len();
    let digits = digits.replace(':', "");
    let (hours, minutes) = if digits.len() <= 2 { (digits.parse::<i64>().ok()?, 0) } else { (digits[..digits.len() - 2].parse::<i64>().ok()?, digits[digits.len() - 2..].parse::<i64>().ok()?) };
    Some(sign * (hours * 60 + minutes))
}

/// "3 hours ago", "hace 2 días", "5분 전", "yesterday": milliseconds before now, None when the text is not one.
fn relative(text: &str) -> Option<i64> {
    let lower = plain(text);
    const MINUTE: i64 = 60_000;
    const DAY: i64 = 1440 * MINUTE;
    let is = |words: &[&str]| words.iter().any(|w| lower.starts_with(&plain(w)));
    if is(&["today", "hoy", "aujourd", "hoje", "hari ini", "oggi", "heute", "сегодня", "bugun", "오늘", "今日", "今天", "just now", "방금", "刚刚", "たった今"]) {
        return Some(0);
    }
    if is(&["yesterday", "ayer", "hier", "ontem", "kemarin", "ieri", "gestern", "вчера", "dun", "어제", "昨日", "昨天"]) {
        return Some(DAY);
    }
    if is(&["day before yesterday", "그제", "그저께", "一昨日", "前天"]) {
        return Some(2 * DAY);
    }
    static AMOUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+|\ban?\b|\bune?\b|\bum[a]?\b)\s*([^\d\s]+)").unwrap());
    let found = AMOUNT.captures(&lower)?;
    let amount: i64 = found[1].parse().unwrap_or(1);
    let unit = &found[2];
    let ago = ["ago", "hace", "il y a", "atras", "yang lalu", "lalu", "fa", "vor", "назад", "once", "전", "前", "truoc", "ha "].iter().any(|w| lower.contains(&plain(w)));
    if !ago && !lower.trim().ends_with(unit) {
        return None;
    }
    let starts = |words: &[&str]| words.iter().any(|w| unit.starts_with(&plain(w)));
    // The longer words first: "minggu" is a week, not minutes, and "hari" a day, not hours.
    let size = if starts(&["mon", "mes", "mois", "bulan", "месяц", "ay", "개월", "か月", "ヶ月", "个月", "thang"]) {
        30 * DAY
    } else if starts(&["week", "seman", "minggu", "settiman", "woche", "недел", "hafta", "주", "週", "周", "tuan"]) || unit == "w" {
        7 * DAY
    } else if starts(&["sec", "seg", "detik", "sek", "сек", "saniye", "초", "秒", "giay"]) || unit == "s" {
        1000
    } else if starts(&["min", "menit", "мин", "dakika", "분", "分", "phut"]) || unit == "m" {
        MINUTE
    } else if starts(&["day", "dia", "jour", "hari", "giorn", "tag", "ден", "дня", "дней", "gun", "일", "日", "天", "ngay"]) || unit == "d" {
        DAY
    } else if starts(&["hour", "hr", "hora", "heure", "jam", "ora", "ore", "stunde", "std", "час", "saat", "시간", "時間", "小时", "小時", "gio"]) || unit == "h" {
        60 * MINUTE
    } else if starts(&["year", "ano", "an", "tahun", "jahr", "год", "лет", "yil", "년", "年", "nam"]) || unit == "y" {
        365 * DAY
    } else {
        return None;
    };
    amount.checked_mul(size)
}

/// Minutes east of UTC on this device.
#[cfg(target_os = "android")]
fn local_offset() -> i64 {
    // SAFETY: localtime_r fills the zeroed struct it is given, and time() takes no buffer.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm.tm_gmtoff as i64 / 60
    }
}
#[cfg(not(target_os = "android"))]
fn local_offset() -> i64 {
    0
}

/// One date as the source writes it → epoch milliseconds; None when nothing reads it.
pub fn parse_date(text: &str, pattern: &str) -> Option<i64> {
    parse_date_at(text, pattern, local_offset(), now_ms())
}

fn parse_date_at(text: &str, pattern: &str, local: i64, now: i64) -> Option<i64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text.chars().all(|c| c.is_ascii_digit()) {
        match text.len() {
            10 => return text.parse::<i64>().ok().map(|n| n * 1000),
            12..=14 if !pattern.starts_with("yyyyMMdd") => return text.parse().ok(),
            _ => {}
        }
    }
    let read = |pattern: &str| parse_pattern(text, pattern).and_then(|p| p.epoch(local, now));
    if text.contains('T') {
        for pattern in ["yyyy-MM-dd'T'HH:mm:ss.SSSX", "yyyy-MM-dd'T'HH:mm:ssX", "yyyy-MM-dd'T'HH:mm:ss.SSS", "yyyy-MM-dd'T'HH:mm:ss", "yyyy-MM-dd'T'HH:mm"] {
            if let Some(found) = read(pattern) {
                return Some(found);
            }
        }
    }
    if !pattern.is_empty() {
        if let Some(found) = read(pattern) {
            return Some(found);
        }
    }
    if let Some(back) = relative(text) {
        return Some(now - back);
    }
    [
        "yyyy-MM-dd HH:mm:ss", "yyyy-MM-dd HH:mm", "yyyy-MM-dd", "yyyy/MM/dd HH:mm", "yyyy/MM/dd", "yyyy.MM.dd HH:mm", "yyyy.MM.dd", "yy.MM.dd", "MM/dd/yyyy", "dd/MM/yyyy", "dd.MM.yyyy", "dd-MM-yyyy",
        "yyyy년 M월 d일", "yyyy年M月d日", "MMM d, yyyy, HH:mm", "MMM d, yyyy HH:mm", "MMMM d, yyyy", "MMM d yyyy", "d MMMM yyyy", "d MMMM, yyyy", "d 'de' MMMM 'de' yyyy", "d 'de' MMMM, yyyy", "d-MMM-yyyy", "EEE, d MMM yyyy HH:mm:ss Z",
        "EEEE, MMMM d, yyyy", "MMM d", "d MMM",
    ]
    .iter()
    .find_map(|pattern| read(pattern))
}

/// parseDates(values, format, locale): each as text; now for what cannot be read, as Mangayomi gives it.
pub fn parse_dates(values: &[serde_json::Value], pattern: &str) -> Vec<String> {
    values.iter().map(|v| parse_date(&crate::ipc::text(v), pattern).unwrap_or_else(now_ms).to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_766_361_600_000; // 2025-12-22T00:00:00Z

    #[test]
    fn packed_scripts() {
        let packed = r#"eval(function(p,a,c,k,e,d){while(c--)if(k[c])p=p.replace(new RegExp('\\b'+c.toString(a)+'\\b','g'),k[c]);return p}('0 1=[\'2://3.4/5.6\'];',7,7,'var|pages|https|cdn|example|1|jpg'.split('|'),0,{}))"#;
        assert_eq!(unpack(packed), ["var pages=['https://cdn.example/1.jpg'];"]);
        assert!(unpack("var a=1").is_empty());
        assert_eq!(unbase("Z", 62), Some(61));
        assert_eq!(unbase("10", 62), Some(62));
        assert_eq!(unbase("zz", 36), Some(1295));
    }

    #[test]
    fn bracket_numbers() {
        assert_eq!(deobfuscate_password("(!+[]+!![]+!![])+(+[])+(!+[]+!![])"), "32");
        assert_eq!(deobfuscate_password("(!+[]+!![]+[])+(!+[]+!![]+!![])"), "23");
    }

    #[test]
    fn dates_by_pattern_and_without() {
        let day = |y, m, d| days(y, m, d) * 86_400_000;
        for (text, pattern, wanted) in [
            ("2023-10-15", "yyyy-MM-dd", day(2023, 10, 15)),
            ("October 15, 2023", "MMMM dd, yyyy", day(2023, 10, 15)),
            ("Oct 5, 23", "MMM d, yy", day(2023, 10, 5)),
            ("15th March 2021", "d MMMM yyyy", day(2021, 3, 15)),
            ("15 août 2022", "d MMMM yyyy", day(2022, 8, 15)),
            ("3 de febrero de 2020", "", day(2020, 2, 3)),
            ("12 мая 2021", "", day(2021, 5, 12)),
            ("5 Ağustos 2023", "d MMMM yyyy", day(2023, 8, 5)),
            ("2023년 1월 2일", "", day(2023, 1, 2)),
            ("2023.01.02", "", day(2023, 1, 2)),
            ("31/12/2022", "dd/MM/yyyy", day(2022, 12, 31)),
            ("20230102", "yyyyMMdd", day(2023, 1, 2)),
            ("1697328000", "", day(2023, 10, 15)),
            ("1697328000123", "", day(2023, 10, 15) + 123),
            ("2023-10-15T01:02:03.5Z", "", day(2023, 10, 15) + 3_723_500),
            ("2023-10-15T09:00:00+09:00", "", day(2023, 10, 15)),
            ("10/15/2023 1:30 PM", "MM/dd/yyyy h:mm a", day(2023, 10, 15) + 13 * 3_600_000 + 1_800_000),
        ] {
            assert_eq!(parse_date_at(text, pattern, 0, NOW), Some(wanted), "{text}");
        }
        // Written in the device's own time.
        assert_eq!(parse_date_at("2023-10-15", "yyyy-MM-dd", 540, NOW), Some(day(2023, 10, 15) - 540 * 60_000));
        for text in ["", "soon", "Chapter 5", "2023-13-40"] {
            assert_eq!(parse_date_at(text, "yyyy-MM-dd", 0, NOW), None, "{text}");
        }
    }

    #[test]
    fn dates_told_from_now() {
        for (text, back) in [("3 hours ago", 3 * 3_600_000), ("an hour ago", 3_600_000), ("hace 2 días", 2 * 86_400_000), ("5분 전", 300_000), ("2 mois", 60 * 86_400_000), ("yesterday", 86_400_000), ("오늘", 0), ("1 minggu yang lalu", 7 * 86_400_000), ("3日前", 3 * 86_400_000), ("3 hari lalu", 3 * 86_400_000), ("2 hafta once", 14 * 86_400_000), ("5h ago", 5 * 3_600_000), ("2 mins ago", 120_000)] {
            assert_eq!(parse_date_at(text, "yyyy-MM-dd", 0, NOW), Some(NOW - back), "{text}");
        }
    }
}
