//! A novel chapter's HTML made safe to put in the app's page: first ammonia keeps only the tags of a text (no script,
//! style, frame, form, link or attribute), then the text is laid out anew as paragraphs, each with its number
//! (`data-pid`), which the translation and the reading position go by. A picture is shown only through the app
//! (`picture` gives its /__lilac_media address), so the page itself never asks a novel's site for anything.

use ego_tree::NodeRef;
use scraper::Node;
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

const TAGS: [&str; 35] = [
    "p", "br", "div", "span", "h1", "h2", "h3", "h4", "h5", "h6", "em", "strong", "b", "i", "u", "s", "blockquote", "hr", "ul", "ol", "li", "ruby", "rt", "rp", "sup", "sub", "img", "table", "thead", "tbody", "tr",
    "th", "td", "pre", "code",
];
/// Gone with what is inside them; any other tag leaves its text.
const DROPPED: [&str; 14] = ["script", "style", "title", "head", "noscript", "template", "iframe", "object", "textarea", "select", "button", "svg", "math", "video"];
const INLINE: [&str; 13] = ["em", "strong", "b", "i", "u", "s", "ruby", "rt", "rp", "sup", "sub", "code", "br"];

pub type Picture = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

#[derive(Default, Debug, PartialEq)]
pub struct Text {
    pub html: String,
    /// Each paragraph's text (without the ruby readings), by its data-pid.
    pub paragraphs: Vec<String>,
}

pub fn clean(html: &str, picture: Picture) -> Text {
    let safe = ammonia::Builder::empty()
        .tags(HashSet::from(TAGS))
        .clean_content_tags(HashSet::from(DROPPED))
        .add_tag_attributes("img", ["src"])
        .url_schemes(HashSet::from(["http", "https"]))
        // Relative addresses reach `picture`, which knows what they are relative to.
        .url_relative(ammonia::UrlRelative::PassThrough)
        .attribute_filter(move |tag, name, value| (tag == "img" && name == "src").then(|| picture(value)).flatten().map(Cow::Owned))
        .clean(html)
        .to_string();
    let tree = scraper::Html::parse_fragment(&safe);
    let mut out = Writer::default();
    out.children(tree.tree.root());
    out.end();
    out.text
}

/// Plain text (a TXT file) as paragraphs, one a line.
pub fn plain(text: &str) -> Text {
    let mut out = Writer::default();
    for line in text.lines() {
        out.push_text(line);
        out.end();
    }
    out.text
}

#[derive(Default)]
struct Writer {
    text: Text,
    /// The paragraph being written: its HTML and its text.
    html: String,
    plain: String,
    pictures: bool,
}

fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
}

impl Writer {
    fn push_text(&mut self, text: &str) {
        escape(text, &mut self.html);
        self.plain.push_str(text);
    }

    /// The paragraph so far is finished, as `tag`.
    fn end_as(&mut self, tag: &str) {
        let (html, plain) = (std::mem::take(&mut self.html), std::mem::take(&mut self.plain));
        let pictures = std::mem::take(&mut self.pictures);
        let words = plain.trim();
        if words.is_empty() {
            if pictures {
                self.text.html.push_str(&format!("<p class=\"novel-picture\">{}</p>", html.trim()));
            }
            return;
        }
        self.text.html.push_str(&format!("<{tag} data-pid=\"{}\">{}</{tag}>", self.text.paragraphs.len(), if tag == "pre" { html.as_str() } else { html.trim() }));
        self.text.paragraphs.push(if tag == "pre" { words.to_string() } else { words.split_whitespace().collect::<Vec<_>>().join(" ") });
    }

    fn end(&mut self) {
        self.end_as("p");
    }

    fn children(&mut self, node: NodeRef<Node>) {
        for child in node.children() {
            self.node(child);
        }
    }

    /// Inside a paragraph.
    fn inline(&mut self, node: NodeRef<Node>, reading: bool) {
        match node.value() {
            Node::Text(text) if reading => escape(text, &mut self.html),
            Node::Text(text) => self.push_text(text),
            Node::Element(element) => {
                let name = element.name();
                if name == "img" {
                    return self.picture(element.attr("src"));
                }
                if name == "br" {
                    self.html.push_str("<br>");
                    return self.plain.push(' ');
                }
                let kept = INLINE.contains(&name);
                if kept {
                    self.html.push_str(&format!("<{name}>"));
                }
                for child in node.children() {
                    self.inline(child, reading || matches!(name, "rt" | "rp"));
                }
                if kept {
                    self.html.push_str(&format!("</{name}>"));
                }
            }
            _ => {}
        }
    }

    fn picture(&mut self, src: Option<&str>) {
        if let Some(src) = src.filter(|s| !s.is_empty()) {
            self.html.push_str("<img loading=\"lazy\" alt=\"\" src=\"");
            escape(src, &mut self.html);
            self.html.push_str("\">");
            self.pictures = true;
        }
    }

    fn node(&mut self, node: NodeRef<Node>) {
        let Node::Element(element) = node.value() else {
            if let Node::Text(text) = node.value() {
                self.push_text(text);
            }
            return;
        };
        match element.name() {
            "br" => self.end(),
            "hr" => {
                self.end();
                self.text.html.push_str("<hr>");
            }
            "img" => {
                self.end();
                self.picture(element.attr("src"));
                self.end();
            }
            "html" | "div" => {
                self.end();
                self.children(node);
                self.end();
            }
            // A paragraph broken by <br> is as many paragraphs.
            "p" => {
                self.end();
                self.children(node);
                self.end();
            }
            tag @ ("h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "pre") => {
                self.end();
                for child in node.children() {
                    self.inline(child, false);
                }
                self.end_as(tag);
            }
            tag @ ("blockquote" | "ul" | "ol" | "li" | "table" | "thead" | "tbody" | "tr" | "th" | "td") => {
                self.end();
                self.text.html.push_str(&format!("<{tag}>"));
                self.children(node);
                self.end();
                self.text.html.push_str(&format!("</{tag}>"));
            }
            // Text's own marks; a span that holds paragraphs is only a box.
            _ if node.descendants().skip(1).any(|n| n.value().as_element().is_some_and(|e| matches!(e.name(), "p" | "div" | "blockquote" | "ul" | "ol" | "table" | "pre" | "hr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"))) => {
                self.children(node);
            }
            "span" => self.children(node),
            _ => self.inline(node, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn through() -> Picture {
        Arc::new(|src| src.starts_with("https://ok.example/").then(|| format!("/__lilac_media?k={}", src.len())))
    }

    #[test]
    fn nothing_that_runs_is_left() {
        let html = clean(
            r##"<p onclick="x()">안녕<script>alert(1)</script><style>p{}</style></p><img src="https://ok.example/a.png" onerror="alert(1)"><img src="javascript:alert(1)"><img src="https://track.example/x.gif">
            <iframe src="https://e.example"></iframe><a href="javascript:alert(1)" style="x">링크</a><svg><script>1</script></svg><form><input value=1><button>b</button></form><p style="position:fixed" id="app" class="view">끝</p><math><mi>x</mi></math><object data=x>o</object><base href="https://e.example"><meta http-equiv=refresh>"##,
            through(),
        );
        assert_eq!(html.html, r#"<p data-pid="0">안녕</p><p class="novel-picture"><img loading="lazy" alt="" src="/__lilac_media?k=24"></p><p data-pid="1">링크</p><p data-pid="2">끝</p>"#);
        for bad in ["<img src=x onerror=alert(1)//", "<<script>script>alert(1)</script>", "<p>&lt;script&gt;alert(1)&lt;/script&gt;</p>", "<svg/onload=alert(1)>", "<noscript><p title=\"</noscript><img src=x onerror=alert(1)>\">"] {
            let out = clean(bad, through()).html;
            assert!(!out.contains("<script") && !out.contains("<img") && !out.contains("<svg"), "{bad} → {out}");
        }
    }

    #[test]
    fn a_text_keeps_its_shape() {
        let text = clean("<h2>1<em>장</em></h2>첫 줄<br><br>둘째 <b>줄</b> &amp; 끝<div>상자<p>&nbsp;</p><p>안 문단</p></div><blockquote><p>인용</p></blockquote><hr><ul><li>하나</li></ul><p><ruby>漢字<rp>(</rp><rt>かんじ</rt><rp>)</rp></ruby>だ</p>", through());
        assert_eq!(
            text.html,
            "<h2 data-pid=\"0\">1<em>장</em></h2><p data-pid=\"1\">첫 줄</p><p data-pid=\"2\">둘째 <b>줄</b> &amp; 끝</p><p data-pid=\"3\">상자</p><p data-pid=\"4\">안 문단</p><blockquote><p data-pid=\"5\">인용</p></blockquote><hr><ul><li><p data-pid=\"6\">하나</p></li></ul><p data-pid=\"7\"><ruby>漢字<rp>(</rp><rt>かんじ</rt><rp>)</rp></ruby>だ</p>"
        );
        assert_eq!(text.paragraphs, ["1장", "첫 줄", "둘째 줄 & 끝", "상자", "안 문단", "인용", "하나", "漢字だ"]);
    }

    #[test]
    fn plain_text() {
        let text = plain("첫 줄 <b>\n\n   \n  둘째\r\n");
        assert_eq!(text.html, "<p data-pid=\"0\">첫 줄 &lt;b&gt;</p><p data-pid=\"1\">둘째</p>");
    }
}
