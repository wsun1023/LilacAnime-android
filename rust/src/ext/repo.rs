//! A repository's list of extensions: Mangayomi's index.json (its JavaScript sources; the Dart ones are shown but cannot
//! run here) or LNReader's plugins.min.json, told apart by what their entries hold.

use super::Kind;
use serde_json::{json, Value};

pub struct Entry {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub lang: String,
    pub version: String,
    pub icon: String,
    pub site: String,
    pub code_url: String,
    /// "manga" or "novel"
    pub media: &'static str,
    pub nsfw: bool,
    pub cloudflare: bool,
    /// Why it cannot be installed ('' when it can).
    pub unsupported: &'static str,
    pub raw: Value,
}

impl Entry {
    pub fn json(&self) -> Value {
        json!({
            "id": self.id, "kind": self.kind.name(), "name": self.name, "lang": self.lang, "version": self.version, "icon": self.icon, "site": self.site, "codeUrl": self.code_url,
            "media": self.media, "nsfw": self.nsfw, "cloudflare": self.cloudflare, "unsupported": self.unsupported, "raw": self.raw,
        })
    }
}

fn text(entry: &Value, key: &str) -> String {
    crate::ipc::text(entry.get(key).unwrap_or(&Value::Null)).trim().to_string()
}

fn flag(entry: &Value, key: &str) -> bool {
    entry.get(key).is_some_and(crate::ipc::truthy)
}

/// A GitHub page of a file is not the file: the address of its raw text.
pub fn raw_url(url: &str) -> String {
    let url = url.trim();
    let Some(rest) = url.strip_prefix("https://github.com/") else { return url.to_string() };
    let parts: Vec<&str> = rest.splitn(5, '/').collect();
    match parts[..] {
        [owner, repo, "blob" | "raw", branch, path] => format!("https://raw.githubusercontent.com/{owner}/{repo}/{branch}/{path}"),
        _ => url.to_string(),
    }
}

fn web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// The list's entries. Anime sources and entries without an address are left out.
pub fn parse(body: &str) -> Result<(Kind, Vec<Entry>), String> {
    let list: Value = serde_json::from_str(body.trim_start_matches('\u{feff}')).map_err(|_| "저장소 목록(JSON)이 아니에요.".to_string())?;
    let list = list.as_array().ok_or("저장소 목록(JSON 배열)이 아니에요.")?;
    let mangayomi = list.iter().any(|e| e.get("sourceCodeUrl").is_some());
    let lnreader = !mangayomi && list.iter().any(|e| e.get("site").is_some() && e.get("url").is_some());
    if !mangayomi && !lnreader {
        return Err("Mangayomi나 LNReader 저장소 형식이 아니에요.".into());
    }
    let kind = if mangayomi { Kind::Mangayomi } else { Kind::LnReader };
    let entries = list.iter().take(5000).filter_map(|e| if mangayomi { mangayomi_entry(e) } else { lnreader_entry(e) }).collect::<Vec<_>>();
    Ok((kind, entries))
}

fn mangayomi_entry(e: &Value) -> Option<Entry> {
    let media = match e.get("itemType").and_then(Value::as_i64) {
        Some(0) => "manga",
        Some(2) => "novel",
        Some(_) => return None,
        // Lists from before itemType.
        None if e.get("isManga").and_then(Value::as_bool) == Some(false) => return None,
        None => "manga",
    };
    let (id, code_url) = (text(e, "id"), text(e, "sourceCodeUrl"));
    let script = match e.get("sourceCodeLanguage").and_then(Value::as_i64) {
        Some(language) => language == 1,
        None => code_url.ends_with(".js"),
    };
    (!id.is_empty() && web(&code_url)).then(|| Entry {
        id: format!("my:{id}"),
        kind: Kind::Mangayomi,
        name: text(e, "name"),
        lang: text(e, "lang"),
        version: text(e, "version"),
        icon: text(e, "iconUrl"),
        site: text(e, "baseUrl"),
        code_url: raw_url(&code_url),
        media,
        nsfw: flag(e, "isNsfw"),
        cloudflare: flag(e, "hasCloudflare"),
        unsupported: if script { "" } else { "미지원(Dart)" },
        raw: e.clone(),
    })
}

fn lnreader_entry(e: &Value) -> Option<Entry> {
    let (id, code_url) = (text(e, "id"), text(e, "url"));
    (!id.is_empty() && web(&code_url)).then(|| Entry {
        id: format!("ln:{id}"),
        kind: Kind::LnReader,
        name: text(e, "name"),
        lang: text(e, "lang"),
        version: text(e, "version"),
        icon: text(e, "iconUrl"),
        site: text(e, "site"),
        code_url: raw_url(&code_url),
        media: "novel",
        nsfw: false,
        cloudflare: false,
        unsupported: "",
        raw: e.clone(),
    })
}

/// Whether version `a` is later than `b` ("1.10.0" > "1.9").
pub fn newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| v.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let (mut a, mut b) = (parts(a), parts(b));
    let size = a.len().max(b.len());
    a.resize(size, 0);
    b.resize(size, 0);
    a > b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mangayomi_lists() {
        let body = json!([
            { "id": 1, "name": "A", "baseUrl": "https://a.example", "lang": "en", "sourceCodeUrl": "https://github.com/o/r/blob/main/a/b.js", "typeSource": "single", "itemType": 0, "sourceCodeLanguage": 1, "version": "0.1", "isNsfw": true },
            { "id": 2, "name": "Dart", "sourceCodeUrl": "https://x.example/a.dart", "itemType": 2, "sourceCodeLanguage": 0 },
            { "id": 3, "name": "Anime", "sourceCodeUrl": "https://x.example/a.js", "itemType": 1, "sourceCodeLanguage": 1 },
            { "id": 4, "name": "Bad", "sourceCodeUrl": "file:///a.js", "itemType": 0, "sourceCodeLanguage": 1 },
        ]);
        let (kind, list) = parse(&body.to_string()).unwrap();
        assert_eq!((kind, list.len()), (Kind::Mangayomi, 2));
        assert_eq!((list[0].id.as_str(), list[0].media, list[0].nsfw, list[0].unsupported), ("my:1", "manga", true, ""));
        assert_eq!(list[0].code_url, "https://raw.githubusercontent.com/o/r/main/a/b.js");
        assert_eq!((list[1].media, list[1].unsupported), ("novel", "미지원(Dart)"));
    }

    #[test]
    fn lnreader_lists() {
        let body = json!([{ "id": "boxnovel", "name": "Box", "site": "https://box.example/", "lang": "English", "version": "1.0.2", "url": "https://x.example/box.js", "iconUrl": "https://x.example/i.png", "customJS": "https://x.example/evil.js" }]);
        let (kind, list) = parse(&body.to_string()).unwrap();
        assert_eq!((kind, list[0].id.as_str(), list[0].media), (Kind::LnReader, "ln:boxnovel", "novel"));
        assert!(parse("{}").is_err() && parse("[]").is_err() && parse("<html>").is_err() && parse("[{\"id\":1}]").is_err());
    }

    #[test]
    fn versions() {
        assert!(newer("1.10.0", "1.9") && newer("0.0.2", "0.0.1") && !newer("1.0", "1.0.0") && !newer("1.0", "1.1"));
    }
}
