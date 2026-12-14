//! 구글 번역 (무료): the address Google Translate's own web widgets use (translate.googleapis.com/translate_a/single,
//! client=gtx), no key needed: 작품 상세 > 리뷰 · 평점's 한국어 번역. Not a published API: Google may limit or close it
//! without notice, and then the review stays in its own language (the error says so).
//!
//! A text goes in pieces of at most MAX_CHUNK characters, cut between lines (a line longer than that between words),
//! one request each, a few at a time; the pieces come back joined as they were.

use crate::server::App;
use futures_util::stream::{self, StreamExt, TryStreamExt};
use serde_json::Value;
use std::time::Duration;

const ENDPOINT: &str = "https://translate.googleapis.com/translate_a/single";
const MAX_CHUNK: usize = 1500;
const PARALLEL: usize = 3;

/// `text` cut into pieces of at most `max` characters that join back into it: whole lines where they fit (each piece
/// keeps the line break after it), a longer line cut after a space (else anywhere).
fn chunks(text: &str, max: usize) -> Vec<String> {
    fn push(out: &mut Vec<String>, current: &mut String) {
        if !current.is_empty() {
            out.push(std::mem::take(current));
        }
    }
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in text.split_inclusive('\n') {
        let length = line.chars().count();
        if current.chars().count() + length <= max {
            current.push_str(line);
            continue;
        }
        push(&mut out, &mut current);
        if length <= max {
            current.push_str(line);
            continue;
        }
        // One line longer than a piece: cut after the last space within reach.
        let mut rest: Vec<char> = line.chars().collect();
        while rest.len() > max {
            let cut = rest[..max].iter().rposition(|c| c.is_whitespace()).map_or(max, |at| at + 1).max(1);
            out.push(rest[..cut].iter().collect());
            rest.drain(..cut);
        }
        current = rest.into_iter().collect();
    }
    push(&mut out, &mut current);
    out
}

/// The translation in Google's answer: [[["번역", "original", …], …], null, "en", …], its first parts joined.
fn joined(answer: &Value) -> Option<String> {
    let parts = answer.get(0)?.as_array()?;
    let text: String = parts.iter().filter_map(|part| part.get(0).and_then(Value::as_str)).collect();
    (!text.is_empty()).then_some(text)
}

async fn piece(app: &App, text: String) -> Result<String, String> {
    if text.trim().is_empty() {
        return Ok(text);
    }
    let mut url = url::Url::parse(ENDPOINT).map_err(|e| e.to_string())?;
    url.query_pairs_mut().append_pair("client", "gtx").append_pair("sl", "auto").append_pair("tl", "ko").append_pair("dt", "t").append_pair("q", &text);
    let response = app.web.get(url).timeout(Duration::from_secs(15)).send().await.map_err(|_| "구글 번역에 연결하지 못했습니다.".to_string())?;
    let status = response.status().as_u16();
    if status == 429 {
        return Err("구글 번역이 잠시 요청을 막았습니다. 잠시 후 다시 시도해 주세요.".into());
    }
    if !(200..300).contains(&status) {
        return Err(format!("구글 번역 HTTP {status}"));
    }
    let answer: Value = response.json().await.map_err(|_| "구글 번역의 답을 읽지 못했습니다.".to_string())?;
    let mut out = joined(&answer).ok_or_else(|| "구글 번역이 빈 답을 보냈습니다.".to_string())?;
    // A piece's own line break kept (Google drops a trailing one).
    if text.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/// One text in Korean.
pub async fn translate(app: &App, text: &str) -> Result<String, String> {
    let pieces: Vec<String> = stream::iter(chunks(text, MAX_CHUNK)).map(|chunk| piece(app, chunk)).buffered(PARALLEL).try_collect().await?;
    Ok(pieces.concat())
}

/// Texts in Korean, in the same order.
pub async fn translate_texts(app: &App, texts: &[String]) -> Result<Vec<String>, String> {
    stream::iter(texts.iter()).then(|text| translate(app, text)).try_collect().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pieces_join_back() {
        let text = "First line.\nSecond line is here.\n\nThird.";
        assert_eq!(chunks(text, 1500), vec![text.to_string()]);
        let pieces = chunks(text, 25);
        assert!(pieces.iter().all(|p| p.chars().count() <= 25));
        assert_eq!(pieces.concat(), text);
        let long = "word ".repeat(100);
        let pieces = chunks(&long, 42);
        assert!(pieces.iter().all(|p| p.chars().count() <= 42 && !p.is_empty()));
        assert_eq!(pieces.concat(), long);
        let solid = "가".repeat(30);
        assert_eq!(chunks(&solid, 10).len(), 3);
        assert!(chunks("", 10).is_empty());
    }

    #[test]
    fn reads_answers() {
        let answer = json!([[["좋은 쇼. ", "Good show. ", null, null, 10], ["정말로.", "Really.", null, null, 10], [null, null, "jeongmallo"]], null, "en"]);
        assert_eq!(joined(&answer).as_deref(), Some("좋은 쇼. 정말로."));
        assert_eq!(joined(&json!([[], null, "en"])), None);
        assert_eq!(joined(&json!({ "error": 1 })), None);
    }
}
