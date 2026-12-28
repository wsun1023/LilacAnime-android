//! 사용자 지정 블로그: Korean subtitle blogs the user added (userData/subtitle-blogs.json), for makers Anissia does not
//! list. Searched for every work like an Anissia maker's blog (community::find_in_blog), after the built-in sources
//! (PLAN/BLOG_SUBTITLE_PLAN.md). Only blogs the finders can read are taken: Naver blogs, Tistory, Blogspot and Google
//! Drive folders, which also keeps a typed address from reaching this phone or the LAN.

use crate::ipc::sites::now_ms;
use crate::ipc::Answer;
use crate::server::App;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;

/// Each blog is searched for every episode looked up, so the list is kept short.
pub const MAX_BLOGS: usize = 10;
const FILE: &str = "subtitle-blogs.json";

/// Reads and writes of the list, one at a time.
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Blog {
    /// The blog's front page (a Google Drive folder's own address).
    pub url: String,
    pub name: String,
    #[serde(rename = "addedAt", default)]
    pub added_at: f64,
}

/// An address as typed, checked: the address to search now (a post stays a post) and the blog to keep (its front
/// page) with a name for it.
#[derive(Debug, PartialEq)]
pub struct Checked {
    pub search: String,
    pub blog: Blog,
}

fn file(app: &App) -> PathBuf {
    app.config.user_data.join(FILE)
}

/// The blog of an address someone typed or pasted ("blog.naver.com/id/123", "https://x.tistory.com/45", …).
pub fn check(input: &str) -> Result<Checked, String> {
    const UNSUPPORTED: &str = "네이버 블로그·티스토리·블로그스팟·에루라보·구글 드라이브 폴더 주소만 넣을 수 있어요.";
    let text = input.trim();
    if text.is_empty() {
        return Err("블로그 주소를 넣어 주세요.".into());
    }
    let text = if text.contains("://") { text.to_string() } else { format!("https://{text}") };
    let url = url::Url::parse(&text).map_err(|_| "블로그 주소가 올바르지 않아요.".to_string())?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return Err(UNSUPPORTED.into());
    }
    let host = url.host_str().unwrap_or("").trim_end_matches('.').to_ascii_lowercase();
    let search = url.to_string();
    let label = |host: &str, suffix: &str| host.strip_suffix(suffix).unwrap_or(host).trim_start_matches("www.").to_string();
    let blog = if host == "blog.naver.com" || host == "m.blog.naver.com" {
        let (id, _) = super::community::naver_blog_ref(&search).ok_or(UNSUPPORTED)?;
        Blog { url: format!("https://blog.naver.com/{id}"), name: id, added_at: 0.0 }
    } else if host.ends_with(".tistory.com") && host != "www.tistory.com" {
        Blog { url: format!("https://{host}/"), name: label(&host, ".tistory.com"), added_at: 0.0 }
    } else if host.ends_with(".blogspot.com") {
        Blog { url: format!("https://{host}/"), name: label(&host, ".blogspot.com"), added_at: 0.0 }
    } else if super::community::is_erulabo_host(&host) {
        Blog { url: "https://erulabo.com/".into(), name: "에루라보".into(), added_at: 0.0 }
    } else if super::community::drive_folder_id(&search).is_some() {
        Blog { url: search.clone(), name: "구글 드라이브".into(), added_at: 0.0 }
    } else {
        return Err(UNSUPPORTED.into());
    };
    Ok(Checked { search, blog })
}

/// The saved blogs, oldest first.
pub fn list(app: &App) -> Vec<Blog> {
    let _turn = LOCK.lock();
    read(app)
}

fn read(app: &App) -> Vec<Blog> {
    std::fs::read(file(app)).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or_default()
}

fn write(app: &App, blogs: &[Blog]) -> Result<(), String> {
    let target = file(app);
    let text = serde_json::to_vec_pretty(blogs).map_err(|e| e.to_string())?;
    crate::files::write_atomic(&target, text).map_err(|e| format!("블로그 목록을 저장하지 못했어요: {e}"))
}

fn answer(blogs: &[Blog]) -> Answer {
    Ok(json!({ "blogs": blogs, "max": MAX_BLOGS }))
}

/// subtitle-blogs:list
pub fn list_ipc(app: &App) -> Answer {
    answer(&list(app))
}

/// subtitle-blogs:add(address, name?): the blog kept (a name given replaces the one taken from the address; a blog
/// already there only gets the new name), with the address to search now.
pub fn add(app: &App, input: &str, name: &str) -> Answer {
    let checked = check(input)?;
    let _turn = LOCK.lock();
    let mut blogs = read(app);
    let name = name.trim();
    let mut blog = checked.blog;
    if let Some(known) = blogs.iter_mut().find(|b| b.url == blog.url) {
        if !name.is_empty() {
            known.name = name.to_string();
        }
        blog = known.clone();
    } else {
        if blogs.len() >= MAX_BLOGS {
            return Err(format!("블로그는 {MAX_BLOGS}개까지 넣을 수 있어요. 안 쓰는 블로그를 지운 뒤 넣어 주세요."));
        }
        if !name.is_empty() {
            blog.name = name.to_string();
        }
        blog.added_at = now_ms();
        blogs.push(blog.clone());
    }
    write(app, &blogs)?;
    let mut out = answer(&blogs)?;
    out["blog"] = json!(blog);
    out["search"] = json!(checked.search);
    Ok(out)
}

/// subtitle-blogs:update(front page address, new address, name): one blog renamed or moved to another address, in
/// its place in the list. An empty name keeps the name it has, unless the address goes to another blog (then the new
/// blog's own name).
pub fn update(app: &App, url: &str, input: &str, name: &str) -> Answer {
    let checked = check(if input.trim().is_empty() { url } else { input })?;
    let _turn = LOCK.lock();
    let mut blogs = read(app);
    let Some(at) = blogs.iter().position(|b| b.url == url) else { return Err("고칠 블로그를 목록에서 찾지 못했어요.".into()) };
    let moved = checked.blog.url != url;
    if moved && blogs.iter().any(|b| b.url == checked.blog.url) {
        return Err("이미 넣어 둔 블로그예요.".into());
    }
    let name = name.trim();
    let blog = &mut blogs[at];
    blog.name = if !name.is_empty() { name.to_string() } else if moved { checked.blog.name } else { blog.name.clone() };
    blog.url = checked.blog.url;
    let blog = blog.clone();
    write(app, &blogs)?;
    let mut out = answer(&blogs)?;
    out["blog"] = json!(blog);
    Ok(out)
}

/// subtitle-blogs:remove(front page address)
pub fn remove(app: &App, url: &str) -> Answer {
    let _turn = LOCK.lock();
    let mut blogs = read(app);
    blogs.retain(|b| b.url != url);
    write(app, &blogs)?;
    answer(&blogs)
}

/// The blogs one search looks at: the address asked for (checked, named as saved when it is), else every saved one.
pub fn to_search(app: &App, asked: Option<&Value>) -> Result<Vec<Blog>, String> {
    match asked.and_then(Value::as_str).map(str::trim).filter(|a| !a.is_empty()) {
        Some(address) => {
            let checked = check(address)?;
            let name = list(app).into_iter().find(|b| b.url == checked.blog.url).map(|b| b.name).unwrap_or(checked.blog.name);
            Ok(vec![Blog { url: checked.search, name, added_at: 0.0 }])
        }
        None => Ok(list(app)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(input: &str) -> (String, String, String) {
        let c = check(input).unwrap();
        (c.search, c.blog.url, c.blog.name)
    }

    #[test]
    fn naver_addresses_are_one_blog() {
        for input in [
            "https://blog.naver.com/subber01",
            "blog.naver.com/subber01/223456789012",
            "https://m.blog.naver.com/subber01/223456789012",
            "https://blog.naver.com/PostView.naver?blogId=subber01&logNo=223456789012",
            "  https://m.blog.naver.com/PostView.naver?blogId=subber01&logNo=1  ",
        ] {
            let (_, url, name) = kept(input);
            assert_eq!(url, "https://blog.naver.com/subber01", "{input}");
            assert_eq!(name, "subber01");
        }
        // A post is searched as the post (this episode's page), the blog kept as its front page.
        assert_eq!(kept("blog.naver.com/subber01/223456789012").0, "https://blog.naver.com/subber01/223456789012");
    }

    #[test]
    fn tistory_and_blogspot() {
        assert_eq!(kept("https://anisub.tistory.com/123"), ("https://anisub.tistory.com/123".into(), "https://anisub.tistory.com/".into(), "anisub".into()));
        assert_eq!(kept("ANISUB.Tistory.com").1, "https://anisub.tistory.com/");
        assert_eq!(kept("https://fansub-ko.blogspot.com/2026/01/post.html").1, "https://fansub-ko.blogspot.com/");
        assert_eq!(kept("http://fansub-ko.blogspot.com").2, "fansub-ko");
    }

    #[test]
    fn erulabo_address_is_accepted() {
        assert_eq!(
            kept("https://erulabo.com/859"),
            ("https://erulabo.com/859".into(), "https://erulabo.com/".into(), "에루라보".into())
        );
        assert_eq!(kept("erulabo.com").1, "https://erulabo.com/");
    }

    #[test]
    fn drive_folder_is_kept_as_is() {
        let (search, url, name) = kept("https://drive.google.com/drive/folders/1AbCdEfGhIjK");
        assert_eq!(search, url);
        assert_eq!(name, "구글 드라이브");
    }

    #[test]
    fn list_add_rename_remove() {
        let dir = std::env::temp_dir().join(format!("lilac_blogs_test_{}", now_ms() as u64));
        std::fs::create_dir_all(&dir).unwrap();
        let app = App::test_app(38917, dir.clone());
        assert!(list(&app).is_empty());

        let added = add(&app, "m.blog.naver.com/subber01/223456789012", "").unwrap();
        assert_eq!(added["search"], "https://m.blog.naver.com/subber01/223456789012");
        assert_eq!(added["blog"]["url"], "https://blog.naver.com/subber01");
        // The same blog again: kept once, renamed.
        add(&app, "https://blog.naver.com/subber01", "서버01").unwrap();
        let saved = list(&app);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].name, "서버01");
        // A search of one of its posts is named as saved.
        let asked = to_search(&app, Some(&json!("blog.naver.com/subber01/1"))).unwrap();
        assert_eq!((asked[0].url.as_str(), asked[0].name.as_str()), ("https://blog.naver.com/subber01/1", "서버01"));

        for n in 1..MAX_BLOGS {
            add(&app, &format!("blog{n}.tistory.com"), "").unwrap();
        }
        assert!(add(&app, "one-more.tistory.com", "").is_err());
        assert_eq!(to_search(&app, None).unwrap().len(), MAX_BLOGS);

        // Renamed in place; moved to another blog; refused onto one already listed or a bad address.
        let renamed = update(&app, "https://blog1.tistory.com/", "", "첫째").unwrap();
        assert_eq!((renamed["blog"]["url"].as_str(), renamed["blog"]["name"].as_str()), (Some("https://blog1.tistory.com/"), Some("첫째")));
        let moved = update(&app, "https://blog1.tistory.com/", "https://m.blog.naver.com/moved01/77", "").unwrap();
        assert_eq!((moved["blog"]["url"].as_str(), moved["blog"]["name"].as_str()), (Some("https://blog.naver.com/moved01"), Some("moved01")));
        assert_eq!(list(&app)[1].url, "https://blog.naver.com/moved01", "kept in its place");
        assert!(update(&app, "https://blog.naver.com/moved01", "blog2.tistory.com", "").is_err());
        assert!(update(&app, "https://blog.naver.com/moved01", "https://example.com/", "").is_err());
        assert!(update(&app, "https://nowhere.tistory.com/", "", "x").is_err());

        remove(&app, "https://blog.naver.com/subber01").unwrap();
        assert_eq!(list(&app).len(), MAX_BLOGS - 1);
        assert!(list(&app).iter().all(|b| b.url != "https://blog.naver.com/subber01"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn other_places_are_refused() {
        for input in [
            "",
            "   ",
            "https://example.com/subs",
            "http://127.0.0.1:38917/__lilac_ipc",
            "http://192.168.0.1/",
            "https://localhost/",
            "file:///sdcard/sub.ass",
            "ftp://anisub.tistory.com/",
            "https://user:pw@anisub.tistory.com/",
            "https://anisub.tistory.com:8443/",
            "https://www.tistory.com/",
            "https://cafe.naver.com/anime",
            "https://blog.naver.com/",
            "https://tistory.com.evil.example/",
        ] {
            assert!(check(input).is_err(), "{input:?} should be refused");
        }
    }
}
