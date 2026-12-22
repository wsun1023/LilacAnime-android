//! Mangayomi's JavaScript sources (shims/mangayomi.js holds the names they use): what their methods give, read into the
//! app's own shapes.

use super::adapt::{chapter, date, field, genres, item, picture};
use serde_json::{json, Value};

pub fn page(value: &Value, site: &str) -> Value {
    let list = value.get("list").or_else(|| value.is_array().then_some(value)).and_then(Value::as_array);
    let items: Vec<Value> = list.into_iter().flatten().filter_map(|m| item(field(m, &["name", "title"]), field(m, &["link", "url"]), picture(site, &field(m, &["imageUrl", "cover"])))).collect();
    let next = !items.is_empty() && value.get("hasNextPage").map(crate::ipc::truthy).unwrap_or(false);
    json!({ "items": items, "hasNext": next })
}

pub fn detail(value: &Value, url: &str, site: &str) -> Value {
    let status = match value.get("status").and_then(Value::as_i64) {
        Some(0) => "ongoing",
        Some(1) => "completed",
        Some(2) => "hiatus",
        Some(3) => "canceled",
        Some(4) => "completed",
        _ => "unknown",
    };
    let chapters: Vec<Value> = value
        .get("chapters")
        .or_else(|| value.get("episodes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| chapter(field(c, &["name"]), field(c, &["url", "link"]), date(c.get("dateUpload")), field(c, &["scanlator"]), None))
        .collect();
    json!({
        "title": field(value, &["name", "title"]), "url": url, "coverUrl": picture(site, &field(value, &["imageUrl", "cover"])), "author": field(value, &["author"]), "artist": field(value, &["artist"]),
        "description": field(value, &["description"]), "genres": genres(value.get("genre").or(value.get("genres"))), "status": status, "chapters": chapters,
    })
}

/// getPageList: addresses, or {url, headers}; the same picture once. [(address, its own headers)]
pub fn pages(value: &Value, site: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut seen = std::collections::HashSet::new();
    let list = value.as_array().into_iter().flatten().filter_map(|p| {
        let (address, headers) = match p {
            Value::String(url) => (url.clone(), Vec::new()),
            _ => (field(p, &["url"]), super::runtime::header_list(p.get("headers"))),
        };
        let address = picture(site, &address);
        (!address.is_empty() && seen.insert(address.clone())).then_some((address, headers))
    });
    list.take(5000).collect()
}
