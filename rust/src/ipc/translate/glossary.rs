//! anime-glossary.cjs: Korean spellings handed to the translators (characters' names from AniList romaji, set phrases,
//! sibling words by the speaker's sex).

use serde_json::Value;
use std::sync::LazyLock;
use regex::Regex;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, PartialEq)]
pub struct Term {
    pub ja: String,
    pub ko: String,
    greeting: bool,
}

fn syllable(key: &str) -> Option<&'static str> {
    Some(match key {
        "a" => "아", "i" => "이", "u" => "우", "e" => "에", "o" => "오",
        "ka" => "카", "ki" => "키", "ku" => "쿠", "ke" => "케", "ko" => "코", "kya" => "캬", "kyu" => "큐", "kyo" => "쿄",
        "ga" => "가", "gi" => "기", "gu" => "구", "ge" => "게", "go" => "고", "gya" => "갸", "gyu" => "규", "gyo" => "교",
        "sa" => "사", "shi" => "시", "si" => "시", "su" => "스", "se" => "세", "so" => "소", "sha" => "샤", "shu" => "슈", "sho" => "쇼", "she" => "셰",
        "za" => "자", "ji" => "지", "zi" => "지", "zu" => "즈", "ze" => "제", "zo" => "조", "ja" => "자", "ju" => "주", "jo" => "조", "je" => "제",
        "ta" => "타", "chi" => "치", "ti" => "티", "tsu" => "츠", "tu" => "츠", "te" => "테", "to" => "토", "cha" => "차", "chu" => "추", "cho" => "초", "che" => "체",
        "da" => "다", "di" => "디", "du" => "두", "dzu" => "즈", "de" => "데", "do" => "도",
        "na" => "나", "ni" => "니", "nu" => "누", "ne" => "네", "no" => "노", "nya" => "냐", "nyu" => "뉴", "nyo" => "뇨",
        "ha" => "하", "hi" => "히", "fu" => "후", "hu" => "후", "he" => "헤", "ho" => "호", "hya" => "햐", "hyu" => "휴", "hyo" => "효", "fa" => "파", "fi" => "피", "fe" => "페", "fo" => "포",
        "ba" => "바", "bi" => "비", "bu" => "부", "be" => "베", "bo" => "보", "bya" => "뱌", "byu" => "뷰", "byo" => "뵤",
        "pa" => "파", "pi" => "피", "pu" => "푸", "pe" => "페", "po" => "포", "pya" => "퍄", "pyu" => "퓨", "pyo" => "표",
        "ma" => "마", "mi" => "미", "mu" => "무", "me" => "메", "mo" => "모", "mya" => "먀", "myu" => "뮤", "myo" => "묘",
        "ya" => "야", "yu" => "유", "yo" => "요",
        "ra" => "라", "ri" => "리", "ru" => "루", "re" => "레", "ro" => "로", "rya" => "랴", "ryu" => "류", "ryo" => "료",
        "wa" => "와", "wo" => "오", "wi" => "위", "we" => "웨", "va" => "바", "vi" => "비", "vu" => "부", "ve" => "베", "vo" => "보",
        _ => return None,
    })
}

/// A final consonant (ㄴ = 4, ㅅ = 19) on the last syllable.
fn with_final(text: &mut String, last: u32) {
    if let Some(c) = text.chars().last() {
        let code = c as u32;
        if (0xac00..0xac00 + 11172).contains(&code) && (code - 0xac00) % 28 == 0 {
            text.pop();
            text.push(char::from_u32(code + last).unwrap_or(c));
        }
    }
}

/// One romaji word in Hangul, or '' when it does not read as Japanese.
fn romaji_word(word: &str) -> String {
    let lower: String = word.to_lowercase().nfd().filter(|c| *c != '\u{304}' && *c != '\u{302}').filter(|c| c.is_ascii_lowercase() || *c == '\'').collect();
    // /ou(?![aiueo])/ → o
    let b = lower.as_bytes();
    let (mut i, mut once) = (0, String::new());
    while i < b.len() {
        if b[i] == b'o' && b.get(i + 1) == Some(&b'u') && !b.get(i + 2).is_some_and(|c| b"aiueo".contains(c)) {
            once.push('o');
            i += 2;
        } else {
            once.push(b[i] as char);
            i += 1;
        }
    }
    let lower = once;
    let mut rest = lower.replace("uu", "u").replace("oo", "o");
    let mut out = String::new();
    while !rest.is_empty() {
        let b = rest.as_bytes();
        if b[0] == b'\'' {
            rest.remove(0);
            continue;
        }
        let n_final = b[0] == b'n' && !b.get(1).is_some_and(|c| b"aiueoy".contains(c));
        let m_final = b[0] == b'm' && b.get(1).is_some_and(|c| b"bpm".contains(c));
        if n_final || m_final {
            if out.is_empty() {
                return String::new();
            }
            with_final(&mut out, 4);
            rest.remove(0);
            continue;
        }
        if (b.len() > 1 && b[0] == b[1] && b"kgsztdhbpcfjmr".contains(&b[0])) || rest.starts_with("tch") {
            if out.is_empty() {
                return String::new();
            }
            with_final(&mut out, 19);
            rest.remove(0);
            continue;
        }
        let Some((size, hangul)) = [3, 2, 1].iter().filter(|s| **s <= rest.len()).find_map(|s| syllable(&rest[..*s]).map(|h| (*s, h))) else { return String::new() };
        out.push_str(hangul);
        rest.drain(..size);
    }
    out
}

pub fn romaji(name: &str) -> String {
    let words: Vec<&str> = name.trim().split(|c: char| c.is_whitespace() || c == '-').filter(|w| !w.is_empty()).collect();
    let parts: Vec<String> = words.iter().map(|w| romaji_word(w)).collect();
    if !parts.is_empty() && parts.iter().all(|p| !p.is_empty()) { parts.join(" ") } else { String::new() }
}

fn kana(c: char) -> bool {
    ('\u{3040}'..='\u{30ff}').contains(&c)
}

/// The native name cut into family and given name.
fn split_native(native: &str, last: &str, first: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = native.split(|c: char| c.is_whitespace() || "・･=＝".contains(c)).filter(|p| !p.is_empty()).collect();
    if parts.len() == 2 {
        return Some((parts[0].into(), parts[1].into()));
    }
    let chars: Vec<char> = native.chars().collect();
    if parts.len() != 1 || chars.len() < 2 {
        return None;
    }
    if let Some(change) = (1..chars.len()).find(|&i| kana(chars[i]) != kana(chars[i - 1])) {
        return Some((chars[..change].iter().collect(), chars[change..].iter().collect()));
    }
    if chars.iter().any(|c| kana(*c)) {
        return None;
    }
    let (l, f) = (last.encode_utf16().count() as f64, first.encode_utf16().count() as f64);
    let cut = ((chars.len() as f64 * l / (l + f)).round().max(1.0) as usize).min(chars.len() - 1);
    Some((chars[..cut].iter().collect(), chars[cut..].iter().collect()))
}

fn field(character: &Value, name: &str) -> String {
    character.get(name).filter(|v| crate::ipc::truthy(v)).map(|v| crate::ipc::js_string(Some(v))).unwrap_or_default().trim().to_string()
}

/// characters: [{name, native, first, last}] from AniList. One spelling per Japanese name.
pub fn character_terms(characters: &[Value]) -> Vec<Term> {
    let mut terms: Vec<Term> = Vec::new();
    let term = |ja: &str, ko: &str| Term { ja: ja.into(), ko: ko.into(), greeting: false };
    for character in characters {
        let (native, first, last) = (field(character, "native"), field(character, "first"), field(character, "last"));
        if native.is_empty() {
            continue;
        }
        let (first_ko, last_ko) = (romaji(&first), romaji(&last));
        if !first.is_empty() && !last.is_empty() && !first_ko.is_empty() && !last_ko.is_empty() {
            terms.push(term(&native, &format!("{last_ko} {first_ko}")));
            if let Some((a, b)) = split_native(&native, &last, &first) {
                terms.push(term(&a, &last_ko));
                terms.push(term(&b, &first_ko));
            }
        } else if last.is_empty() && !first_ko.is_empty() {
            terms.push(term(&native, &first_ko));
        }
    }
    let mut out: Vec<Term> = Vec::new();
    for t in terms {
        if !t.ja.is_empty() && !out.iter().any(|o| o.ja == t.ja) {
            out.push(t);
        }
    }
    out
}

fn phrases() -> Vec<Term> {
    [
        ("いただきます", "잘 먹겠습니다", true), ("ごちそうさまでした", "잘 먹었습니다", true), ("ごちそうさま", "잘 먹었어", true),
        ("ただいま", "다녀왔어", true), ("おかえりなさい", "어서 와", true), ("おかえり", "어서 와", true),
        ("いってきます", "다녀올게", true), ("行ってきます", "다녀올게", true), ("いってらっしゃい", "잘 다녀와", true), ("行ってらっしゃい", "잘 다녀와", true),
        ("おやすみなさい", "안녕히 주무세요", true), ("おやすみ", "잘 자", true),
        ("お疲れ様でした", "수고하셨습니다", false), ("お疲れさまでした", "수고하셨습니다", false), ("お疲れ様です", "수고하십니다", false), ("お疲れさまです", "수고하십니다", false),
        ("よろしくお願いします", "잘 부탁드립니다", false), ("よろしくお願いいたします", "잘 부탁드립니다", false),
        ("先輩", "선배", false), ("先生", "선생님", false), ("マジで", "진짜", false),
    ]
    .into_iter()
    .map(|(ja, ko, greeting)| Term { ja: ja.into(), ko: ko.into(), greeting })
    .collect()
}

fn edge(c: Option<char>) -> bool {
    c.is_none_or(|c| c.is_whitespace() || "、。，．！？!?…‥「」『』（）()〜~ー・".contains(c))
}

fn found(line: &str, term: &Term) -> bool {
    let line: Vec<char> = line.chars().collect();
    let ja: Vec<char> = term.ja.chars().collect();
    if ja.is_empty() || ja.len() > line.len() {
        return false;
    }
    for at in 0..=line.len() - ja.len() {
        if line[at..at + ja.len()] != ja[..] {
            continue;
        }
        let before = if at > 0 { Some(line[at - 1]) } else { None };
        let after = line.get(at + ja.len()).copied();
        if term.greeting {
            if edge(before) && edge(after) {
                return true;
            }
            continue;
        }
        if ja.len() > 1 {
            return true;
        }
        if edge(before) && (edge(after) || after.is_some_and(|c| "さくちく様殿君氏先っ".contains(c))) {
            return true;
        }
    }
    false
}

fn longest_only(hits: Vec<Term>) -> Vec<Term> {
    hits.iter()
        .enumerate()
        .filter(|(i, term)| !hits.iter().enumerate().any(|(j, other)| j != *i && other.ja.chars().count() > term.ja.chars().count() && other.ja.contains(&term.ja)))
        .map(|(_, t)| t.clone())
        .collect()
}

/// The entries that appear in a line; one inside a longer one is left out.
pub fn terms_for(line: &str, terms: &[Term]) -> Vec<Term> {
    longest_only(terms.iter().cloned().chain(phrases()).filter(|t| found(line, t)).collect())
}

/// The cast member a speaker tag names.
fn cast_member<'a>(tag: &str, characters: &'a [Value]) -> Option<&'a Value> {
    static PAREN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\([^)]*\)|（[^）]*）").unwrap());
    let name: String = PAREN.replace_all(tag, "").chars().filter(|c| !c.is_whitespace() && *c != '\u{3000}').collect();
    if name.is_empty() || name.chars().any(|c| "･・、,".contains(c)) {
        return None;
    }
    let parts = |c: &Value| {
        let native = c.get("native").map(|v| crate::ipc::text(v)).unwrap_or_default();
        let mut list = vec![native.chars().filter(|c| !c.is_whitespace() && *c != '\u{3000}').collect::<String>()];
        let last = c.get("last").map(|v| crate::ipc::text(v)).unwrap_or_default();
        let first = c.get("first").map(|v| crate::ipc::text(v)).unwrap_or_default();
        if let Some((a, b)) = split_native(native.trim(), &last, &first) {
            list.push(a);
            list.push(b);
        }
        list
    };
    if let Some(full) = characters.iter().find(|c| parts(c)[0] == name) {
        return Some(full);
    }
    let matches: Vec<&Value> = characters.iter().filter(|c| parts(c)[1..].contains(&name)).collect();
    if matches.len() == 1 { Some(matches[0]) } else { None }
}

/// Terms for the sibling words in a cue, for the tagged speaker's sex.
pub fn speaker_terms(text: &str, characters: &[Value]) -> Vec<Term> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[（(]((?:[^（）()]|\([^)]*\))+)[）)]").unwrap());
    const BROTHER: [&str; 8] = ["お兄ちゃん", "おにいちゃん", "おにーちゃん", "お兄さん", "おにいさん", "兄ちゃん", "兄さん", "兄貴"];
    const SISTER: [&str; 9] = ["お姉ちゃん", "おねえちゃん", "おねーちゃん", "おね～ちゃん", "お姉さん", "おねえさん", "姉ちゃん", "姉さん", "姉貴"];
    let mut terms: Vec<Term> = Vec::new();
    let mut speaker: Option<&Value> = None;
    for line in text.split('\n') {
        if let Some(tag) = TAG.captures(line) {
            speaker = cast_member(&tag[1], characters);
        }
        let gender = speaker.and_then(|s| s.get("gender")).map(|g| crate::ipc::text(g).to_lowercase()).unwrap_or_default();
        if gender != "male" && gender != "female" {
            continue;
        }
        let male = gender == "male";
        for (list, word) in [(&BROTHER[..], if male { "형" } else { "오빠" }), (&SISTER[..], if male { "누나" } else { "언니" })] {
            for ja in list {
                if line.contains(ja) && !terms.iter().any(|t| t.ja == *ja) {
                    terms.push(Term { ja: (*ja).into(), ko: word.into(), greeting: false });
                }
            }
        }
    }
    longest_only(terms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names() {
        assert_eq!(romaji("Mahiru"), "마히루");
        assert_eq!(romaji("Shiina"), "시이나");
        assert_eq!(romaji("Amane"), "아마네");
        assert_eq!(romaji("Kyouko"), "쿄코");
        assert_eq!(romaji("Kenji"), "켄지");
        assert_eq!(romaji("Hattori"), "핫토리");
        assert_eq!(romaji("Lelouch"), "");
        let cast = [json!({"name": "Mahiru Shiina", "native": "椎名真昼", "first": "Mahiru", "last": "Shiina", "gender": "Female"})];
        let terms = character_terms(&cast);
        assert_eq!(terms.iter().map(|t| (t.ja.as_str(), t.ko.as_str())).collect::<Vec<_>>(), [("椎名真昼", "시이나 마히루"), ("椎名", "시이나"), ("真昼", "마히루")]);
        assert_eq!(terms_for("真昼さん、いただきます", &terms).iter().map(|t| t.ja.as_str()).collect::<Vec<_>>(), ["真昼", "いただきます"]);
        let sota = [json!({"native": "堀 創太", "first": "Souta", "last": "Hori", "gender": "Male"})];
        assert_eq!(speaker_terms("（創太）お姉ちゃん！", &sota).iter().map(|t| t.ko.as_str()).collect::<Vec<_>>(), ["누나"]);
    }
}
