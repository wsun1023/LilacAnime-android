//! LNReader's plugins (shims/lnreader.js holds the packages they ask for): what their methods give, read into the app's
//! own shapes.

use super::adapt::{chapter, date, field, genres, item, picture};
use serde_json::{json, Value};

pub fn page(value: &Value, site: &str) -> Value {
    let items: Vec<Value> = value.as_array().into_iter().flatten().filter_map(|n| item(field(n, &["name"]), field(n, &["path", "url"]), picture(site, &field(n, &["cover"])))).collect();
    // The plugins do not say whether there is more: an empty page is the end.
    json!({ "items": items, "hasNext": !items.is_empty() })
}

pub fn chapters(value: &Value) -> Vec<Value> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| chapter(field(c, &["name"]), field(c, &["path", "url"]), date(c.get("releaseTime")), field(c, &["scanlator"]), c.get("chapterNumber").and_then(Value::as_f64)))
        .collect()
}

pub fn detail(value: &Value, path: &str, site: &str, mut list: Vec<Value>) -> Value {
    let status = match field(value, &["status"]).as_str() {
        "Ongoing" => "ongoing",
        "Completed" | "Publishing Finished" => "completed",
        "On Hiatus" => "hiatus",
        "Cancelled" => "canceled",
        _ => "unknown",
    };
    // The plugins list the first chapter first, the app the newest.
    list.reverse();
    json!({
        "title": field(value, &["name"]), "url": path, "coverUrl": picture(site, &field(value, &["cover"])), "author": field(value, &["author"]), "artist": field(value, &["artist"]),
        "description": field(value, &["summary"]), "genres": genres(value.get("genres")), "status": status, "chapters": list,
    })
}
