use super::*;
use crate::ext::testing::{self, put, site, Reply};
use std::time::Duration;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nxx";

const MANGA: &str = r#"class DefaultExtension extends MProvider {
  get c() { return new Client(); }
  async getDetail(url) { const r = await this.c.get(this.source.baseUrl + url); if (r.statusCode !== 200) throw new Error("없음"); return { name: "만화", imageUrl: "/cover.png", status: 1, chapters: [{ name: "2화", url: "/c/2" }, { name: "1화", url: "/c/1" }] }; }
  async getPageList(url) { return url === "/c/1" ? ["/p/1.png", "/p/2.png", "/p/3.png"] : ["/none.png"]; }
}"#;
const NOVEL: &str = r#"class DefaultExtension extends MProvider {
  async getDetail(url) { return { name: "소설", chapters: [{ name: "1화", url: "/n/1" }] }; }
  async getHtmlContent(name, url) { return `<h1>${name}</h1><script>x</script><p>First line.</p><img src="/p/1.png"><p>Second <b>line</b>.</p>`; }
}"#;

async fn ask(app: &Arc<App>, channel: &str, args: Value) -> Answer {
    call(app, channel, args.as_array().unwrap()).await.unwrap()
}

async fn status(app: &Arc<App>, address: &str) -> u16 {
    media_proxy::serve(app, &Default::default(), address.split_once('?').unwrap().1).await.status().as_u16()
}

async fn settled(app: &Arc<App>) -> Vec<Value> {
    for _ in 0..200 {
        let list = download::list(app);
        if list.iter().all(|i| i["status"] == "done" || i["status"] == "error") {
            return list;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("downloads did not end: {:?}", download::list(app));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manga_from_its_page_to_reading_offline() {
    let (app, _dir) = testing::app("read-manga");
    let open = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let up = open.clone();
    let site = site(&app, move |path, _| match path {
        _ if !up.load(std::sync::atomic::Ordering::Relaxed) => Reply::status(503),
        "/w/1" => Reply::html("x"),
        "/cover.png" | "/p/1.png" | "/p/2.png" | "/p/3.png" => Reply::bytes("image/png", PNG),
        _ => Reply::status(404),
    })
    .await;
    put(&app, "my:7", &site, "manga", MANGA);
    let work = json!({ "ext": "my:7", "url": "/w/1" });
    let about = ask(&app, "read:detail", json!([work])).await.unwrap();
    assert_eq!((about["title"].as_str(), about["media"].as_str(), about["favorite"].as_bool(), about["link"].as_str()), (Some("만화"), Some("manga"), Some(false), Some(format!("{site}/w/1").as_str())));
    assert_eq!(about["refreshing"], false);
    // Cached mode returns immediately from RAM without touching the network while fresh.
    open.store(false, std::sync::atomic::Ordering::Relaxed);
    let cached = ask(&app, "read:detail", json!([work, "cached"])).await.unwrap();
    assert_eq!((cached["title"].as_str(), cached["refreshing"].as_bool(), cached["stale"].is_null()), (Some("만화"), Some(false), true));
    open.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(status(&app, about["cover"].as_str().unwrap()).await, 200);
    let pages = ask(&app, "read:pages", json!([work, "/c/1"])).await.unwrap();
    assert_eq!((pages["pages"].as_array().unwrap().len(), pages["downloaded"].as_bool()), (3, Some(false)));

    let full = json!({ "ext": "my:7", "url": "/w/1", "title": "만화", "media": "manga", "coverUrl": about["coverUrl"] });
    ask(&app, "read:progress", json!([full, { "chapter": "/c/1", "name": "1화", "page": 1, "total": 3, "done": false }])).await.unwrap();
    ask(&app, "read:favorite", json!([full, true])).await.unwrap();
    assert_eq!(ask(&app, "read:library", json!([])).await.unwrap()[0]["lastProgress"]["page"], 1);

    ask(&app, "read:download-start", json!([full, [{ "url": "/c/1", "name": "1화" }, { "url": "/c/2", "name": "2화" }]])).await.unwrap();
    let list = settled(&app).await;
    assert_eq!((list[0]["status"].as_str(), list[0]["done"].as_i64(), list[0]["size"].as_i64()), (Some("done"), Some(3), Some(30)));
    assert_eq!(list[1]["status"], "error");

    // The site is gone: the work, its cover and the downloaded chapter are still there.
    open.store(false, std::sync::atomic::Ordering::Relaxed);
    let about = ask(&app, "read:detail", json!([work])).await.unwrap();
    assert!(about["stale"].is_string());
    assert_eq!((about["chapters"][1]["download"].as_str(), about["chapters"][1]["progress"]["page"].as_i64()), (Some("done"), Some(1)));
    assert_eq!(status(&app, about["cover"].as_str().unwrap()).await, 200);
    let pages = ask(&app, "read:pages", json!([work, "/c/1"])).await.unwrap();
    assert_eq!(pages["downloaded"], true);
    assert_eq!(status(&app, pages["pages"][2].as_str().unwrap()).await, 200);

    let dir = PathBuf::from(text(&list[0]["dir"]));
    assert!(dir.is_dir());
    let id = library::id_of("my:7", "/w/1");
    assert_eq!(ask(&app, "read:download-delete", json!([id, []])).await.unwrap(), json!([]));
    assert!(!dir.parent().unwrap().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_novel_chapter_is_cleaned_and_kept() {
    let (app, _dir) = testing::app("read-novel");
    let site = site(&app, |path, _| if path == "/p/1.png" { Reply::bytes("image/png", PNG) } else { Reply::status(404) }).await;
    put(&app, "my:8", &site, "novel", NOVEL);
    let work = json!({ "ext": "my:8", "url": "/w", "title": "소설", "media": "novel" });
    ask(&app, "read:detail", json!([work])).await.unwrap();
    let chapter = ask(&app, "read:chapter", json!([work, "/n/1", "1화"])).await.unwrap();
    let html = chapter["html"].as_str().unwrap().to_string();
    assert!(html.starts_with("<h1 data-pid=\"0\">1화</h1><p data-pid=\"1\">First line.</p><p class=\"novel-picture\"><img") && !html.contains("script") && !html.contains(&site), "{html}");
    let picture = html.split("src=\"").nth(1).unwrap().split('"').next().unwrap().to_string();
    assert_eq!(status(&app, &picture).await, 200);

    ask(&app, "read:download-start", json!([work, [{ "url": "/n/1", "name": "1화" }]])).await.unwrap();
    assert_eq!(settled(&app).await[0]["status"], "done");
    app.ipc.read.chapters.lock().clear();
    ext::testing::put(&app, "my:8", &site, "novel", "class DefaultExtension extends MProvider {}");
    let again = ask(&app, "read:chapter", json!([work, "/n/1", "1화"])).await.unwrap();
    assert_eq!((again["downloaded"].as_bool(), again["hash"].as_str()), (Some(true), chapter["hash"].as_str()));
    // Without an engine set up, the translation says so and leaves nothing behind.
    assert!(ask(&app, "read:translate-start", json!([work, "/n/1", "1화", {}])).await.is_err());
    assert_eq!(ask(&app, "read:translate-get", json!([work, "/n/1"])).await.unwrap(), Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_of_ones_own() {
    let (app, dir) = testing::app("read-local");
    let file = dir.0.join("picked").join("내 책.epub");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, epub::tests::sample(true)).unwrap();
    let work = import_file(&app, file.clone()).await.unwrap();
    assert!(!file.exists(), "the picker's copy is not kept twice");
    assert_eq!((work["title"].as_str(), work["media"].as_str(), work["source"].as_str()), (Some("시험 책"), Some("novel"), Some("내 파일")));
    assert_eq!(status(&app, work["cover"].as_str().unwrap()).await, 200);
    let about = ask(&app, "read:detail", json!([work])).await.unwrap();
    assert_eq!((about["title"].as_str(), about["chapters"][1]["name"].as_str(), about["chapters"][1]["url"].as_str()), (Some("시험 책"), Some("첫 장"), Some("e:0")));
    let chapter = ask(&app, "read:chapter", json!([work, "e:0", ""])).await.unwrap();
    let html = chapter["html"].as_str().unwrap();
    assert_eq!(status(&app, html.split("src=\"").nth(1).unwrap().split('"').next().unwrap()).await, 200);
    ask(&app, "read:local-remove", json!([work["id"]])).await.unwrap();
    assert_eq!(ask(&app, "read:library", json!([])).await.unwrap(), json!([]));
    assert!(ask(&app, "read:detail", json!([work])).await.is_err());
}
