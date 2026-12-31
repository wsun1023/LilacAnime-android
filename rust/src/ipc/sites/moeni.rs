//! Moeni serves a React shell. Read its public catalog and metadata, then
//! use the rendered episode anchors and the site's own player for playback.
use super::{enc, kept, provider_fetch, schedule_entry};
use crate::ipc::{play::page::Page, subfile::ANDROID_WEBVIEW_UA, Answer};
use crate::server::App;
use serde_json::{json, Map, Value};
use std::{sync::Arc, time::Duration};
use unicode_normalization::UnicodeNormalization;

const WEB: &str = "https://moeni.net/";
const API: &str = "https://api.moeni.net/web/";

async fn get(app: &App, path: &str) -> Answer {
    provider_fetch(app, &format!("{API}{path}"), true, Some(WEB)).await
}

fn id_of(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.trim_start_matches("moeni:").parse().ok()).filter(|id| *id > 0)
}

fn card(item: &Value) -> Option<Value> {
    let id = id_of(&item["id"])?;
    let title = item["title"].as_str()?.trim();
    if title.is_empty() {
        return None;
    }
    let mut image = format!("https://img.moeni.net/{id}");
    if let Some(version) = item["img"].as_str() {
        image.push_str(&format!("?i={}", enc(version)));
    }
    let count = id_of(&item["ep"]);
    Some(json!({
        "provider": "moeni", "mal_id": format!("moeni:{id}"), "id": id, "title": title,
        "url": format!("{WEB}{id}"), "images": {"webp": {"large_image_url": image}},
        "episodes": count, "availableEpisodes": count, "type": item["categories_name"].as_str().unwrap_or("애니"),
        "genres": [], "updatedAt": item["date"]
    }))
}

fn cards(root: &Value) -> Result<Vec<Value>, String> {
    let rows = root.as_array().or_else(|| root["data"].as_array()).ok_or("모에니 목록 형식이 변경되었습니다.")?;
    Ok(rows.iter().filter_map(card).collect())
}

fn key(s: &str) -> String {
    s.nfkc().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn page(rows: &Value, query: Option<&str>, offset: usize) -> Answer {
    let q = key(query.unwrap_or_default());
    let mut matches = rows.as_array().ok_or("모에니 목록이 없습니다.")?.iter()
        .filter(|v| q.is_empty() || key(v["title"].as_str().unwrap_or_default()).contains(&q))
        .skip(offset).filter_map(card);
    let data: Vec<_> = matches.by_ref().take(if q.is_empty() { 36 } else { usize::MAX }).collect();
    let next = offset + data.len();
    Ok(json!({"data": data, "nextOffset": next, "done": matches.next().is_none()}))
}

pub async fn catalog(app: &Arc<App>, query: Option<&str>, offset: &Value) -> Answer {
    let rows = kept(app, |a| &a.ipc.sites.home, "moeni|list".into(), 600_000.0, usize::MAX, |app| async move {
        let list = get(&app, "datalist").await?;
        if !list.as_array().is_some_and(|v| !v.is_empty()) {
            return Err("모에니 목록을 불러오지 못했습니다.".into());
        }
        Ok(list)
    }).await?;
    page(&rows, query, offset.as_u64().unwrap_or(0) as usize)
}

pub async fn home(app: &App, season: bool) -> Answer {
    let root = get(app, if season { "main" } else { "category/onair" }).await?;
    Ok(json!({"data": cards(&root)?}))
}

pub async fn popular(app: &App) -> Answer {
    let root = provider_fetch(app, "https://api.moeni.net/v1/top", true, Some(WEB)).await?;
    Ok(json!({"data": cards(&root)?, "done": true}))
}

pub async fn schedule_items(app: &App, day: i64) -> Result<Vec<Value>, String> {
    let day = ["일", "월", "화", "수", "목", "금", "토"][day as usize];
    let root = get(app, &format!("category/{}", enc(day))).await?;
    Ok(cards(&root)?.into_iter().map(schedule_entry).collect())
}

pub async fn detail(app: &App, anime: Map<String, Value>) -> Answer {
    let id = anime.get("id").and_then(id_of).or_else(|| anime.get("mal_id").and_then(id_of)).ok_or("모에니 작품 번호가 없습니다.")?;
    let root = get(app, &id.to_string()).await?;
    let data = card(&root).filter(|v| v["id"] == id).ok_or("모에니 작품 정보를 찾지 못했습니다.")?;
    Ok(json!({"data": data, "episodes": []}))
}

// Both thumbnail and button layouts contain a full set of hash links.
// Thumbnails may repeat the same anchors on the current page.
const LINKS: &str = r##"(()=>{
 if(location.origin!=='https://moeni.net')return null;
 const links=[...new Set(Array.from(document.querySelectorAll('.playlist a[href*="#"],[id$="-tabpane-ep"] a[href*="#"],.list-group-item a[href^="#"]'),a=>a.hash).filter(h=>h.length>1))];
 if(links.length)return links;
 if(document.querySelector('.playlist,[id$="-tabpane-ep"]'))return null;
 return document.body?.innerText.includes('시청 가능한 영상이 없습니다')?[]:null;
})()"##;

pub async fn episodes(app: &Arc<App>, id: Option<&Value>) -> Answer {
    let id = id.and_then(id_of).ok_or("작품 번호 오류")?;
    if !app.bridge.present() {
        return Err("Android WebView가 필요합니다.".into());
    }
    kept(app, |a| &a.ipc.sites.detail, format!("moeni-episodes|{id}"), 300_000.0, 200, move |app| async move {
        let page = Page::open(&app, "persist:lilac-moeni", 960, 640, "").await;
        page.load(&format!("{WEB}{id}"), WEB, "", "");
        tokio::time::timeout(Duration::from_secs(16), async {
            loop {
                tokio::time::sleep(Duration::from_millis(450)).await;
                match page.eval_in("", LINKS).await {
                    Ok(links @ Value::Array(_)) => return Ok(links),
                    Err(error) if error.contains("destroyed") => return Err(error),
                    _ => {}
                }
            }
        }).await.map_err(|_| "모에니 회차 목록 로딩 시간 초과".to_string())?
    }).await
}

/// Match a single exact catalog title, retaining season and part numbers.
pub async fn matching_id(app: &Arc<App>, titles: &[String]) -> Option<u64> {
    let mut found = None;
    for title in titles.iter().filter(|s| !key(s).is_empty()).take(3) {
        let rows = catalog(app, Some(title), &Value::Null).await.ok()?;
        for item in rows["data"].as_array()? {
            if key(item["title"].as_str()?) == key(title) {
                let id = id_of(&item["id"])?;
                if found.is_some_and(|old| old != id) {
                    return None;
                }
                found = Some(id);
            }
        }
    }
    found
}

fn episode_address(raw: &str) -> Option<(u64, String)> {
    let tail = raw.strip_prefix(WEB)?;
    let (id, hash) = tail.split_once('#')?;
    if hash.is_empty() || !id.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((id.parse().ok()?, format!("#{hash}")))
}

// The page chooses the media source. A browser-local MediaSource cannot be
// passed to ExoPlayer or to the download worker.
fn direct_url(raw: &str) -> Option<bool> {
    let url = url::Url::parse(raw).ok()?;
    if url.scheme() != "https" || crate::stream::blocked_host(&url) || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let path = url.path().to_ascii_lowercase();
    if path.ends_with(".m3u8") { Some(true) } else if path.ends_with(".mp4") { Some(false) } else { None }
}

async fn inspect(app: &Arc<App>, id: u64, hash: Option<String>, number: Option<u64>) -> Answer {
    if !app.bridge.present() {
        return Err("Android WebView가 필요합니다.".into());
    }
    let args = json!({"id": id, "captionsOnly": hash.is_none(), "hash": hash, "number": number});
    let script = format!("({})({args})", include_str!("moeni-media.js"));
    tokio::time::timeout(Duration::from_secs(20), async {
        let page = Page::open(app, "persist:lilac-moeni", 960, 640, "").await;
        page.load(&format!("{WEB}{id}"), WEB, "", "");
        loop {
            tokio::time::sleep(Duration::from_millis(350)).await;
            if let Ok(result @ Value::Object(_)) = page.eval_in("", &script).await {
                return result;
            }
        }
    }).await.map_err(|_| "모에니 영상 정보를 확인하지 못했습니다.".to_string())
}

fn timestamp(seconds: f64) -> String {
    let ms = (seconds * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3600000, ms / 60000 % 60, ms / 1000 % 60, ms % 1000)
}

fn captions(data: &Value) -> Option<String> {
    let mut out = String::from("WEBVTT\n\n");
    for cue in data["cues"].as_array()?.iter().take(10000) {
        let (Some(start), Some(end), Some(text)) = (cue[0].as_f64(), cue[1].as_f64(), cue[2].as_str()) else { continue };
        if start < 0.0 || end <= start || end > 86400.0 || text.trim().is_empty() {
            continue;
        }
        let text = text.lines().map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n").replace("-->", "→");
        out.push_str(&format!("{} --> {}\n{text}\n\n", timestamp(start), timestamp(end)));
        if out.len() > 4_000_000 {
            return None;
        }
    }
    crate::ipc::meta::titles::has_hangul(&out).then_some(out)
}

fn save_track(app: &App, data: &Value) -> Option<Map<String, Value>> {
    let vtt = captions(data)?;
    Some(crate::ipc::subfile::save_provider(app, "moeni", vtt.as_bytes(), "vtt"))
}

pub async fn subtitle(app: &Arc<App>, id: u64, number: u64) -> Option<Map<String, Value>> {
    // The shared subtitle lookup can outlive its caller's timeout. Keep the
    // inspection running to its own deadline so Page::drop destroys the WebView.
    let owner = app.clone();
    let data = tokio::spawn(async move { inspect(&owner, id, None, Some(number)).await }).await.ok()?.ok()?;
    save_track(app, &data)
}

pub async fn resolve(app: &Arc<App>, episode: &Value) -> Answer {
    let (id, hash) = episode_address(episode["url"].as_str().unwrap_or_default()).ok_or("잘못된 모에니 회차입니다.")?;
    let data = inspect(app, id, Some(hash), None).await?;
    let raw = data["direct"].as_str().unwrap_or_default();
    let hls = direct_url(raw).ok_or("이 회차는 모에니 WebView에서만 재생할 수 있어 다운로드할 수 없습니다.")?;
    let mut stream = json!({"url":raw, "hls":hls, "referer":WEB, "subtitleTracks":[],
        "headers":{"Referer":WEB,"User-Agent":ANDROID_WEBVIEW_UA}});
    if let Some(file) = save_track(app, &data) {
        stream["subtitlePath"] = file["path"].clone();
        stream["subtitleUrl"] = file["url"].clone();
        stream["subtitleLabel"] = json!("모에니 한국어 자막");
    }
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn media_types_and_episode_origin() {
        assert_eq!(direct_url("https://example.org/show.m3u8?v=2"), Some(true));
        assert_eq!(direct_url("https://example.org/show.mp4"), Some(false));
        assert!(direct_url("blob:https://moeni.net/id").is_none());
        assert!(direct_url("https://127.0.0.1/show.mp4").is_none());
        assert!(episode_address("https://other.net/1#abc").is_none());
        assert_eq!(episode_address("https://moeni.net/3535#part-02"), Some((3535, "#part-02".into())));
    }
    #[test]
    fn only_valid_korean_cues() {
        assert_eq!(captions(&json!({"cues":[[3,1,"삭제"],[1.25,62.5,"안녕\r\n하세요"]]})).unwrap(),
            "WEBVTT\n\n00:00:01.250 --> 00:01:02.500\n안녕\n하세요\n\n");
        assert!(captions(&json!({"cues":[[0,1,"hello"]]})).is_none());
    }
    #[test]
    fn catalog_search_and_pagination() {
        let rows = json!((1..=37).map(|id| json!({"id": id, "title": format!("애니 {id}기")})).collect::<Vec<_>>());
        let first = page(&rows, None, 0).unwrap();
        assert_eq!(first["nextOffset"], 36);
        assert_eq!(first["done"], false);
        let last = page(&rows, None, 36).unwrap();
        assert_eq!(last["done"], true);
        assert_eq!(last["data"][0]["mal_id"], "moeni:37");
        assert_eq!(page(&rows, Some("애니-３７기"), 0).unwrap()["data"], last["data"]);
    }
    #[test]
    fn detail_card() {
        let item = card(&json!({"id": 3535, "title": "작품", "ep": "24", "img": "3"})).unwrap();
        assert_eq!(item["episodes"], 24);
        assert_eq!(item["images"]["webp"]["large_image_url"], "https://img.moeni.net/3535?i=3");
        assert!(id_of(&json!("moeni:1/other")).is_none());
    }
}
