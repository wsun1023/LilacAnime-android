//! 작품 상세 > 리뷰 · 평점 (anime:reviews, anime:summarize-reviews, anime:translate-review): AniList's scores, how many
//! finished or dropped the work, and its users' reviews, read only.
//!
//! A review's body is AniList's markdown mixed with HTML; it is given as plain text segments (no markup reaches the
//! page), the ones written as ~!spoilers!~ marked, so the page can blur them. A review's Korean translation is asked of
//! 구글 번역 only (the free address, no key; see translate::google), the AI 3줄 요약 of the translation API picked in 설정
//! (see translate::cloud::ask_once). Each is kept for the session.
//!
//! The page passes the AniList id anime:extras found (mediaId) when it has it: the work is then asked for at once,
//! without looking it up again, and the page asks ahead, as soon as the extras come, so the tab opens with it.

use super::*;
use crate::ipc::translate::cloud::{self, ApiErr};
use regex::Regex;
use std::sync::LazyLock;

const REVIEWS_QUERY: &str = "query($id:Int,$mal:Int,$page:Int,$sort:[ReviewSort],$reviews:Boolean!){Media(id:$id,idMal:$mal,type:ANIME){id averageScore meanScore favourites popularity stats{scoreDistribution{score amount} statusDistribution{status amount}} reviews(page:$page,perPage:8,sort:$sort) @include(if:$reviews){pageInfo{hasNextPage total} nodes{id score rating ratingAmount summary body createdAt siteUrl user{name avatar{medium}}}}}}";
const SORTS: [&str; 4] = ["RATING_DESC", "CREATED_AT_DESC", "SCORE_DESC", "SCORE_ASC"];
const STATUSES: [&str; 5] = ["COMPLETED", "CURRENT", "PAUSED", "DROPPED", "PLANNING"];
const TTL_MS: f64 = 30.0 * 60000.0;

#[derive(Default)]
pub struct State {
    /// Answers by work, sort, page and whether reviews were asked, for half an hour.
    pages: Mutex<IndexMap<String, (f64, Value)>>,
    /// AI 3줄 요약 by AniList id, and translations by review, for the session.
    summaries: Mutex<HashMap<String, Value>>,
    translations: Mutex<IndexMap<String, Value>>,
}

fn state(app: &App) -> &State {
    &meta(app).reviews
}

/// The AniList id the page already knows for the work (anime:extras' anilistId).
fn media_id(request: &Map<String, Value>) -> Option<f64> {
    let id = js_number(request.get("mediaId"));
    (id.is_finite() && id > 0.0).then_some(id.floor())
}

fn request_of(value: Option<&Value>) -> (Map<String, Value>, Map<String, Value>) {
    let request = value.and_then(Value::as_object).cloned().unwrap_or_default();
    let anime = request.get("anime").and_then(Value::as_object).cloned().unwrap_or_default();
    (request, anime)
}

pub(super) async fn call(app: &Arc<App>, channel: &str, args: &[Value]) -> Answer {
    let (request, anime) = request_of(args.first());
    match channel {
        "anime:reviews" => {
            let sort = request.get("sort").and_then(Value::as_str).filter(|s| SORTS.contains(s)).unwrap_or("RATING_DESC");
            let page = js_number(request.get("page")).max(1.0).min(50.0);
            let page = if page.is_finite() { page as u32 } else { 1 };
            reviews(app, &anime, media_id(&request), sort, page, request.get("includeReviews").is_none_or(truthy)).await
        }
        "anime:summarize-reviews" => summarize(app, &anime, media_id(&request), request.get("force").is_some_and(truthy)).await,
        _ => translate(app, &request).await,
    }
}

/// anime:reviews: the work's scores and watch statuses, and with includeReviews a page of eight reviews. Value::Null
/// when AniList has no entry for the work.
async fn reviews(app: &Arc<App>, anime: &Map<String, Value>, media_id: Option<f64>, sort: &str, page: u32, include: bool) -> Answer {
    let work = media_id.map_or_else(|| extras_key(anime), |id| format!("al:{id}"));
    let key = format!("{work}|{sort}|{page}|{include}");
    {
        let pages = state(app).pages.lock();
        let fresh = |key: &str| pages.get(key).filter(|(at, _)| now_ms() - at < TTL_MS).map(|(_, value)| value.clone());
        // The scores alone: also in the first page of reviews kept for the work.
        if let Some(value) = fresh(&key).or_else(|| if include { None } else { fresh(&format!("{work}|RATING_DESC|1|true")) }) {
            return Ok(value);
        }
    }
    let variables = match media_id {
        Some(id) => Some(json!({ "id": json_number(id) })),
        None => anilist_variables(app, anime).await?,
    };
    let Some(mut variables) = variables else { return Ok(Value::Null) };
    variables["page"] = json!(page);
    variables["sort"] = json!([sort]);
    variables["reviews"] = json!(include);
    let data = anilist(app, REVIEWS_QUERY, variables).await.map_err(|e| e.message)?;
    let Some(media) = data.get("Media").filter(|m| truthy(m)) else { return Ok(Value::Null) };
    let answer = shaped(media, sort, page, include);
    let mut pages = state(app).pages.lock();
    // Kept by the AniList id too: asked first without it (as the page opens), asked after with it (the tab, sorting).
    if media_id.is_none() {
        pages.insert(format!("al:{}|{sort}|{page}|{include}", js_number(media.get("id"))), (now_ms(), answer.clone()));
    }
    pages.insert(key, (now_ms(), answer.clone()));
    if pages.len() > 120 {
        pages.shift_remove_index(0);
    }
    Ok(answer)
}

/// AniList's Media as the page shows it.
fn shaped(media: &Value, sort: &str, page: u32, include: bool) -> Value {
    let stats = media.get("stats");
    let mut scores: Vec<(i64, f64)> = (1..=10).map(|n| (n * 10, 0.0)).collect();
    for item in list(stats.and_then(|s| s.get("scoreDistribution"))) {
        let score = js_number(item.get("score"));
        if let Some(slot) = scores.iter_mut().find(|(s, _)| *s as f64 == score) {
            slot.1 = number_or_zero(item.get("amount"));
        }
    }
    let mut statuses = Map::new();
    for name in STATUSES {
        let amount = list(stats.and_then(|s| s.get("statusDistribution"))).iter().find(|i| i.get("status").and_then(Value::as_str) == Some(name)).map_or(0.0, |i| number_or_zero(i.get("amount")));
        statuses.insert(name.into(), json_number(amount));
    }
    let number = |name: &str| id_number(media.get(name)).map_or(Value::Null, json_number);
    let mut answer = json!({
        "anilistId": json_number(js_number(media.get("id"))),
        "averageScore": number("averageScore"),
        "meanScore": number("meanScore"),
        "favourites": json_number(number_or_zero(media.get("favourites"))),
        "popularity": json_number(number_or_zero(media.get("popularity"))),
        "scores": scores.iter().map(|(score, amount)| json!({ "score": score, "amount": json_number(*amount) })).collect::<Vec<_>>(),
        "statuses": statuses,
        "sort": sort,
        "page": page,
        "reviews": Value::Null,
    });
    if include {
        let connection = media.get("reviews");
        answer["reviews"] = Value::Array(list(connection.and_then(|c| c.get("nodes"))).iter().filter_map(review).collect());
        answer["hasNext"] = json!(connection.and_then(|c| c.pointer("/pageInfo/hasNextPage")).is_some_and(truthy));
        answer["total"] = json_number(number_or_zero(connection.and_then(|c| c.pointer("/pageInfo/total"))));
    }
    answer
}

fn review(node: &Value) -> Option<Value> {
    let id = id_number(node.get("id"))?;
    let body = review_body(&node.get("body").map(text).unwrap_or_default());
    let summary = plain_text(&node.get("summary").map(text).unwrap_or_default());
    if body.is_empty() && summary.is_empty() {
        return None;
    }
    let avatar = node.pointer("/user/avatar/medium").map(text).unwrap_or_default();
    let url = node.get("siteUrl").map(text).unwrap_or_default();
    Some(json!({
        "id": json_number(id),
        "score": json_number(number_or_zero(node.get("score"))),
        "rating": json_number(number_or_zero(node.get("rating"))),
        "ratingAmount": json_number(number_or_zero(node.get("ratingAmount"))),
        "summary": summary,
        "body": body,
        "createdAt": json_number(number_or_zero(node.get("createdAt")) * 1000.0),
        "user": js_trim(&node.pointer("/user/name").map(text).unwrap_or_default()),
        "avatar": if https(&avatar) { avatar } else { String::new() },
        "url": if url.starts_with("https://anilist.co/") { url } else { String::new() },
    }))
}

/// A review's body as segments of plain text, {text, spoiler}: AniList's ~!spoiler!~ marks split it, and the markup in
/// each part is taken out (see plain_text).
fn review_body(raw: &str) -> Vec<Value> {
    let raw = raw.replace("\r\n", "\n");
    let mut segments = Vec::new();
    let mut push = |part: &str, spoiler: bool| {
        let clean = plain_text(part);
        if !clean.is_empty() {
            segments.push(json!({ "text": clean, "spoiler": spoiler }));
        }
    };
    let mut rest = raw.as_str();
    while let Some(open) = rest.find("~!") {
        let Some(close) = rest[open + 2..].find("!~") else { break };
        push(&rest[..open], false);
        push(&rest[open + 2..open + 2 + close], true);
        rest = &rest[open + 2 + close + 2..];
    }
    push(rest, false);
    segments
}

/// AniList markup as plain text: HTML tags (line breaks kept), images and videos (img220(...), youtube(...),
/// ![..](..)), links as their text, bold / centre / strike marks, headings, quotes and rules; entities decoded.
fn plain_text(raw: &str) -> String {
    static RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
        [
            (r"(?i)<br\s*/?>", "\n"),
            (r"(?i)</(p|div|h\d|li)>", "\n"),
            (r"(?s)<[^>]*>", ""),
            (r"(?i)(img|webm|youtube)\d*%?\([^)]*\)", ""),
            (r"!\[[^\]]*\]\([^)]*\)", ""),
            (r"\[([^\]]*)\]\([^)]*\)", "$1"),
            (r"~~~|\*\*|__|~~", ""),
            (r"(?m)^[ \t]*#{1,6}[ \t]*", ""),
            (r"(?m)^[ \t]*>[ \t]?", ""),
            (r"(?m)^[ \t]*(-{3,}|\*{3,}|_{3,})[ \t]*$", ""),
            (r"[ \t]+\n", "\n"),
            (r"\n{3,}", "\n\n"),
        ]
        .into_iter()
        .map(|(pattern, to)| (Regex::new(pattern).unwrap(), to))
        .collect()
    });
    let mut out = raw.to_string();
    for (pattern, to) in RULES.iter() {
        out = pattern.replace_all(&out, *to).into_owned();
    }
    let out = out.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&#039;", "'").replace("&amp;", "&");
    out.trim().to_string()
}

fn api_message(error: ApiErr) -> String {
    error.message
}

/// anime:summarize-reviews: the five most liked reviews as three lines in Korean (good points, weak points, who it
/// suits), kept per work for the session; force asks again.
async fn summarize(app: &Arc<App>, anime: &Map<String, Value>, media_id: Option<f64>, force: bool) -> Answer {
    let page = reviews(app, anime, media_id, "RATING_DESC", 1, true).await?;
    let id = js_string(page.get("anilistId"));
    let reviews: Vec<&Value> = list(page.get("reviews")).iter().take(5).collect();
    if reviews.is_empty() {
        return Err("요약할 리뷰가 없습니다.".into());
    }
    if !force {
        if let Some(kept) = state(app).summaries.lock().get(&id) {
            return Ok(kept.clone());
        }
    }
    // Each review: its score, summary and the parts that give nothing away, the first 1,500 characters.
    let input: Vec<Value> = reviews
        .iter()
        .map(|r| {
            let body: String = list(r.get("body")).iter().filter(|s| !s.get("spoiler").is_some_and(truthy)).map(|s| js_string(s.get("text"))).collect::<Vec<_>>().join("\n");
            json!({ "score": r.get("score"), "summary": r.get("summary"), "text": body.chars().take(1500).collect::<String>() })
        })
        .collect();
    let instructions = "You summarize what anime fans say in their reviews, for a Korean viewer deciding whether to watch. \
        The input is JSON: reviews with their score out of 100. Do not reveal plot twists or endings. Answer with JSON only: \
        {\"good\": \"...\", \"bad\": \"...\", \"audience\": \"...\"}, each one natural Korean sentence of at most 80 characters: \
        good = what reviewers praise, bad = what they find lacking, audience = who would enjoy it.";
    let answer = cloud::ask_once(app, instructions, &json!({ "reviews": input }).to_string()).await.map_err(api_message)?;
    let parsed = cloud::json_answer(&answer).filter(|v| v.is_object()).ok_or_else(|| "AI 요약을 읽지 못했습니다. 다시 시도해 주세요.".to_string())?;
    let line = |name: &str| js_trim(&parsed.get(name).map(text).unwrap_or_default()).to_string();
    let summary = json!({ "good": line("good"), "bad": line("bad"), "audience": line("audience"), "count": reviews.len() });
    if summary["good"] == "" && summary["bad"] == "" && summary["audience"] == "" {
        return Err("AI 요약이 비어 있습니다. 다시 시도해 주세요.".into());
    }
    state(app).summaries.lock().insert(id, summary.clone());
    Ok(summary)
}

/// anime:translate-review: {id, summary, segments: [text]} in Korean by 구글 번역, the segments in the same order
/// (spoilers stay where they were), kept for the session.
async fn translate(app: &Arc<App>, request: &Map<String, Value>) -> Answer {
    let summary = js_trim(&request.get("summary").map(text).unwrap_or_default()).to_string();
    let segments: Vec<String> = list(request.get("segments")).iter().map(|s| js_string(Some(s))).collect();
    let key = format!("{}|{}", js_string(request.get("id")), segments.len());
    if let Some(kept) = state(app).translations.lock().get(&key) {
        return Ok(kept.clone());
    }
    let mut texts = vec![if summary.is_empty() { "-".to_string() } else { summary.clone() }];
    texts.extend(segments.iter().cloned());
    let out = crate::ipc::translate::google::translate_texts(app, &texts).await?;
    let answer = json!({ "summary": if summary.is_empty() { String::new() } else { out[0].clone() }, "segments": out[1..].to_vec() });
    let mut translations = state(app).translations.lock();
    translations.insert(key, answer.clone());
    if translations.len() > 200 {
        translations.shift_remove_index(0);
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoilers_and_markup() {
        let body = "# Great show\r\n\r\nI **loved** it. img220(https://x/y.png)\n~!The hero dies\nat the end!~ Still, [watch it](https://a.b) <br>now.&amp; ~!unclosed";
        let segments = review_body(body);
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0], json!({ "text": "Great show\n\nI loved it.", "spoiler": false }));
        assert_eq!(segments[1], json!({ "text": "The hero dies\nat the end", "spoiler": true }));
        assert_eq!(segments[2]["text"], "Still, watch it\nnow.& ~!unclosed");
        assert_eq!(plain_text("<script>alert(1)</script>~~~center~~~"), "alert(1)center");
        assert!(review_body("img(https://only.png)").is_empty());
    }

    #[test]
    fn shapes_stats() {
        let media = json!({ "id": 5, "averageScore": 84, "favourites": 1200,
            "stats": { "scoreDistribution": [{ "score": 100, "amount": 40 }, { "score": 70, "amount": 9 }],
                       "statusDistribution": [{ "status": "COMPLETED", "amount": 500 }, { "status": "DROPPED", "amount": 20 }] },
            "reviews": { "pageInfo": { "hasNextPage": true, "total": 30 }, "nodes": [
                { "id": 1, "score": 90, "rating": 42, "ratingAmount": 50, "summary": "Nice", "body": "Good", "createdAt": 1700000000, "user": { "name": "a", "avatar": { "medium": "http://insecure" } }, "siteUrl": "https://anilist.co/review/1" },
                { "id": 2, "summary": "", "body": "" } ] } });
        let answer = shaped(&media, "RATING_DESC", 1, true);
        assert_eq!(answer["scores"].as_array().unwrap().len(), 10);
        assert_eq!(answer["scores"][9], json!({ "score": 100, "amount": 40 }));
        assert_eq!(answer["scores"][6]["amount"], 9);
        assert_eq!(answer["statuses"]["COMPLETED"], 500);
        assert_eq!(answer["statuses"]["CURRENT"], 0);
        assert_eq!(answer["meanScore"], Value::Null);
        assert_eq!(answer["reviews"].as_array().unwrap().len(), 1);
        assert_eq!(answer["reviews"][0]["createdAt"], 1_700_000_000_000i64);
        assert_eq!(answer["reviews"][0]["avatar"], "");
        assert_eq!(answer["hasNext"], true);
        assert_eq!(shaped(&media, "RATING_DESC", 1, false)["reviews"], Value::Null);
    }
}
