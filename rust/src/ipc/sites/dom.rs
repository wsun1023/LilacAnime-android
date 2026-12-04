//! What main.cjs does with cheerio, on scraper (both HTML5 parsers: html5ever here, parse5 there, the same tree).

use scraper::{ElementRef, Html, Node, Selector};

/// cheerio.load(html)
pub fn load(html: &str) -> Html {
    Html::parse_document(html)
}

fn selector(css: &str) -> Selector {
    Selector::parse(css).unwrap_or_else(|_| panic!("bad selector {css}"))
}

/// $(css): every element of the page matching, in document order.
pub fn all<'a>(doc: &'a Html, css: &str) -> Vec<ElementRef<'a>> {
    doc.select(&selector(css)).collect()
}

pub fn first<'a>(doc: &'a Html, css: &str) -> Option<ElementRef<'a>> {
    doc.select(&selector(css)).next()
}

/// el.find(css)
pub fn find<'a>(el: ElementRef<'a>, css: &str) -> Vec<ElementRef<'a>> {
    el.select(&selector(css)).collect()
}

/// el.find(css).first()
pub fn find_first<'a>(el: ElementRef<'a>, css: &str) -> Option<ElementRef<'a>> {
    el.select(&selector(css)).next()
}

/// el.closest(css): the element itself or its nearest ancestor that matches.
pub fn closest<'a>(el: ElementRef<'a>, css: &str) -> Option<ElementRef<'a>> {
    let wanted = selector(css);
    let mut node = Some(el);
    while let Some(current) = node {
        if wanted.matches(&current) {
            return Some(current);
        }
        node = current.parent().and_then(ElementRef::wrap);
    }
    None
}

/// el.is(css)
pub fn is(el: ElementRef, css: &str) -> bool {
    selector(css).matches(&el)
}

/// el.parent()
pub fn parent(el: ElementRef) -> Option<ElementRef> {
    el.parent().and_then(ElementRef::wrap)
}

/// .text(): every text below, in order.
pub fn text(el: ElementRef) -> String {
    el.text().collect()
}

/// .text() of a selection (empty: '').
pub fn text_of(el: Option<ElementRef>) -> String {
    el.map(text).unwrap_or_default()
}

/// .attr(name)
pub fn attr<'a>(el: ElementRef<'a>, name: &str) -> Option<&'a str> {
    el.value().attr(name)
}

/// .attr(name) of a selection's first element.
pub fn attr_of<'a>(el: Option<ElementRef<'a>>, name: &str) -> Option<&'a str> {
    el.and_then(|e| e.value().attr(name))
}

/// .children(css)
pub fn children<'a>(el: ElementRef<'a>, css: &str) -> Vec<ElementRef<'a>> {
    let wanted = selector(css);
    el.children().filter_map(ElementRef::wrap).filter(|c| wanted.matches(c)).collect()
}

/// .clone().children(css).remove().end().text(): the text below, leaving out the direct children matching.
pub fn text_without_children(el: ElementRef, css: &str) -> String {
    let wanted = selector(css);
    let mut out = String::new();
    for child in el.children() {
        match child.value() {
            Node::Text(t) => out.push_str(t),
            Node::Element(_) => {
                if let Some(element) = ElementRef::wrap(child) {
                    if !wanted.matches(&element) {
                        out.push_str(&text(element));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// $.html(node)
pub fn outer_html(el: ElementRef) -> String {
    el.html()
}
