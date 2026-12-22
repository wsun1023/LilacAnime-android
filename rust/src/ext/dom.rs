//! The pages an extension reads: parsed with scraper's html5ever and kept here, the JS side holding only numbers
//! (`Document`/`Element` of Mangayomi's sources, cheerio's `$` of LNReader's plugins). The selectors are matched by a
//! small engine of our own, as both worlds use jQuery's and jsoup's additions (`:contains()`, `:eq()`, `:has(> a)`, ...)
//! that a browser's selectors do not have.

use ego_tree::{NodeId, NodeRef, Tree};
use regex::Regex;
use scraper::{ElementRef, Html, Node};
use serde_json::{json, Value};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};

/// Nodes handed out in one call of the extension.
pub const HANDLE_LIMIT: usize = 50_000;
/// HTML parsed in one call.
const HTML_LIMIT: usize = 32 * 1024 * 1024;
/// Comparisons one selector may take.
const WORK_LIMIT: u64 = 60_000_000;

type Ref<'a> = NodeRef<'a, Node>;

// --- selectors -----------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Comb {
    Inside,
    Child,
    Next,
    After,
}

#[derive(Debug)]
enum Part {
    Tag(String),
    Id(String),
    Class(String),
    Attr { name: String, op: char, value: String, any_case: bool },
    Contains { text: String, own: bool, any_case: bool },
    Matches { regex: Regex, own: bool },
    Has(Vec<Complex>),
    Not(Vec<Complex>),
    Is(Vec<Complex>),
    Nth { a: i64, b: i64, of_type: bool, last: bool },
    /// jsoup's :eq/:gt/:lt: the element's place among its parent's children.
    Sibling { op: char, n: i64 },
    /// jQuery's: the place among what is matched so far.
    Position { op: char, n: i64 },
    Empty,
    Parent,
    Root,
    Scope,
    Checked,
    Header,
    /// :hover and the like.
    Never,
}

#[derive(Debug)]
struct Complex {
    /// A combinator the selector begins with (`> a`), from the element it is asked on.
    leading: Option<Comb>,
    steps: Vec<(Comb, Vec<Part>)>,
}

impl Complex {
    fn positional(&self) -> bool {
        self.steps.iter().any(|(_, parts)| parts.iter().any(|p| matches!(p, Part::Position { .. })))
    }
}

/// Whose rules a selector follows.
#[derive(Clone, Copy, PartialEq)]
pub enum Dialect {
    Jsoup,
    Cheerio,
}

struct Parser<'a> {
    text: Vec<char>,
    at: usize,
    dialect: Dialect,
    source: &'a str,
    depth: usize,
}

fn parse_selector(source: &str, dialect: Dialect) -> Result<Vec<Complex>, String> {
    if source.len() > 4000 {
        return Err("선택자가 너무 길어요".into());
    }
    Parser { text: source.chars().collect(), at: 0, dialect, source, depth: 0 }.list()
}

impl Parser<'_> {
    fn bad<T>(&self) -> Result<T, String> {
        Err(format!("알 수 없는 선택자: {}", self.source))
    }
    fn peek(&self) -> Option<char> {
        self.text.get(self.at).copied()
    }
    fn space(&mut self) -> bool {
        let from = self.at;
        while self.peek().is_some_and(char::is_whitespace) {
            self.at += 1;
        }
        self.at > from
    }
    fn name(&mut self) -> Result<String, String> {
        let mut out = String::new();
        while let Some(c) = self.peek() {
            if c == '\\' && self.at + 1 < self.text.len() {
                out.push(self.text[self.at + 1]);
                self.at += 2;
            } else if c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
                out.push(c);
                self.at += 1;
            } else {
                break;
            }
        }
        if out.is_empty() { self.bad() } else { Ok(out) }
    }
    /// What is between this "(" and its ")", quotes and nested parentheses respected.
    fn argument(&mut self) -> Result<String, String> {
        if self.peek() != Some('(') {
            return self.bad();
        }
        self.at += 1;
        let (from, mut depth, mut quote) = (self.at, 1, None);
        while let Some(c) = self.peek() {
            match (c, quote) {
                ('\\', _) => self.at += 1,
                (c, Some(q)) if c == q => quote = None,
                (_, Some(_)) => {}
                // An apostrophe in :contains(don't) opens nothing: only one with a partner does.
                ('"' | '\'', None) if self.text[self.at + 1..].contains(&c) => quote = Some(c),
                ('(', None) => depth += 1,
                (')', None) => {
                    depth -= 1;
                    if depth == 0 {
                        let inner = self.text[from..self.at].iter().collect();
                        self.at += 1;
                        return Ok(inner);
                    }
                }
                _ => {}
            }
            self.at += 1;
        }
        self.bad()
    }
    fn list(&mut self) -> Result<Vec<Complex>, String> {
        let mut all = Vec::new();
        loop {
            self.space();
            all.push(self.complex()?);
            match self.peek() {
                Some(',') => self.at += 1,
                None => return Ok(all),
                _ => return self.bad(),
            }
        }
    }
    fn combinator(&mut self) -> Option<Comb> {
        let comb = match self.peek()? {
            '>' => Comb::Child,
            '+' => Comb::Next,
            '~' => Comb::After,
            _ => return None,
        };
        self.at += 1;
        self.space();
        Some(comb)
    }
    fn complex(&mut self) -> Result<Complex, String> {
        let leading = self.combinator();
        let mut steps = vec![(leading.unwrap_or(Comb::Inside), self.compound()?)];
        loop {
            let spaced = self.space();
            let comb = match self.peek() {
                None | Some(',') => break,
                _ => match self.combinator() {
                    Some(comb) => comb,
                    None if spaced => Comb::Inside,
                    None => return self.bad(),
                },
            };
            steps.push((comb, self.compound()?));
            if steps.len() > 30 {
                return self.bad();
            }
        }
        Ok(Complex { leading, steps })
    }
    fn compound(&mut self) -> Result<Vec<Part>, String> {
        let mut parts = Vec::new();
        let from = self.at;
        while let Some(c) = self.peek() {
            match c {
                '*' => self.at += 1,
                '#' => {
                    self.at += 1;
                    parts.push(Part::Id(self.name()?));
                }
                '.' => {
                    self.at += 1;
                    parts.push(Part::Class(self.name()?));
                }
                '[' => parts.push(self.attribute()?),
                ':' => {
                    while self.peek() == Some(':') {
                        self.at += 1;
                    }
                    parts.push(self.pseudo()?);
                }
                c if self.at == from && (c.is_alphanumeric() || c == '_' || c == '\\' || !c.is_ascii()) => {
                    let mut name = self.name()?;
                    if self.peek() == Some('|') && self.text.get(self.at + 1) != Some(&'=') {
                        self.at += 1;
                        name = self.name()?;
                    }
                    parts.push(Part::Tag(name.to_lowercase()));
                }
                _ => break,
            }
        }
        if self.at == from { self.bad() } else { Ok(parts) }
    }
    fn attribute(&mut self) -> Result<Part, String> {
        self.at += 1;
        self.space();
        // jsoup's [^data-]: an attribute whose name begins so.
        if self.peek() == Some('^') {
            self.at += 1;
            let value = self.name()?.to_lowercase();
            self.space();
            if self.peek() != Some(']') {
                return self.bad();
            }
            self.at += 1;
            return Ok(Part::Attr { name: String::new(), op: 'p', value, any_case: false });
        }
        let mut name = self.name()?.to_lowercase();
        if self.peek() == Some(':') {
            // xlink:href, abs:href
            self.at += 1;
            let rest = self.name()?.to_lowercase();
            name = if name == "abs" { rest } else { format!("{name}:{rest}") };
        }
        self.space();
        let mut op = match self.peek() {
            Some(']') => {
                self.at += 1;
                return Ok(Part::Attr { name, op: '?', value: String::new(), any_case: false });
            }
            Some(c) if "=~|^$*!".contains(c) => c,
            _ => return self.bad(),
        };
        self.at += 1;
        if op != '=' {
            if self.peek() != Some('=') {
                return self.bad();
            }
            self.at += 1;
        }
        self.space();
        let quote = self.peek().filter(|c| matches!(c, '"' | '\''));
        let mut value = String::new();
        if let Some(quote) = quote {
            self.at += 1;
            loop {
                match self.peek() {
                    Some(c) if c == quote => break,
                    Some('\\') if self.at + 1 < self.text.len() => {
                        self.at += 1;
                        value.push(self.text[self.at]);
                    }
                    Some(c) => value.push(c),
                    None => return self.bad(),
                }
                self.at += 1;
            }
            self.at += 1;
        } else {
            while let Some(c) = self.peek().filter(|c| *c != ']' && !c.is_whitespace()) {
                value.push(c);
                self.at += 1;
            }
        }
        self.space();
        let mut any_case = false;
        if let Some('i' | 'I' | 's' | 'S') = self.peek() {
            any_case = matches!(self.peek(), Some('i' | 'I'));
            self.at += 1;
            self.space();
        }
        if self.peek() != Some(']') {
            return self.bad();
        }
        self.at += 1;
        if value.is_empty() && "^$*~".contains(op) {
            op = '0';
        }
        Ok(Part::Attr { name, op, value, any_case })
    }
    fn nested(&mut self) -> Result<Vec<Complex>, String> {
        let inner = self.argument()?;
        if self.depth > 8 {
            return self.bad();
        }
        Parser { text: inner.chars().collect(), at: 0, dialect: self.dialect, source: self.source, depth: self.depth + 1 }.list()
    }
    fn number(&mut self) -> Result<i64, String> {
        let text = self.argument()?;
        text.trim().parse().or_else(|_| self.bad())
    }
    fn pseudo(&mut self) -> Result<Part, String> {
        let name = self.name()?.to_lowercase();
        let jsoup = self.dialect == Dialect::Jsoup;
        let unquoted = |text: String| {
            let t = text.trim();
            let quoted = t.len() >= 2 && (t.starts_with('"') && t.ends_with('"') || t.starts_with('\'') && t.ends_with('\''));
            if quoted { t[1..t.len() - 1].to_string() } else { t.to_string() }
        };
        let nth = |a, b, of_type, last| Ok(Part::Nth { a, b, of_type, last });
        match name.as_str() {
            "contains" | "containsown" | "containstext" | "icontains" => {
                let text = unquoted(self.argument()?);
                let any_case = jsoup || name == "icontains";
                Ok(Part::Contains { text: if any_case { text.to_lowercase() } else { text }, own: name == "containsown", any_case })
            }
            "matches" | "matchesown" if jsoup => {
                let pattern = self.argument()?;
                Ok(Part::Matches { regex: Regex::new(&pattern).or_else(|_| self.bad())?, own: name == "matchesown" })
            }
            "has" => Ok(Part::Has(self.nested()?)),
            "not" => Ok(Part::Not(self.nested()?)),
            "is" | "where" | "matches" | "any" => Ok(Part::Is(self.nested()?)),
            "eq" | "gt" | "lt" | "nth" => {
                let op = match name.as_str() {
                    "gt" => '>',
                    "lt" => '<',
                    _ => '=',
                };
                let n = self.number()?;
                Ok(if jsoup { Part::Sibling { op, n } } else { Part::Position { op, n } })
            }
            "first" => Ok(Part::Position { op: '=', n: 0 }),
            "last" => Ok(Part::Position { op: '=', n: -1 }),
            "even" => Ok(Part::Position { op: '2', n: 0 }),
            "odd" => Ok(Part::Position { op: '2', n: 1 }),
            "first-child" => nth(0, 1, false, false),
            "last-child" => nth(0, 1, false, true),
            "first-of-type" => nth(0, 1, true, false),
            "last-of-type" => nth(0, 1, true, true),
            "only-child" => Ok(Part::Is(parse_selector(":first-child:last-child", self.dialect)?)),
            "only-of-type" => Ok(Part::Is(parse_selector(":first-of-type:last-of-type", self.dialect)?)),
            "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                let text: String = self.argument()?.to_lowercase().split_whitespace().collect();
                let (a, b) = match text.as_str() {
                    "odd" => (2, 1),
                    "even" => (2, 0),
                    _ => match text.split_once('n') {
                        Some((a, b)) => {
                            let a = match a {
                                "" | "+" => 1,
                                "-" => -1,
                                a => a.parse().or_else(|_| self.bad())?,
                            };
                            (a, if b.is_empty() { 0 } else { b.trim_start_matches('+').parse().or_else(|_| self.bad())? })
                        }
                        None => (0, text.parse().or_else(|_| self.bad())?),
                    },
                };
                nth(a, b, name.contains("type"), name.contains("last"))
            }
            "empty" => Ok(Part::Empty),
            "parent" => Ok(Part::Parent),
            "root" => Ok(Part::Root),
            "scope" => Ok(Part::Scope),
            "checked" | "selected" => Ok(Part::Checked),
            "header" => Ok(Part::Header),
            "link" | "any-link" => Ok(Part::Attr { name: "href".into(), op: '?', value: String::new(), any_case: false }),
            "input" | "button" | "image" | "text" | "checkbox" | "radio" | "submit" | "hidden" => {
                let list = match name.as_str() {
                    "input" => "input,textarea,select,button".to_string(),
                    "button" => "button,input[type=button]".to_string(),
                    kind => format!("input[type={kind}]"),
                };
                Ok(Part::Is(parse_selector(&list, self.dialect)?))
            }
            "hover" | "active" | "focus" | "visited" | "target" | "before" | "after" => Ok(Part::Never),
            _ => self.bad(),
        }
    }
}

fn element<'a>(node: &Ref<'a>) -> Option<&'a scraper::node::Element> {
    node.value().as_element()
}

fn attr<'a>(node: &Ref<'a>, name: &str) -> Option<&'a str> {
    element(node)?.attrs.iter().find(|(key, _)| {
        &*key.local == name || key.prefix.as_ref().is_some_and(|p| name.split_once(':').is_some_and(|(a, b)| a == &**p && b == &*key.local))
    }).map(|(_, value)| &**value)
}

fn next_element<'a>(node: &Ref<'a>) -> Option<Ref<'a>> {
    node.next_siblings().find(|n| n.value().is_element())
}

fn prev_element<'a>(node: &Ref<'a>) -> Option<Ref<'a>> {
    node.prev_siblings().find(|n| n.value().is_element())
}

fn text_of(node: &Ref) -> String {
    node.descendants().filter_map(|n| n.value().as_text().map(|t| &**t)).collect()
}

fn own_text(node: &Ref) -> String {
    node.children().filter_map(|n| n.value().as_text().map(|t| &**t)).collect()
}

fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct Matcher<'a, 'w> {
    scope: Ref<'a>,
    work: &'w Cell<u64>,
}

impl<'a> Matcher<'a, '_> {
    fn part(&self, node: &Ref<'a>, part: &Part) -> bool {
        self.work.set(self.work.get() + 1);
        if self.work.get() > WORK_LIMIT {
            return false;
        }
        let Some(el) = element(node) else { return false };
        let text = |own: bool| {
            let text = if own { own_text(node) } else { text_of(node) };
            self.work.set(self.work.get() + text.len() as u64 / 16);
            text
        };
        match part {
            Part::Tag(tag) => el.name().eq_ignore_ascii_case(tag),
            Part::Id(id) => attr(node, "id") == Some(id.as_str()),
            Part::Class(class) => attr(node, "class").is_some_and(|c| c.split_ascii_whitespace().any(|c| c == class)),
            Part::Attr { op: 'p', value, .. } => el.attrs().any(|(name, _)| name.starts_with(value.as_str())),
            Part::Attr { name, op, value, any_case } => {
                let Some(found) = attr(node, name) else { return *op == '!' };
                let (found, value) = if *any_case { (found.to_lowercase(), value.to_lowercase()) } else { (found.to_string(), value.clone()) };
                match op {
                    '?' => true,
                    '=' => found == value,
                    '!' => found != value,
                    '~' => found.split_ascii_whitespace().any(|w| w == value),
                    '|' => found == value || found.strip_prefix(value.as_str()).is_some_and(|rest| rest.starts_with('-')),
                    '^' => found.starts_with(&value),
                    '$' => found.ends_with(&value),
                    '*' => found.contains(&value),
                    _ => false,
                }
            }
            Part::Contains { text: wanted, own, any_case } => {
                let text = squeeze(&text(*own));
                if *any_case { text.to_lowercase().contains(wanted.as_str()) } else { text.contains(wanted.as_str()) }
            }
            Part::Matches { regex, own } => regex.is_match(&text(*own)),
            Part::Has(list) => {
                let inner = Matcher { scope: *node, work: self.work };
                list.iter().any(|complex| match complex.leading {
                    Some(Comb::Next | Comb::After) => node.next_siblings().flat_map(|s| s.descendants()).any(|n| inner.complex(&n, complex)),
                    _ => node.descendants().skip(1).any(|n| inner.complex(&n, complex)),
                })
            }
            Part::Not(list) => !list.iter().any(|complex| self.complex(node, complex)),
            Part::Is(list) => list.iter().any(|complex| self.complex(node, complex)),
            Part::Nth { a, b, of_type, last } => {
                let same = |n: &Ref<'a>| element(n).is_some_and(|e| !of_type || e.name() == el.name());
                let before = if *last { node.next_siblings().filter(same).count() } else { node.prev_siblings().filter(same).count() };
                self.work.set(self.work.get() + before as u64);
                let index = before as i64 + 1 - b;
                if *a == 0 { index == 0 } else { index % a == 0 && index / a >= 0 }
            }
            Part::Sibling { op, n } => {
                let index = node.prev_siblings().filter(|s| s.value().is_element()).count() as i64;
                match op {
                    '>' => index > *n,
                    '<' => index < *n,
                    _ => index == *n,
                }
            }
            // Decided over the whole set (Matcher::set).
            Part::Position { .. } => true,
            Part::Empty => !node.children().any(|c| c.value().is_element() || c.value().is_text()),
            Part::Parent => node.has_children(),
            Part::Root => node.parent().is_some_and(|p| !p.value().is_element()),
            Part::Scope => node.id() == self.scope.id(),
            Part::Checked => attr(node, "checked").or(attr(node, "selected")).is_some(),
            Part::Header => matches!(el.name(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6"),
            Part::Never => false,
        }
    }

    fn compound(&self, node: &Ref<'a>, parts: &[Part]) -> bool {
        node.value().is_element() && parts.iter().all(|p| self.part(node, p))
    }

    fn complex(&self, node: &Ref<'a>, complex: &Complex) -> bool {
        self.steps(node, complex, complex.steps.len() - 1)
    }

    /// Whether `node` is the step `at` of the selector, the ones before it found around it.
    fn steps(&self, node: &Ref<'a>, complex: &Complex, at: usize) -> bool {
        if self.work.get() > WORK_LIMIT || !self.compound(node, &complex.steps[at].1) {
            return false;
        }
        if at == 0 {
            let is_scope = |n: Ref<'a>| n.id() == self.scope.id();
            return match complex.leading {
                None | Some(Comb::Inside) => true,
                Some(Comb::Child) => node.parent().is_some_and(is_scope),
                Some(Comb::Next) => prev_element(node).is_some_and(is_scope),
                Some(Comb::After) => node.prev_siblings().any(is_scope),
            };
        }
        match complex.steps[at].0 {
            Comb::Inside => node.ancestors().any(|n| self.steps(&n, complex, at - 1)),
            Comb::Child => node.parent().is_some_and(|n| self.steps(&n, complex, at - 1)),
            Comb::Next => prev_element(node).is_some_and(|n| self.steps(&n, complex, at - 1)),
            Comb::After => node.prev_siblings().any(|n| self.steps(&n, complex, at - 1)),
        }
    }

    /// A selector with jQuery's positions (`li:first a`), step by step from the element it is asked on.
    fn set(&self, complex: &Complex) -> Vec<Ref<'a>> {
        let mut current = vec![self.scope];
        for (comb, parts) in &complex.steps {
            let mut seen = HashSet::new();
            let mut next: Vec<Ref<'a>> = Vec::new();
            for from in &current {
                let candidates: Vec<Ref<'a>> = match comb {
                    Comb::Inside => from.descendants().skip(1).collect(),
                    Comb::Child => from.children().collect(),
                    Comb::Next => next_element(from).into_iter().collect(),
                    Comb::After => from.next_siblings().collect(),
                };
                for node in candidates {
                    self.work.set(self.work.get() + 1);
                    if self.work.get() > WORK_LIMIT {
                        return Vec::new();
                    }
                    if node.value().is_element() && seen.insert(node.id()) {
                        next.push(node);
                    }
                }
            }
            for part in parts {
                if let Part::Position { op, n } = part {
                    let count = next.len() as i64;
                    let n = if *n < 0 { count + n } else { *n };
                    let mut index = -1;
                    next.retain(|_| {
                        index += 1;
                        match op {
                            '=' => index == n,
                            '>' => index > n,
                            '<' => index < n,
                            _ => index % 2 == n,
                        }
                    });
                } else {
                    next.retain(|node| self.part(node, part));
                }
            }
            current = next;
        }
        current
    }
}

fn select<'a>(scope: Ref<'a>, list: &[Complex], first: bool) -> Result<Vec<NodeId>, String> {
    let work = Cell::new(0);
    let out = select_in(scope, list, first, &work);
    if work.get() > WORK_LIMIT {
        return Err("선택자를 찾는 데 너무 오래 걸려요".into());
    }
    Ok(out)
}

fn select_in(scope: Ref, list: &[Complex], first: bool, work: &Cell<u64>) -> Vec<NodeId> {
    let matcher = Matcher { scope, work };
    let mut picked: HashSet<NodeId> = HashSet::new();
    for complex in list.iter().filter(|c| c.positional()) {
        picked.extend(matcher.set(complex).iter().map(|n| n.id()));
    }
    let plain: Vec<&Complex> = list.iter().filter(|c| !c.positional()).collect();
    let beside = list.iter().any(|c| matches!(c.leading, Some(Comb::Next | Comb::After)));
    let mut out = Vec::new();
    let mut take = |node: Ref| {
        if node.value().is_element() && (picked.contains(&node.id()) || plain.iter().any(|c| matcher.complex(&node, c))) {
            out.push(node.id());
        }
        first && !out.is_empty()
    };
    for node in scope.descendants().skip(1) {
        if take(node) {
            return out;
        }
    }
    if beside {
        for node in scope.next_siblings().flat_map(|s| s.descendants()) {
            if take(node) {
                return out;
            }
        }
    }
    out
}

// --- the table -----------------------------------------------------------------------------------------------------

#[derive(Default)]
pub struct Dom {
    docs: HashMap<u32, Html>,
    nodes: HashMap<u32, (u32, NodeId)>,
    ids: HashMap<(u32, NodeId), u32>,
    /// Goes on counting over calls, so a number kept from an earlier call finds nothing instead of another node.
    next: u32,
    parsed: usize,
}

fn append_copy(tree: &mut Tree<Node>, parent: NodeId, before: Option<NodeId>, from: Ref) {
    // Depth-first without recursion: a page can be nested deeper than the stack.
    let mut stack: Vec<(NodeId, NodeId)> = Vec::new();
    for edge in from.traverse() {
        match edge {
            ego_tree::iter::Edge::Open(node) => {
                let value = node.value().clone();
                let id = match stack.last() {
                    Some((_, to)) => tree.get_mut(*to).expect("just added").append(value).id(),
                    None => match before.and_then(|b| tree.get_mut(b)) {
                        Some(mut sibling) => sibling.insert_before(value).id(),
                        None => tree.get_mut(parent).expect("parent").append(value).id(),
                    },
                };
                stack.push((node.id(), id));
            }
            ego_tree::iter::Edge::Close(_) => {
                stack.pop();
            }
        }
    }
}

fn escape_text(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn outer_html(node: &Ref) -> String {
    match node.value() {
        Node::Element(_) => ElementRef::wrap(*node).map(|e| e.html()).unwrap_or_default(),
        Node::Text(text) => escape_text(text),
        Node::Comment(text) => format!("<!--{}-->", &**text),
        Node::Document | Node::Fragment => node.children().map(|c| outer_html(&c)).collect(),
        Node::Doctype(doctype) => format!("<!DOCTYPE {}>", doctype.name()),
        _ => String::new(),
    }
}

impl Dom {
    pub fn clear(&mut self) {
        self.docs.clear();
        self.nodes.clear();
        self.ids.clear();
        self.parsed = 0;
    }

    fn handle(&mut self, doc: u32, node: NodeId) -> Result<u32, String> {
        if let Some(id) = self.ids.get(&(doc, node)) {
            return Ok(*id);
        }
        if self.nodes.len() >= HANDLE_LIMIT {
            return Err(format!("한 번에 다룰 수 있는 요소({HANDLE_LIMIT}개)를 넘었어요"));
        }
        self.next += 1;
        self.nodes.insert(self.next, (doc, node));
        self.ids.insert((doc, node), self.next);
        Ok(self.next)
    }

    fn handles(&mut self, doc: u32, nodes: Vec<NodeId>) -> Result<Value, String> {
        nodes.into_iter().map(|n| self.handle(doc, n).map(Value::from)).collect::<Result<Vec<_>, _>>().map(Value::Array)
    }

    pub fn parse(&mut self, html: &str, document: bool) -> Result<u32, String> {
        self.parsed += html.len();
        if self.parsed > HTML_LIMIT {
            return Err("한 번에 읽는 HTML이 너무 커요".into());
        }
        let parsed = if document { Html::parse_document(html) } else { Html::parse_fragment(html) };
        let root = if document { parsed.tree.root().id() } else { parsed.root_element().id() };
        self.next += 1;
        let doc = self.next;
        self.docs.insert(doc, parsed);
        self.handle(doc, root)
    }

    fn find(&self, id: u32) -> Option<(u32, Ref<'_>)> {
        let (doc, node) = self.nodes.get(&id)?;
        Some((*doc, self.docs.get(doc)?.tree.get(*node)?))
    }

    /// One question from the JS side: [handle, ...]. Null when the element is not there.
    pub fn call(&mut self, op: &str, args: &[Value], dialect: Dialect) -> Result<Value, String> {
        let text = |i: usize| args.get(i).map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| crate::ipc::text(v))).unwrap_or_default();
        if op == "parse" {
            return Ok(json!(self.parse(&text(0), args.get(1).and_then(Value::as_bool).unwrap_or(true))?));
        }
        let id = args.first().and_then(Value::as_u64).unwrap_or(0) as u32;
        let Some((doc, node)) = self.find(id) else { return Ok(Value::Null) };
        let one = |found: Option<Ref>| found.map(|n| n.id());
        let element_child = |n: &Ref| n.value().is_element();
        let found: Option<NodeId> = match op {
            "select" | "selectFirst" => {
                let list = parse_selector(&text(1), dialect)?;
                let nodes = select(node, &list, op == "selectFirst")?;
                return if op == "select" { self.handles(doc, nodes) } else { nodes.first().map(|n| self.handle(doc, *n).map(Value::from)).unwrap_or(Ok(Value::Null)) };
            }
            "matches" => {
                let list = parse_selector(&text(1), dialect)?;
                let work = Cell::new(0);
                let scope = node.tree().root();
                return Ok(json!(matches_any(scope, node, &list, &work)));
            }
            "text" => return Ok(json!(node.value().as_text().map(|t| t.to_string()).unwrap_or_else(|| text_of(&node)))),
            "ownText" => return Ok(json!(own_text(&node))),
            "outer" => return Ok(json!(outer_html(&node))),
            "inner" => return Ok(json!(node.children().map(|c| outer_html(&c)).collect::<String>())),
            "attr" => return Ok(json!(attr(&node, &text(1).to_lowercase()))),
            "attrs" => return Ok(element(&node).map(|e| Value::Object(e.attrs().map(|(k, v)| (k.to_string(), json!(v))).collect())).unwrap_or(Value::Null)),
            "tag" => return Ok(json!(element(&node).map(|e| e.name().to_string()))),
            "namespace" => return Ok(json!(element(&node).map(|e| e.name.ns.to_string()))),
            "kind" => {
                return Ok(json!(match node.value() {
                    Node::Element(e) if matches!(e.name(), "script" | "style") => e.name(),
                    Node::Element(_) => "tag",
                    Node::Text(_) => "text",
                    Node::Comment(_) => "comment",
                    Node::Doctype(_) => "directive",
                    _ => "root",
                }))
            }
            "data" => return Ok(json!(node.value().as_text().map(|t| t.to_string()).or_else(|| node.value().as_comment().map(|c| c.to_string())))),
            // The first address of the element or anything in it, whatever attribute name ends so (data-src, ...).
            "firstAttr" => {
                let name = text(1);
                let exact = node.descendants().find_map(|n| attr(&n, &name).map(str::to_string));
                let near = || node.descendants().find_map(|n| element(&n)?.attrs().find(|(k, _)| k.ends_with(&name)).map(|(_, v)| v.to_string()));
                return Ok(json!(exact.or_else(near)));
            }
            "styleUrl" => {
                static URL: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| Regex::new(r#"url\(\s*['"]?([^'")]+)"#).unwrap());
                let style = node.descendants().find_map(|n| attr(&n, "style").and_then(|s| URL.captures(s)).map(|c| c[1].to_string()));
                return Ok(json!(style.or_else(|| node.descendants().find_map(|n| element(&n).filter(|e| e.name() == "img").and_then(|_| attr(&n, "src")).map(str::to_string)))));
            }
            "children" => {
                let nodes = node.children().filter(element_child).map(|n| n.id()).collect();
                return self.handles(doc, nodes);
            }
            "contents" => {
                let nodes = node.children().map(|n| n.id()).collect();
                return self.handles(doc, nodes);
            }
            "xpath" => return xpath(node, &text(1)).map(|v| json!(v)),
            "parent" => one(node.parent().filter(|p| !p.value().is_document() && !p.value().is_fragment())),
            "next" => one(next_element(&node)),
            "prev" => one(prev_element(&node)),
            "nextNode" => one(node.next_sibling()),
            "prevNode" => one(node.prev_sibling()),
            "documentElement" => one(node.tree().root().children().find(element_child)),
            "remove" => {
                let node = node.id();
                if let Some(mut found) = self.docs.get_mut(&doc).and_then(|d| d.tree.get_mut(node)) {
                    found.detach();
                }
                return Ok(Value::Null);
            }
            "setAttr" => {
                let (node, name, value) = (node.id(), text(1).to_lowercase(), args.get(2).filter(|v| !v.is_null()).map(|_| text(2)));
                self.set_attr(doc, node, &name, value.as_deref());
                return Ok(Value::Null);
            }
            "insert" => {
                let (node, html, place) = (node.id(), text(1), text(2));
                return self.insert(doc, node, &html, &place).map(|_| Value::Null);
            }
            "setText" => {
                let (node, value) = (node.id(), escape_text(&text(1)));
                return self.insert(doc, node, &value, "inner").map(|_| Value::Null);
            }
            _ => return Err(format!("dom.{op}: 지원하지 않아요")),
        };
        match found {
            Some(node) => self.handle(doc, node).map(Value::from),
            None => Ok(Value::Null),
        }
    }

    fn set_attr(&mut self, doc: u32, node: NodeId, name: &str, value: Option<&str>) {
        // An attribute's name type is made by the parser: the names html5ever knows and any other alike.
        let valid = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_:.".contains(c));
        let made = valid.then(|| Html::parse_fragment(&format!("<p {name}=\"\"></p>"))).and_then(|h| h.tree.root().descendants().find_map(|n| n.value().as_element().filter(|e| e.name() == "p").and_then(|e| e.attrs.first().map(|(k, _)| k.clone()))));
        let Some(mut found) = self.docs.get_mut(&doc).and_then(|d| d.tree.get_mut(node)) else { return };
        let Node::Element(el) = found.value() else { return };
        el.attrs.retain(|(key, _)| &*key.local != name);
        if let (Some(key), Some(value)) = (made, value) {
            el.attrs.push((key, value.into()));
            el.attrs.sort_by(|a, b| a.0.cmp(&b.0));
        }
    }

    fn insert(&mut self, doc: u32, node: NodeId, html: &str, place: &str) -> Result<(), String> {
        self.parsed += html.len();
        if self.parsed > HTML_LIMIT {
            return Err("한 번에 읽는 HTML이 너무 커요".into());
        }
        let fragment = Html::parse_fragment(html);
        let Some(tree) = self.docs.get_mut(&doc).map(|d| &mut d.tree) else { return Ok(()) };
        let Some(target) = tree.get(node) else { return Ok(()) };
        if place == "inner" {
            let old: Vec<NodeId> = target.children().map(|c| c.id()).collect();
            for child in old {
                if let Some(mut child) = tree.get_mut(child) {
                    child.detach();
                }
            }
        }
        let target = tree.get(node).expect("still there");
        let (parent, before) = match place {
            "inner" | "append" => (node, None),
            "prepend" => (node, target.first_child().map(|c| c.id())),
            _ => {
                let Some(parent) = target.parent() else { return Ok(()) };
                (parent.id(), if place == "after" { target.next_sibling().map(|c| c.id()) } else { Some(node) })
            }
        };
        for child in fragment.root_element().children() {
            append_copy(tree, parent, before, child);
        }
        if place == "replace" {
            if let Some(mut old) = tree.get_mut(node) {
                old.detach();
            }
        }
        Ok(())
    }
}

fn matches_any(scope: Ref, node: Ref, list: &[Complex], work: &Cell<u64>) -> bool {
    let matcher = Matcher { scope, work };
    list.iter().any(|c| if c.positional() { matcher.set(c).iter().any(|n| n.id() == node.id()) } else { matcher.complex(&node, c) })
}

// --- XPath: the part sources use ------------------------------------------------------------------------------------

/// `//div[@class='a'][2]/a/@href`, `.../text()`: steps, names or *, predicates (a place, last(), an attribute or the
/// text equal to or containing something, joined by and/or), `|` between paths. The texts found.
fn xpath(node: Ref, path: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for path in split_outside(path, '|') {
        out.extend(xpath_one(node, path.trim())?);
    }
    Ok(out)
}

fn split_outside(text: &str, by: char) -> Vec<String> {
    let (mut out, mut depth, mut quote, mut current) = (Vec::new(), 0, None, String::new());
    for c in text.chars() {
        match (c, quote) {
            (c, Some(q)) if c == q => quote = None,
            (_, Some(_)) => {}
            ('"' | '\'', None) => quote = Some(c),
            ('[' | '(', None) => depth += 1,
            (']' | ')', None) => depth -= 1,
            (c, None) if c == by && depth == 0 => {
                out.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    out.push(current);
    out
}

fn xpath_value(node: &Ref, expression: &str) -> Option<String> {
    let e = expression.trim();
    if let Some(name) = e.strip_prefix('@') {
        return Some(attr(node, &name.to_lowercase()).unwrap_or("").to_string());
    }
    if let Some(inner) = e.strip_prefix("normalize-space(").and_then(|r| r.strip_suffix(')')) {
        return Some(squeeze(&xpath_value(node, if inner.trim().is_empty() { "." } else { inner })?));
    }
    match e {
        "text()" => return Some(own_text(node)),
        "." | "string()" | "string(.)" => return Some(text_of(node)),
        _ => {}
    }
    let quoted = e.len() >= 2 && ((e.starts_with('\'') && e.ends_with('\'')) || (e.starts_with('"') && e.ends_with('"')));
    quoted.then(|| e[1..e.len() - 1].to_string())
}

fn xpath_test(node: &Ref, test: &str) -> Option<bool> {
    let test = test.trim();
    for (word, any) in [(" or ", true), (" and ", false)] {
        // Split at the word outside quotes and parentheses.
        let marked = test.replace(word, "\u{1}");
        let parts = split_outside(&marked, '\u{1}');
        if parts.len() > 1 {
            let mut results = Vec::new();
            for part in parts {
                results.push(xpath_test(node, &part.replace('\u{1}', word))?);
            }
            return Some(if any { results.contains(&true) } else { !results.contains(&false) });
        }
    }
    if let Some(inner) = test.strip_prefix("not(").and_then(|r| r.strip_suffix(')')) {
        return Some(!xpath_test(node, inner)?);
    }
    let checks: [(&str, fn(&str, &str) -> bool); 3] = [("contains(", |a, b| a.contains(b)), ("starts-with(", |a, b| a.starts_with(b)), ("ends-with(", |a, b| a.ends_with(b))];
    for (name, check) in checks {
        if let Some(inner) = test.strip_prefix(name).and_then(|r| r.strip_suffix(')')) {
            let parts = split_outside(inner, ',');
            return Some(check(&xpath_value(node, parts.first()?)?, &xpath_value(node, parts.get(1)?)?));
        }
    }
    for (sign, equal) in [("!=", false), ("=", true)] {
        if let Some((a, b)) = test.split_once(sign) {
            return Some((xpath_value(node, a)? == xpath_value(node, b)?) == equal);
        }
    }
    if let Some(name) = test.strip_prefix('@') {
        return Some(attr(node, &name.to_lowercase()).is_some());
    }
    test.chars().all(|c| c.is_ascii_alphanumeric() || c == '-').then(|| node.children().any(|c| element(&c).is_some_and(|e| e.name() == test)))
}

fn xpath_one(node: Ref, path: &str) -> Result<Vec<String>, String> {
    let bad = || format!("지원하지 않는 XPath: {path}");
    let mut rest = path;
    let mut current = vec![node];
    if let Some(r) = rest.strip_prefix('.').filter(|r| r.starts_with('/')) {
        rest = r;
    }
    let mut first = true;
    let mut work = 0usize;
    while !rest.is_empty() {
        let deep = rest.starts_with("//");
        rest = if deep { &rest[2..] } else { rest.strip_prefix('/').unwrap_or(rest) };
        let step = split_outside(rest, '/').first().cloned().unwrap_or_default();
        rest = &rest[step.len()..];
        let around = |n: &Ref| -> bool { n.value().is_element() };
        if let Some(name) = step.strip_prefix('@') {
            let nodes: Vec<Ref> = if deep { current.iter().flat_map(|n| n.descendants()).collect() } else { current };
            let name = name.to_lowercase();
            return Ok(nodes.iter().filter_map(|n| attr(n, &name)).map(str::to_string).collect());
        }
        if step == "text()" {
            let nodes: Vec<Ref> = if deep { current.iter().flat_map(|n| n.descendants()).collect() } else { current.iter().flat_map(|n| n.children()).collect() };
            return Ok(nodes.iter().filter_map(|n| n.value().as_text()).map(|t| t.to_string()).collect());
        }
        if step == ".." {
            current = current.iter().filter_map(|n| n.parent()).collect();
            first = false;
            continue;
        }
        let (axis, step) = step.split_once("::").map(|(a, s)| (a.to_string(), s.to_string())).unwrap_or((String::new(), step));
        let name_end = step.find('[').unwrap_or(step.len());
        let name = step[..name_end].trim().to_lowercase();
        if name.is_empty() || !(name == "*" || name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
            return Err(bad());
        }
        let mut tests = Vec::new();
        let mut left = &step[name_end..];
        while let Some(inner) = left.strip_prefix('[') {
            let end = closing(inner).ok_or_else(bad)?;
            tests.push(inner[..end].trim().to_string());
            left = &inner[end + 1..];
        }
        let mut seen = HashSet::new();
        let mut next: Vec<Ref> = Vec::new();
        for from in &current {
            let mut group: Vec<Ref> = match axis.as_str() {
                "following-sibling" => from.next_siblings().filter(around).collect(),
                "preceding-sibling" => from.prev_siblings().filter(around).collect(),
                "parent" => from.parent().into_iter().collect(),
                "ancestor" => from.ancestors().filter(around).collect(),
                "" | "child" | "descendant" if deep || axis == "descendant" => from.descendants().skip(1).filter(around).collect(),
                "" | "child" => from.children().filter(around).collect(),
                _ => return Err(bad()),
            };
            // An absolute path asked on a document begins at its root, on an element at the element itself.
            if first && !deep && path.starts_with('/') && element(from).is_some_and(|e| e.name() == name) {
                group = vec![*from];
            }
            work += group.len();
            if work > 5_000_000 {
                return Err("XPath를 찾는 데 너무 오래 걸려요".into());
            }
            group.retain(|n| name == "*" || element(n).is_some_and(|e| e.name() == name));
            for test in &tests {
                let place = |n: &Ref| {
                    let same = |s: &Ref| element(s).is_some_and(|e| name == "*" || e.name() == name);
                    (n.prev_siblings().filter(same).count() + 1, n.next_siblings().filter(same).count() + 1)
                };
                if let Ok(index) = test.parse::<usize>() {
                    group.retain(|n| if axis.is_empty() { place(n).0 == index } else { true });
                    if !axis.is_empty() {
                        group = group.into_iter().skip(index.saturating_sub(1)).take(1).collect();
                    }
                } else if test == "last()" {
                    group.retain(|n| place(n).1 == 1);
                } else {
                    let mut failed = false;
                    group.retain(|n| {
                        xpath_test(n, test).unwrap_or_else(|| {
                            failed = true;
                            false
                        })
                    });
                    if failed {
                        return Err(bad());
                    }
                }
            }
            next.extend(group.into_iter().filter(|n| seen.insert(n.id())));
        }
        current = next;
        first = false;
    }
    Ok(current.iter().map(text_of).collect())
}

/// Where the bracket opened just before `text` closes.
fn closing(text: &str) -> Option<usize> {
    let (mut depth, mut quote) = (0, None);
    for (at, c) in text.char_indices() {
        match (c, quote) {
            (c, Some(q)) if c == q => quote = None,
            (_, Some(_)) => {}
            ('"' | '\'', None) => quote = Some(c),
            ('[', None) => depth += 1,
            (']', None) if depth == 0 => return Some(at),
            (']', None) => depth -= 1,
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><head><title>T</title></head><body>
      <div class="list a-b" id="top"><a class="item one" href="/1" title="First">첫 번째 <b>작품</b></a><a class="item" href="/2">Second</a><span>끝</span><a href="https://x.example/3.jpg" data-src="/lazy.jpg">Third</a></div>
      <ul><li>가</li><li class="on">나</li><li>다</li><li>라</li></ul><p style="background:url('/bg.png')"></p><p>Status: <i>Ongoing</i></p></body></html>"#;

    struct Page(Dom, u32, Dialect);
    impl Page {
        fn new(html: &str, dialect: Dialect) -> Self {
            let mut dom = Dom::default();
            let root = dom.parse(html, true).unwrap();
            Page(dom, root, dialect)
        }
        fn ask(&mut self, op: &str, args: Value) -> Value {
            self.0.call(op, args.as_array().unwrap(), self.2).unwrap()
        }
        fn texts(&mut self, css: &str) -> Vec<String> {
            let found = self.ask("select", json!([self.1, css]));
            found.as_array().unwrap().iter().map(|h| self.ask("text", json!([h])).as_str().unwrap().to_string()).collect()
        }
    }

    #[test]
    fn plain_css() {
        let mut page = Page::new(PAGE, Dialect::Jsoup);
        for (css, count) in [
            ("a", 3), ("a.item", 2), (".item.one", 1), ("#top > a", 3), ("div a, li", 7), ("a[href]", 3), ("a[href^=/]", 2), ("a[href$='.jpg']", 1), ("a[href*=example]", 1), ("[title=\"First\"]", 1),
            ("[title=first i]", 1), ("div[class|=list]", 0), ("div[class~=a-b]", 1), ("li + li", 3), ("li.on ~ li", 2), ("li:nth-child(2n+1)", 2), ("li:nth-child(odd)", 2), ("li:nth-last-child(1)", 1), ("li:first-child", 1),
            ("li:not(.on)", 3), ("ul:has(> li.on)", 1), ("div:has(li)", 0), ("a:not([title]):not([data-src])", 1), ("a:last-of-type", 1), ("body *", 14), ("a[^data-]", 1), ("html body div#top.list a b", 1), ("p:empty", 1), (":root", 1),
        ] {
            assert_eq!(page.texts(css).len(), count, "{css}");
        }
        assert!(page.0.call("select", &[json!(page.1), json!("a[")], Dialect::Jsoup).is_err());
        assert!(page.0.call("select", &[json!(page.1), json!(":unknown")], Dialect::Jsoup).is_err());
    }

    #[test]
    fn jquery_additions_in_both_dialects() {
        let mut jsoup = Page::new(PAGE, Dialect::Jsoup);
        assert_eq!(jsoup.texts("a:contains(second)"), ["Second"]);
        assert_eq!(jsoup.texts("p:contains(Status:) i"), ["Ongoing"]);
        assert_eq!(jsoup.texts("p:containsOwn(Ongoing)").len(), 0);
        assert_eq!(jsoup.texts("li:matches(^[가나]$)"), ["가", "나"]);
        // jsoup's :eq counts among siblings, cheerio's among what was found.
        assert_eq!(jsoup.texts("a:eq(3)"), ["Third"]);
        assert_eq!(jsoup.texts("li:gt(1)"), ["다", "라"]);
        let mut cheerio = Page::new(PAGE, Dialect::Cheerio);
        assert_eq!(cheerio.texts("a:eq(2)"), ["Third"]);
        assert_eq!(cheerio.texts("a:contains(second)").len(), 0);
        assert_eq!(cheerio.texts("li:last"), ["라"]);
        assert_eq!(cheerio.texts("li:first, li:last"), ["가", "라"]);
        assert_eq!(cheerio.texts("li:even"), ["가", "다"]);
        assert_eq!(cheerio.texts("ul:first li:lt(2)"), ["가", "나"]);
    }

    #[test]
    fn elements_answer_about_themselves() {
        let mut page = Page::new(PAGE, Dialect::Jsoup);
        let top = page.ask("selectFirst", json!([page.1, "#top"]));
        // Asked on an element, the selector may name what is around it, and never gives the element itself.
        assert_eq!(page.ask("select", json!([top, "body a"])).as_array().unwrap().len(), 3);
        assert_eq!(page.ask("select", json!([top, "div"])), json!([]));
        assert_eq!(page.ask("select", json!([top, "> a"])).as_array().unwrap().len(), 3);
        let first = page.ask("selectFirst", json!([top, "a"]));
        assert_eq!(page.ask("text", json!([first])), "첫 번째 작품");
        assert_eq!(page.ask("ownText", json!([first])), "첫 번째 ");
        assert_eq!(page.ask("inner", json!([first])), "첫 번째 <b>작품</b>");
        assert_eq!(page.ask("attr", json!([first, "HREF"])), "/1");
        assert_eq!(page.ask("attr", json!([first, "none"])), Value::Null);
        assert_eq!(page.ask("tag", json!([first])), "a");
        assert_eq!(page.ask("parent", json!([first])), top);
        assert_eq!(page.ask("firstAttr", json!([top, "src"])), "/lazy.jpg");
        assert_eq!(page.ask("styleUrl", json!([page.1])), "/bg.png");
        assert_eq!(page.ask("selectFirst", json!([page.1, ".none"])), Value::Null);
        // The same element is the same number; a number of an earlier call is nothing.
        assert_eq!(page.ask("selectFirst", json!([page.1, "a.one"])), first);
        page.0.clear();
        let root = page.0.parse("<p>new</p>", true).unwrap();
        assert_eq!(page.ask("text", json!([first])), Value::Null);
        assert_eq!(page.ask("text", json!([root])), "new");
    }

    #[test]
    fn changes_to_the_tree() {
        let mut page = Page::new("<div id=a><p>1</p><script>x</script><p class=k>2</p></div>", Dialect::Cheerio);
        let div = page.ask("selectFirst", json!([page.1, "#a"]));
        let script = page.ask("selectFirst", json!([page.1, "script"]));
        page.ask("remove", json!([script]));
        let last = page.ask("selectFirst", json!([page.1, ".k"]));
        page.ask("insert", json!([last, "<i>b</i><i>c</i>", "before"]));
        page.ask("insert", json!([div, "<u>0</u>", "prepend"]));
        page.ask("insert", json!([last, "<b>3</b>", "replace"]));
        page.ask("setAttr", json!([div, "data-x", "5\"<"]));
        page.ask("setAttr", json!([div, "id", null]));
        assert_eq!(page.ask("outer", json!([div])), "<div data-x=\"5&quot;&lt;\"><u>0</u><p>1</p><i>b</i><i>c</i><b>3</b></div>");
        page.ask("setText", json!([div, "<x>"]));
        assert_eq!(page.ask("inner", json!([div])), "&lt;x&gt;");
    }

    #[test]
    fn xpath_paths() {
        let mut page = Page::new(PAGE, Dialect::Jsoup);
        let root = page.1;
        let mut ask = |path: &str| page.ask("xpath", json!([root, path]));
        assert_eq!(ask("//a/@href"), json!(["/1", "/2", "https://x.example/3.jpg"]));
        assert_eq!(ask("//div[@id='top']/a[2]/text()"), json!(["Second"]));
        assert_eq!(ask("//li[contains(@class,'on')]"), json!(["나"]));
        assert_eq!(ask("//li[contains(text(),'다') or @class='on']"), json!(["나", "다"]));
        assert_eq!(ask("//li[last()]"), json!(["라"]));
        assert_eq!(ask("/html/body/ul/li[1]"), json!(["가"]));
        assert_eq!(ask("//li[@class='on']/following-sibling::li"), json!(["다", "라"]));
        assert_eq!(ask("//title | //p/i"), json!(["T", "Ongoing"]));
        assert_eq!(ask("//a[not(@title)][1]/@href"), json!([]));
    }

    #[test]
    fn too_many_elements_is_an_error() {
        let mut page = Page::new(&"<i></i>".repeat(HANDLE_LIMIT + 10), Dialect::Jsoup);
        assert!(page.0.call("select", &[json!(page.1), json!("i")], Dialect::Jsoup).unwrap_err().contains("50000"));
    }

    #[test]
    fn deep_nesting_does_not_end_the_process() {
        let mut page = Page::new(&"<div>".repeat(20_000), Dialect::Jsoup);
        assert!(!page.ask("select", json!([page.1, "div:first-child"])).as_array().unwrap().is_empty());
        page.ask("text", json!([page.1]));
        let body = page.ask("selectFirst", json!([page.1, "body"]));
        page.ask("inner", json!([body]));
    }
}
