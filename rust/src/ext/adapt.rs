//! What the two kinds of extension give, made one: {items, hasNext}, a work's {title, cover, chapters, ...} and a
//! chapter's pages or HTML, whichever kind it came from (mangayomi.rs and lnreader.rs read their own shapes).

use crate::ipc::{js_string, text};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

pub fn field(value: &Value, names: &[&str]) -> String {
    names.iter().map(|n| text(value.get(n).unwrap_or(&Value::Null)).trim().to_string()).find(|t| !t.is_empty()).unwrap_or_default()
}

/// A picture's address, absolute; '' for none (a data: placeholder is the plugin's "no cover").
pub fn picture(site: &str, value: &str) -> String {
    let value = value.trim();
    if value.is_empty() || value.starts_with("data:") {
        return String::new();
    }
    let parsed = url::Url::parse(value).or_else(|_| url::Url::parse(site).and_then(|base| base.join(value)));
    parsed.ok().filter(|u| matches!(u.scheme(), "http" | "https")).map(|u| u.to_string()).unwrap_or_default()
}

pub fn item(title: String, url: String, cover: String) -> Option<Value> {
    (!url.is_empty() && !title.is_empty()).then(|| json!({ "title": title.chars().take(500).collect::<String>(), "url": url, "coverUrl": cover }))
}

/// "Vol.2 Ch.12.5 - 제목", "제 12화", "12": the chapter's number.
pub fn chapter_number(name: &str) -> Option<f64> {
    static NAMED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:chapter|chap|ch|cap[ií]tulo|cap|episode|ep|bölüm|глава|chương|제|第|#)\s*\.?\s*(\d+(?:\.\d+)?)").unwrap());
    static KOREAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)\s*(?:화|話|话|章|장|편|회)").unwrap());
    static VOLUME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:volume|vol|season|시즌|s)\s*\.?\s*\d+|\d+\s*권").unwrap());
    static ANY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(?:\.\d+)?").unwrap());
    let bare = VOLUME.replace_all(name, " ");
    let found = KOREAN.captures(&bare).or_else(|| NAMED.captures(&bare)).and_then(|c| c.get(1)).or_else(|| ANY.find(&bare));
    found.and_then(|m| m.as_str().parse().ok())
}

pub fn chapter(name: String, url: String, date: Option<i64>, scanlator: String, number: Option<f64>) -> Option<Value> {
    (!url.is_empty()).then(|| {
        let number = number.filter(|n| n.is_finite()).or_else(|| chapter_number(&name));
        json!({ "name": if name.is_empty() { url.clone() } else { name }, "url": url, "date": date, "scanlator": scanlator, "number": number.map(crate::ipc::json_number) })
    })
}

/// Genres as a list, whether given as one or as "a, b".
pub fn genres(value: Option<&Value>) -> Vec<String> {
    let list: Vec<String> = match value {
        Some(Value::Array(items)) => items.iter().map(|v| js_string(Some(v))).collect(),
        Some(Value::String(line)) => line.split(',').map(str::to_string).collect(),
        _ => Vec::new(),
    };
    list.into_iter().map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).take(60).collect()
}

/// A date as epoch milliseconds, whether a number, digits in a text, or a date.
pub fn date(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(n) => n.as_f64().map(|n| n as i64).filter(|n| *n > 0),
        Value::String(s) => super::utils::parse_date(s, ""),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_in_chapter_names() {
        for (name, number) in [("Chapter 12.5: X", Some(12.5)), ("Vol.2 Ch.7", Some(7.0)), ("제 103화 - 2부", Some(103.0)), ("3권 12화", Some(12.0)), ("第5話", Some(5.0)), ("12", Some(12.0)), ("프롤로그", None), ("Season 2 Episode 4", Some(4.0))] {
            assert_eq!(chapter_number(name), number, "{name}");
        }
    }

    #[test]
    fn pictures() {
        assert_eq!(picture("https://a.example/x/", "/c.jpg"), "https://a.example/c.jpg");
        assert_eq!(picture("https://a.example", "//cdn.example/c.jpg"), "https://cdn.example/c.jpg");
        assert_eq!(picture("", "c.jpg"), "");
        assert_eq!(picture("https://a.example", "data:image/png;base64,xx"), "");
        assert_eq!(picture("https://a.example", "javascript:alert(1)"), "");
    }
}
