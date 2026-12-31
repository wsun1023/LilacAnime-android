//! Community Korean subtitle finders (Kairan, Csora, Anissia, Google Drive folders, Tistory, Naver blogs, WinPNG)
//! and download Korean subtitle resolution (main.cjs' findOnlineSubtitle, anissia:makers, findDownloadSubtitle).

use super::matching::{
    community_link_episodes, community_post_episodes, community_post_title, community_score, community_seasons, community_title, is_community_cumulative, is_community_final, is_community_font, pick_community_file, plan_community_links, round_score_diff, search_season, select_community_file, Anchor, CandidateFile, PlannedLink,
};
use super::tracks;
use crate::ipc::meta::display::anilist_media;
use crate::ipc::meta::titles::{community_season, has_hangul, is_hangul, js_len, js_space, js_trim, simple_title};
use crate::ipc::meta::{anilist, read_cache, write_cache};
use crate::ipc::misc::anissia_fetch;
use crate::ipc::play::page::Page;
use crate::ipc::sites::{absolute_url, enc, js_text, now_ms, provider_fetch};
use crate::ipc::subfile::{self, LINKKF_UA};
use crate::ipc::{js_number, js_number_format, js_string, json_number, truthy, Answer};
use crate::server::App;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use regex::Regex;
use scraper::{Html, Selector};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

/// "blog": the blogs the user added (blogs.rs), last.
const COMMUNITY_SOURCES: [&str; 5] = ["kairan", "csora", "anissia", "aniall", "blog"];
const DOWNLOAD_KOREAN_SOURCES: [&str; 8] = ["kairan", "csora", "anissia", "aniall", "blog", "gemini", "linkkf", "user"];
const ANIALL_ORIGIN: &str = "https://aniall.tistory.com";

type SharedPosts = Shared<BoxFuture<'static, Result<Vec<Post>, String>>>;
type SharedOffsets = Shared<BoxFuture<'static, Result<Vec<f64>, String>>>;
type SharedTitles = Shared<BoxFuture<'static, (Vec<String>, Vec<f64>)>>;

#[derive(Clone, Debug)]
pub struct Post {
    pub title: String,
    pub url: String,
    pub html: String,
    pub page_title: String,
    pub log_no: String,
}

#[derive(Default)]
pub struct CommunityState {
    posts: Mutex<HashMap<String, (f64, Vec<Post>)>>,
    post_requests: Mutex<HashMap<String, SharedPosts>>,
    post_retry_at: Mutex<HashMap<String, f64>>,
    prequels: Mutex<HashMap<i64, (f64, Vec<f64>)>>,
    prequel_requests: Mutex<HashMap<i64, SharedOffsets>>,
    search_titles: Mutex<HashMap<String, (f64, SharedTitles)>>,
    drive_listings: Mutex<HashMap<String, (f64, Vec<DriveEntry>)>>,
    aniall_searches: Mutex<HashMap<String, (f64, Vec<Post>)>>,
    aniall_pages: Mutex<HashMap<String, (f64, String)>>,
}

fn state(app: &App) -> &CommunityState {
    &app.ipc.subfind.community
}

fn s(value: Option<&Value>) -> String {
    match value {
        Some(v) if truthy(v) => js_string(Some(v)),
        _ => String::new(),
    }
}

fn is_subtitle_file(name: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(ass|ssa|srt|vtt|smi)$").unwrap());
    RE.is_match(name)
}

fn drive_id(url: &str) -> Option<String> {
    static FILE_D: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/file/d/([^/?]+)").unwrap());
    static Q_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[?&]id=([^&]+)").unwrap());
    FILE_D.captures(url).or_else(|| Q_ID.captures(url)).map(|c| c[1].to_string())
}

pub(super) fn drive_folder_id(url: &str) -> Option<String> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"drive\.google\.com/(?:drive/(?:u/\d+/)?folders/|embeddedfolderview\?id=)([\w-]+)").unwrap());
    RE.captures(url).map(|c| c[1].to_string())
}

// --- Blogger posts index (communityPosts) --------------------------------------------------------------------------

async fn community_posts(app: &Arc<App>, blog_in: &str, force: bool) -> Result<Vec<Post>, String> {
    let parsed = url::Url::parse(blog_in).map_err(|_| "Invalid URL".to_string())?;
    let blog = parsed.origin().ascii_serialization();
    let host_first = parsed.host_str().unwrap_or("blog").split('.').next().unwrap_or("blog").to_string();
    let file_name = format!("community-{host_first}.json");

    let cached: Option<(f64, Vec<Post>)> = {
        let mem = state(app).posts.lock().get(&blog).cloned();
        match mem {
            Some(c) => Some(c),
            None => {
                let raw = read_cache(app, &file_name);
                let time = js_number(raw.get("time"));
                let list: Vec<Post> = raw
                    .get("posts")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|p| Post {
                        title: s(p.get("title")),
                        url: s(p.get("url")),
                        html: s(p.get("html")),
                        page_title: String::new(),
                        log_no: String::new(),
                    })
                    .collect();
                if !list.is_empty() && time.is_finite() { Some((time, list)) } else { None }
            }
        }
    };
    let now = now_ms();
    let age = cached.as_ref().filter(|(_, p)| !p.is_empty()).map_or(f64::INFINITY, |(t, _)| now - *t);
    let retry_at = state(app).post_retry_at.lock().get(&blog).copied().unwrap_or(0.0);
    if age < if force { 10.0 * 60.0 * 1000.0 } else { 24.0 * 3600.0 * 1000.0 } || (cached.as_ref().is_some_and(|(_, p)| !p.is_empty()) && now < retry_at) {
        if let Some(c) = cached {
            state(app).posts.lock().insert(blog, c.clone());
            return Ok(c.1);
        }
    }
    let fut = {
        let mut reqs = state(app).post_requests.lock();
        if let Some(existing) = reqs.get(&blog) {
            existing.clone()
        } else {
            let (app_c, blog_c, file_c, cached_c) = (app.clone(), blog.clone(), file_name.clone(), cached.clone());
            let fut: SharedPosts = async move {
                match fetch_blogger_posts(&app_c, &blog_c).await {
                    Ok(posts) => {
                        let now = now_ms();
                        state(&app_c).posts.lock().insert(blog_c.clone(), (now, posts.clone()));
                        let mut save = Map::new();
                        save.insert("time".into(), json_number(now));
                        save.insert(
                            "posts".into(),
                            Value::Array(posts.iter().map(|p| json!({ "title": p.title, "url": p.url, "html": p.html })).collect()),
                        );
                        write_cache(&app_c, &file_c, &save);
                        state(&app_c).post_retry_at.lock().remove(&blog_c);
                        Ok(posts)
                    }
                    Err(err) => {
                        state(&app_c).post_retry_at.lock().insert(blog_c.clone(), now_ms() + 60_000.0);
                        if let Some(c) = cached_c.filter(|(_, p)| !p.is_empty()) {
                            state(&app_c).posts.lock().insert(blog_c, c.clone());
                            Ok(c.1)
                        } else {
                            Err(err)
                        }
                    }
                }
            }
            .boxed()
            .shared();
            reqs.insert(blog.clone(), fut.clone());
            fut
        }
    };
    let res = fut.await;
    state(app).post_requests.lock().remove(&blog);
    res
}

async fn fetch_blogger_posts(app: &App, blog: &str) -> Result<Vec<Post>, String> {
    let ref_url = format!("{blog}/");
    let page = |start: usize| {
        let url = format!("{blog}/feeds/posts/default?alt=json&max-results=150&start-index={start}");
        let ref_u = ref_url.clone();
        async move { provider_fetch(app, &url, true, Some(&ref_u)).await }
    };
    let first = page(1).await?;
    let total = js_number(first.get("feed").and_then(|f| f.get("openSearch$totalResults")).and_then(|t| t.get("$t")));
    let total = if total.is_finite() && total > 0.0 { total as usize } else { 0 };
    let mut starts = Vec::new();
    let mut st = 151usize;
    while st <= total {
        starts.push(st);
        st += 150;
    }
    let mut roots = vec![first];
    if !starts.is_empty() {
        use futures_util::stream::{self, StreamExt};
        let mut results: Vec<(usize, Result<Value, String>)> = stream::iter(starts.into_iter().enumerate())
            .map(|(idx, start)| async move { (idx, page(start).await) })
            .buffer_unordered(3)
            .collect()
            .await;
        results.sort_by_key(|(idx, _)| *idx);
        for (_, r) in results {
            roots.push(r?);
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut posts: Vec<Post> = Vec::new();
    for root in roots {
        for entry in root.get("feed").and_then(|f| f.get("entry")).and_then(Value::as_array).into_iter().flatten() {
            let url = entry
                .get("link")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .find(|x| x.get("rel").and_then(Value::as_str) == Some("alternate"))
                .and_then(|x| x.get("href"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !url.is_empty() && seen.insert(url.clone()) {
                let title = s(entry.get("title").and_then(|t| t.get("$t")));
                let html = s(entry.get("content").and_then(|t| t.get("$t")).filter(|v| truthy(v)).or_else(|| entry.get("summary").and_then(|t| t.get("$t"))));
                posts.push(Post { title, url, html, page_title: String::new(), log_no: String::new() });
            }
        }
    }
    if posts.is_empty() || (total > 0 && posts.len() < total) {
        return Err("자막 게시물 목록을 다 받지 못했습니다.".into());
    }
    Ok(posts)
}

// --- Links & post ranking (communityLinks, rankCommunityPosts) -----------------------------------------------------

/// "극장판", "劇場版", "The Movie": a movie's mark, which one side may carry and the other not.
static MOVIE_MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)극장판|劇場版|(?-u:\b)(?:the[\s\u{feff}]+)?movie(?-u:\b)").unwrap());

/// A title without its movie mark ("극장판 명탐정 코난: 척안의 잔상" → "명탐정 코난: 척안의 잔상").
fn without_movie_mark(text: &str) -> String {
    js_trim(&MOVIE_MARK.replace_all(text, " ")).to_string()
}

#[derive(Clone, Debug)]
struct RankedMatch {
    post: Post,
    score: f64,
    season: u32,
    file_season: Option<u32>,
    links: Vec<String>,
    link_info: Vec<PlannedLink>,
    episode: f64,
    strict: bool,
    bundle: bool,
}

#[cfg(test)]
fn community_links(post: &Post, episode: f64, offsets: &[f64], allow_offset: bool, season: Option<u32>) -> Option<(Vec<String>, Vec<PlannedLink>, f64, bool, bool)> {
    community_links_inner(post, episode, offsets, allow_offset, season, false)
}

fn community_links_inner(post: &Post, episode: f64, offsets: &[f64], allow_offset: bool, season: Option<u32>, ignore_title_ep: bool) -> Option<(Vec<String>, Vec<PlannedLink>, f64, bool, bool)> {
    static HREF_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)drive\.google\.com|docs\.google\.com|\.(?:zip|7z|rar)(?:$|\?)|\.(?:ass|ssa|srt|vtt|smi)(?:$|\?)").unwrap());
    static TORRENT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.torrent(?:$|[?&])").unwrap());
    static LABEL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(?:ass|ssa|srt|vtt|smi|zip|7z|rar)(?:[\s\u{feff}]*\(?\d+(?:\.\d+)?[\s\u{feff}]*[KMG]B\)?)?$").unwrap());

    let doc = Html::parse_document(&post.html);
    let sel = Selector::parse("a[href]").unwrap();
    let mut anchors: Vec<Anchor> = Vec::new();
    for a in doc.select(&sel) {
        let raw_href = a.value().attr("href").unwrap_or("");
        let href = absolute_url(raw_href, Some(&post.url));
        let label = js_trim(&a.text().collect::<String>()).to_string();
        if TORRENT_RE.is_match(&href) || TORRENT_RE.is_match(&label) {
            continue;
        }
        if (HREF_RE.is_match(&href) || LABEL_RE.is_match(&label)) && !anchors.iter().any(|x| x.href == href) {
            anchors.push(Anchor { href, label });
        }
    }
    if url::Url::parse(&post.url).ok().and_then(|u| u.host_str().map(is_erulabo_host)).unwrap_or(false) {
        static FILE_PATH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/file/[^/?#]+$").unwrap());
        static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
        let btn_sel = Selector::parse("#post-body button[data-file-url], button[data-file-url]").unwrap();
        let title_sel = Selector::parse(".og-title").unwrap();
        for btn in doc.select(&btn_sel) {
            if btn.value().classes().any(|c| c == "og-font-link") {
                continue;
            }
            let raw_path = btn.value().attr("data-file-url").unwrap_or("");
            if !FILE_PATH_RE.is_match(raw_path) {
                continue;
            }
            let href = absolute_url(raw_path, Some(&post.url));
            if anchors.iter().any(|x| x.href == href) {
                continue;
            }
            let raw_label = btn
                .select(&title_sel)
                .next()
                .map(|el| el.text().collect::<String>())
                .unwrap_or_else(|| btn.text().collect::<String>());
            let label = js_trim(&SPACES.replace_all(&raw_label, " ")).to_string();
            anchors.push(Anchor { href, label });
        }
    }
    let title_episodes = if ignore_title_ep { super::matching::Episodes::default() } else { community_post_episodes(&post.title) };
    let plan = |num: f64| plan_community_links(&post.title, &title_episodes, &anchors, num, season);
    let named = |found: &super::matching::LinkPlan| found.tiers.iter().any(|tier| tier.iter().any(|link| community_link_episodes(&link.label).any()));
    let mut number = episode;
    let mut found = plan(episode);
    if allow_offset && !title_episodes.any() && !named(&found) {
        for &offset in offsets {
            let next = episode + offset;
            if !next.is_finite() || next <= episode {
                continue;
            }
            let other = plan(next);
            if named(&other) {
                number = next;
                found = other;
                break;
            }
        }
    }
    if found.tiers.is_empty() {
        return None;
    }
    // A post titled with other episodes ("12화(끝)") is not this episode's, unless its links are an explicit
    // multi-episode bundle covering this episode ("1~12화.zip", "[이전 화 포함].zip", or an unnamed archive on a final post).
    let mut cross_ep_bundle = false;
    if title_episodes.any() && !title_episodes.has(number) {
        static ARC_LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(?:zip|7z|rar)(?:$|\?|[\s\u{feff}(])").unwrap());
        let final_post = is_community_final(&post.title);
        let max_ep = title_episodes
            .list
            .iter()
            .copied()
            .chain(title_episodes.ranges.iter().map(|r| r.1))
            .fold(f64::NEG_INFINITY, f64::max);
        let is_bundle_link = |link: &PlannedLink| {
            let named = community_link_episodes(&link.label);
            if named.has(number) {
                return true;
            }
            if is_community_cumulative(&link.label) && number <= max_ep {
                return true;
            }
            final_post && number <= max_ep && !named.any() && (ARC_LINK.is_match(&link.label) || ARC_LINK.is_match(&link.href))
        };
        found.tiers = found
            .tiers
            .into_iter()
            .map(|tier| tier.into_iter().filter(is_bundle_link).collect::<Vec<_>>())
            .filter(|tier| !tier.is_empty())
            .collect();
        if found.tiers.is_empty() {
            return None;
        }
        cross_ep_bundle = true;
    }
    let mut link_info: Vec<PlannedLink> = Vec::new();
    for (idx, tier) in found.tiers.iter().enumerate() {
        for link in tier {
            let mut l = link.clone();
            l.tier = idx;
            if cross_ep_bundle {
                l.exact = false;
            }
            link_info.push(l);
        }
    }
    for f in &found.fonts {
        link_info.push(PlannedLink { href: f.href.clone(), label: f.label.clone(), exact: false, tier: 99, font: true });
    }
    let bundle = cross_ep_bundle
        || !title_episodes.ranges.is_empty()
        || title_episodes.list.len() > 1
        || found.tiers.iter().flatten().any(|link| {
            let e = community_link_episodes(&link.label);
            !e.ranges.is_empty() || e.list.len() > 1
        });
    let strict = bundle || !found.tiers.first().and_then(|t| t.first()).is_some_and(|l| l.exact);
    let links: Vec<String> = link_info.iter().map(|l| l.href.clone()).collect();
    Some((links, link_info, number, strict, bundle))
}

/// A post titled without Hangul ("LIAR GAME") whose files name the work in Korean ("라이어 게임 1-3 SubsPlease"): how
/// well the name before a file's episodes matches the title asked, if well (0.8 or more), else 0.
fn file_named_score(post: &Post, name: &str) -> f64 {
    static WORK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(.*?\S)[\s\u{feff}]+(?:s\d|시즌|season|\d)").unwrap());
    if post.title.chars().any(is_hangul) {
        return 0.0;
    }
    let doc = Html::parse_fragment(&post.html);
    let sel = Selector::parse("a[href]").unwrap();
    let best = doc
        .select(&sel)
        .filter_map(|a| WORK.captures(js_trim(&a.text().collect::<String>())).map(|c| c[1].to_string()))
        .map(|work| community_score(name, &community_title(&work)))
        .fold(0.0f64, f64::max);
    if best >= 0.8 { best } else { 0.0 }
}

/// The season of a post holding two, each named by its subtitle ("클레바테스 1기 -마수의 왕과 아기와 시체 용사- / 2기
/// -마수의 왕과 거짓된 용사 전승-"), whose subtitle the title asked contains.
fn season_by_subtitle(post_title: &str, asked: &str) -> Option<u32> {
    static PART: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+)[\s\u{feff}]*기([^/]*)").unwrap());
    let key = super::matching::title_key(asked);
    PART.captures_iter(post_title).find_map(|c| {
        let sub = super::matching::title_key(&c[2]);
        (js_len(&sub) >= 4 && key.contains(sub.as_str())).then(|| c[1].parse().ok()).flatten()
    })
}

static STRIP_SEASON_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s\u{feff}]*(?:\d+[\s\u{feff}]*기|season[\s\u{feff}]*\d+|시즌[\s\u{feff}]*\d+|\d+(?:st|nd|rd|th)[\s\u{feff}]*season)").unwrap());

fn compact_simple(text: &str) -> String {
    simple_title(text).chars().filter(|c| !js_space(*c)).collect()
}

/// Strips the explicit season marker from a queried title; when `season >= 2` came from a spaced trailing digit
/// ("이세계 유유자적 농가 2") with no `N기`/`Season N`, strips that trailing digit too so `base` stays season-neutral.
fn strip_season_from_wanted(wanted: &str, season: u32) -> String {
    static TRAIL_DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([가-힣])[\s\u{feff}]+([2-9])[\s\u{feff}]*$").unwrap());
    let mut base_raw = String::with_capacity(wanted.len());
    let mut last = 0;
    for m in STRIP_SEASON_RE.find_iter(wanted) {
        if m.as_str().ends_with('기') && wanted[m.end()..].chars().next().is_some_and(is_hangul) {
            continue;
        }
        base_raw.push_str(&wanted[last..m.start()]);
        base_raw.push(' ');
        last = m.end();
    }
    base_raw.push_str(&wanted[last..]);
    let mut base = community_title(&base_raw);
    if season >= 2 && community_season(wanted).is_none() {
        if let Some(c) = TRAIL_DIGIT.captures(&base) {
            if c[2].parse::<u32>().ok() == Some(season) {
                let end = c.get(1).unwrap().end();
                base = js_trim(&base[..end]).to_string();
            }
        }
    }
    base
}

/// Distinctive subtitle following a season marker ("주술회전 3기 「사멸회유」" -> "사멸회유",
/// "... 4th Season 2학년 1학기" -> "2학년1학기") so unmarked sequel posts carrying that arc name match.
fn season_arc_key(wanted: &str) -> Option<String> {
    for m in STRIP_SEASON_RE.find_iter(wanted) {
        if m.as_str().ends_with('기') && wanted[m.end()..].chars().next().is_some_and(is_hangul) {
            continue;
        }
        let key = compact_simple(&wanted[m.end()..]);
        if js_len(&key) >= 2 {
            return Some(key);
        }
    }
    None
}

/// Whether `raw_title` is a whole-season post whose trailing single digit is the season ("옆집 천사님 2",
/// "비극의 원흉... 2 자막") rather than an episode number.
fn is_trailing_season_post(raw_title: &str, season: u32, wanted_base: &str) -> bool {
    static TAIL_NOISE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:[\s\u{feff}]*(?:\((?:끝|완|完)\)|\[(?:끝|완|完)\]|자막))+$").unwrap());
    static TRAIL_DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[가-힣][\s\u{feff}]+([2-9])[\s\u{feff}]*$").unwrap());
    if season < 2 || community_season(raw_title).is_some() || super::matching::community_episodes(raw_title).any() {
        return false;
    }
    let norm = crate::ipc::meta::titles::nfkc(raw_title);
    let cleaned = TAIL_NOISE.replace(&norm, "");
    let Some(n) = TRAIL_DIGIT.captures(cleaned.as_ref()).and_then(|c| c[1].parse::<u32>().ok()) else {
        return false;
    };
    let suffix = n.to_string();
    n == season && !js_trim(wanted_base).ends_with(&suffix)
}

/// Whether `post_title` belongs to `season`, including spaced trailing digits ("해골기사님은 지금 이세계 모험 중 2",
/// "옆집 천사님 2", "비극의 원흉... 2 자막") when `season >= 2` and `wanted_base` itself does not end with that digit
/// (so "페르소나 5" stays Season 1).
fn post_matches_season(post_title: &str, season: u32, wanted_base: &str) -> bool {
    static TRAIL_DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[가-힣][\s\u{feff}]+([2-9])[\s\u{feff}]*$").unwrap());
    let pt = community_post_title(post_title);
    if community_seasons(&pt).contains(&season) || is_trailing_season_post(post_title, season, wanted_base) {
        return true;
    }
    if season >= 2 && community_season(&pt).is_none() {
        if let Some(n) = TRAIL_DIGIT.captures(&pt).and_then(|c| c[1].parse::<u32>().ok()) {
            let suffix = n.to_string();
            if n == season && !js_trim(wanted_base).ends_with(&suffix) {
                return true;
            }
        }
    }
    false
}

fn rank_community_posts(posts: &[Post], title: &str, episode: f64, original_title: &str, offsets: &[f64], asked_season: Option<u32>) -> Vec<RankedMatch> {
    static SKIP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"작업[\s\u{feff}]*중|하차").unwrap());

    let file_season = asked_season.or_else(|| search_season(title, original_title));
    let season = file_season.unwrap_or(1);
    // A movie asked for: its post may carry the mark or not ("명탐정 코난- 척안의 잔상 자막"), so neither side's counts.
    let want_movie = MOVIE_MARK.is_match(title) || MOVIE_MARK.is_match(original_title);
    let wanted = community_title(&if want_movie { without_movie_mark(title) } else { title.to_string() });
    let base = strip_season_from_wanted(&wanted, season);
    let rank = |list: Vec<&Post>, name: &str, number: f64| -> Vec<RankedMatch> {
        let mut out: Vec<RankedMatch> = list
            .into_iter()
            .filter_map(|post| {
                let trailing_season = is_trailing_season_post(&post.title, season, &base);
                let post_title = if trailing_season { community_title(&post.title) } else { community_post_title(&post.title) };
                let post_title = if want_movie { community_title(&without_movie_mark(&post_title)) } else { post_title };
                let mut score = community_score(name, &post_title);
                if score < 0.52 {
                    score = file_named_score(post, name);
                }
                if score < 0.52 {
                    return None;
                }
                // Asked by a season's subtitle alone: the season the post's title gives that subtitle.
                let (season, file_season) = match file_season.is_none().then(|| season_by_subtitle(&post.title, name)).flatten() {
                    Some(own) => (own, Some(own)),
                    None => (season, file_season),
                };
                // Asked for the first season, a post naming more of the work ("주술회전 사멸회유 전편") is a later part.
                if season == 1 && super::matching::extends_title(name, &post_title) {
                    return None;
                }
                let (links, link_info, ep, strict, bundle) = community_links_inner(post, number, offsets, season > 1, Some(season), trailing_season)?;
                Some(RankedMatch { post: post.clone(), score, season, file_season, links, link_info, episode: ep, strict, bundle })
            })
            .collect();
        out.sort_by(|a, b| round_score_diff(b.score, a.score).then_with(|| a.strict.cmp(&b.strict)));
        out
    };
    // A movie's post is no TV episode's subtitle, unless a movie is what is asked for.
    let usable: Vec<&Post> = posts.iter().filter(|p| !SKIP.is_match(&p.title) && (want_movie || !MOVIE_MARK.is_match(&p.title))).collect();
    let direct_in: Vec<&Post> = usable.iter().copied().filter(|p| post_matches_season(&p.title, season, &base)).collect();
    let direct = rank(direct_in, &wanted, episode);
    if !direct.is_empty() || season < 2 {
        return direct;
    }
    let unmarked: Vec<&Post> = usable.iter().copied().filter(|p| community_season(&community_post_title(&p.title)).is_none()).collect();
    if let Some(arc) = season_arc_key(&wanted) {
        let arc_in: Vec<&Post> = unmarked.iter().copied().filter(|p| compact_simple(&community_post_title(&p.title)).contains(arc.as_str())).collect();
        let arc_found = rank(arc_in, &base, episode);
        if !arc_found.is_empty() {
            return arc_found;
        }
    }
    for &offset in offsets {
        let number = episode + offset;
        let found: Vec<RankedMatch> = rank(unmarked.clone(), &base, number)
            .into_iter()
            .filter(|x| {
                x.episode == number
                    && (community_post_episodes(&x.post.title).has(number)
                        || !x.strict
                        || (!community_post_episodes(&x.post.title).any() && is_community_final(&x.post.title)))
            })
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

// --- Previous seasons' episodes (AniList prequel chain) ------------------------------------------------------------

async fn previous_season_episodes(app: &Arc<App>, anime: &Map<String, Value>, title: &str) -> Result<Vec<f64>, String> {
    let season = search_season(title, &s(anime.get("title"))).unwrap_or(1);
    if season < 2 {
        return Ok(Vec::new());
    }
    let mut id = js_number(anime.get("anilistId"));
    if !(id != 0.0 && id.is_finite()) {
        let atitle = s(anime.get("title"));
        if !atitle.is_empty() && !has_hangul(&atitle) {
            if let Ok(Some(media)) = anilist_media(app, &atitle, anime).await {
                id = js_number(media.get("id"));
            }
        }
    }
    if !(id != 0.0 && id.is_finite()) {
        return Ok(Vec::new());
    }
    let id = id as i64;
    if let Some((at, offsets)) = state(app).prequels.lock().get(&id).cloned() {
        if now_ms() - at < 10.0 * 60.0 * 1000.0 {
            return Ok(offsets);
        }
    }
    let fut = {
        let mut reqs = state(app).prequel_requests.lock();
        if let Some(existing) = reqs.get(&id) {
            existing.clone()
        } else {
            let app_c = app.clone();
            let fut: SharedOffsets = async move {
                const QUERY: &str = "query($id:Int){Media(id:$id,type:ANIME){relations{edges{relationType node{id format episodes}}}}}";
                let mut counts: Vec<f64> = Vec::new();
                let mut seen: HashSet<i64> = HashSet::new();
                let mut current = id;
                for _ in 0..8 {
                    if current == 0 || !seen.insert(current) {
                        break;
                    }
                    let data = anilist(&app_c, QUERY, json!({ "id": current })).await.map_err(|e| e.message)?;
                    let Some(edges) = data.get("Media").and_then(|m| m.get("relations")).and_then(|r| r.get("edges")).and_then(Value::as_array) else {
                        return Err("이전 시즌 회차 정보를 읽지 못했습니다.".into());
                    };
                    let prequel = edges.iter().find(|edge| {
                        edge.get("relationType").and_then(Value::as_str) == Some("PREQUEL")
                            && matches!(edge.get("node").and_then(|n| n.get("format")).and_then(Value::as_str), Some("TV" | "TV_SHORT" | "ONA"))
                            && edge.get("node").and_then(|n| n.get("episodes")).is_some_and(truthy)
                    });
                    let Some(prequel) = prequel else { break };
                    let next_id = js_number(prequel.get("node").and_then(|n| n.get("id"))) as i64;
                    if seen.contains(&next_id) {
                        break;
                    }
                    let count = js_number(prequel.get("node").and_then(|n| n.get("episodes")));
                    if !count.is_finite() || count <= 0.0 {
                        break;
                    }
                    counts.push(count);
                    current = next_id;
                }
                let mut offsets: Vec<f64> = Vec::new();
                if let Some(&first) = counts.first() {
                    if first > 0.0 {
                        offsets.push(first);
                    }
                }
                let sum: f64 = counts.iter().sum();
                if sum > 0.0 && !offsets.contains(&sum) {
                    offsets.push(sum);
                }
                let mut cache = state(&app_c).prequels.lock();
                if cache.len() > 128 {
                    if let Some(k) = cache.keys().next().copied() {
                        cache.remove(&k);
                    }
                }
                cache.insert(id, (now_ms(), offsets.clone()));
                Ok(offsets)
            }
            .boxed()
            .shared();
            reqs.insert(id, fut.clone());
            fut
        }
    };
    let res = fut.await;
    state(app).prequel_requests.lock().remove(&id);
    res
}

// --- Google Drive folders ------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct DriveEntry {
    id: String,
    name: String,
    folder: bool,
}

/// A Drive folder's listing, kept 10 minutes.
async fn drive_folder_entries(app: &App, id: &str) -> Result<Vec<DriveEntry>, String> {
    if let Some((at, entries)) = state(app).drive_listings.lock().get(id).cloned() {
        if now_ms() - at < 10.0 * 60.0 * 1000.0 {
            return Ok(entries);
        }
    }
    let entries = fetch_drive_folder_entries(app, id).await?;
    let mut cache = state(app).drive_listings.lock();
    cache.retain(|_, (at, _)| now_ms() - *at < 10.0 * 60.0 * 1000.0);
    cache.insert(id.to_string(), (now_ms(), entries.clone()));
    Ok(entries)
}

async fn fetch_drive_folder_entries(app: &App, id: &str) -> Result<Vec<DriveEntry>, String> {
    let url = format!("https://drive.google.com/embeddedfolderview?id={}", enc(id));
    let html = provider_fetch(app, &url, false, Some("https://drive.google.com/")).await?;
    let text = js_text(&html);
    let doc = Html::parse_document(&text);
    let entry_sel = Selector::parse(".flip-entry").unwrap();
    let a_sel = Selector::parse("a").unwrap();
    let title_sel = Selector::parse(".flip-entry-title").unwrap();
    let mut out = Vec::new();
    for node in doc.select(&entry_sel) {
        let eid = node.value().attr("id").unwrap_or("").strip_prefix("entry-").unwrap_or("").to_string();
        let href = node.select(&a_sel).next().and_then(|a| a.value().attr("href")).unwrap_or("");
        let name = node.select(&title_sel).next().map(|t| js_trim(&t.text().collect::<String>()).to_string()).unwrap_or_default();
        if !eid.is_empty() && !name.is_empty() {
            out.push(DriveEntry { id: eid, name, folder: href.contains("/folders/") });
        }
    }
    Ok(out)
}

async fn drive_folder_files(app: &App, id: &str, title: &str) -> Vec<DriveEntry> {
    static SUB_OR_ARC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(?:ass|ssa|srt|vtt|smi|zip|7z|rar)$").unwrap());
    static FONT_FILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(?:ttf|otf|ttc|woff2?)$").unwrap());
    static STRUCTURAL_TV: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:tva?|본편|자막|subs?|ass|smi|srt)$").unwrap());
    static NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").unwrap());

    #[derive(Clone)]
    struct Item {
        id: String,
        depth: usize,
        matched: bool,
        path: Vec<i64>,
    }
    let want_movie = MOVIE_MARK.is_match(title);
    let wanted = community_title(title);
    let named = |entry: &DriveEntry| community_score(&wanted, &community_title(&entry.name)) >= 0.52;
    let is_structural = |entry: &DriveEntry| {
        let name = js_trim(&entry.name);
        if want_movie { MOVIE_MARK.is_match(name) } else { STRUCTURAL_TV.is_match(name) }
    };
    let mut queue = vec![Item { id: id.to_string(), depth: 0, matched: false, path: Vec::new() }];
    let mut seen: HashSet<String> = HashSet::new();
    let mut root_fonts: Vec<DriveEntry> = Vec::new();
    let mut listings = 0usize;

    while !queue.is_empty() && listings < 40 {
        queue.sort_by(|a, b| {
            let max_len = a.path.len().max(b.path.len());
            for i in 0..max_len {
                let x = a.path.get(i).copied().unwrap_or(-1);
                let y = b.path.get(i).copied().unwrap_or(-1);
                if x != y {
                    return y.cmp(&x);
                }
            }
            a.depth.cmp(&b.depth)
        });
        let take = queue.len().min(6);
        let batch: Vec<Item> = queue.drain(..take).filter(|item| seen.insert(item.id.clone())).collect();
        listings += batch.len();
        let listed = futures_util::future::join_all(batch.iter().map(|item| async move { drive_folder_entries(app, &item.id).await.unwrap_or_default() })).await;
        let mut own: Option<Vec<Item>> = None;
        for (item, entries) in batch.into_iter().zip(listed) {
            let (folders, mut files): (Vec<DriveEntry>, Vec<DriveEntry>) = entries.into_iter().partition(|e| e.folder);
            if item.depth == 0 {
                for f in &files {
                    if (is_community_font(&f.name) || FONT_FILE.is_match(&f.name)) && !root_fonts.iter().any(|x| x.id == f.id) {
                        root_fonts.push(f.clone());
                    }
                }
            }
            if files.iter().any(|e| SUB_OR_ARC.is_match(&e.name) && !is_community_font(&e.name)) && (item.depth == 0 || item.matched) {
                for rf in &root_fonts {
                    if !files.iter().any(|x| x.id == rf.id) {
                        files.push(rf.clone());
                    }
                }
                return files;
            }
            let mut titled: Vec<DriveEntry> = folders.iter().filter(|f| named(f)).cloned().collect();
            if titled.is_empty() && item.depth == 0 {
                titled = folders.iter().filter(|f| is_structural(f)).cloned().collect();
            }
            if !titled.is_empty() && own.is_none() {
                own = Some(titled.iter().map(|e| Item { id: e.id.clone(), depth: item.depth + 1, matched: true, path: item.path.clone() }).collect());
            }
            if item.depth < 5 {
                for f in folders.into_iter().filter(|f| !titled.iter().any(|t| t.id == f.id) && (want_movie || !MOVIE_MARK.is_match(&f.name))) {
                    let mut p = item.path.clone();
                    let n = NUM.find(&f.name).and_then(|m| m.as_str().parse::<i64>().ok()).unwrap_or(0);
                    p.push(n);
                    queue.push(Item { id: f.id, depth: item.depth + 1, matched: item.matched, path: p });
                }
            }
        }
        if let Some(own_items) = own {
            queue = own_items;
        }
    }
    Vec::new()
}

// --- Downloading a matched post (downloadCommunityMatch) -----------------------------------------------------------

/// How long a downloaded subtitle archive is kept, so each episode of a whole-season ZIP doesn't download it again.
const ARCHIVE_KEEP_MS: u64 = 6 * 3600 * 1000;

fn url_hash(url: &str) -> u64 {
    url.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// Canonicalizes volatile Kakao CDN query signatures so the same attachment hits the 6-hour disk cache across episodes.
fn cache_key_url(url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) {
            if host == "kakaocdn.net" || host.ends_with(".kakaocdn.net") {
                return format!("{}://{}{}", parsed.scheme(), host, parsed.path());
            }
        }
    }
    url.to_string()
}

fn is_archive_bytes(data: &[u8]) -> bool {
    data.starts_with(b"PK") || data.starts_with(super::jimaku::SEVEN_Z_MAGIC) || super::is_rar_magic(data)
}

fn is_fresh(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age.as_millis() < ARCHIVE_KEEP_MS as u128)
}

/// download_drive_buffer, with ZIP/7z archives kept on disk for a while.
async fn cached_download(app: &App, url: &str, referer: Option<&str>) -> Result<super::Downloaded, String> {
    let cache_dir = app.config.user_data.join("subtitles").join(".community-archives");
    let key = cache_key_url(url);
    let cached = cache_dir.join(format!("{:016x}.zip", url_hash(&key)));
    if is_fresh(&cached) {
        if let Ok(data) = std::fs::read(&cached) {
            if is_archive_bytes(&data) {
                return Ok(super::Downloaded { data, file_name: String::new() });
            }
        }
    }
    let buf = super::download_drive_buffer(app, url, referer).await?;
    if is_archive_bytes(&buf.data) && std::fs::create_dir_all(&cache_dir).is_ok() {
        for old in std::fs::read_dir(&cache_dir).into_iter().flatten().flatten() {
            if !is_fresh(&old.path()) {
                let _ = std::fs::remove_file(old.path());
            }
        }
        let _ = std::fs::write(&cached, &buf.data);
    }
    Ok(buf)
}

const WEBVIEW_CANCELED: &str = "자막 다운로드를 취소했습니다.";
const WEBVIEW_NEEDED: &str = "보안 확인이 필요한 자막입니다. Anissia에서 제작자를 직접 선택해 주세요.";

pub(super) fn is_erulabo_host(host: &str) -> bool {
    matches!(host.trim_end_matches('.').to_ascii_lowercase().as_str(), "erulabo.com" | "www.erulabo.com")
}

fn is_erulabo_file_url(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    u.host_str().is_some_and(is_erulabo_host) && u.path().starts_with("/file/")
}

fn disposition_file_name(disposition: &str) -> String {
    static ENCODED_FN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)filename\*[\s\u{feff}]*=[\s\u{feff}]*(?:UTF-8|utf-8)''([^;]+)").unwrap());
    static PLAIN_FN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)filename[\s\u{feff}]*=[\s\u{feff}]*"?([^";]+)"?"#).unwrap());
    if let Some(cap) = ENCODED_FN.captures(disposition) {
        percent_encoding::percent_decode_str(&cap[1]).decode_utf8_lossy().into_owned()
    } else if let Some(cap) = PLAIN_FN.captures(disposition) {
        let bytes: Vec<u8> = cap[1].chars().map(|c| c as u8).collect();
        String::from_utf8(bytes).unwrap_or_else(|_| cap[1].to_string())
    } else {
        String::new()
    }
}

enum ErulaboDownload {
    File(super::Downloaded),
    DriveFolder(String),
}

/// Downloads a Turnstile-protected erulabo.com file by opening the post in the visible in-app WebView
/// so the user can complete the security check directly, caching the result for 6 hours.
async fn download_erulabo_file(app: &App, file_url: &str, post_url: &str, post_title: &str, interactive: bool) -> Result<ErulaboDownload, String> {
    let cache_dir = app.config.user_data.join("subtitles").join(".community-archives");
    let hash = url_hash(&cache_key_url(file_url));
    let cached = cache_dir.join(format!("erulabo_{hash:016x}.bin"));
    let cached_name = cache_dir.join(format!("erulabo_{hash:016x}.name"));
    if is_fresh(&cached) {
        if let Ok(data) = std::fs::read(&cached) {
            if data.len() >= 16 {
                let file_name = std::fs::read_to_string(&cached_name).unwrap_or_default();
                return Ok(ErulaboDownload::File(super::Downloaded { data, file_name }));
            }
        }
    }
    if !interactive || !app.bridge.present() {
        return Err(WEBVIEW_NEEDED.into());
    }
    let answer = app
        .bridge
        .post("/webview/download", json!({ "url": post_url, "title": post_title }), Duration::from_secs(600))
        .await?;
    if answer.get("canceled").and_then(Value::as_bool) == Some(true) {
        return Err(WEBVIEW_CANCELED.into());
    }
    if let Some(err) = answer.get("error").and_then(Value::as_str).filter(|e| !e.is_empty()) {
        return Err(err.to_string());
    }
    let (data, file_name) = if let Some(drive_url) = answer.get("driveUrl").and_then(Value::as_str).filter(|u| !u.is_empty()) {
        if drive_folder_id(drive_url).is_some() {
            return Ok(ErulaboDownload::DriveFolder(drive_url.to_string()));
        }
        let target = match drive_id(drive_url) {
            Some(id) => format!("https://drive.usercontent.google.com/download?id={}&export=download&confirm=t", enc(&id)),
            None => drive_url.to_string(),
        };
        let buf = cached_download(app, &target, None).await?;
        (buf.data, buf.file_name)
    } else {
        let tmp_path = answer.get("path").and_then(Value::as_str).unwrap_or("");
        if tmp_path.is_empty() {
            return Err("다운로드된 자막 파일을 읽지 못했습니다.".into());
        }
        let data = std::fs::read(tmp_path).map_err(|_| "다운로드된 자막 파일을 읽지 못했습니다.".to_string())?;
        let _ = std::fs::remove_file(tmp_path);
        let mut file_name = answer.get("fileName").and_then(Value::as_str).unwrap_or("").trim().to_string();
        if file_name.is_empty() {
            let disp = answer.get("contentDisposition").and_then(Value::as_str).unwrap_or("");
            file_name = disposition_file_name(disp);
        }
        if file_name.is_empty() {
            if let Some(dl_url) = answer.get("url").and_then(Value::as_str) {
                if let Ok(u) = url::Url::parse(dl_url) {
                    if let Some(last) = u.path().split('/').next_back().filter(|s| !s.is_empty()) {
                        file_name = percent_encoding::percent_decode_str(last).decode_utf8_lossy().into_owned();
                    }
                }
            }
        }
        (data, file_name)
    };
    if data.len() < 16 || data.len() > 300 * 1024 * 1024 {
        return Err("다운로드된 자막 파일이 올바르지 않습니다.".into());
    }
    if (is_archive_bytes(&data) || super::community_subtitle_ext(&data).is_some()) && std::fs::create_dir_all(&cache_dir).is_ok() {
        let _ = std::fs::write(&cached, &data);
        if !file_name.is_empty() {
            let _ = std::fs::write(&cached_name, &file_name);
        }
    }
    Ok(ErulaboDownload::File(super::Downloaded { data, file_name }))
}

async fn download_one_link(app: &App, link: &PlannedLink, m: &RankedMatch, source: &str, title: &str, dir: &Path, count_hint: usize, interactive: bool) -> Result<Vec<String>, String> {
    static ARC_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(?:zip|7z|rar)$").unwrap());
    static ASS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(?:ass|ssa)$").unwrap());
    static SIZE_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s\u{feff}]*\d+(?:\.\d+)?[\s\u{feff}]*[KMG]B[\s\u{feff}]*$").unwrap());
    static TFILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^t?file\.").unwrap());
    static EXT_STRIP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.[^.]+$").unwrap());

    if let Some(folder) = drive_folder_id(&link.href) {
        let entries = drive_folder_files(app, &folder, title).await;
        let cands: Vec<CandidateFile> = entries.iter().map(|e| CandidateFile { file: e.id.clone(), name: e.name.clone(), size: 0 }).collect();
        let picked = pick_community_file(&cands, m.episode, false, true, false, m.file_season.or(Some(m.season)));
        let mut targets: Vec<DriveEntry> = match &picked {
            Some(p) => entries.iter().find(|e| e.id == p.file).into_iter().cloned().collect(),
            None => entries.iter().filter(|e| ARC_RE.is_match(&e.name) && super::matching::community_file_episode(&e.name).episode.is_none()).take(2).cloned().collect(),
        };
        if let Some(p) = &picked {
            if ASS_RE.is_match(&p.name) {
                targets.extend(entries.iter().filter(|e| is_community_font(&e.name)).cloned());
            }
        }
        let mut files = Vec::new();
        for entry in targets {
            let sub_link = PlannedLink {
                href: format!("https://drive.google.com/file/d/{}/view", entry.id),
                label: entry.name,
                exact: link.exact,
                tier: link.tier,
                font: false,
            };
            let got = Box::pin(download_one_link(app, &sub_link, m, source, title, dir, count_hint + files.len(), interactive)).await?;
            files.extend(got);
        }
        return Ok(files);
    }
    let original = &link.href;
    let buf = if is_erulabo_file_url(original) {
        match download_erulabo_file(app, original, &m.post.url, &m.post.title, interactive).await? {
            ErulaboDownload::DriveFolder(folder_url) => {
                let folder_link = PlannedLink {
                    href: folder_url,
                    label: link.label.clone(),
                    exact: link.exact,
                    tier: link.tier,
                    font: link.font,
                };
                return Box::pin(download_one_link(app, &folder_link, m, source, title, dir, count_hint, false)).await;
            }
            ErulaboDownload::File(buf) => buf,
        }
    } else {
        let did = drive_id(original);
        let url = match &did {
            Some(id) => format!("https://drive.usercontent.google.com/download?id={}&export=download&confirm=t", enc(id)),
            None => original.clone(),
        };
        let referer = if did.is_some() { None } else { Some(m.post.url.as_str()) };
        let Ok(buf) = cached_download(app, &url, referer).await else { return Ok(Vec::new()) };
        buf
    };
    if buf.data.len() < 16 || buf.data.len() > 300 * 1024 * 1024 {
        return Ok(Vec::new());
    }
    if let Ok(Some(unpacked)) = super::extract_community_archive(&buf.data, dir) {
        return Ok(unpacked.into_iter().map(|p| p.to_string_lossy().into_owned()).filter(|p| is_subtitle_file(p)).collect());
    }
    let Some(ext) = super::community_subtitle_ext(&buf.data) else { return Ok(Vec::new()) };
    let mut name = buf.file_name;
    if !is_subtitle_file(&name) {
        if let Ok(u) = url::Url::parse(original) {
            if let Some(last) = u.path().split('/').next_back() {
                name = percent_encoding::percent_decode_str(last).decode_utf8_lossy().into_owned();
            }
        }
    }
    let label_clean = js_trim(&SIZE_TAIL.replace(&link.label, "")).to_string();
    if (!is_subtitle_file(&name) || TFILE.is_match(&name)) && is_subtitle_file(&label_clean) {
        name = label_clean;
    }
    let base = if is_subtitle_file(&name) && !TFILE.is_match(&name) {
        let clean = super::community_file_name(&name);
        format!("raw{count_hint}_{}", EXT_STRIP.replace(&clean, ""))
    } else {
        format!("{source}_file{count_hint}")
    };
    let out = dir.join(format!("{base}{ext}"));
    if std::fs::write(&out, &buf.data).is_err() {
        return Ok(Vec::new());
    }
    Ok(vec![out.to_string_lossy().into_owned()])
}

async fn download_community_match(app: &App, m: &RankedMatch, source: &str, title: &str, episode: f64, interactive: bool) -> Answer {
    let simp = simple_title(title);
    let slug = simp.split_whitespace().collect::<Vec<_>>().join("_");
    let root = app.config.user_data.join("subtitles").join(if slug.is_empty() { "anime" } else { &slug }).join(js_number_format(episode));
    let dir = super::make_temp_dir(&root, &format!("{source}-"))?;

    let mut tiers: Vec<usize> = m.link_info.iter().filter(|l| !l.font).map(|l| l.tier).collect();
    tiers.sort_unstable();
    tiers.dedup();

    let mut candidates: Vec<String> = Vec::new();
    let mut selected: Option<CandidateFile> = None;
    for tier in tiers {
        let links: Vec<&PlannedLink> = m.link_info.iter().filter(|l| !l.font && l.tier == tier).collect();
        let mut files: Vec<String> = Vec::new();
        for link in &links {
            let got = download_one_link(app, link, m, source, title, &dir, candidates.len() + files.len(), interactive).await?;
            files.extend(got);
        }
        candidates.extend(files.iter().cloned());
        let exact = links.iter().all(|l| l.exact);
        let cands: Vec<CandidateFile> = files
            .iter()
            .map(|f| {
                let p = Path::new(f);
                CandidateFile {
                    file: f.clone(),
                    name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    size: std::fs::metadata(p).map(|md| md.len()).unwrap_or(0),
                }
            })
            .collect();
        let strict = if exact || m.link_info.is_empty() { m.strict } else { true };
        selected = pick_community_file(&cands, m.episode, exact, strict, m.bundle, m.file_season);
        if selected.is_some() {
            break;
        }
    }
    let Some(selected) = selected else { return Err("이 회차에 맞는 자막 파일을 추출하지 못했습니다.".into()) };
    for font_link in m.link_info.iter().filter(|l| l.font) {
        let _ = download_one_link(app, font_link, m, source, title, &dir, candidates.len(), false).await;
    }
    let mut res = subfile::result(app, Path::new(&selected.file));
    res.insert("source".into(), json!(source));
    res.insert("post".into(), json!(m.post.url));
    res.insert("postTitle".into(), json!(m.post.title));
    res.insert("all".into(), json!(candidates));
    Ok(Value::Object(res))
}

// --- WinPNG hidden WebView extraction (Tistory makers) -------------------------------------------------------------

const WINPNG_SCRIPT: &str = r#"(async()=>{
  window.alert=()=>{};window.prompt=()=>null;window.confirm=()=>false;
  const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
  for(let i=0;i<20&&typeof window.downloadZip!=='function';i++)await wait(250);
  if(typeof window.downloadZip!=='function')return [];
  const read=async url=>{try{return url?await (await fetch(url)).text():null}catch{return null}};
  for(const img of document.querySelectorAll('.contents_style img, .tt_article_useless_p_margin img, article img')){
    img.click();let entries=[];
    for(let i=0;i<60;i++){await wait(500);entries=[...document.querySelectorAll('a[data-href]')];if(entries.length&&!document.querySelector('a.processing'))break}
    if(!entries.length)continue;
    const out=[];
    for(const a of entries){const name=a.download||'';out.push({name,ass:await read(a.getAttribute('data-ass')),smi:await read(a.getAttribute('data-smi')||a.getAttribute('data-cleared')),raw:/\.(?:ass|ssa|srt|vtt)$/i.test(name)?await read(a.getAttribute('data-href')):null})}
    return out;
  }
  return [];
})()"#;

async fn win_png_subtitle(app: &Arc<App>, page_url: &str, title: &str, episode: f64, matched: bool) -> Option<Value> {
    static WINPNG_EXTRA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)non-?telop|(?-u:\b)NC(?:OP|ED)(?-u:\b)|tokuten|(?-u:\b)SP\d|(?-u:\b)PV(?-u:\b)|(?-u:\b)CM(?-u:\b)|menu|preview|trailer").unwrap());
    static EXT_STRIP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.[^.]+$").unwrap());
    if !app.bridge.present() {
        return None;
    }
    let page = Page::open(app, "persist:lilac-provider", 1280, 900, LINKKF_UA).await;
    page.load(page_url, "", LINKKF_UA, "");
    let work = async {
        // Wait briefly for initial load before evaluating WinPNG script
        page.wait(Duration::from_secs(3)).await;
        page.eval_in("", WINPNG_SCRIPT).await
    };
    let entries = tokio::time::timeout(Duration::from_secs(60), work).await.ok()?.ok()?;
    drop(page);
    let entries: Vec<&Value> = entries
        .as_array()?
        .iter()
        .filter(|e| e.get("ass").is_some_and(truthy) || e.get("raw").is_some_and(truthy) || e.get("smi").is_some_and(truthy))
        .collect();
    if entries.is_empty() {
        return None;
    }
    let simp = simple_title(title);
    let slug = simp.split_whitespace().collect::<Vec<_>>().join("_");
    let root = app.config.user_data.join("subtitles").join(if slug.is_empty() { "anime" } else { &slug }).join(js_number_format(episode));
    let dir = super::make_temp_dir(&root, "anissia-winpng-").ok()?;
    let mut files: Vec<CandidateFile> = Vec::new();
    for (index, entry) in entries.into_iter().enumerate() {
        let name = s(entry.get("name"));
        let ext = if entry.get("ass").is_some_and(truthy) {
            ".ass".to_string()
        } else if entry.get("raw").is_some_and(truthy) {
            match name.rfind('.') {
                Some(i) if i > 0 => name[i..].to_lowercase(),
                _ => ".srt".into(),
            }
        } else {
            ".smi".to_string()
        };
        let stem = EXT_STRIP.replace(&name, "");
        let clean_stem = super::community_file_name(&stem);
        let out = dir.join(format!("winpng_{index}_{clean_stem}{ext}"));
        let body = s(entry.get("ass").filter(|v| truthy(v)).or_else(|| entry.get("raw").filter(|v| truthy(v))).or(entry.get("smi")));
        let body = body.strip_prefix('\u{feff}').unwrap_or(&body);
        if std::fs::write(&out, body).is_err() {
            continue;
        }
        let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
        files.push(CandidateFile { file: out.to_string_lossy().into_owned(), name: format!("{stem}{ext}"), size });
    }
    let filtered: Vec<CandidateFile> = files.iter().filter(|f| !WINPNG_EXTRA.is_match(&f.name)).cloned().collect();
    let selected = select_community_file(&filtered, episode, !matched, false, None)?;
    let mut res = subfile::result(app, Path::new(&selected.file));
    res.insert("source".into(), json!("anissia"));
    res.insert("post".into(), json!(page_url));
    res.insert("postTitle".into(), json!(title));
    res.insert("all".into(), json!(files.into_iter().map(|f| f.file).collect::<Vec<_>>()));
    Some(Value::Object(res))
}

// --- Anissia, Tistory, Naver blogs ---------------------------------------------------------------------------------

/// Anissia's works for a title, best first (an exact name over one with words of its own, "나의 히어로 아카데미아 More").
async fn anissia_anime(app: &App, title: &str, original_title: &str) -> Result<Vec<Value>, String> {
    static TILDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[~〜～][^~〜～]*[~〜～]").unwrap());
    static DASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[\s\u{feff}])-[^-]+-").unwrap());
    static ROMAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"III|II|IV|VI|V").unwrap());
    static SEASON_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s\u{feff}]*(?:\d+[\s\u{feff}]*기|season[\s\u{feff}]*\d+|시즌[\s\u{feff}]*\d+)[\s\u{feff}]*$").unwrap());
    static PUNCT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"[!?！？.,:;·'"“”‘’♡♥☆★]+"#).unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
    static LAST_DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[가-힣][\s\u{feff}]+([2-9])$").unwrap());

    let season = search_season(title, original_title).unwrap_or(1);
    let wanted = community_title(title);
    let step1 = TILDE.replace_all(&wanted, " ").into_owned();
    // DASH with lookahead (?=\s|$)
    let mut step2 = String::with_capacity(step1.len());
    let mut last = 0;
    for m in DASH.find_iter(&step1) {
        if step1[m.end()..].chars().next().is_none_or(js_space) {
            step2.push_str(&step1[last..m.start()]);
            step2.push(' ');
            last = m.end();
        }
    }
    step2.push_str(&step1[last..]);
    // ROMAN with lookbehind (?<=[가-힣\s]) and lookahead (?=\s|$)
    let mut step3 = String::with_capacity(step2.len());
    last = 0;
    for m in ROMAN.find_iter(&step2) {
        let before_ok = step2[..m.start()].chars().next_back().is_some_and(|c| is_hangul(c) || js_space(c));
        let after_ok = step2[m.end()..].chars().next().is_none_or(js_space);
        if before_ok && after_ok {
            step3.push_str(&step2[last..m.start()]);
            step3.push(' ');
            last = m.end();
        }
    }
    step3.push_str(&step2[last..]);
    let step4 = SEASON_END.replace(&step3, "");
    let bare = js_trim(&SPACES.replace_all(&step4, " ")).to_string();
    let plain_step = PUNCT.replace_all(&bare, " ");
    let plain = js_trim(&SPACES.replace_all(&plain_step, " ")).to_string();
    let mut queries: Vec<String> = Vec::new();
    let words: Vec<&str> = plain.split(' ').collect();
    for q in [bare, plain.clone(), words.iter().take(2).copied().collect::<Vec<_>>().join(" "), words.first().copied().unwrap_or("").to_string()] {
        if js_len(&q) >= 2 && !queries.contains(&q) {
            queries.push(q);
        }
    }
    let mut seen: indexmap::IndexMap<String, Value> = indexmap::IndexMap::new();
    let mut best: Vec<(Value, f64)> = Vec::new();
    let exact_key = |v: &str| simple_title(v).chars().filter(|c| !js_space(*c)).collect::<String>();
    let wanted_exact = exact_key(&plain);
    let mut last_error: Option<String> = None;
    let mut answered = false;

    for query in queries {
        for page in 0..3 {
            let result = match anissia_fetch(app, &format!("/anime/list/{page}?q={}", enc(&query))).await {
                Ok(r) if r.get("content").is_some_and(Value::is_array) => {
                    answered = true;
                    r
                }
                Ok(_) => {
                    last_error = Some("Anissia 검색 응답을 읽지 못했습니다.".into());
                    break;
                }
                Err(e) => {
                    last_error = Some(e);
                    break;
                }
            };
            let content = result["content"].as_array().unwrap();
            for item in content {
                seen.insert(js_string(item.get("animeNo")), item.clone());
            }
            let mut scored: Vec<(Value, f64)> = seen
                .values()
                .filter(|item| {
                    let subj = s(item.get("subject"));
                    let s_num = community_season(&subj).unwrap_or_else(|| LAST_DIGIT.captures(&subj).and_then(|c| c[1].parse().ok()).unwrap_or(1));
                    s_num == season
                })
                .map(|item| {
                    let subj = s(item.get("subject"));
                    let exact = if exact_key(&subj) == wanted_exact { 0.01 } else { 0.0 };
                    (item.clone(), community_score(&wanted, &subj) + exact)
                })
                .filter(|(_, sc)| *sc >= 0.52)
                .collect();
            scored.sort_by(|a, b| crate::ipc::sites::by(b.1 - a.1));
            best = scored;
            if best.first().is_some_and(|(_, sc)| *sc >= 0.98) {
                return Ok(best.into_iter().map(|(item, _)| item).collect());
            }
            let total_pages = js_number(result.get("totalPages"));
            let total_pages = if total_pages.is_finite() && total_pages > 0.0 { total_pages } else { 1.0 };
            if result.get("last") == Some(&json!(true)) || (page as f64 + 1.0) >= total_pages || content.is_empty() {
                break;
            }
        }
    }
    if !answered {
        if let Some(err) = last_error {
            return Err(err);
        }
    }
    Ok(best.into_iter().map(|(item, _)| item).collect())
}

fn anissia_maker_support(website: &str) -> &'static str {
    static OWN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:kairan03|csora556)\.blogspot\.com$").unwrap());
    static OK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.blogspot\.com$|\.tistory\.com$|^(?:m\.)?blog\.naver\.com$").unwrap());
    let Ok(u) = url::Url::parse(website) else { return "invalid" };
    let host = u.host_str().unwrap_or("");
    if OWN.is_match(host) {
        "own-source"
    } else if OK.is_match(host) || is_erulabo_host(host) || drive_folder_id(website).is_some() {
        "ok"
    } else {
        "unsupported"
    }
}

async fn anissia_makers(app: &App, title: &str, original_title: &str) -> Result<Option<(Value, Vec<Value>)>, String> {
    let candidates = anissia_anime(app, title, original_title).await?;
    let mut first: Option<(Value, Vec<Value>)> = None;
    // The best work with makers: a close name without any is passed over for the next one.
    for anime in candidates.into_iter().take(3) {
        let raw = anissia_fetch(app, &format!("/anime/caption/animeNo/{}", js_string(anime.get("animeNo")))).await?;
        let mut captions: Vec<Value> = raw
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| {
                let w = s(item.get("website")).to_ascii_lowercase();
                w.starts_with("http://") || w.starts_with("https://")
            })
            .cloned()
            .collect();
        captions.sort_by(|a, b| js_string(b.get("updDt")).encode_utf16().cmp(js_string(a.get("updDt")).encode_utf16()));
        if !captions.is_empty() {
            return Ok(Some((anime, captions)));
        }
        first.get_or_insert((anime, captions));
    }
    Ok(first)
}

/// anissia:makers IPC handler.
pub async fn anissia_makers_ipc(app: &Arc<App>, title: &str, anime: &Map<String, Value>) -> Answer {
    let provider = s(anime.get("provider"));
    let titles = if matches!(provider.as_str(), "reanime" | "animenosub" | "miruro") {
        super::korean_title_candidates(app, title, anime).await.unwrap_or_else(|_| vec![title.to_string()])
    } else {
        vec![title.to_string()]
    };
    let orig = s(anime.get("title"));
    for name in titles {
        if let Ok(Some((found, captions))) = anissia_makers(app, &name, &orig).await {
            let mut makers: Vec<Value> = Vec::new();
            for item in captions {
                let mname = item.get("name").cloned().unwrap_or(Value::Null);
                if makers.iter().any(|other| other["name"] == mname) {
                    continue;
                }
                makers.push(json!({
                    "name": mname,
                    "episode": item.get("episode").cloned().unwrap_or(Value::Null),
                    "support": anissia_maker_support(&s(item.get("website"))),
                }));
            }
            return Ok(json!({ "subject": found.get("subject").cloned().unwrap_or(json!("")), "makers": makers }));
        }
    }
    Ok(json!({ "subject": "", "makers": [] }))
}

fn tistory_listed_posts(html: &str) -> Vec<(String, String)> {
    let doc = Html::parse_document(html);
    let sel = Selector::parse(r#"script[type="application/ld+json"]"#).unwrap();
    let mut found = Vec::new();
    fn walk(value: &Value, found: &mut Vec<(String, String)>) {
        match value {
            Value::Array(arr) => {
                for v in arr {
                    walk(v, found);
                }
            }
            Value::Object(map) => {
                if map.get("@type").and_then(Value::as_str) == Some("ListItem") {
                    if let Some(item) = map.get("item").and_then(Value::as_object) {
                        let url = item.get("@id").filter(|v| truthy(v)).or_else(|| item.get("url").filter(|v| truthy(v)));
                        let name = item.get("name").filter(|v| truthy(v));
                        if let (Some(u), Some(n)) = (url, name) {
                            found.push((js_string(Some(u)), js_string(Some(n))));
                        }
                    }
                }
                for v in map.values() {
                    walk(v, found);
                }
            }
            _ => {}
        }
    }
    for script in doc.select(&sel) {
        let raw: String = script.text().collect();
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            walk(&v, &mut found);
        }
    }
    found
}

/// Extracts a Tistory post's own leaf category URL from Tistory's built-in `.another_category h4` heading.
fn tistory_post_category(html: &str, origin: &str) -> Option<String> {
    let doc = Html::parse_document(html);
    let sel = Selector::parse(r#".another_category h4 a[href*="/category/"]"#).unwrap();
    doc.select(&sel)
        .last()
        .and_then(|a| a.value().attr("href"))
        .map(|h| absolute_url(h.split('?').next().unwrap_or(""), Some(origin)))
        .filter(|u| !u.is_empty())
}

/// Cleans bracket/tilde punctuation from a subject so Tistory search still hits when the blog uses different brackets
/// ("<널 사랑할 생각은 없어>..." vs "「널 사랑할 생각은 없어」...") or omits "~부제~".
fn clean_search_variants(subject: &str) -> Vec<String> {
    static TILDE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[~〜～][^~〜～]*[~〜～]").unwrap());
    static BRACKETS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[<>「」『』【】\[\]()]").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
    let mut out = Vec::new();
    let bare = js_trim(&SPACES.replace_all(&TILDE.replace_all(subject, " "), " ")).to_string();
    if !bare.is_empty() && bare != subject {
        out.push(bare.clone());
    }
    let unpunct = js_trim(&SPACES.replace_all(&BRACKETS.replace_all(&bare, " "), " ")).to_string();
    if !unpunct.is_empty() && unpunct != subject && !out.contains(&unpunct) {
        out.push(unpunct);
    }
    out
}

async fn tistory_posts(app: &App, origin: &str, subject: &str, extra_queries: &[String], seed_category: Option<&str>) -> (Vec<Post>, Vec<Post>) {
    static RSS_ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<item\b[^>]*>([\s\S]*?)</item>").unwrap());
    static RSS_LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<link[^>]*>([\s\S]*?)</link>").unwrap());
    static RSS_TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<title[^>]*>(?:<!\[CDATA\[([\s\S]*?)\]\]>|([\s\S]*?))</title>").unwrap());
    static SERIES_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s\u{feff}]*(?:\d+[\s\u{feff}]*기|season[\s\u{feff}]*\d+|시즌[\s\u{feff}]*\d+|최종장|완결편|파이널|(?-u:\b)final(?-u:\b))[\s\u{feff}]*$").unwrap());
    static POST_HREF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:https?://[^/]+)?/(?:entry/([^/?#]+)|\d+)$").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());

    let mut posts: indexmap::IndexMap<String, Post> = indexmap::IndexMap::new();
    let add = |posts: &mut indexmap::IndexMap<String, Post>, url: &str, title: &str| {
        let u = absolute_url(url, Some(origin));
        let t = js_trim(&SPACES.replace_all(title, " ")).to_string();
        if !u.is_empty() && !t.is_empty() && !posts.contains_key(&u) {
            posts.insert(u.clone(), Post { url: u, title: t, html: String::new(), page_title: String::new(), log_no: String::new() });
        }
    };
    // RSS
    let rss_url = crate::ipc::sites::test_target(&format!("{origin}/rss"));
    if let Ok(Ok(resp)) = tokio::time::timeout(
        Duration::from_secs(20),
        app.web
            .get(&rss_url)
            .header("User-Agent", LINKKF_UA)
            .header("Accept", "application/rss+xml,application/xml;q=0.9,*/*;q=0.8")
            .header("Referer", format!("{origin}/"))
            .send(),
    )
    .await
    {
        if resp.status().is_success() {
            if let Ok(xml) = resp.text().await {
                for item in RSS_ITEM.captures_iter(&xml) {
                    let body = &item[1];
                    let link = RSS_LINK.captures(body).and_then(|c| c.get(1)).map(|m| m.as_str().trim()).unwrap_or("");
                    let title = RSS_TITLE.captures(body).and_then(|c| c.get(1).or(c.get(2))).map(|m| m.as_str()).unwrap_or("");
                    add(&mut posts, link, title);
                }
            }
        }
    }
    let series = {
        let mut out = subject.to_string();
        if let Some(m) = SERIES_TAIL.find(subject) {
            if !(m.as_str().ends_with('기') && subject[m.end()..].chars().next().is_some_and(is_hangul)) {
                out = js_trim(&subject[..m.start()]).to_string();
            }
        }
        out
    };
    let wanted = [community_title(subject), community_title(&series)];
    let mut categories: HashMap<String, f64> = HashMap::new();
    if let Some(cat) = seed_category.filter(|c| !c.is_empty()) {
        categories.insert(cat.to_string(), 1.0);
    }
    let mut queries: Vec<String> = Vec::new();
    let unmarked = without_movie_mark(subject);
    for q in [subject.to_string(), series, unmarked]
        .into_iter()
        .chain(clean_search_variants(subject))
        .chain(extra_queries.iter().cloned())
    {
        if !q.is_empty() && !queries.contains(&q) {
            queries.push(q);
        }
    }
    let a_sel = Selector::parse("a[href]").unwrap();
    let cat_sel = Selector::parse(r#"a[href*="/category/"]"#).unwrap();
    for query in queries {
        let Ok(html_v) = provider_fetch(app, &format!("{origin}/search/{}", enc(&query)), false, Some(&format!("{origin}/"))).await else { continue };
        let html = js_text(&html_v);
        let doc = Html::parse_document(&html);
        for a in doc.select(&a_sel) {
            let href = a.value().attr("href").unwrap_or("");
            if let Some(c) = POST_HREF.captures(href) {
                if c.get(1).is_some_and(|m| m.as_str() == "post") {
                    continue;
                }
                add(&mut posts, href, &tistory_search_title(&a));
            }
        }
        for a in doc.select(&cat_sel) {
            let href = a.value().attr("href").unwrap_or("");
            let Some(after) = href.split("/category/").nth(1) else { continue };
            let decoded = percent_encoding::percent_decode_str(after).decode_utf8_lossy();
            let name = decoded.split('/').next_back().unwrap_or("").split('?').next().unwrap_or("");
            let score = wanted.iter().map(|t| community_score(t, &community_title(name))).fold(0.0f64, f64::max);
            if score >= 0.52 {
                let clean_href = absolute_url(href.split('?').next().unwrap_or(""), Some(origin));
                let entry = categories.entry(clean_href).or_insert(0.0);
                if *entry < score {
                    *entry = score;
                }
            }
        }
    }
    let mut cat_list: Vec<(String, f64)> = categories.into_iter().collect();
    cat_list.sort_by(|a, b| crate::ipc::sites::by(b.1 - a.1));
    let mut seed_cat_posts: indexmap::IndexMap<String, Post> = indexmap::IndexMap::new();
    for (href, _) in cat_list.into_iter().take(2) {
        let is_seed = seed_category.is_some_and(|c| c == href);
        for page in 1..=3 {
            let before = posts.len();
            let seed_before = seed_cat_posts.len();
            let url = if page > 1 { format!("{href}?page={page}") } else { href.clone() };
            let Ok(html_v) = provider_fetch(app, &url, false, Some(&format!("{origin}/"))).await else { break };
            for (u, t) in tistory_listed_posts(&js_text(&html_v)) {
                add(&mut posts, &u, &t);
                if is_seed {
                    add(&mut seed_cat_posts, &u, &t);
                }
            }
            if posts.len() == before && (!is_seed || seed_cat_posts.len() == seed_before) {
                break;
            }
        }
    }
    (posts.into_values().collect(), seed_cat_posts.into_values().collect())
}

/// A Tistory search result's post title. Tistory marks the link with it (data-tiara-name); the link's text runs the
/// summary on ("…2기 자막 1.수정 마음대로…"), whose numbers read as episodes, so it is cut after the episode, else at 80
/// characters.
fn tistory_search_title(a: &scraper::ElementRef) -> String {
    static CUT_EP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^.*?\d+[\s\u{feff}]*(?:화|회|편)(?:[\s\u{feff}]*\((?:끝|완|完)\)|[\s\u{feff}]*-끝-)?").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
    if let Some(name) = ["data-tiara-name", "data-tiara-copy"].iter().find_map(|k| a.value().attr(k)).map(str::trim).filter(|t| !t.is_empty()) {
        return js_trim(&SPACES.replace_all(name, " ")).to_string();
    }
    let text = js_trim(&SPACES.replace_all(&a.text().collect::<String>(), " ")).to_string();
    CUT_EP.find(&text).map(|m| m.as_str().to_string()).unwrap_or_else(|| text.chars().take(80).collect())
}

fn anissia_nickname(page_title: &str, subject: &str) -> String {
    static NOTICE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s\u{feff}]*\[(?:지연|공지|안내|휴재)\]").unwrap());
    static HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.*?\S)[\s\u{feff}]*\d+[\s\u{feff}]*(?:화|회|편|장)").unwrap());
    static SEASON_EP_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.*?\S)[\s\u{feff}]+\d{1,2}[\s\u{feff}]*[-–—][\s\u{feff}]*\d{1,3}[\s\u{feff}]*$").unwrap());
    static CLEAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+[\s\u{feff}]*(?:화|회|편|장)|\((?:끝|완|完)\)|完|자막|-끝-").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
    if NOTICE.is_match(page_title) {
        return String::new();
    }
    let head = HEAD
        .captures(page_title)
        .or_else(|| SEASON_EP_TAIL.captures(page_title))
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| page_title.to_string());
    let name = js_trim(&SPACES.replace_all(&CLEAN.replace_all(&head, " "), " ")).to_string();
    if js_len(&name) >= 2 && community_score(&community_title(subject), &name) < 0.52 { name } else { String::new() }
}

/// Builds a linked post's title for an Anissia-referenced post: keeps `page_title` when it already names `subject`,
/// otherwise uses `subject` plus only the season/episode/final markers from `page_title` (never concatenating an
/// unrelated alias like "꽃 피우는 그대들에게" or "카미노 시즈쿠" that would trigger `extends_title`).
fn linked_post_title(subject: &str, page_title: &str) -> String {
    static SEASON_EP_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+(\d{1,2})[\s\u{feff}]*[-–—][\s\u{feff}]*(\d{1,3})[\s\u{feff}]*$").unwrap());
    let pt = js_trim(page_title);
    if !pt.is_empty() {
        let key = super::matching::title_key(subject);
        if community_score(&community_title(subject), &community_post_title(pt)) >= 0.52
            || (!key.is_empty() && super::matching::title_key(pt).contains(key.as_str()))
        {
            return pt.to_string();
        }
    }
    let mut parts: Vec<String> = vec![js_trim(subject).to_string()];
    let mut ep_added = false;
    let mut season_added = community_season(subject).is_some();
    if let Some(c) = SEASON_EP_TAIL.captures(pt) {
        if let (Ok(s_num), Ok(ep_num)) = (c[1].parse::<u32>(), c[2].parse::<f64>()) {
            if s_num >= 2 && !season_added {
                parts.push(format!("{s_num}기"));
                season_added = true;
            }
            parts.push(format!("{}화", js_number_format(ep_num)));
            ep_added = true;
        }
    }
    if !season_added {
        if let Some(s_num) = community_season(&community_post_title(pt)) {
            if s_num >= 2 {
                parts.push(format!("{s_num}기"));
            }
        }
    }
    if !ep_added {
        let eps = community_post_episodes(pt);
        if let Some(&(a, b)) = eps.ranges.first() {
            parts.push(format!("{}~{}화", js_number_format(a), js_number_format(b)));
        } else if !eps.list.is_empty() {
            let joined: Vec<String> = eps.list.iter().map(|&n| js_number_format(n)).collect();
            parts.push(format!("{}화", joined.join(",")));
        }
    }
    if is_community_final(pt) {
        parts.push("(끝)".to_string());
    }
    js_trim(&parts.join(" ")).to_string()
}

/// A post page's title without the blog's name after it ("작품 3화 - 블로그", "작품 | 블로그", "작품 :: 블로그"). Only a separator with spaces
/// on both sides goes: "명탐정 코난- 척안의 잔상 자막" and "작품: 부제" are the post's own title.
fn linked_page_title(raw: &str) -> String {
    static SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+(?:[-|:]|::)[\s\u{feff}]+[^-|:]*$").unwrap());
    js_trim(&SUFFIX.replace(raw, "")).to_string()
}

async fn anissia_linked_post(app: &App, url: &str, subject: &str, origin: &str) -> Option<Post> {
    let html_v = provider_fetch(app, url, false, Some(&format!("{origin}/"))).await.ok()?;
    let html = js_text(&html_v);
    let doc = Html::parse_document(&html);
    let og_sel = Selector::parse(r#"meta[property="og:title"]"#).unwrap();
    let title_sel = Selector::parse("title").unwrap();
    let raw = doc
        .select(&og_sel)
        .next()
        .and_then(|m| m.value().attr("content"))
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .or_else(|| doc.select(&title_sel).next().map(|t| t.text().collect::<String>()))
        .unwrap_or_default();
    let page_title = linked_page_title(&raw);
    let full = linked_post_title(subject, &page_title);
    Some(Post { url: url.to_string(), title: full, page_title, html, log_no: String::new() })
}

fn erulabo_collection(html: &str) -> Option<String> {
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
    let doc = Html::parse_document(html);
    let sel = Selector::parse(".post-collection").unwrap();
    doc.select(&sel)
        .next()
        .map(|el| js_trim(&SPACES.replace_all(&el.text().collect::<String>(), " ")).to_string())
        .filter(|s| !s.is_empty())
}

fn erulabo_parse_search_html(html: &str, origin: &str, skip_pv: bool) -> (Vec<Post>, bool) {
    static POST_HREF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:https?://[^/]+)?/\d+$").unwrap());
    static PV_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z0-9])pv(?:[^a-z0-9]|$)").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());

    let doc = Html::parse_document(html);
    let item_sel = Selector::parse("a.post-list-item[href]").unwrap();
    let title_sel = Selector::parse(".post-list-title").unwrap();
    let img_sel = Selector::parse("img[alt]").unwrap();
    let next_sel = Selector::parse(r#"a.page-link[rel="next"]"#).unwrap();

    let mut posts: indexmap::IndexMap<String, Post> = indexmap::IndexMap::new();
    for a in doc.select(&item_sel) {
        let href = a.value().attr("href").unwrap_or("");
        if !POST_HREF.is_match(href) {
            continue;
        }
        let raw_title = a
            .select(&title_sel)
            .next()
            .map(|el| el.text().collect::<String>())
            .or_else(|| a.select(&img_sel).next().and_then(|img| img.value().attr("alt").map(str::to_string)))
            .unwrap_or_else(|| a.text().collect::<String>());
        let title = js_trim(&SPACES.replace_all(&raw_title, " ")).to_string();
        if title.is_empty() || (skip_pv && PV_RE.is_match(&title)) {
            continue;
        }
        let url = absolute_url(href, Some(origin));
        if !url.is_empty() && !posts.contains_key(&url) {
            posts.insert(url.clone(), Post { url, title, html: String::new(), page_title: String::new(), log_no: String::new() });
        }
    }
    let has_next = doc.select(&next_sel).next().is_some();
    (posts.into_values().collect(), has_next)
}

async fn erulabo_search_query(app: &App, origin: &str, query: &str, max_pages: usize, skip_pv: bool) -> Vec<Post> {
    let mut posts: indexmap::IndexMap<String, Post> = indexmap::IndexMap::new();
    for page in 1..=max_pages {
        let url = if page > 1 {
            format!("{origin}/search?keyword={}&page={page}", enc(query))
        } else {
            format!("{origin}/search?keyword={}", enc(query))
        };
        let Ok(html_v) = provider_fetch(app, &url, false, Some(&format!("{origin}/"))).await else { break };
        let before = posts.len();
        let (found, has_next) = erulabo_parse_search_html(&js_text(&html_v), origin, skip_pv);
        for post in found {
            posts.entry(post.url.clone()).or_insert(post);
        }
        if !has_next || posts.len() == before {
            break;
        }
    }
    posts.into_values().collect()
}

async fn erulabo_keyword_posts(app: &App, origin: &str, subject: &str, extra_queries: &[String]) -> Vec<Post> {
    static SERIES_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s\u{feff}]*(?:제?[\s\u{feff}]*\d+[\s\u{feff}]*기|season[\s\u{feff}]*\d+|시즌[\s\u{feff}]*\d+)[\s\u{feff}]*$").unwrap());
    static PV_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z0-9])pv(?:[^a-z0-9]|$)").unwrap());
    let skip_pv = !PV_RE.is_match(subject);
    let series = {
        let mut out = subject.to_string();
        if let Some(m) = SERIES_TAIL.find(subject) {
            if !(m.as_str().ends_with('기') && subject[m.end()..].chars().next().is_some_and(is_hangul)) {
                out = js_trim(&subject[..m.start()]).to_string();
            }
        }
        out
    };
    let unmarked = without_movie_mark(subject);
    let mut queries: Vec<String> = Vec::new();
    for q in [subject.to_string(), series, unmarked].into_iter().chain(extra_queries.iter().cloned()) {
        if !q.is_empty() && !queries.contains(&q) {
            queries.push(q);
        }
    }
    let mut posts: indexmap::IndexMap<String, Post> = indexmap::IndexMap::new();
    for query in queries {
        for post in erulabo_search_query(app, origin, &query, 3, skip_pv).await {
            posts.entry(post.url.clone()).or_insert(post);
        }
    }
    posts.into_values().collect()
}

pub(super) fn naver_blog_ref(url: &str) -> Option<(String, String)> {
    static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:m\.)?blog\.naver\.com$").unwrap());
    let u = url::Url::parse(url).ok()?;
    if !HOST.is_match(u.host_str().unwrap_or("")) {
        return None;
    }
    let parts: Vec<&str> = u.path().split('/').filter(|p| !p.is_empty()).collect();
    let q = |k: &str| u.query_pairs().find(|(key, _)| key == k).map(|(_, v)| v.into_owned());
    let blog_id = q("blogId").filter(|v| !v.is_empty()).or_else(|| {
        parts.first().and_then(|p| (!p.to_ascii_lowercase().ends_with(".naver")).then(|| (*p).to_string()))
    })?;
    let log_no = q("logNo")
        .filter(|v| !v.is_empty())
        .or_else(|| parts.get(1).and_then(|p| p.bytes().all(|b| b.is_ascii_digit()).then(|| (*p).to_string())))
        .unwrap_or_default();
    Some((blog_id, log_no))
}

/// The value of a JS '…' literal's body (`\"` → `"`, `\\` → `\`); `\uXXXX` is kept, JSON reads it the same.
fn js_single_quoted(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('u') => out.push_str("\\u"),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

async fn naver_post(app: &App, blog_id: &str, log_no: &str) -> Result<Post, String> {
    static FILES_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"aPostFiles\[\d+\] = JSON\.parse\('(.*?)'\.replace").unwrap());
    static DRIVE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)drive\.google\.com|docs\.google\.com").unwrap());
    static TITLE_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]*:[\s\u{feff}]*네이버[\s\u{feff}]*블로그[\s\u{feff}]*$").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
    let url = format!("https://blog.naver.com/PostView.naver?blogId={}&logNo={}", enc(blog_id), enc(log_no));
    let page = js_text(&provider_fetch(app, &url, false, Some(&format!("https://blog.naver.com/{blog_id}"))).await?);
    let esc = |v: &str| v.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut links_html = String::new();
    for cap in FILES_RE.captures_iter(&page) {
        let cleaned = js_single_quoted(&cap[1]).replace("\\'", "");
        if let Ok(arr) = serde_json::from_str::<Vec<Value>>(&cleaned) {
            for file in arr {
                let u = s(file.get("encodedAttachFileUrl"));
                if !u.is_empty() && seen_urls.insert(u.clone()) {
                    let n = s(file.get("encodedAttachFileName"));
                    links_html.push_str(&format!(r#"<a href="{}">{}</a>"#, esc(&u), esc(&n)));
                }
            }
        }
    }
    let doc = Html::parse_document(&page);
    let a_sel = Selector::parse("a[href]").unwrap();
    for a in doc.select(&a_sel) {
        let href = a.value().attr("href").unwrap_or("").trim();
        if DRIVE_RE.is_match(href) && seen_urls.insert(href.to_string()) {
            let label = js_trim(&SPACES.replace_all(&a.text().collect::<String>(), " ")).to_string();
            links_html.push_str(&format!(r#"<a href="{}">{}</a>"#, esc(href), esc(&label)));
        }
    }
    let title_sel = Selector::parse("title").unwrap();
    let raw_t = doc.select(&title_sel).next().map(|t| t.text().collect::<String>()).unwrap_or_default();
    let page_title = js_trim(&TITLE_TAIL.replace(&raw_t, "")).to_string();
    Ok(Post { url, title: String::new(), page_title, html: links_html, log_no: log_no.to_string() })
}

async fn naver_posts(app: &App, blog_id: &str, subject: &str, extra_queries: &[String]) -> Vec<Post> {
    static SERIES_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s\u{feff}]*(?:\d+[\s\u{feff}]*기|season[\s\u{feff}]*\d+|시즌[\s\u{feff}]*\d+|최종장|완결편|파이널|(?-u:\b)final(?-u:\b))[\s\u{feff}]*$").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());

    let mut posts: indexmap::IndexMap<String, Post> = indexmap::IndexMap::new();
    let p_sel = Selector::parse("p").unwrap();
    let mut add = |item: &Value| {
        let log_no = s(item.get("logNo"));
        let raw_t = s(item.get("title").filter(|v| truthy(v)).or(item.get("titleWithInspectMessage")));
        let doc = Html::parse_fragment(&format!("<p>{raw_t}</p>"));
        let title = doc.select(&p_sel).next().map(|p| js_trim(&SPACES.replace_all(&p.text().collect::<String>(), " ")).to_string()).unwrap_or_default();
        if !log_no.is_empty() && !title.is_empty() && !posts.contains_key(&log_no) {
            posts.insert(
                log_no.clone(),
                Post {
                    url: format!("https://blog.naver.com/PostView.naver?blogId={}&logNo={log_no}", enc(blog_id)),
                    log_no,
                    title,
                    html: String::new(),
                    page_title: String::new(),
                },
            );
        }
    };
    let api = |pathname: String| {
        let url = format!("https://m.blog.naver.com/api/blogs/{}{pathname}", enc(blog_id));
        let referer = format!("https://m.blog.naver.com/{blog_id}");
        async move { provider_fetch(app, &url, true, Some(&referer)).await }
    };
    if let Ok(root) = api("/post-list?categoryNo=0&itemCount=30&page=1".into()).await {
        for item in root.get("result").and_then(|r| r.get("items")).and_then(Value::as_array).into_iter().flatten() {
            add(item);
        }
    }
    let series = js_trim(&SERIES_TAIL.replace(subject, "")).to_string();
    let mut queries: Vec<String> = Vec::new();
    let unmarked = without_movie_mark(subject);
    for q in [subject.to_string(), series, unmarked].into_iter().chain(extra_queries.iter().cloned()) {
        if !q.is_empty() && !queries.contains(&q) {
            queries.push(q);
        }
    }
    for query in queries {
        for page in 1..=4 {
            let Ok(root) = api(format!("/search/post?query={}&page={page}", enc(&query))).await else { break };
            let result = root.get("result");
            let list = result.and_then(|r| r.get("list")).and_then(Value::as_array);
            let Some(list) = list else { break };
            for item in list {
                add(item);
            }
            let total = js_number(result.and_then(|r| r.get("totalCount")));
            let total = if total.is_finite() { total } else { 0.0 };
            if list.is_empty() || (page as f64 * list.len() as f64) >= total {
                break;
            }
        }
    }
    posts.into_values().collect()
}

// --- Top-level finders (Kairan, Csora, Anissia, subtitle:find) -----------------------------------------------------

async fn find_community_subtitle(app: &Arc<App>, source: &str, title: &str, episode: f64, original_title: &str, offsets: &[f64]) -> Answer {
    let (blog, label) = if source == "kairan" { ("https://kairan03.blogspot.com", "Kairan") } else { ("https://csora556.blogspot.com", "Csora") };
    let mut attempted: HashSet<String> = HashSet::new();
    let mut last_error: Option<String> = None;
    for force in [false, true] {
        let posts = community_posts(app, blog, force).await?;
        let matches: Vec<RankedMatch> = rank_community_posts(&posts, title, episode, original_title, offsets, None)
            .into_iter()
            .filter(|m| !attempted.contains(&json!([m.post.url, m.links]).to_string()))
            .take(5)
            .collect();
        for m in matches {
            attempted.insert(json!([m.post.url, m.links]).to_string());
            match download_community_match(app, &m, source, title, episode, false).await {
                Ok(val) => return Ok(val),
                Err(err) => last_error = Some(err),
            }
        }
    }
    Err(last_error.unwrap_or_else(|| format!("{label} 자막 게시물을 찾지 못했습니다.")))
}

/// Extracts an episode number from a short/cryptic post title inside a dedicated work category
/// ("AI35" -> 35, "34" -> 34, "멤쵸33" -> 33, "세츠나 32" -> 32), excluding 4-digit years and full multi-word titles.
fn bare_trailing_episode(title: &str) -> Option<f64> {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^\d]{0,12}(\d{1,3})$").unwrap());
    let norm = crate::ipc::meta::titles::nfkc(title);
    let trimmed = js_trim(&norm);
    let cap = RE.captures(trimmed)?;
    let n: f64 = cap[1].parse().ok()?;
    (n >= 1.0 && n <= 999.0).then_some(n)
}

/// Highest single-episode number among anchor labels in a post's HTML (e.g. `Odekake Kozame 98.smi` -> 98.0),
/// used to infer continuous-numbering sequel offsets when `page_title` carries no episode number.
fn max_html_link_episode(html: &str) -> Option<f64> {
    let doc = Html::parse_document(html);
    let sel = Selector::parse("a[href]").unwrap();
    let mut best: Option<f64> = None;
    for a in doc.select(&sel) {
        let label = js_trim(&a.text().collect::<String>()).to_string();
        let eps = community_link_episodes(&label);
        if eps.list.len() == 1 && eps.ranges.is_empty() {
            let n = eps.list[0];
            if n.is_finite() && n > 0.0 {
                best = Some(best.map_or(n, |cur| cur.max(n)));
            }
        }
    }
    best
}

/// The listed posts of a Tistory or Naver blog worth opening for an episode, at most four: titled with the episode
/// (or, in a later season numbered on from the last, with episode + an earlier season's count) first, then a series'
/// one post titled without episodes ("뒤에 있는 카무이 씨 자막", "…2기 자막") whose links say which episodes it has.
/// Each names the work (a movie with or without its mark).
fn tistory_likely_posts(listed: Vec<Post>, subject: &str, title: &str, episode: f64, season: u32, offsets: &[f64]) -> Vec<Post> {
    let base_of = |v: &str| strip_season_from_wanted(&community_title(&without_movie_mark(v)), season);
    let (base_subj, base_title) = (base_of(subject), base_of(title));
    let arc = season_arc_key(subject).or_else(|| season_arc_key(title));
    let mut numbered: Vec<Post> = Vec::new();
    let mut series: Vec<Post> = Vec::new();
    for post in listed {
        let trailing_season = is_trailing_season_post(&post.title, season, &base_subj) || is_trailing_season_post(&post.title, season, &base_title);
        let pt = if trailing_season { community_title(&post.title) } else { community_post_title(&post.title) };
        let pt_base = strip_season_from_wanted(&community_title(&without_movie_mark(&pt)), season);
        if community_score(&base_subj, &pt_base).max(community_score(&base_title, &pt_base)) < 0.52 {
            continue;
        }
        let eps = if trailing_season { super::matching::Episodes::default() } else { community_post_episodes(&post.title) };
        let arc_hit = season > 1
            && community_season(&pt).is_none()
            && arc.as_deref().is_some_and(|k| compact_simple(&pt).contains(k));
        let matches_season = post_matches_season(&post.title, season, &base_subj) || post_matches_season(&post.title, season, &base_title) || arc_hit;
        if (matches_season && eps.has(episode)) || (season > 1 && community_season(&pt).is_none() && offsets.iter().any(|&off| eps.has(episode + off))) {
            numbered.push(post);
        } else if !eps.any() && (matches_season || (season > 1 && community_season(&pt).is_none() && !offsets.is_empty() && is_community_final(&post.title))) {
            series.push(post);
        }
    }
    numbered.into_iter().chain(series).take(4).collect()
}

/// What a search of one blog found: the subtitle, or nothing (`closed`: the post the address names could not be
/// opened, private or deleted).
enum BlogFind {
    Found(Value),
    Missing { closed: bool, error: Option<String> },
}

/// A post of one blog that has the episode, best first: one to download, or a WinPNG subtitle already taken out of
/// its picture.
enum Candidate {
    Match(Box<RankedMatch>),
    Ready(Value),
}

#[derive(Default)]
struct BlogScan {
    candidates: Vec<Candidate>,
    closed: bool,
}

/// The episode's subtitle on one blog: its best posts, downloaded in turn until one gives a file. `source` names the
/// result and its folder.
#[allow(clippy::too_many_arguments)]
async fn find_in_blog(app: &Arc<App>, source: &str, website: &str, subject: &str, title: &str, episode: f64, original_title: &str, offsets: &[f64], asked_season: Option<u32>, caption_ep: Option<f64>, interactive: bool) -> BlogFind {
    let scan = scan_blog(app, website, subject, title, episode, original_title, offsets, asked_season, caption_ep).await;
    let mut last_error: Option<String> = None;
    for candidate in scan.candidates {
        match candidate {
            Candidate::Ready(mut result) => {
                result["source"] = json!(source);
                return BlogFind::Found(result);
            }
            Candidate::Match(m) => match download_community_match(app, &m, source, subject, episode, interactive).await {
                Ok(result) => return BlogFind::Found(result),
                Err(err) if err == WEBVIEW_CANCELED || err == WEBVIEW_NEEDED => {
                    return BlogFind::Missing { closed: scan.closed, error: Some(err) };
                }
                Err(err) => last_error = Some(err),
            },
        }
    }
    BlogFind::Missing { closed: scan.closed, error: last_error }
}

/// The episode's subtitle on one blog or post address (an Anissia maker's, or one the user added): Blogspot's whole post
/// list, a Tistory or Naver blog searched by the work's name (and the name the blog gives it), a Google Drive folder, or
/// a Tistory post whose file is hidden in a picture (WinPNG): the posts that have the episode, nothing downloaded yet
/// (but a WinPNG file).
#[allow(clippy::too_many_arguments)]
async fn scan_blog(app: &Arc<App>, website: &str, subject: &str, title: &str, episode: f64, original_title: &str, offsets: &[f64], asked_season: Option<u32>, caption_ep: Option<f64>) -> BlogScan {
    static PAREN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\([^)]*\)").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());
    static NICK_SE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s\u{feff}]*(\d{1,2})[\s\u{feff}]*[-–—][\s\u{feff}]*(\d{1,3})").unwrap());
    static NICK_EP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s\u{feff}]*(\d{1,3})").unwrap());
    static FINAL_SUBJ: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:최종장|완결편|파이널|(?-u:\b)final(?-u:\b))").unwrap());

    let Ok(parsed_url) = url::Url::parse(website) else { return BlogScan::default() };
    let origin = parsed_url.origin().ascii_serialization();
    let host = parsed_url.host_str().unwrap_or("").to_ascii_lowercase();
    let season = asked_season.unwrap_or(1);
    let mut closed = false;
    if drive_folder_id(website).is_some() {
        let m = RankedMatch {
            post: Post { title: subject.to_string(), url: website.to_string(), html: String::new(), page_title: String::new(), log_no: String::new() },
            score: 1.0,
            season,
            file_season: asked_season,
            links: vec![website.to_string()],
            link_info: vec![PlannedLink { href: website.to_string(), label: String::new(), exact: false, tier: 0, font: false }],
            episode,
            strict: true,
            bundle: true,
        };
        return BlogScan { candidates: vec![Candidate::Match(Box::new(m))], closed: false };
    }
    let naver = naver_blog_ref(website);
    let erulabo = is_erulabo_host(&host);
    let erulabo_post_url = erulabo && {
        let p = parsed_url.path().trim_matches('/');
        !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())
    };
    let mut linked = match &naver {
        Some((blog_id, log_no)) if !log_no.is_empty() => match naver_post(app, blog_id, log_no).await {
            Ok(mut p) => {
                p.title = linked_post_title(subject, &p.page_title);
                Some(p)
            }
            Err(_) => {
                closed = true;
                None
            }
        },
        Some(_) => None,
        None if erulabo && !erulabo_post_url => None,
        None => anissia_linked_post(app, website, subject, &origin).await,
    };
    static PAREN_SEASON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\([\s\u{feff}]*(\d+)[\s\u{feff}]*기[\s\u{feff}]*\)").unwrap());
    let linked_title = community_post_title(linked.as_ref().map_or("", |p| p.page_title.as_str()));
    // Subtitled sequel whose Anissia title carries no season number ("... 결승 멤버 결정전", "골든 카무이 최종장")
    // while the maker adds a season number ("... (4기)", "골든 카무이 5기"): adopt that season so linked/search/files align.
    let (asked_season, season) = match asked_season {
        Some(s) => (Some(s), s),
        None => {
            let adopted = PAREN_SEASON
                .captures(&linked_title)
                .and_then(|c| c[1].parse::<u32>().ok())
                .filter(|&n| n > 1)
                .or_else(|| {
                    if !FINAL_SUBJ.is_match(subject) {
                        return None;
                    }
                    let ls = community_season(&linked_title).filter(|&n| n > 1)?;
                    let subj_base = community_title(&FINAL_SUBJ.replace_all(subject, " "));
                    let link_base = strip_season_from_wanted(&linked_title, ls);
                    (community_score(&subj_base, &link_base) >= 0.52).then_some(ls)
                });
            match adopted {
                Some(ls) => (Some(ls), ls),
                None => (None, season),
            }
        }
    };
    let wrong_linked_season = community_season(&linked_title).is_some() && !community_seasons(&linked_title).contains(&season);
    if wrong_linked_season {
        linked = None;
    }
    // Continuous-numbering sequel (e.g. Anissia "2기" ep=13 pointing to blog "25화 -끝-", or isulbi "외출하는 아기상어 시즌2"
    // ep=38 pointing to post with `Odekake Kozame 98.smi`): infer offset even when AniList prequel count was unavailable.
    let mut local_offsets = offsets.to_vec();
    if season > 1 && community_season(&linked_title).is_none() {
        if let (Some(cap_ep), Some(l)) = (caption_ep.filter(|&n| n.is_finite() && n > 0.0), &linked) {
            let leps = community_post_episodes(&l.page_title);
            let linked_ep = if leps.list.len() == 1 && leps.ranges.is_empty() {
                Some(leps.list[0])
            } else if !leps.any() {
                bare_trailing_episode(&l.page_title).or_else(|| max_html_link_episode(&l.html))
            } else {
                None
            };
            if let Some(ep_val) = linked_ep.filter(|&v| v > cap_ep) {
                let inferred = (ep_val - cap_ep).round();
                if inferred >= 1.0 && !local_offsets.contains(&inferred) {
                    local_offsets.push(inferred);
                }
            }
        }
    }
    let offsets = local_offsets.as_slice();
    let mut matches: Vec<RankedMatch> = Vec::new();
    if host.ends_with(".blogspot.com") {
        let Ok(mut posts) = community_posts(app, &origin, false).await else { return BlogScan { candidates: Vec::new(), closed } };
        if let Some(l) = &linked {
            posts.push(l.clone());
        }
        let nickname = anissia_nickname(linked.as_ref().map_or("", |p| p.page_title.as_str()), subject);
        let mut names: Vec<&str> = vec![subject, title];
        if !nickname.is_empty() {
            names.push(&nickname);
        }
        for &name in &names {
            if matches.is_empty() {
                matches = rank_community_posts(&posts, name, episode, original_title, offsets, asked_season);
            }
        }
        if matches.is_empty() {
            if let Ok(mut refreshed) = community_posts(app, &origin, true).await {
                if let Some(l) = &linked {
                    refreshed.push(l.clone());
                }
                for &name in &names {
                    if matches.is_empty() {
                        matches = rank_community_posts(&refreshed, name, episode, original_title, offsets, asked_season);
                    }
                }
            }
        }
    } else if host.ends_with(".tistory.com") || naver.is_some() {
        let nickname = anissia_nickname(linked.as_ref().map_or("", |p| p.page_title.as_str()), subject);
        let mut nicknames = Vec::new();
        if !nickname.is_empty() {
            nicknames.push(nickname.clone());
            let clean = js_trim(&SPACES.replace_all(&PAREN.replace_all(&nickname, " "), " ")).to_string();
            if !clean.is_empty() && !nicknames.contains(&clean) {
                nicknames.push(clean);
            }
        }
        let seed_category = linked
            .as_ref()
            .filter(|p| !p.page_title.trim_start().starts_with("[지연]") && !p.page_title.trim_start().starts_with("[공지]"))
            .and_then(|p| tistory_post_category(&p.html, &origin));
        let (raw_listed, seed_cat_posts) = match &naver {
            Some((blog_id, _)) => (naver_posts(app, blog_id, subject, &nicknames).await, Vec::new()),
            None => tistory_posts(app, &origin, subject, &nicknames, seed_category.as_deref()).await,
        };
        let listed: Vec<Post> = raw_listed
            .into_iter()
            .map(|mut post| {
                if !nickname.is_empty() && post.title.contains(&nickname) && community_score(&community_title(subject), &community_post_title(&post.title)) < 0.52 {
                    if let Some(at) = post.title.find(&nickname) {
                        let rest = &post.title[at + nickname.len()..];
                        if let Some(c) = NICK_SE.captures(rest) {
                            let end = c.get(0).unwrap().end();
                            if !rest[end..].chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
                                if let (Ok(s_num), Ok(ep_num)) = (c[1].parse::<u32>(), c[2].parse::<u32>()) {
                                    post.title = if s_num > 1 && community_season(subject).is_none() {
                                        format!("{subject} {s_num}기 {ep_num}화")
                                    } else {
                                        format!("{subject} {ep_num}화")
                                    };
                                }
                            }
                        } else if let Some(c) = NICK_EP.captures(rest) {
                            let end = c.get(0).unwrap().end();
                            if !rest[end..].chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
                                if let Ok(n) = c[1].parse::<u32>() {
                                    post.title = if season > 1 && community_season(subject).is_none() {
                                        format!("{subject} {season}기 {n}화")
                                    } else {
                                        format!("{subject} {n}화")
                                    };
                                }
                            }
                        }
                    }
                }
                post
            })
            .collect();
        let mut likely = tistory_likely_posts(listed, subject, title, episode, season, offsets);
        // Dedicated single-work Tistory category whose posts use cryptic episode-only titles
        // (e.g. fuko.tistory.com/category/26/H200: "AI35", "34", "멤쵸33", "인공지능 25").
        if likely.is_empty() && !seed_cat_posts.is_empty() {
            if let Some(l) = &linked {
                if community_score(&community_title(subject), &community_post_title(&l.page_title)) < 0.52 {
                    if let Some(linked_ep) = bare_trailing_episode(&l.page_title) {
                        let numbered_seed: Vec<(Post, f64)> = seed_cat_posts
                            .into_iter()
                            .filter_map(|p| {
                                let ep = bare_trailing_episode(&p.title)?;
                                ((ep - linked_ep).abs() <= 60.0).then_some((p, ep))
                            })
                            .collect();
                        let distinct_eps: HashSet<i64> = numbered_seed.iter().map(|(_, ep)| ep.round() as i64).collect();
                        if distinct_eps.len() >= 2 {
                            let base_subj = strip_season_from_wanted(&community_title(subject), season);
                            for (mut p, ep) in numbered_seed {
                                if ep == episode {
                                    p.title = format!("{subject} {}화", js_number_format(ep));
                                    likely.push(p);
                                } else if season > 1 && offsets.iter().any(|&off| ep == episode + off) {
                                    p.title = format!("{base_subj} {}화", js_number_format(ep));
                                    likely.push(p);
                                }
                            }
                            likely.truncate(4);
                        }
                    }
                }
            }
        }
        let fetched_html = futures_util::future::join_all(likely.iter().map(|post| {
            let (naver, origin, url, log_no) = (naver.clone(), origin.clone(), post.url.clone(), post.log_no.clone());
            async move {
                match naver {
                    Some((blog_id, _)) => naver_post(app, &blog_id, &log_no).await.map(|p| p.html).unwrap_or_default(),
                    None => provider_fetch(app, &url, false, Some(&format!("{origin}/"))).await.map(|v| js_text(&v)).unwrap_or_default(),
                }
            }
        }))
        .await;
        for (post, html) in likely.iter_mut().zip(fetched_html) {
            post.html = html;
        }
        let mut posts: Vec<Post> = likely.iter().filter(|p| !p.html.is_empty()).cloned().collect();
        if let Some(l) = &linked {
            if !likely.iter().any(|p| p.url == l.url) {
                posts.push(l.clone());
            }
        }
        for name in [subject, title] {
            if matches.is_empty() {
                matches = rank_community_posts(&posts, name, episode, original_title, offsets, asked_season);
            }
        }
        if matches.is_empty() && host.ends_with(".tistory.com") {
            let episode_urls: HashSet<String> = likely.iter().map(|p| p.url.clone()).collect();
            let mut urls: Vec<String> = likely.iter().map(|p| p.url.clone()).collect();
            if let Some(extra) = linked.as_ref().map(|p| p.url.clone()).or_else(|| (!wrong_linked_season).then(|| website.to_string())) {
                if !urls.contains(&extra) {
                    urls.push(extra);
                }
            }
            for url in urls.into_iter().take(3) {
                if let Some(result) = win_png_subtitle(app, &url, subject, episode, episode_urls.contains(&url)).await {
                    return BlogScan { candidates: vec![Candidate::Ready(result)], closed };
                }
            }
        }
    } else if erulabo {
        static PV_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z0-9])pv(?:[^a-z0-9]|$)").unwrap());
        let skip_pv = !PV_RE.is_match(subject);
        let collection = linked.as_ref().and_then(|p| erulabo_collection(&p.html));
        let mut likely: Vec<Post> = Vec::new();
        if let Some(coll) = collection.as_deref() {
            let listed = erulabo_search_query(app, &origin, &format!("coll:{coll}"), 5, skip_pv).await;
            likely = tistory_likely_posts(listed, subject, title, episode, season, offsets);
        }
        if likely.is_empty() {
            let nickname = anissia_nickname(linked.as_ref().map_or("", |p| p.page_title.as_str()), subject);
            let mut nicknames = Vec::new();
            if !nickname.is_empty() {
                nicknames.push(nickname.clone());
                let clean = js_trim(&SPACES.replace_all(&PAREN.replace_all(&nickname, " "), " ")).to_string();
                if !clean.is_empty() && !nicknames.contains(&clean) {
                    nicknames.push(clean);
                }
            }
            let listed = erulabo_keyword_posts(app, &origin, subject, &nicknames).await;
            likely = tistory_likely_posts(listed, subject, title, episode, season, offsets);
        }
        let linked_url = linked.as_ref().map(|p| p.url.as_str()).unwrap_or("");
        let linked_html = linked.as_ref().map(|p| p.html.as_str()).unwrap_or("");
        let fetched_html = futures_util::future::join_all(likely.iter().map(|post| {
            let (origin, url) = (origin.clone(), post.url.clone());
            let reuse = if !linked_html.is_empty() && post.url == linked_url { Some(linked_html.to_string()) } else { None };
            async move {
                if let Some(html) = reuse {
                    return html;
                }
                provider_fetch(app, &url, false, Some(&format!("{origin}/"))).await.map(|v| js_text(&v)).unwrap_or_default()
            }
        }))
        .await;
        for (post, html) in likely.iter_mut().zip(fetched_html) {
            post.html = html;
        }
        let mut posts: Vec<Post> = likely.iter().filter(|p| !p.html.is_empty()).cloned().collect();
        if let Some(l) = &linked {
            if !likely.iter().any(|p| p.url == l.url) {
                posts.push(l.clone());
            }
        }
        for name in [subject, title] {
            if matches.is_empty() {
                matches = rank_community_posts(&posts, name, episode, original_title, offsets, asked_season);
            }
        }
    }
    BlogScan { candidates: matches.into_iter().take(5).map(|m| Candidate::Match(Box::new(m))).collect(), closed }
}

async fn find_anissia_subtitle(app: &Arc<App>, title: &str, episode: f64, original_title: &str, offsets: &[f64], maker: &str, interactive: bool) -> Answer {
    static OWN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:kairan03|csora556)\.blogspot\.com$").unwrap());
    static LAST_DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[가-힣][\s\u{feff}]+([2-9])$").unwrap());

    let Some((anime, all_captions)) = anissia_makers(app, title, original_title).await? else {
        return Err("Anissia에서 작품을 찾지 못했습니다.".into());
    };
    let subject = s(anime.get("subject"));
    let captions: Vec<Value> = if !maker.is_empty() {
        all_captions.into_iter().filter(|item| s(item.get("name")) == maker).collect()
    } else {
        all_captions
    };
    let asked_season = search_season(title, original_title)
        .or_else(|| community_season(&subject))
        .or_else(|| LAST_DIGIT.captures(&subject).and_then(|c| c[1].parse().ok()));

    let mut closed_makers: Vec<String> = Vec::new();
    let mut special_error: Option<String> = None;
    for caption in captions {
        let website = s(caption.get("website"));
        let Ok(parsed_url) = url::Url::parse(&website) else { continue };
        if OWN.is_match(&parsed_url.host_str().unwrap_or("").to_ascii_lowercase()) {
            continue;
        }
        let cap_ep = {
            let n = js_number(caption.get("episode"));
            (n.is_finite() && n > 0.0).then_some(n)
        };
        match find_in_blog(app, "anissia", &website, &subject, title, episode, original_title, offsets, asked_season, cap_ep, interactive).await {
            BlogFind::Found(mut val) => {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("maker".into(), caption.get("name").cloned().unwrap_or(Value::Null));
                    obj.insert("anissiaTitle".into(), json!(subject));
                }
                return Ok(val);
            }
            BlogFind::Missing { closed, error } => {
                if closed {
                    closed_makers.push(s(caption.get("name")));
                }
                if error.as_deref() == Some(WEBVIEW_CANCELED) {
                    return Err(WEBVIEW_CANCELED.into());
                }
                if error.as_deref() == Some(WEBVIEW_NEEDED) {
                    special_error = error;
                }
            }
        }
    }
    if let Some(err) = special_error {
        return Err(err);
    }
    if !closed_makers.is_empty() {
        return Err(format!("Anissia 자막을 찾지 못했습니다. 제작자 글을 열 수 없습니다(비공개·삭제): {}", closed_makers.join(", ")));
    }
    Err("Anissia 자막을 찾지 못했습니다.".into())
}

const NO_BLOGS: &str = "사용자 지정 블로그가 없습니다.";

/// The episode's subtitle on the blogs the user added (or the one address asked for), searched as Anissia makers'
/// blogs are, under the title asked (the caller tries each Korean title). Three blogs at a time, the first in the list
/// that has it winning.
#[allow(clippy::too_many_arguments)]
async fn find_blog_subtitle(app: &Arc<App>, title: &str, episode: f64, original_title: &str, offsets: &[f64], asked: Option<&Value>, post: Option<&Value>, interactive: bool) -> Answer {
    let blogs = super::blogs::to_search(app, asked)?;
    if blogs.is_empty() {
        return Err(NO_BLOGS.into());
    }
    let asked_season = search_season(title, original_title);
    // One post picked from the list (blog_subtitle_list): that one, its blog searched again to plan the download.
    if let (Some(post), [blog]) = (post.and_then(Value::as_str).filter(|p| !p.is_empty()), blogs.as_slice()) {
        let scan = scan_blog(app, &blog.url, title, title, episode, original_title, offsets, asked_season, None).await;
        let picked = scan.candidates.into_iter().find_map(|c| match c {
            Candidate::Match(m) if m.post.url == post => Some(m),
            _ => None,
        });
        let Some(m) = picked else { return Err("고른 글에서 이 회차 자막을 다시 찾지 못했습니다.".into()) };
        let mut val = download_community_match(app, &m, "blog", title, episode, interactive).await?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert("maker".into(), json!(blog.name));
            obj.insert("blog".into(), json!(blog.url));
        }
        return Ok(val);
    }
    let mut closed: Vec<String> = Vec::new();
    let mut special_error: Option<String> = None;
    for batch in blogs.chunks(3) {
        let found = futures_util::future::join_all(
            batch.iter().map(|blog| find_in_blog(app, "blog", &blog.url, title, title, episode, original_title, offsets, asked_season, None, interactive)),
        )
        .await;
        for (blog, found) in batch.iter().zip(found) {
            match found {
                BlogFind::Found(mut val) => {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("maker".into(), json!(blog.name));
                        obj.insert("blog".into(), json!(blog.url));
                    }
                    return Ok(val);
                }
                BlogFind::Missing { closed: is_closed, error } => {
                    if is_closed {
                        closed.push(blog.name.clone());
                    }
                    if error.as_deref() == Some(WEBVIEW_CANCELED) {
                        return Err(WEBVIEW_CANCELED.into());
                    }
                    if error.as_deref() == Some(WEBVIEW_NEEDED) {
                        special_error = error;
                    }
                }
            }
        }
    }
    if let Some(err) = special_error {
        return Err(err);
    }
    if !closed.is_empty() {
        return Err(format!("블로그 자막을 찾지 못했습니다. 글을 열 수 없습니다(비공개·삭제): {}", closed.join(", ")));
    }
    Err(if blogs.len() == 1 { "이 블로그에서 자막을 찾지 못했습니다." } else { "사용자 지정 블로그에서 자막을 찾지 못했습니다." }.into())
}

/// 블로그 목록 (subtitle-blogs:search): the posts with the episode on every saved blog (or the one asked for), like
/// Jimaku's file list, under the first Korean title that finds any. Nothing is downloaded but WinPNG files (their
/// result comes along, ready to play); a pick of the others goes through subtitle:find with { blog, post }.
pub async fn blog_subtitle_list(app: &Arc<App>, title: &str, episode: f64, anime: &Map<String, Value>, options: &Map<String, Value>) -> Answer {
    if !episode.is_finite() || episode <= 0.0 {
        return Err("자막 회차가 올바르지 않습니다.".into());
    }
    let blogs = super::blogs::to_search(app, options.get("blog"))?;
    if blogs.is_empty() {
        return Err(NO_BLOGS.into());
    }
    let (titles, offsets) = search_titles(app, title, anime).await;
    let original_title = s(anime.get("title"));
    let mut closed: Vec<String> = Vec::new();
    for name in unique_titles(&titles) {
        let asked_season = search_season(&name, &original_title);
        let mut items: Vec<Value> = Vec::new();
        closed.clear();
        for batch in blogs.chunks(3) {
            let scans = futures_util::future::join_all(batch.iter().map(|blog| scan_blog(app, &blog.url, &name, &name, episode, &original_title, &offsets, asked_season, None))).await;
            for (blog, scan) in batch.iter().zip(scans) {
                if scan.closed {
                    closed.push(blog.name.clone());
                }
                let mut seen: Vec<String> = Vec::new();
                for candidate in scan.candidates.into_iter().take(3) {
                    let mut item = match candidate {
                        Candidate::Match(m) => {
                            if seen.contains(&m.post.url) {
                                continue;
                            }
                            seen.push(m.post.url.clone());
                            let post_title = if drive_folder_id(&m.post.url).is_some() { "구글 드라이브 폴더".to_string() } else { community_post_title(&m.post.title) };
                            json!({ "post": m.post.url, "title": post_title, "score": m.score, "bundle": m.bundle })
                        }
                        Candidate::Ready(mut result) => {
                            result["source"] = json!("blog");
                            result["maker"] = json!(blog.name);
                            result["blog"] = json!(blog.url);
                            json!({ "post": s(result.get("post")), "title": s(result.get("postTitle")), "result": result })
                        }
                    };
                    item["blog"] = json!(blog.url);
                    item["name"] = json!(blog.name);
                    item["searchTitle"] = json!(name);
                    items.push(item);
                }
            }
        }
        if !items.is_empty() {
            return Ok(json!({ "items": items, "closed": closed }));
        }
    }
    if !closed.is_empty() {
        return Err(format!("블로그 자막을 찾지 못했습니다. 글을 열 수 없습니다(비공개·삭제): {}", closed.join(", ")));
    }
    Err(if blogs.len() == 1 { "이 블로그에서 자막을 찾지 못했습니다." } else { "사용자 지정 블로그에서 자막을 찾지 못했습니다." }.into())
}

// --- Aniall (aniall.tistory.com 자막자료실) -------------------------------------------------------------------------

/// Excludes torrent posts and machine-translated posts (e.g. `_구글번역기자막`) completely.
fn aniall_is_excluded_title(title: &str) -> bool {
    static TORRENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[\s_\-\[\(])torrent(?:$|[\s_\-\]\)\.])|토렌트").unwrap());
    static MACHINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)구글[\s_]*번역|기계[\s_]*번역|파파고|papago|google[\s_]*translate").unwrap());
    TORRENT.is_match(title) || MACHINE.is_match(title)
}

/// Strips release-group/codec/subtitle noise from an Aniall post title while preserving season numbers as `N기`.
fn aniall_clean_title(raw: &str) -> String {
    static LEAD_GROUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:\s*\[[^\]]*\])+").unwrap());
    static SUB_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s_\-]*(?:통합[\s_]*)?자막(?:\s*모음)?\s*$").unwrap());
    static BRACKET_TECH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)[\[\(][^\]\)]*(?:bdrip|remux|bluray|blu-ray|web-dl|webrip|1080p|720p|2160p|1920x1080|1280x720|x264|x265|hevc|avc|10[\s\-]?bit|8[\s\-]?bit|ma10p|flac|aac|ddp|atmos|bs\d+|at-x|tokyo\s*mx|ver\.|hchcsen)[^\]\)]*[\]\)]").unwrap()
    });
    static GROUP_BRACKET_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[A-Za-z0-9_\-\.]{2,20}\]\s*$").unwrap());
    static TV_SP_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:[\s\-]*\b(?:tv|ova|sp)\b(?:\s*\+\s*\b(?:tv|ova|sp)\b)*)+\s*$").unwrap());
    static SEASON_JE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"제[\s_]*([1-9]\d?)[\s_]*기").unwrap());
    static SEASON_S: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(^|[\s_\-])s0?([1-9]\d?)($|[\s_\-\[\(])").unwrap());
    static SEASON_KO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:시즌|season)[\s_]*0?([1-9]\d?)").unwrap());
    static INLINE_TECH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(^|[\s_\-\.])(?:1920x1080|1280x720|3840x2160|2160p|1080p|720p|480p|4k|bdrip|bd[\s\-]*remux|remux|bluray|blu-ray|web-dl|webrip|nf|x264|x265|hevc|avc(?:-[a-z0-9]+)?|10[\s\-]?bit|8[\s\-]?bit|ma10p|flac(?:\s*2\.0)?|aac(?:\s*2\.0)?|ddp\d(?:\.\d)?|atmos|multi|dual[\s\-]?audio|v\d+|부제)($|[\s_\-\.])").unwrap()
    });
    static RELEASE_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-[A-Za-z0-9]{2,14}\s*$").unwrap());
    static EDGE_PUNCT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s_\-:]+|[\s_\-:]+$").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());

    let mut text = LEAD_GROUP.replace(raw, " ").into_owned();
    text = SUB_TAIL.replace(&text, " ").into_owned();
    text = BRACKET_TECH.replace_all(&text, " ").into_owned();
    text = GROUP_BRACKET_TAIL.replace(&text, " ").into_owned();
    text = SEASON_JE.replace_all(&text, "$1기").into_owned();
    text = SEASON_KO.replace_all(&text, "$1기").into_owned();
    for _ in 0..4 {
        let next = SEASON_S.replace_all(&text, "$1$2기$3").into_owned();
        if next == text {
            break;
        }
        text = next;
    }
    text = TV_SP_TAIL.replace(&text, " ").into_owned();
    // Repeated pass because adjacent tech tokens share delimiters
    for _ in 0..6 {
        let next = INLINE_TECH.replace_all(&text, "$1 $2").into_owned();
        if next == text {
            break;
        }
        text = next;
    }
    text = RELEASE_TAIL.replace(&text, " ").into_owned();
    text = TV_SP_TAIL.replace(&text, " ").into_owned();
    text = SPACES.replace_all(&text, " ").into_owned();
    EDGE_PUNCT.replace_all(&text, "").trim().to_string()
}

const ANIALL_MAX_SEARCH_PAGES: usize = 5;

fn aniall_has_trailing_season_digit(title: &str) -> bool {
    static TRAIL_DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s\u{feff}]+([2-9])$").unwrap());
    let Some(cap) = TRAIL_DIGIT.captures(title) else { return false };
    let start = cap.get(0).unwrap().start();
    let before = title[..start].trim_end().to_lowercase();
    if before.is_empty() {
        return false;
    }
    for bad in ["season", "시즌", "part", "파트", "vol.", "vol", "제", "부", "편", "화", "회"] {
        if before.ends_with(bad) {
            return false;
        }
    }
    true
}

/// Normalizes a trailing bare season number (`나의 히어로 아카데미아 5` -> `나의 히어로 아카데미아 5기`)
/// unless the queried base series title itself ends with a single digit (e.g. `페르소나 5`).
fn aniall_normalize_trailing_season(post_title: &str, base_series: &str) -> String {
    if aniall_has_trailing_season_digit(base_series) || !aniall_has_trailing_season_digit(post_title) {
        return post_title.to_string();
    }
    format!("{post_title}기")
}

fn aniall_search_max_page(html: &str) -> usize {
    static PAGE_NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[?&]page=(\d+)").unwrap());
    let doc = Html::parse_document(html);
    let paging_sel = Selector::parse(".paging a[href], #paging a[href]").unwrap();
    let mut max_page = 1usize;
    for a in doc.select(&paging_sel) {
        let href = a.value().attr("href").unwrap_or("");
        if let Some(c) = PAGE_NUM.captures(href) {
            if let Ok(n) = c[1].parse::<usize>() {
                max_page = max_page.max(n);
            }
        }
    }
    max_page
}

fn aniall_parse_search_html(html: &str, origin: &str) -> Vec<Post> {
    static POST_HREF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:https?://[^/]+)?/(\d+)(?:[?#].*)?$").unwrap());
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\u{feff}]+").unwrap());

    let doc = Html::parse_document(html);
    let entry_sel = Selector::parse("div.entry").unwrap();
    let entry_title_sel = Selector::parse("h2 a[href], .titlewrap a[href]").unwrap();

    let entries: Vec<_> = doc.select(&entry_sel).collect();
    if !entries.is_empty() {
        let mut seen: HashSet<String> = HashSet::new();
        let mut out = Vec::new();
        for entry in entries {
            let Some(a) = entry.select(&entry_title_sel).next() else { continue };
            let href = a.value().attr("href").unwrap_or("");
            let Some(c) = POST_HREF.captures(href) else { continue };
            let url = format!("{origin}/{}", &c[1]);
            if !seen.insert(url.clone()) {
                continue;
            }
            let raw_title = js_trim(&SPACES.replace_all(&a.text().collect::<String>(), " ")).to_string();
            if raw_title.is_empty() || aniall_is_excluded_title(&raw_title) {
                continue;
            }
            let entry_html = entry.html();
            if !aniall_is_subtitle_page(&entry_html) {
                continue;
            }
            let cleaned = aniall_clean_title(&raw_title);
            if cleaned.is_empty() {
                continue;
            }
            out.push(Post {
                title: cleaned,
                url,
                html: entry_html,
                page_title: raw_title,
                log_no: c[1].to_string(),
            });
        }
        return out;
    }

    let container_sel = Selector::parse("#content_part_wrap_list.searchlist a[href], .searchlist a[href], #content ol li a[href]").unwrap();
    let fallback_sel = Selector::parse("a[href]").unwrap();

    let mut anchors: Vec<_> = doc.select(&container_sel).collect();
    if anchors.is_empty() {
        anchors = doc.select(&fallback_sel).collect();
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for a in anchors {
        let href = a.value().attr("href").unwrap_or("");
        let Some(c) = POST_HREF.captures(href) else { continue };
        let url = format!("{origin}/{}", &c[1]);
        if !seen.insert(url.clone()) {
            continue;
        }
        let raw_title = js_trim(&SPACES.replace_all(&a.text().collect::<String>(), " ")).to_string();
        if raw_title.is_empty() || aniall_is_excluded_title(&raw_title) {
            continue;
        }
        let cleaned = aniall_clean_title(&raw_title);
        if cleaned.is_empty() {
            continue;
        }
        out.push(Post {
            title: cleaned,
            url,
            html: String::new(),
            page_title: raw_title,
            log_no: c[1].to_string(),
        });
    }
    out
}

fn aniall_has_embedded_link(html: &str) -> bool {
    if html.is_empty() {
        return false;
    }
    let lower = html.to_ascii_lowercase();
    lower.contains("fileblock")
        || lower.contains("drive.google.com")
        || lower.contains("docs.google.com")
        || lower.contains(".zip")
        || lower.contains(".7z")
        || lower.contains(".rar")
        || lower.contains(".smi")
        || lower.contains(".srt")
        || lower.contains(".ass")
        || lower.contains(".vtt")
}

fn aniall_page_title(html: &str) -> String {
    let doc = Html::parse_document(html);
    let sel = Selector::parse("title").unwrap();
    doc.select(&sel).next().map(|el| js_trim(&el.text().collect::<String>()).to_string()).unwrap_or_default()
}

fn aniall_is_subtitle_page(html: &str) -> bool {
    if html.contains("category/%EC%9E%90%EB%A7%89%EC%9E%90%EB%A3%8C%EC%8B%A4") || html.contains("category/자막자료실") {
        return true;
    }
    let doc = Html::parse_document(html);
    let sel = Selector::parse("figure.fileblock a[href]").unwrap();
    doc.select(&sel).any(|a| {
        let href = a.value().attr("href").unwrap_or("").to_ascii_lowercase();
        !href.contains(".torrent")
            && (href.contains(".zip") || href.contains(".7z") || href.contains(".rar") || href.contains(".ass") || href.contains(".srt") || href.contains(".smi") || href.contains(".vtt"))
    })
}

async fn aniall_search_posts(app: &App, query: &str) -> Vec<Post> {
    let key = query.trim().to_string();
    if key.is_empty() {
        return Vec::new();
    }
    let now = now_ms();
    if let Some((at, cached)) = state(app).aniall_searches.lock().get(&key).cloned() {
        if now - at < 10.0 * 60.0 * 1000.0 {
            return cached;
        }
    }
    let encoded = enc(&key);
    let ref_url = format!("{ANIALL_ORIGIN}/");
    let url = format!("{ANIALL_ORIGIN}/search/{encoded}");
    let Ok(html_v) = provider_fetch(app, &url, false, Some(&ref_url)).await else {
        return Vec::new();
    };
    let page1_html = js_text(&html_v);
    let mut posts = aniall_parse_search_html(&page1_html, ANIALL_ORIGIN);
    let max_page = aniall_search_max_page(&page1_html).min(ANIALL_MAX_SEARCH_PAGES);
    if max_page > 1 {
        let mut seen: HashSet<String> = posts.iter().map(|p| p.url.clone()).collect();
        let extra = futures_util::future::join_all((2..=max_page).map(|page| {
            let page_url = format!("{ANIALL_ORIGIN}/search/{encoded}?page={page}");
            let ref_u = ref_url.clone();
            async move {
                let Ok(v) = provider_fetch(app, &page_url, false, Some(&ref_u)).await else {
                    return Vec::new();
                };
                aniall_parse_search_html(&js_text(&v), ANIALL_ORIGIN)
            }
        }))
        .await;
        for page_posts in extra {
            for p in page_posts {
                if seen.insert(p.url.clone()) {
                    posts.push(p);
                }
            }
        }
    }
    let mut cache = state(app).aniall_searches.lock();
    cache.retain(|_, (at, _)| now - *at < 10.0 * 60.0 * 1000.0);
    cache.insert(key, (now, posts.clone()));
    posts
}

async fn aniall_fetch_post(app: &App, url: &str) -> Option<String> {
    let now = now_ms();
    if let Some((at, html)) = state(app).aniall_pages.lock().get(url).cloned() {
        if now - at < 10.0 * 60.0 * 1000.0 {
            return Some(html);
        }
    }
    let html = js_text(&provider_fetch(app, url, false, Some(&format!("{ANIALL_ORIGIN}/"))).await.ok()?);
    if html.is_empty() {
        return None;
    }
    let mut cache = state(app).aniall_pages.lock();
    cache.retain(|_, (at, _)| now - *at < 10.0 * 60.0 * 1000.0);
    cache.insert(url.to_string(), (now, html.clone()));
    Some(html)
}

async fn find_aniall_subtitle(app: &Arc<App>, title: &str, episode: f64, original_title: &str, offsets: &[f64]) -> Answer {
    static SERIES_TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s\u{feff}]*(?:\d+[\s\u{feff}]*기|season[\s\u{feff}]*\d+|시즌[\s\u{feff}]*\d+)[\s\u{feff}]*$").unwrap());
    static MOVIE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)극장판|劇場版|(?-u:\b)(?:the[\s\u{feff}]+)?movie(?-u:\b)").unwrap());
    static SUB_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[_\s]자막\s*$").unwrap());

    let series = {
        let mut out = title.to_string();
        if let Some(m) = SERIES_TAIL.find(title) {
            if !(m.as_str().ends_with('기') && title[m.end()..].chars().next().is_some_and(is_hangul)) {
                out = js_trim(&title[..m.start()]).to_string();
            }
        }
        out
    };

    let mut queries = Vec::new();
    for q in [title.to_string(), series.clone()] {
        let q = js_trim(&q).to_string();
        if !q.is_empty() && !queries.contains(&q) {
            queries.push(q);
        }
    }

    let mut by_url: indexmap::IndexMap<String, Post> = indexmap::IndexMap::new();
    for q in &queries {
        for p in aniall_search_posts(app, q).await {
            by_url.entry(p.url.clone()).or_insert(p);
        }
    }
    if by_url.is_empty() {
        return Err("Aniall 자막 게시물을 찾지 못했습니다.".into());
    }

    let file_season = search_season(title, original_title);
    let season = file_season.unwrap_or(1);
    let wanted = community_title(title);
    let want_movie = MOVIE.is_match(title) || MOVIE.is_match(original_title);

    let mut scored: Vec<(Post, f64, bool)> = by_url
        .into_values()
        .filter(|p| want_movie || !MOVIE.is_match(&p.title))
        .filter_map(|mut p| {
            p.title = aniall_normalize_trailing_season(&p.title, &series);
            let pt = community_post_title(&p.title);
            let score = community_score(&wanted, &pt);
            if score < 0.45 {
                return None;
            }
            let explicit_sub = SUB_SUFFIX.is_match(&p.page_title);
            let season_hit = community_seasons(&pt).contains(&season);
            let bonus = if season_hit { 0.15 } else { 0.0 };
            Some((p, score + bonus, explicit_sub))
        })
        .collect();
    scored.sort_by(|a, b| round_score_diff(b.1, a.1).then_with(|| b.2.cmp(&a.2)));

    let mut loaded: Vec<Post> = Vec::new();
    let mut fetched = 0usize;
    for (mut post, _, _) in scored.into_iter().take(20) {
        if aniall_has_embedded_link(&post.html) {
            loaded.push(post);
            continue;
        }
        if fetched >= 6 {
            continue;
        }
        fetched += 1;
        let Some(html) = aniall_fetch_post(app, &post.url).await else { continue };
        let full_title = aniall_page_title(&html);
        if aniall_is_excluded_title(&full_title) || !aniall_is_subtitle_page(&html) {
            continue;
        }
        post.html = html;
        loaded.push(post);
    }

    let matches = rank_community_posts(&loaded, title, episode, original_title, offsets, None);
    let mut last_error: Option<String> = None;
    for m in matches.into_iter().take(5) {
        match download_community_match(app, &m, "aniall", title, episode, false).await {
            Ok(mut val) => {
                if !m.post.page_title.is_empty() {
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("postTitle".into(), json!(m.post.page_title));
                    }
                }
                return Ok(val);
            }
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| "Aniall 자막 게시물을 찾지 못했습니다.".into()))
}

async fn find_community_subtitle_by_titles(app: &Arc<App>, source: &str, titles: &[String], episode: f64, original_title: &str, offsets: &[f64], options: &Map<String, Value>) -> Answer {
    if !COMMUNITY_SOURCES.contains(&source) {
        return Err("지원하지 않는 자막 소스입니다.".into());
    }
    if !episode.is_finite() || episode <= 0.0 {
        return Err("자막 회차가 올바르지 않습니다.".into());
    }
    let interactive = options.get("interactive").is_some_and(truthy);
    let mut last_error: Option<String> = None;
    for title in unique_titles(titles) {
        let res = if source == "anissia" {
            find_anissia_subtitle(app, &title, episode, original_title, offsets, &s(options.get("maker")), interactive).await
        } else if source == "blog" {
            find_blog_subtitle(app, &title, episode, original_title, offsets, options.get("blog"), options.get("post"), interactive).await
        } else if source == "aniall" {
            find_aniall_subtitle(app, &title, episode, original_title, offsets).await
        } else {
            find_community_subtitle(app, source, &title, episode, original_title, offsets).await
        };
        match res {
            Ok(mut val) => {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("searchTitle".into(), json!(title));
                }
                return Ok(val);
            }
            Err(err) if err == WEBVIEW_CANCELED => return Err(err),
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.unwrap_or_else(|| "자막 게시물을 찾지 못했습니다.".into()))
}

/// subtitle:find (findOnlineSubtitle): shares title + prequel-offset lookups across concurrent Kairan/Csora/Anissia calls for 60 s.
pub async fn find_online_subtitle(app: &Arc<App>, source: &str, title: &str, episode: f64, anime: &Map<String, Value>, options: &Map<String, Value>) -> Answer {
    // Nothing to search (no blog added): no title lookups either.
    if source == "blog" && !options.get("blog").is_some_and(truthy) && super::blogs::list(app).is_empty() {
        return Err(NO_BLOGS.into());
    }
    let (titles, offsets) = search_titles(app, title, anime).await;
    find_community_subtitle_by_titles(app, source, &titles, episode, &s(anime.get("title")), &offsets, options).await
}

/// The Korean titles to search a work under, and the episode counts of its earlier seasons: one lookup a minute per
/// title, shared by every source asking at once.
async fn search_titles(app: &Arc<App>, title: &str, anime: &Map<String, Value>) -> (Vec<String>, Vec<f64>) {
    let provider = s(anime.get("provider"));
    let aid = s(anime.get("id"));
    let lookup_key = json!([title, provider, aid]).to_string();
    let fut = {
        let mut cache = state(app).search_titles.lock();
        let now = now_ms();
        cache.retain(|_, (at, _)| now - *at < 60_000.0);
        if let Some((_, existing)) = cache.get(&lookup_key) {
            existing.clone()
        } else {
            let (app_c, title_s, anime_c, prov_s) = (app.clone(), title.to_string(), anime.clone(), provider.clone());
            let fut: SharedTitles = async move {
                let titles_fut = async {
                    if matches!(prov_s.as_str(), "reanime" | "animenosub" | "miruro") {
                        super::korean_title_candidates(&app_c, &title_s, &anime_c).await.unwrap_or_else(|_| vec![title_s.clone()])
                    } else {
                        vec![title_s.clone()]
                    }
                };
                let offsets_fut = async { previous_season_episodes(&app_c, &anime_c, &title_s).await.unwrap_or_default() };
                tokio::join!(titles_fut, offsets_fut)
            }
            .boxed()
            .shared();
            cache.insert(lookup_key, (now, fut.clone()));
            fut
        }
    };
    fut.await
}

fn unique_titles(titles: &[String]) -> Vec<String> {
    let mut uniq: Vec<String> = Vec::new();
    for t in titles {
        let trimmed = js_trim(t).to_string();
        if !trimmed.is_empty() && !uniq.contains(&trimmed) {
            uniq.push(trimmed);
        }
    }
    uniq
}

// --- Download Korean subtitle lookup (findDownloadSubtitle) --------------------------------------------------------

fn community_subtitle_label(source: &str, result: &Value) -> String {
    match source {
        "anissia" => {
            let maker = s(result.get("maker"));
            format!("Anissia{} 자막", if maker.is_empty() { String::new() } else { format!(" · {maker}") })
        }
        "kairan" => "Kairan 자막".into(),
        "aniall" => "Aniall 자막".into(),
        // The name the blog was given alone ("서버01 자막").
        "blog" => {
            let maker = s(result.get("maker"));
            format!("{} 자막", if maker.is_empty() { "블로그" } else { maker.as_str() })
        }
        _ => "Csora 자막".into(),
    }
}

/// findDownloadSubtitle (main.cjs): saved Korean subtitle -> stream's own -> other site's Korean track ->
/// Kairan/Csora/Anissia -> other saved subtitle.
pub async fn find_download_subtitle(app: &Arc<App>, job: &Value, stream: Option<&Value>) -> Option<Value> {
    let key = super::download_subtitle_key(job);
    let saved: Vec<Value> = if !key.is_empty() {
        crate::ipc::subtitles::list(app, &key).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default()
    } else {
        Vec::new()
    };
    let preferred = s(job.get("subtitleSource"));
    let preferred = if preferred.is_empty() { "reanime".to_string() } else { preferred };
    let from_saved = |entry: &Value| {
        json!({
            "source": entry.get("source").cloned().unwrap_or(Value::Null),
            "path": entry.get("path").cloned().unwrap_or(Value::Null),
            "assPath": entry.get("assPath").cloned().unwrap_or(Value::Null),
            "fonts": entry.get("fonts").cloned().unwrap_or(json!([])),
            "label": entry.get("label").cloned().unwrap_or(Value::Null),
        })
    };
    let is_korean_saved = |entry: Option<&Value>| {
        entry.is_some_and(|e| e.get("source").and_then(Value::as_str).is_some_and(|src| DOWNLOAD_KOREAN_SOURCES.contains(&src)))
    };
    let saved_preferred = if preferred == "reanime" && saved.first().and_then(|e| e.get("source")).and_then(Value::as_str) == Some("gemini") {
        saved.first()
    } else {
        saved.iter().find(|e| e.get("source").and_then(Value::as_str) == Some(preferred.as_str()))
    };
    if is_korean_saved(saved_preferred) {
        return saved_preferred.map(from_saved);
    }
    if stream.is_some_and(|st| st.get("subtitleUrl").is_some_and(truthy)) {
        return Some(json!({ "stream": true }));
    }
    if let Some(any_korean) = saved.iter().find(|e| is_korean_saved(Some(e))) {
        return Some(from_saved(any_korean));
    }
    let anime = job.get("anime").and_then(Value::as_object).cloned().unwrap_or_default();
    let episode = job.get("episode").and_then(Value::as_object).cloned().unwrap_or_default();
    if job.get("otherSiteTracks") != Some(&json!(false)) {
        if let Some(track) = tracks::other_site_korean_track(app, &anime, &episode).await {
            let file_opt = if let Some(p) = track.get("path").and_then(Value::as_str).filter(|p| !p.is_empty() && Path::new(p).exists()) {
                Some(json!({ "path": p, "assPath": track.get("assPath").cloned().unwrap_or(Value::Null) }))
            } else {
                let url = s(track.get("url"));
                let referer = s(track.get("referer"));
                subfile::save_remote(app, &url, &crate::ipc::play::track_options(app, &url, &referer))
                    .await
                    .ok()
                    .map(|f| Value::Object(subfile::result(app, &f)))
            };
            if let Some(file) = file_opt {
                let origin_label = match track.get("origin").and_then(Value::as_str) {
                    Some("miruro") => "Miruro",
                    Some("ohli24") => "애니24",
                    Some("moeni") => "모에니",
                    Some("linkani") => "링크애니",
                    Some("linkkf") => "Linkkf",
                    _ => "Re:Anime",
                };
                return Some(json!({
                    "source": "reanime",
                    "korean": true,
                    "path": file.get("path").cloned().unwrap_or(Value::Null),
                    "assPath": file.get("assPath").cloned().unwrap_or(Value::Null),
                    "fonts": [],
                    "label": format!("{origin_label} {} 자막", s(track.get("label"))),
                }));
            }
        }
    }
    let mut order: Vec<&str> = Vec::new();
    if COMMUNITY_SOURCES.contains(&preferred.as_str()) {
        order.push(COMMUNITY_SOURCES.iter().copied().find(|&c| c == preferred).unwrap());
        for &c in &COMMUNITY_SOURCES {
            if c != preferred {
                order.push(c);
            }
        }
    } else {
        order.extend_from_slice(&COMMUNITY_SOURCES);
    }
    let title = s(job.get("title").filter(|v| truthy(v)).or_else(|| anime.get("title")));
    let ep_num = js_number(job.get("episodeNumber"));
    let ep_num = if ep_num != 0.0 && ep_num.is_finite() { ep_num } else { 1.0 };
    let empty_opts = Map::new();
    for source in order {
        if let Ok(result) = find_online_subtitle(app, source, &title, ep_num, &anime, &empty_opts).await {
            return Some(json!({
                "source": source,
                "path": result.get("path").cloned().unwrap_or(Value::Null),
                "assPath": result.get("assPath").cloned().unwrap_or(Value::Null),
                "fonts": result.get("fonts").cloned().unwrap_or(json!([])),
                "label": community_subtitle_label(source, &result),
            }));
        }
    }
    saved_preferred.or_else(|| saved.first()).map(from_saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Tistory post the way nezumi99.tistory.com writes them: one post for the whole series, titled without an
    /// episode ("…2기 자막"), the files zipped by episode range ("여성향 모브2 3-12.Zip", size under the name).
    fn tistory_series_post(title: &str, files: &[&str]) -> Post {
        let html = files
            .iter()
            .map(|f| format!(r#"<figure class="fileblock"><a href="https://blog.kakaocdn.net/dna/x/{}?credential=a&attach=1&knm=tfile.zip"><div class="filename"><span class="name">{f}</span></div><div class="size">0.10MB</div></a></figure>"#, enc(f)))
            .collect::<String>();
        Post { title: title.into(), url: "https://nezumi99.tistory.com/1".into(), html, page_title: String::new(), log_no: String::new() }
    }

    /// A Blogspot post the way ehtelerosa.blogspot.com writes them: one post per work ("작품 1기/2기"), each file a
    /// Google Drive link named with its season, episodes and release ("작품 S2 1-2 SubsPlease").
    fn blogspot_drive_post(title: &str, files: &[&str]) -> Post {
        let html = files
            .iter()
            .enumerate()
            .map(|(i, f)| format!(r#"<p><a href="https://drive.google.com/file/d/1abc{i}xyz/view?usp=sharing">{f}</a></p>"#))
            .collect::<String>();
        Post { title: title.into(), url: format!("https://ehtelerosa.blogspot.com/{}.html", title.len()), html, page_title: String::new(), log_no: String::new() }
    }

    #[test]
    fn blogspot_post_of_seasons_with_drive_files() {
        let young_master = blogspot_drive_post("도망 잘 치는 도련님 1기/2기", &["도망 잘 치는 도련님 S2 02 SubsPlease", "도망 잘 치는 도련님 S2 1-2 SubsPlease", "도망 잘 치는 도련님 1-12 SubsPlease"]);
        let posts = std::slice::from_ref(&young_master);
        let first = |title: &str, ep: f64, season: Option<u32>| ranked(posts, title, ep, &[12.0], season).first().map(|m| m.1.clone());
        // Its own file first, then the bundle that also has it.
        assert_eq!(first("도망 잘 치는 도련님 2기", 2.0, Some(2)).as_deref(), Some("도망 잘 치는 도련님 S2 02 SubsPlease + 도망 잘 치는 도련님 S2 1-2 SubsPlease"));
        assert_eq!(first("도망 잘 치는 도련님 2기", 1.0, Some(2)).as_deref(), Some("도망 잘 치는 도련님 S2 1-2 SubsPlease"));
        assert_eq!(first("도망 잘 치는 도련님 2기", 3.0, Some(2)), None, "season 2 has two episodes so far");
        assert_eq!(first("도망 잘 치는 도련님", 5.0, None).as_deref(), Some("도망 잘 치는 도련님 1-12 SubsPlease"));

        // "시즌 2" is a season: season 1's tenth episode is not season 2's ninth file, nor the other way round.
        let orchestra = blogspot_drive_post("푸른 오케스트라 1기/2기", &["푸른 오케스트라 시즌 2 09 Tsundere", "푸른 오케스트라 시즌 2 1-9 Tsundere", "푸른 오케스트라 1-24 Tsundere"]);
        let posts = std::slice::from_ref(&orchestra);
        assert_eq!(ranked(posts, "푸른 오케스트라 2기", 9.0, &[24.0], Some(2))[0].1, "푸른 오케스트라 시즌 2 09 Tsundere + 푸른 오케스트라 시즌 2 1-9 Tsundere");
        assert_eq!(ranked(posts, "푸른 오케스트라", 10.0, &[], None)[0].1, "푸른 오케스트라 1-24 Tsundere");

        // One episode then the release: that episode, not any.
        let cat = blogspot_drive_post("검은 고양이와 마녀의 교실", &["검은 고양이와 마녀의 교실 04 SubsPlease", "검은 고양이와 마녀의 교실 1-3 SubsPlease"]);
        assert_eq!(ranked(std::slice::from_ref(&cat), "검은 고양이와 마녀의 교실", 2.0, &[], None)[0].1, "검은 고양이와 마녀의 교실 1-3 SubsPlease");
    }

    #[test]
    fn blogspot_post_named_in_english_or_by_season_subtitle() {
        let liar = blogspot_drive_post("LIAR GAME", &["라이어 게임 2-3 SubsPlease", "라이어 게임 1-3 SubsPlease"]);
        assert_eq!(ranked(&[liar], "라이어 게임", 2.0, &[], None).len(), 1);
        let other = blogspot_drive_post("REVENGER", &["리벤저 1-12 SubsPlease"]);
        assert!(ranked(&[other], "라이어 게임", 2.0, &[], None).is_empty());

        let clevatess = blogspot_drive_post("클레바테스 1기 -마수의 왕과 아기와 시체 용사- / 2기 -마수의 왕과 거짓된 용사 전승-", &["클레바테스 S2 03-04 SubsPlease", "클레바테스 S2 1-4 SubsPlease", "클레바테스 1-12 SubsPlease"]);
        let posts = std::slice::from_ref(&clevatess);
        assert_eq!(ranked(posts, "클레바테스 -마수의 왕과 거짓된 용사 전승-", 3.0, &[12.0], None)[0].1, "클레바테스 S2 03-04 SubsPlease + 클레바테스 S2 1-4 SubsPlease");
        assert_eq!(ranked(posts, "클레바테스 -마수의 왕과 아기와 시체 용사-", 5.0, &[], None)[0].1, "클레바테스 1-12 SubsPlease");
    }

    #[test]
    fn link_names_with_season_and_release() {
        use super::super::matching::{community_link_episodes, link_season};
        for (label, episode, season) in [
            ("도망 잘 치는 도련님 S2 02 SubsPlease", Some(2.0), Some(2)),
            ("푸른 오케스트라 시즌 2 09 Tsundere", Some(9.0), Some(2)),
            ("검은 고양이와 마녀의 교실 04 SubsPlease", Some(4.0), None),
            ("자동판매기로 다시 태어난 나는 미궁을 방랑한다 3기 01 SubsPlease", Some(1.0), Some(3)),
            ("요자쿠라 일가의 대작전 2기 05 ToonsHub(DSNP)", Some(5.0), Some(2)),
        ] {
            let e = community_link_episodes(label);
            assert_eq!((e.list.first().copied(), link_season(label)), (episode, season), "{label}");
        }
    }

    fn ranked(posts: &[Post], title: &str, episode: f64, offsets: &[f64], season: Option<u32>) -> Vec<(f64, String)> {
        rank_community_posts(posts, title, episode, "", offsets, season)
            .into_iter()
            .map(|m| (m.episode, m.link_info.iter().filter(|l| !l.font).map(|l| l.label.clone()).collect::<Vec<_>>().join(" + ")))
            .collect()
    }

    #[test]
    fn series_post_files_by_episode_range() {
        let mob = tistory_series_post("여성향 게임 세계는 모브에게 가혹한 세계입니다 2기 자막", &["여성향 모브2 3-12.Zip", "여성향 모브2 1-2.zip"]);
        let mob_title = "여성향 게임 세계는 모브에게 가혹한 세계입니다 2기";
        assert_eq!(ranked(std::slice::from_ref(&mob), mob_title, 1.0, &[12.0], Some(2)), vec![(1.0, "여성향 모브2 1-2.zip0.10MB".to_string())]);
        assert_eq!(ranked(std::slice::from_ref(&mob), mob_title, 7.0, &[12.0], Some(2)), vec![(7.0, "여성향 모브2 3-12.Zip0.10MB".to_string())]);
        assert!(ranked(std::slice::from_ref(&mob), mob_title, 13.0, &[12.0], Some(2)).is_empty(), "no file has episode 13");
        // Season 3 numbered on from season 2: episode 1 is the 25th.
        let her = tistory_series_post("너를 너무너무너무너무 좋아하는100명의 그녀 3기 자막", &["100 그녀3 25-36.zip"]);
        assert_eq!(ranked(&[her], "너를 너무너무너무너무 좋아하는 100명의 그녀 3기", 1.0, &[12.0, 24.0], Some(3))[0].0, 25.0);
        let kamui = tistory_series_post("뒤에 있는 카무이 씨 자막", &["카무이씨 1-12.Zip"]);
        assert_eq!(ranked(&[kamui], "뒤에 있는 카무이 씨", 4.0, &[], None)[0].0, 4.0);
    }

    #[test]
    fn movie_post_with_or_without_its_mark() {
        let conan = tistory_series_post("명탐정 코난- 척안의 잔상 자막", &["척안의 잔상.Zip"]);
        for title in ["명탐정 코난: 척안의 잔상", "극장판 명탐정 코난: 척안의 잔상"] {
            assert_eq!(ranked(std::slice::from_ref(&conan), title, 1.0, &[], None).len(), 1, "{title}");
        }
        let marked = tistory_series_post("극장판 명탐정 코난 척안의 잔상 자막", &["척안의 잔상.Zip"]);
        assert_eq!(ranked(&[marked], "명탐정 코난: 척안의 잔상", 1.0, &[], None).len(), 0, "a movie's post is no TV episode's");
    }

    #[test]
    fn tistory_opens_numbered_posts_then_the_series_post() {
        let post = |title: &str, url: &str| Post { title: title.into(), url: url.into(), html: String::new(), page_title: String::new(), log_no: String::new() };
        let listed = vec![
            post("여성향 게임 세계는 모브에게 가혹한 세계입니다 2기 자막", "/117"),
            post("여성향 게임 세계는 모브에게 가혹한 세계입니다 2기 5화", "/90"),
            post("여성향 게임 세계는 모브에게 가혹한 세계입니다 자막", "/20"),
            post("뒤에 있는 카무이 씨 자막", "/122"),
        ];
        let urls = |v: Vec<Post>| v.into_iter().map(|p| p.url).collect::<Vec<_>>();
        let subj = "여성향 게임 세계는 모브에게 가혹한 세계입니다 2기";
        // The 5th episode's own post first, then season 2's series post; season 1's post and another work's are not opened.
        assert_eq!(urls(tistory_likely_posts(listed.clone(), subj, subj, 5.0, 2, &[12.0])), vec!["/90", "/117"]);
        assert_eq!(urls(tistory_likely_posts(listed.clone(), subj, subj, 6.0, 2, &[12.0])), vec!["/117"]);
        let movie = vec![post("명탐정 코난- 척안의 잔상 자막", "/38"), post("극장판 후토탐정: 가면라이더 스컬의 초상 자막", "/94")];
        assert_eq!(urls(tistory_likely_posts(movie, "극장판 명탐정 코난: 척안의 잔상", "극장판 명탐정 코난: 척안의 잔상", 1.0, 1, &[])), vec!["/38"]);
    }

    #[test]
    fn linked_post_title_keeps_its_own_dash() {
        assert_eq!(linked_page_title("명탐정 코난- 척안의 잔상 자막"), "명탐정 코난- 척안의 잔상 자막");
        assert_eq!(linked_page_title("Re:제로부터 시작하는 이세계 생활 3기 5화"), "Re:제로부터 시작하는 이세계 생활 3기 5화");
        assert_eq!(linked_page_title("작품 3화 - 자막 블로그"), "작품 3화");
        assert_eq!(linked_page_title("작품 3화 | 자막 블로그"), "작품 3화");
        assert_eq!(linked_page_title("작품 3화 :: 자막 블로그"), "작품 3화");
        assert_eq!(linked_page_title("작품 3화 : 자막 블로그"), "작품 3화");
    }

    #[test]
    fn tistory_search_result_title_without_its_summary() {
        let html = r#"<a href="/38" class="link-article" data-tiara-name="명탐정 코난- 척안의 잔상 자막"><strong class="title">명탐정 코난- 척안의 잔상 자막</strong><p class="summary">1.수정 마음대로 하셔도 됩니다2.수정하신분 본인 출처</p></a>
            <a href="/5">작품 12화 자막 1.수정 마음대로 하셔도 됩니다</a>"#;
        let doc = Html::parse_fragment(html);
        let sel = Selector::parse("a").unwrap();
        let titles: Vec<String> = doc.select(&sel).map(|a| tistory_search_title(&a)).collect();
        assert_eq!(titles, vec!["명탐정 코난- 척안의 잔상 자막", "작품 12화"]);
    }

    #[test]
    fn naver_attached_files_literal_is_unescaped() {
        let body = r#"[{\"encodedAttachFileName\": \"[SubsPlease] Romelia Senki - 11 (1080p).ass\",\"encodedAttachFileUrl\": \"https:\/\/download.blog.naver.com\/open\/x\/a.ass\"},{\"encodedAttachFileName\": \"고 it\\\'s.zip\"}]"#;
        let files: Vec<Value> = serde_json::from_str(&js_single_quoted(body).replace("\\'", "")).unwrap();
        assert_eq!(s(files[0].get("encodedAttachFileName")), "[SubsPlease] Romelia Senki - 11 (1080p).ass");
        assert_eq!(s(files[0].get("encodedAttachFileUrl")), "https://download.blog.naver.com/open/x/a.ass");
        assert_eq!(s(files[1].get("encodedAttachFileName")), "고 its.zip");
    }

    #[test]
    fn naver_linked_post_titled_as_the_work_is_ranked() {
        let subj = "세계 최강의 마녀, 시작했습니다";
        assert_eq!(linked_post_title(subj, subj), subj);
        assert_eq!(linked_post_title(subj, "10화 자막"), format!("{subj} 10화"));
        let post = Post {
            url: "https://blog.naver.com/PostView.naver?blogId=b&logNo=1".into(),
            title: linked_post_title(subj, subj),
            page_title: subj.into(),
            html: r#"<a href="https://download.blog.naver.com/open/x/Majo%20-%2010.zip">Sekai Saikyou no Majo, Hajimemashita - 10.zip</a><a href="https://download.blog.naver.com/open/y/sekamajo%2001~10.zip">sekamajo 01~10.zip</a>"#.into(),
            log_no: "1".into(),
        };
        for ep in [1.0, 10.0] {
            let found = rank_community_posts(std::slice::from_ref(&post), subj, ep, "Sekai Saikyou no Majo, Hajimemashita", &[], Some(1));
            assert!(!found.is_empty(), "ep{ep}");
        }
    }

    #[test]
    fn aniall_clean_title_strips_release_tags() {
        let t1 = aniall_clean_title("[Moozzi2] 카구야 님은 고백받고 싶어 -천재들의 연애 두뇌전-의 TV 애니메이션 제3기 부제 [ x265-10Bit Ver. ] - TV + SP_자막");
        assert!(t1.contains("카구야 님은 고백받고 싶어"), "t1={t1}");
        assert!(community_seasons(&t1).contains(&3), "t1={t1}");

        let t2 = aniall_clean_title("4월은 너의 거짓말 S01 1080p BluRay Remux MULTi FLAC 2.0 AVC-Fuchs_자막");
        assert_eq!(t2, "4월은 너의 거짓말 1기");
        assert!(community_score(&community_title("4월은 너의 거짓말"), &community_post_title(&t2)) >= 0.6);

        let t3 = aniall_clean_title("[LP-Raws] 원룸 S01 S02 S03[Ma10p_1080p]_자막");
        let seasons = community_seasons(&t3);
        assert!(seasons.contains(&1) && seasons.contains(&2) && seasons.contains(&3), "t3={t3} seasons={seasons:?}");

        let t4 = aniall_clean_title("[ReinForce] 츠구모모 (BDRip 1920x1080 x264 FLAC)_자막");
        assert_eq!(t4, "츠구모모");

        let t5 = aniall_clean_title("공각기동대 SAC 2045 S02 1080p NF WEB-DL DDP5.1 Atmos x264-tG1R0_자막");
        assert_eq!(t5, "공각기동대 SAC 2045 2기");
        assert!(community_seasons(&t5).contains(&2));
    }

    #[test]
    fn aniall_search_html_filters_torrents_and_mt() {
        let html = r#"
            <div id="content_part_wrap_list" class="searchlist">
              <ol>
                <li><a href="/5655">[Moozzi2] 카구야 님은 고백받고 싶어 제3기_Torrent</a></li>
                <li><a href="/5641">투 비 히어로 X S01 1080p BluRay Remux-Sylvar_구글번역기자막</a></li>
                <li><a href="/5642">투 비 히어로 X S01 기계번역 자막</a></li>
                <li><a href="/5589">[Moozzi2] 카구야 님은 고백받고 싶어 - TV + SP_자막</a></li>
                <li><a href="/4709">[ReinForce] 카구야 님은 고백받고 싶어 (BDRip 1920x1080 x264 FLAC)_자막</a></li>
              </ol>
            </div>
            <div class="sidebar">
              <a href="/9999">사이드바 최근글_자막</a>
            </div>
        "#;
        let posts = aniall_parse_search_html(html, ANIALL_ORIGIN);
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].url, "https://aniall.tistory.com/5589");
        assert_eq!(posts[0].title, "카구야 님은 고백받고 싶어");
        assert_eq!(posts[1].url, "https://aniall.tistory.com/4709");
        assert_eq!(posts[1].title, "카구야 님은 고백받고 싶어");
    }

    #[test]
    fn aniall_search_entries_filter_torrent_category_and_parse_paging() {
        let html = r#"
            <div id="content_part_wrap_list" class="searchlist">
              <ol>
                <li><a href="/2093">[Ohys-Raws] 나의 히어로 아카데미아 5 (NTV 1280x720 x264 AAC)</a></li>
                <li><a href="/2092">[Ohys-Raws] 나의 히어로 아카데미아 5 (NTV 1280x720 x264 AAC)</a></li>
                <li><a href="/1985">[Ohys-Raws] 나의 히어로 아카데미아 (TBS 1280x720 x264 AAC)</a></li>
                <li><a href="/1984">[Ohys-Raws] 나의 히어로 아카데미아 (TBS 1280x720 x264 AAC)</a></li>
              </ol>
            </div>
            <div class="entry">
              <div class="titlewrap">
                <h2><a href="/2093">[Ohys-Raws] 나의 히어로 아카데미아 5 (NTV 1280x720 x264 AAC)</a></h2>
                <span class="category"><a href="/category/%ED%86%A0%EB%A0%8C%ED%8A%B8%20%EC%9E%90%EB%A3%8C%EC%8B%A4">토렌트 자료실</a></span>
              </div>
              <figure class="fileblock"><a href="https://blog.kakaocdn.net/dna/a/b/c/mha5.torrent">mha5.torrent</a></figure>
            </div>
            <div class="entry">
              <div class="titlewrap">
                <h2><a href="/2092">[Ohys-Raws] 나의 히어로 아카데미아 5 (NTV 1280x720 x264 AAC)</a></h2>
                <span class="category"><a href="/category/%EC%9E%90%EB%A7%89%EC%9E%90%EB%A3%8C%EC%8B%A4">자막자료실</a></span>
              </div>
              <figure class="fileblock"><a href="https://blog.kakaocdn.net/dna/a/b/c/mha5.zip">mha5.zip</a></figure>
            </div>
            <div class="entry">
              <div class="titlewrap">
                <h2><a href="/1985">[Ohys-Raws] 나의 히어로 아카데미아 (TBS 1280x720 x264 AAC)</a></h2>
                <span class="category"><a href="/category/%ED%86%A0%EB%A0%8C%ED%8A%B8%20%EC%9E%90%EB%A3%8C%EC%8B%A4">토렌트 자료실</a></span>
              </div>
              <figure class="fileblock"><a href="https://blog.kakaocdn.net/dna/a/b/c/mha1.torrent">mha1.torrent</a></figure>
            </div>
            <div class="entry">
              <div class="titlewrap">
                <h2><a href="/1984">[Ohys-Raws] 나의 히어로 아카데미아 (TBS 1280x720 x264 AAC)</a></h2>
                <span class="category"><a href="/category/%EC%9E%90%EB%A7%89%EC%9E%90%EB%A3%8C%EC%8B%A4">자막자료실</a></span>
              </div>
              <figure class="fileblock"><a href="https://blog.kakaocdn.net/dna/a/b/c/mha1.zip">mha1.zip</a></figure>
            </div>
            <div class="paging">
              <span class="numbox">
                <a href="/search/test?page=1" class="num"><span class="selected">1</span></a>
                <a href="/search/test?page=2" class="num"><span>2</span></a>
              </span>
            </div>
        "#;
        assert_eq!(aniall_search_max_page(html), 2);
        let mut posts = aniall_parse_search_html(html, ANIALL_ORIGIN);
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].url, "https://aniall.tistory.com/2092");
        assert_eq!(posts[1].url, "https://aniall.tistory.com/1984");
        assert!(aniall_has_embedded_link(&posts[1].html));

        for p in &mut posts {
            p.title = aniall_normalize_trailing_season(&p.title, "나의 히어로 아카데미아");
        }
        assert_eq!(posts[0].title, "나의 히어로 아카데미아 5기");
        assert_eq!(posts[1].title, "나의 히어로 아카데미아");

        // Season 1 ep 1 and ep 5 both pick /1984, not /2092 (Season 5)
        let s1_ep1 = rank_community_posts(&posts, "나의 히어로 아카데미아 1기", 1.0, "Boku no Hero Academia", &[], None);
        assert_eq!(s1_ep1.len(), 1);
        assert_eq!(s1_ep1[0].post.url, "https://aniall.tistory.com/1984");

        let s1_ep5 = rank_community_posts(&posts, "나의 히어로 아카데미아 1기", 5.0, "Boku no Hero Academia", &[], None);
        assert_eq!(s1_ep5.len(), 1);
        assert_eq!(s1_ep5[0].post.url, "https://aniall.tistory.com/1984");

        // Season 5 picks /2092
        let s5_ep1 = rank_community_posts(&posts, "나의 히어로 아카데미아 5기", 1.0, "Boku no Hero Academia 5", &[], None);
        assert_eq!(s5_ep1.len(), 1);
        assert_eq!(s5_ep1[0].post.url, "https://aniall.tistory.com/2092");

        // Titles legitimately ending in a digit (e.g. 페르소나 5) are preserved
        assert_eq!(aniall_normalize_trailing_season("페르소나 5", "페르소나 5"), "페르소나 5");
    }

    #[test]
    fn kakaocdn_cache_key_ignores_signature() {
        let a = "https://blog.kakaocdn.net/dna/cwZcBT/dJMcacMuVFs/AAA/test.zip?credential=abc&expires=100&signature=SIG1&attach=1";
        let b = "https://blog.kakaocdn.net/dna/cwZcBT/dJMcacMuVFs/AAA/test.zip?credential=xyz&expires=200&signature=SIG2&attach=1";
        assert_eq!(cache_key_url(a), cache_key_url(b));
        assert_eq!(url_hash(&cache_key_url(a)), url_hash(&cache_key_url(b)));
        let other = "https://example.com/sub.zip?id=1";
        assert_eq!(cache_key_url(other), other);
    }

    #[test]
    fn community_archive_handles_7z_magic() {
        let dir = std::env::temp_dir().join(format!("lilac-7z-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let bad_7z = b"7z\xBC\xAF\x27\x1Cnot-a-valid-archive";
        assert!(is_archive_bytes(bad_7z));
        // 7z magic enters sevenz extractor rather than returning Ok(None) like non-archives
        assert!(super::super::extract_community_archive(bad_7z, &dir).is_err());
        let bad_rar = b"Rar!\x1A\x07\x01\x00not-a-valid-rar";
        assert!(is_archive_bytes(bad_rar));
        assert!(super::super::extract_community_archive(bad_rar, &dir).is_err());
        assert!(super::super::extract_community_archive(b"plain text", &dir).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn erulabo_support_search_and_links() {
        assert_eq!(anissia_maker_support("https://erulabo.com/859"), "ok");
        assert_eq!(anissia_maker_support("https://www.erulabo.com/909"), "ok");

        let search_html = r#"
            <a href="/922" class="post-list-item">
                <div class="post-list-title">전생 귀족, 감정 스킬로 성공하다 제3기 PV 자막</div>
            </a>
            <a href="/909" class="post-list-item">
                <div class="post-list-title">[完] <b class="highlighting">전생</b> 귀족, 감정 스킬로 성공하다 제3기 자막 (12)</div>
            </a>
            <a href="/859" class="post-list-item">
                <div class="post-list-title"><b class="highlighting">전생</b> 귀족, 감정 스킬로 성공하다 제3기 자막 (1)</div>
            </a>
            <ul class="pagination">
                <li><a class="page-link" href="https://erulabo.com/search?keyword=coll%3A%EC%A0%84%EC%83%9D&amp;page=2" rel="next">Next</a></li>
            </ul>
        "#;
        let (listed, has_next) = erulabo_parse_search_html(search_html, "https://erulabo.com", true);
        assert!(has_next);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].url, "https://erulabo.com/909");
        assert_eq!(listed[1].url, "https://erulabo.com/859");

        let likely = tistory_likely_posts(listed, "전생 귀족, 감정 스킬로 성공하다 3기", "전생 귀족, 감정 스킬로 성공하다 3기", 1.0, 3, &[]);
        assert_eq!(likely.len(), 1);
        assert_eq!(likely[0].url, "https://erulabo.com/859");

        let post_html = r#"
            <div role="button" class="post-collection">전생 귀족</div>
            <div id="post-body">
                <div class="og-link-wrap og-subtitle-card">
                    <button type="button" class="og-link og-link-button og-file-main" data-file-url="/file/6cd2c4cf-60b3-483b-bf8a-a08fc870ea87">
                        <span class="og-title">전생귀족3 (1)</span>
                    </button>
                    <button type="button" class="og-font-link" data-file-url="/file/bb7ecd2f-05c1-49a6-886d-cdd9e57e427d">
                        <span>폰트 다운로드</span>
                    </button>
                </div>
            </div>
        "#;
        assert_eq!(erulabo_collection(post_html).as_deref(), Some("전생 귀족"));
        let post = Post {
            url: "https://erulabo.com/859".into(),
            title: "전생 귀족, 감정 스킬로 성공하다 제3기 자막 (1)".into(),
            html: post_html.into(),
            page_title: "전생 귀족, 감정 스킬로 성공하다 제3기 자막 (1)".into(),
            log_no: String::new(),
        };
        let ranked = rank_community_posts(&[post], "전생 귀족, 감정 스킬로 성공하다 3기", 1.0, "Tensei Kizoku 3", &[], Some(3));
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].links, vec!["https://erulabo.com/file/6cd2c4cf-60b3-483b-bf8a-a08fc870ea87"]);
        assert!(is_erulabo_file_url(&ranked[0].links[0]));
    }

    #[test]
    fn q4_anissia_fixes_drive_nickname_and_bundles() {
        // 1. Google Drive folders are supported in anissia_maker_support (수퍼소닉EX).
        assert_eq!(anissia_maker_support("https://drive.google.com/drive/folders/1p25lnE0v1SOXkwjMlJi5Iohp4ndKTxQI"), "ok");

        // 2. anissia_nickname preserves numbers inside title (U-17, 4기) and ignores delay notices.
        let subject = "신 테니스의 왕자 U-17 WORLD CUP 결승 멤버 결정전";
        assert_eq!(
            anissia_nickname("신 테니스의 왕자 U-17 월드컵 결승멤버결정전 (4기) 13화 -끝-", subject),
            "신 테니스의 왕자 U-17 월드컵 결승멤버결정전 (4기)"
        );
        assert_eq!(anissia_nickname("[지연] 지금 상황", "FX 전사 쿠루미"), "");

        // 3. Final/cumulative bundle archives on a later episode post match earlier episodes (레메제라, kanna, 얀제로),
        // while single-episode unnamed links on a final post stay rejected.
        let naver_final = Post {
            url: "https://blog.naver.com/PostView.naver?blogId=losttiger&logNo=224525920866".into(),
            title: "[자막] 안녕하세요. 반한 사람에게 사랑의 묘약을 의뢰받은 마녀입니다. (제12화) _완결".into(),
            page_title: String::new(),
            html: r#"<a href="https://download.blog.naver.com/open/a">[SubsPlease] Doumo - 12 (1080p).ass</a><a href="https://download.blog.naver.com/open/b">どうも、好きな人に惚れ薬を依頼された魔女です。.zip</a>"#.into(),
            log_no: "224525920866".into(),
        };
        let ep1 = community_links(&naver_final, 1.0, &[], false, Some(1)).expect("ep 1 bundle zip");
        assert_eq!(ep1.0, vec!["https://download.blog.naver.com/open/b"]);
        assert!(ep1.3 && ep1.4);

        let yarnzero = Post {
            url: "https://yarnzero.tistory.com/112".into(),
            title: "어떤 암부의 소녀공서 11화 자막 END".into(),
            page_title: String::new(),
            html: r#"<a href="https://blog.kakaocdn.net/a">어떤 암부의 소녀공서 11화 [이전 화 포함].zip 4.39MB</a><a href="https://blog.kakaocdn.net/b">어떤 암부의 소녀공서 11화.zip 4.11MB</a>"#.into(),
            log_no: String::new(),
        };
        let ep3 = community_links(&yarnzero, 3.0, &[], false, Some(1)).expect("ep 3 cumulative zip");
        assert_eq!(ep3.0, vec!["https://blog.kakaocdn.net/a"]);

        let kanna = Post {
            url: "https://kannasub.tistory.com/entry/test".into(),
            title: "빌려준 마력은 리볼빙으로 강제징수 12화 자막 (終)".into(),
            page_title: String::new(),
            html: r#"<a href="https://blog.kakaocdn.net/all">빌려준 마력은 리볼빙으로 강제징수 1~12화(終)(ASS).zip 0.12MB</a><a href="https://blog.kakaocdn.net/one">빌려준 마력은 리볼빙으로 강제징수 12화(終).zip 0.02MB</a>"#.into(),
            log_no: String::new(),
        };
        let ep2 = community_links(&kanna, 2.0, &[], false, Some(1)).expect("ep 2 named range zip");
        assert_eq!(ep2.0, vec!["https://blog.kakaocdn.net/all"]);

        // Unnamed non-archive link on a 12화(끝) post must still be rejected for ep 1.
        let single_drive = Post {
            url: "https://example.blogspot.com/12.html".into(),
            title: "주술회전 사멸회유 전편 12화(끝) 자막".into(),
            page_title: String::new(),
            html: r#"<a href="https://drive.google.com/file/d/abc123/view">다운로드</a>"#.into(),
            log_no: String::new(),
        };
        assert!(community_links(&single_drive, 1.0, &[], false, Some(1)).is_none());
    }

    #[test]
    fn q3_anissia_fixes_spaced_season_clean_query_and_category() {
        // 1. Spaced trailing season digit ("해골기사님은 지금 이세계 모험 중 2") matches Season 2 without breaking "페르소나 5".
        assert!(post_matches_season("[完] 해골기사님은 지금 이세계 모험 중 2", 2, "해골기사님은 지금 이세계 모험 중"));
        assert!(!post_matches_season("페르소나 5", 5, "페르소나 5"));

        // 2. Clean search variants strip angle brackets and ~subtitle~ for Tistory search.
        let v1 = clean_search_variants("<널 사랑할 생각은 없어>라던 차기 공작님이 어째선지 제게 푹 빠졌어요");
        assert!(v1.iter().any(|s| s == "널 사랑할 생각은 없어 라던 차기 공작님이 어째선지 제게 푹 빠졌어요"));
        let v2 = clean_search_variants("열받은 영애는 복수를 다짐했습니다 ~마도서의 힘으로 조국을 부숴버릴게요~");
        assert!(v2.iter().any(|s| s == "열받은 영애는 복수를 다짐했습니다"));

        // 3. Tistory post's own leaf category extraction from .another_category h4.
        let html = r#"<div class="another_category"><h4>'<a href="/category/오와리">오와리</a> &gt; <a href="/category/%EC%98%A4%EC%99%80%EB%A6%AC/sub">서브</a>' 카테고리의 다른 글</h4></div>"#;
        assert_eq!(
            tistory_post_category(html, "https://sumomomo.tistory.com").as_deref(),
            Some("https://sumomomo.tistory.com/category/%EC%98%A4%EC%99%80%EB%A6%AC/sub")
        );
    }

    #[test]
    fn q12_anissia_fixes_seasons_arcs_linked_and_cryptic_posts() {
        // 1. Trailing single season digit on whole-season posts ("옆집 천사님 2", "비극의 원흉... 2 자막")
        //    must match Season 2 for all episodes (not be stripped as Episode 2).
        let csora_post = Post {
            url: "https://csora556.blogspot.com/2026/04/2.html".into(),
            title: "옆집 천사님 2".into(),
            page_title: String::new(),
            html: r#"<a href="https://drive.google.com/file/d/abc/view">1 ~ 12화</a>"#.into(),
            log_no: String::new(),
        };
        let r_csora = rank_community_posts(&[csora_post], "옆집 천사님 때문에 어느샌가 인간적으로 타락한 사연 2기", 1.0, "Otonari no Tenshi-sama 2", &[], Some(2));
        assert_eq!(r_csora.len(), 1);
        assert_eq!(r_csora[0].links, vec!["https://drive.google.com/file/d/abc/view"]);

        let kiriu_post = Post {
            url: "https://kiriu.tistory.com/307".into(),
            title: "비극의 원흉이 되는 최강악역 최종보스 여왕은 국민을 위해 헌신합니다 2 자막".into(),
            page_title: String::new(),
            html: r#"<a href="https://blog.kakaocdn.net/a/LasTame.zip">LasTame S2.zip 0.17MB</a><a href="https://blog.kakaocdn.net/b/font.zip">LasTame S2 font.zip 4.45MB</a>"#.into(),
            log_no: String::new(),
        };
        let likely_kiriu = tistory_likely_posts(vec![kiriu_post.clone()], "비극의 원흉이 되는 최강악역 최종보스 여왕은 국민을 위해 헌신합니다 Season 2", "비극의 원흉이 되는 최강악역 최종보스 여왕은 국민을 위해 헌신합니다 Season 2", 5.0, 2, &[]);
        assert_eq!(likely_kiriu.len(), 1);
        let r_kiriu = rank_community_posts(&[kiriu_post], "비극의 원흉이 되는 최강악역 최종보스 여왕은 국민을 위해 헌신합니다 Season 2", 5.0, "LasTame Season 2", &[], Some(2));
        assert_eq!(r_kiriu.len(), 1);

        // 2. Spaced trailing season digit on both subject and post ("이세계 유유자적 농가 2" -> "[完] 이세계 유유자적 농가 2 자막 (12)").
        let erulabo_post = Post {
            url: "https://erulabo.com/771".into(),
            title: "[完] 이세계 유유자적 농가 2 자막 (12)".into(),
            page_title: String::new(),
            html: r#"<div id="post-body"><button data-file-url="/file/test-id"><span class="og-title">농가2 (12)</span></button></div>"#.into(),
            log_no: String::new(),
        };
        let likely_eru = tistory_likely_posts(vec![erulabo_post.clone()], "이세계 유유자적 농가 2", "이세계 유유자적 농가 2", 12.0, 2, &[]);
        assert_eq!(likely_eru.len(), 1);
        let r_eru = rank_community_posts(&[erulabo_post], "이세계 유유자적 농가 2", 12.0, "Isekai Nonbiri Nouka 2", &[], Some(2));
        assert_eq!(r_eru.len(), 1);

        // 3. Sequels with distinctive arc subtitle and no season number in blog posts (주술회전 3기 사멸회유, 실력지상주의 4th 2학년 1학기)
        //    match the arc posts without falsely matching Season 1.
        let jjk_s1 = Post {
            url: "https://kairan03.blogspot.com/s1.html".into(),
            title: "주술회전 1화 자막".into(),
            page_title: String::new(),
            html: r#"<a href="https://drive.google.com/file/d/s1/view">다운</a>"#.into(),
            log_no: String::new(),
        };
        let jjk_s3 = Post {
            url: "https://kairan03.blogspot.com/s3.html".into(),
            title: "주술회전 사멸회유 전편 1, 2화 자막".into(),
            page_title: String::new(),
            html: r#"<a href="https://drive.google.com/file/d/s3/view">다운</a>"#.into(),
            log_no: String::new(),
        };
        let r_jjk = rank_community_posts(&[jjk_s1, jjk_s3], "주술회전 3기 「사멸회유」", 1.0, "Jujutsu Kaisen 3rd Season", &[47.0], Some(3));
        assert_eq!(r_jjk.len(), 1);
        assert_eq!(r_jjk[0].post.url, "https://kairan03.blogspot.com/s3.html");

        let cote_s1 = Post {
            url: "https://kairan03.blogspot.com/cote1.html".into(),
            title: "어서오세요 실력지상주의 교실에 5화 자막".into(),
            page_title: String::new(),
            html: r#"<a href="https://drive.google.com/file/d/c1/view">다운</a>"#.into(),
            log_no: String::new(),
        };
        let cote_s4 = Post {
            url: "https://kairan03.blogspot.com/cote4.html".into(),
            title: "어서오세요 실력지상주의 교실에  2학년 1학기 5화 자막".into(),
            page_title: String::new(),
            html: r#"<a href="https://drive.google.com/file/d/c4/view">다운</a>"#.into(),
            log_no: String::new(),
        };
        let r_cote = rank_community_posts(&[cote_s1, cote_s4], "어서 오세요 실력지상주의 교실에 4th Season 2학년 1학기", 5.0, "Youkoso 4th Season", &[38.0], Some(4));
        assert_eq!(r_cote.len(), 1);
        assert_eq!(r_cote[0].post.url, "https://kairan03.blogspot.com/cote4.html");

        // 4. Whole-series bundle post ("메달리스트 전체 자막") matches Season 2 continuous episodes (ep 1 + 13 = 14).
        let medalist_all = Post {
            url: "https://felia.tistory.com/1024".into(),
            title: "메달리스트 전체 자막".into(),
            page_title: String::new(),
            html: r#"<a href="https://drive.google.com/file/d/m_tv/view">자막 다운로드</a>"#.into(),
            log_no: String::new(),
        };
        let likely_med = tistory_likely_posts(vec![medalist_all.clone()], "메달리스트 2기", "메달리스트 2기", 1.0, 2, &[13.0]);
        assert_eq!(likely_med.len(), 1);
        let r_med = rank_community_posts(&[medalist_all], "메달리스트 2기", 1.0, "Medalist 2nd Season", &[13.0], Some(2));
        assert_eq!(r_med.len(), 1);
        assert_eq!(r_med[0].episode, 14.0);

        // 5. Linked posts with localized aliases (isulbi, ehtelerosa, redblizzard) keep subject cleanly without extends_title rejection.
        let isulbi_title = linked_post_title("신의 물방울", "카미노 시즈쿠");
        assert_eq!(isulbi_title, "신의 물방울");
        let isulbi_post = Post {
            url: "https://isulbi.tistory.com/40".into(),
            title: isulbi_title,
            page_title: "카미노 시즈쿠".into(),
            html: r#"<a href="https://blog.kakaocdn.net/a/s.smi">Kami no Shizuku - 05SubsPlease.smi 0.05MB</a>"#.into(),
            log_no: String::new(),
        };
        let r_isulbi = rank_community_posts(&[isulbi_post], "신의 물방울", 5.0, "Kami no Shizuku", &[], None);
        assert_eq!(r_isulbi.len(), 1);

        assert_eq!(anissia_nickname("끝이 아닌 시작 2-12", "최강의 왕, 두 번째 인생에는 무엇을 하는가? Season2"), "끝이 아닌 시작");
        assert_eq!(linked_post_title("최강의 왕, 두 번째 인생에는 무엇을 하는가? Season2", "끝이 아닌 시작 2-12"), "최강의 왕, 두 번째 인생에는 무엇을 하는가? Season2 12화");
        assert_eq!(linked_post_title("골든 카무이 최종장", "골든 카무이 5기 13화 자막"), "골든 카무이 최종장 5기 13화");

        // 6. Cryptic episode-only titles (fuko.tistory.com/category/26/H200) and link-based offset inference (isulbi/21).
        assert_eq!(bare_trailing_episode("AI35"), Some(35.0));
        assert_eq!(bare_trailing_episode("34"), Some(34.0));
        assert_eq!(bare_trailing_episode("멤쵸33"), Some(33.0));
        assert_eq!(bare_trailing_episode("인공지능 25"), Some(25.0));
        assert_eq!(bare_trailing_episode("2026년 4분기 신작 애니 OTT 총정리"), None);
        assert_eq!(max_html_link_episode(r#"<a href="/a">[Gecko] Odekake Kozame 98.smi 0.00MB</a><a href="/b">[Kozame] Odekake Kozame 1-60.Zip 0.08MB</a>"#), Some(98.0));
    }
}
