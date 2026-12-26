//    Copyright [2026] [Purnendu Kumar]

//    Licensed under the Apache License, Version 2.0 (the "License");
//    you may not use this file except in compliance with the License.
//    You may obtain a copy of the License at

//        http://www.apache.org/licenses/LICENSE-2.0

//    Unless required by applicable law or agreed to in writing, software
//    distributed under the License is distributed on an "AS IS" BASIS,
//    WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
//    See the License for the specific language governing permissions and
//    limitations under the License.

//! Block HTML → canonical nodes, for [`normalize_asset`](crate::normalize_asset).
//!
//! | HTML | Canonical node |
//! |---|---|
//! | `<p>`, `<div>` (no attributes) | their content |
//! | `<p align="center">`, `<div align=…>`, `<center>` | `directive` `align` with `attrs.to` |
//! | `<h1>` … `<h6>`, also with `align` | `heading`, in an `align` directive |
//! | `<details>` with `<summary>` | collapsible `directive` `callout` |
//! | `<video src>`, YouTube / Vimeo `<iframe>` | `directive` `video` with `attrs.src` |
//! | `<img>`, `<a href>`, `<b>`, `<u>`, `<code>`, … in the above | the inline node |
//!
//! An element may open in one HTML block and close in a later one, with
//! Markdown between them. Conversion is all or nothing: if any tag or
//! attribute from an opening tag to its closing tag is not understood, the
//! HTML stays as it was.

use serde_json::{Map, Value, json};

use crate::depth::MAX_NESTING_DEPTH;
use crate::normalize::{
    Tag, delimiters_work, image_node, inline_nodes, line_break, parse_tag, range, t,
};
use crate::parser::decode_entity;

/// Elements open at once in one conversion.
const MAX_OPEN: usize = 8;

/// Convert the HTML in `nodes` and in every block container below them.
pub(crate) fn convert_blocks(nodes: &mut Vec<Value>) {
    // Bounds the work wasted on elements that turn out not to close.
    let mut budget = 200_000;
    walk(nodes, 0, true, &mut budget);
}

fn walk(nodes: &mut Vec<Value>, depth: usize, convert: bool, budget: &mut usize) {
    // Leave room for the levels a conversion adds (each element, then a
    // paragraph, its inlines and their text).
    if convert && depth + MAX_OPEN + 4 <= MAX_NESTING_DEPTH {
        let mut i = 0;
        while i < nodes.len() {
            match convert_at(&nodes[i..], budget) {
                Some((used, new)) => {
                    let originals: Vec<Value> = nodes.drain(i..i + used).collect();
                    let mut new = new;
                    put_back(&mut new, &originals);
                    let n = new.len();
                    nodes.splice(i..i, new);
                    i += n;
                }
                None => i += 1,
            }
        }
    }
    for node in nodes {
        // Whether a list is tight depends on the paragraphs directly in its
        // items, so HTML there is left alone.
        let convert = !matches!(
            t(node),
            "list" | "definition_list" | "list_item" | "_def_body"
        );
        let kind_is_block = matches!(
            t(node),
            "blockquote"
                | "directive"
                | "list"
                | "list_item"
                | "footnote_def"
                | "definition_list"
                | "_def_body"
        );
        if !kind_is_block {
            continue;
        }
        for key in ["children", "items"] {
            if let Some(Value::Array(kids)) = node.get_mut(key) {
                walk(kids, depth + 1, convert, budget);
            }
        }
    }
}

/// Replace the placeholders (indices) left by [`convert_at`] with the
/// original blocks.
fn put_back(new: &mut [Value], originals: &[Value]) {
    for v in new {
        if let Some(k) = v.as_u64() {
            *v = originals[k as usize].clone();
        } else if let Some(Value::Array(kids)) = v.get_mut("children") {
            put_back(kids, originals);
        }
    }
}

/// An open element (the first frame is the surrounding container).
struct Frame {
    name: String,
    attrs: Vec<(String, String)>,
    start: Option<u64>,
    blocks: Vec<Value>,
    inlines: Vec<Value>,
    /// Text of the `<summary>` (in `<details>`).
    summary: Option<String>,
    /// `src` of a `<source>` (in `<video>`).
    source: Option<String>,
}

impl Frame {
    fn new(name: String, attrs: Vec<(String, String)>, start: Option<u64>) -> Self {
        Self {
            name,
            attrs,
            start,
            blocks: Vec::new(),
            inlines: Vec::new(),
            summary: None,
            source: None,
        }
    }

    /// Whether it holds blocks (else only inlines).
    fn holds_blocks(&self) -> bool {
        matches!(self.name.as_str(), "" | "p" | "div" | "center" | "details")
    }

    /// End the paragraph being collected.
    fn flush(&mut self, at: Option<[u64; 2]>) -> Option<()> {
        let kids = trimmed(std::mem::take(&mut self.inlines))?;
        if !kids.is_empty() {
            self.blocks
                .push(node("paragraph", at, vec![("children", json!(kids))]));
        }
        Some(())
    }
}

/// The HTML source of a block: an `html_block`, or a paragraph made only of
/// a `<video>` element (which does not start an HTML block).
fn html_of(block: &Value) -> Option<String> {
    match t(block) {
        "html_block" => block["html"].as_str().map(str::to_string),
        "paragraph" => {
            let kids = block["children"].as_array()?;
            let first = kids.first()?["html"].as_str()?;
            if !matches!(parse_tag(first), Some(Tag::Open { name, .. }) if name == "video") {
                return None;
            }
            let mut html = String::new();
            for k in kids {
                match t(k) {
                    "raw_html" => html.push_str(k["html"].as_str()?),
                    "text" if k["text"].as_str()?.trim().is_empty() => html.push(' '),
                    _ => return None,
                }
            }
            Some(html)
        }
        _ => None,
    }
}

/// Convert the HTML starting at `nodes[0]`. Returns how many nodes it spans
/// and the replacement, in which a number `k` stands for `nodes[k]`.
fn convert_at(nodes: &[Value], budget: &mut usize) -> Option<(usize, Vec<Value>)> {
    html_of(&nodes[0])?;
    let mut stack = vec![Frame::new(String::new(), Vec::new(), None)];
    for (k, block) in nodes.iter().enumerate() {
        let html = html_of(block);
        *budget = budget.checked_sub(1 + html.as_ref().map_or(0, String::len))?;
        let at = range(block);
        match html {
            Some(html) => html_tokens(&html, at, &mut stack)?,
            None => {
                let top = stack.last_mut()?;
                if !top.holds_blocks() || (top.name == "details" && top.summary.is_none()) {
                    return None;
                }
                top.flush(at)?;
                top.blocks.push(json!(k));
            }
        }
        if stack.len() == 1 {
            let mut root = stack.pop()?;
            root.flush(at)?;
            return Some((k + 1, root.blocks));
        }
    }
    None
}

fn html_tokens(html: &str, at: Option<[u64; 2]>, stack: &mut Vec<Frame>) -> Option<()> {
    let mut rest = html;
    while !rest.is_empty() {
        if !rest.starts_with('<') {
            let end = rest.find('<').unwrap_or(rest.len());
            text(&rest[..end], at, stack)?;
            rest = &rest[end..];
            continue;
        }
        let len = tag_len(rest)?;
        match parse_tag(&rest[..len])? {
            Tag::Close(name) => close(&name, at, stack)?,
            Tag::Open {
                name,
                attrs,
                self_closing,
            } => {
                let void = matches!(name.as_str(), "img" | "br" | "hr" | "source");
                if self_closing && !void {
                    return None;
                }
                open(name, attrs, at, stack)?;
            }
        }
        rest = &rest[len..];
    }
    Some(())
}

/// Length of the tag at the start of `s`, minding quoted attribute values.
fn tag_len(s: &str) -> Option<usize> {
    let mut quote = None;
    for (i, b) in s.bytes().enumerate() {
        match (quote, b) {
            (Some(q), _) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(b),
            (None, b'>') => return Some(i + 1),
            _ => {}
        }
    }
    None
}

fn text(s: &str, at: Option<[u64; 2]>, stack: &mut [Frame]) -> Option<()> {
    let top = stack.last_mut()?;
    if s.trim().is_empty() {
        if !top.inlines.is_empty() {
            top.inlines
                .push(node("text", at, vec![("text", json!(" "))]));
        }
        return Some(());
    }
    // Text in `<details>` before its summary, or in a video, has no place.
    if matches!(top.name.as_str(), "video" | "iframe")
        || (top.name == "details" && top.summary.is_none())
    {
        return None;
    }
    let text = collapse(&decode(s));
    top.inlines
        .push(node("text", at, vec![("text", json!(text))]));
    Some(())
}

fn open(
    name: String,
    attrs: Vec<(String, String)>,
    at: Option<[u64; 2]>,
    stack: &mut Vec<Frame>,
) -> Option<()> {
    let top = stack.last_mut()?;
    let first_in_details = top.name == "details" && top.summary.is_none();
    match name.as_str() {
        "img" => {
            if matches!(top.name.as_str(), "video" | "iframe") || first_in_details {
                return None;
            }
            top.inlines.push(node_from(image_node(&attrs)?, at));
        }
        "br" if attrs.is_empty() && !first_in_details => {
            top.inlines.push(line_break(false, at));
        }
        "hr" if attrs.is_empty() && top.holds_blocks() && !first_in_details => {
            top.flush(at)?;
            top.blocks.push(node("hr", at, vec![]));
        }
        "source" if top.name == "video" => {
            if top.source.is_none() {
                top.source = Some(attr(&attrs, "src")?.to_string());
            }
        }
        "summary" if first_in_details && attrs.is_empty() => {
            stack.push(Frame::new(name, attrs, None));
        }
        "p" | "div" | "center" | "details" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "video"
        | "iframe" => {
            if !top.holds_blocks() || first_in_details {
                return None;
            }
            top.flush(at)?;
            stack.push(Frame::new(name, attrs, at.map(|r| r[0])));
        }
        "a" | "b" | "strong" | "i" | "em" | "s" | "del" | "strike" | "sub" | "sup" | "u"
        | "kbd" | "mark" | "code" | "span" => {
            if matches!(top.name.as_str(), "video" | "iframe") || first_in_details {
                return None;
            }
            stack.push(Frame::new(name, attrs, at.map(|r| r[0])));
        }
        _ => return None,
    }
    (stack.len() <= MAX_OPEN).then_some(())
}

fn close(name: &str, at: Option<[u64; 2]>, stack: &mut Vec<Frame>) -> Option<()> {
    if stack.len() < 2 || stack.last()?.name != name {
        return None;
    }
    let mut f = stack.pop()?;
    let span = match (f.start, at) {
        (Some(a), Some([_, b])) => Some([a, b]),
        _ => at,
    };
    let parent = stack.last_mut()?;
    match name {
        "p" | "div" | "center" => {
            f.flush(at)?;
            match alignment(name, &f.attrs)? {
                Some(to) => parent.blocks.push(aligned(to, span, f.blocks)),
                None => parent.blocks.append(&mut f.blocks),
            }
        }
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = name[1..].parse::<u8>().ok()?;
            let mut kids = trimmed(f.inlines)?;
            one_line(&mut kids);
            let heading = node(
                "heading",
                span,
                vec![("level", json!(level)), ("children", json!(kids))],
            );
            match alignment(name, &f.attrs)? {
                Some(to) => parent.blocks.push(aligned(to, span, vec![heading])),
                None => parent.blocks.push(heading),
            }
        }
        "summary" => parent.summary = Some(plain_text(&trimmed(f.inlines)?)?),
        "details" => {
            f.flush(at)?;
            let open = match f.attrs.as_slice() {
                [] => false,
                [(k, _)] if k == "open" => true,
                _ => return None,
            };
            let title = f.summary.filter(|s| !s.is_empty())?;
            parent.blocks.push(directive(
                "callout",
                json!({"kind": "note", "open": open, "title": title}),
                span,
                f.blocks,
            ));
        }
        "video" => {
            const KNOWN: [&str; 11] = [
                "src",
                "title",
                "controls",
                "width",
                "height",
                "poster",
                "preload",
                "autoplay",
                "loop",
                "muted",
                "playsinline",
            ];
            if !f.attrs.iter().all(|(k, _)| KNOWN.contains(&k.as_str())) {
                return None;
            }
            let src = attr(&f.attrs, "src").map(str::to_string).or(f.source)?;
            parent
                .blocks
                .push(video(&src, &f.attrs, name == "video", span)?);
        }
        "iframe" => {
            let src = attr(&f.attrs, "src")?;
            let src = match src.strip_prefix("//") {
                Some(rest) => format!("https://{rest}"),
                None => src.to_string(),
            };
            let host = src.strip_prefix("https://")?.split('/').next()?;
            let host = host.strip_prefix("www.").unwrap_or(host);
            if !matches!(
                host,
                "youtube.com" | "youtube-nocookie.com" | "player.vimeo.com"
            ) {
                return None;
            }
            parent
                .blocks
                .push(video(&src, &f.attrs, name == "video", span)?);
        }
        _ => {
            let mut new = inline_nodes(name, &f.attrs, joined(f.inlines), span).ok()?;
            parent.inlines.append(&mut new);
        }
    }
    Some(())
}

fn attr<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// The alignment an element asks for: `Some(None)` for none, `None` if it
/// has any other attribute.
fn alignment(name: &str, attrs: &[(String, String)]) -> Option<Option<&'static str>> {
    let value = match (name, attrs) {
        ("center", []) => return Some(Some("center")),
        (_, []) => return Some(None),
        ("center", _) => return None,
        (_, [(k, v)]) if k == "align" => v.trim().to_ascii_lowercase(),
        (_, [(k, v)]) if k == "style" => {
            let (prop, value) = v.trim().trim_end_matches(';').split_once(':')?;
            if !prop.trim().eq_ignore_ascii_case("text-align") {
                return None;
            }
            value.trim().to_ascii_lowercase()
        }
        _ => return None,
    };
    match value.as_str() {
        "left" => Some(Some("left")),
        "center" => Some(Some("center")),
        "right" => Some(Some("right")),
        _ => None,
    }
}

fn aligned(to: &str, at: Option<[u64; 2]>, blocks: Vec<Value>) -> Value {
    directive("align", json!({ "to": to }), at, blocks)
}

fn video(
    src: &str,
    attrs: &[(String, String)],
    from_video: bool,
    at: Option<[u64; 2]>,
) -> Option<Value> {
    let src = decode(src.trim());
    if src.is_empty() || src.chars().any(char::is_control) {
        return None;
    }
    let mut m = Map::new();
    m.insert("src".into(), json!(src));
    if let Some(title) = attr(attrs, "title").map(|s| collapse(&decode(s))) {
        let title = title.trim();
        if !title.is_empty() {
            m.insert("title".into(), json!(title));
        }
    }
    // A YouTube `<iframe>` always has a width; it is not the author's choice.
    if from_video && let Some(width) = attr(attrs, "width") {
        let width = width.trim();
        match width.parse::<u32>() {
            Ok(n) => m.insert("width".into(), json!(n)),
            Err(_) if width.ends_with('%') => m.insert("width".into(), json!(width)),
            Err(_) => return None,
        };
    }
    Some(directive("video", Value::Object(m), at, Vec::new()))
}

fn directive(name: &str, attrs: Value, at: Option<[u64; 2]>, children: Vec<Value>) -> Value {
    node(
        "directive",
        at,
        vec![
            ("name", json!(name)),
            ("attrs", attrs),
            ("children", Value::Array(children)),
        ],
    )
}

fn node(kind: &str, at: Option<[u64; 2]>, fields: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    m.insert("t".into(), json!(kind));
    for (k, v) in fields {
        m.insert(k.into(), v);
    }
    node_from(m, at)
}

fn node_from(mut m: Map<String, Value>, at: Option<[u64; 2]>) -> Value {
    if let Some(r) = at {
        m.insert("range".into(), json!(r));
    }
    Value::Object(m)
}

/// Neighbouring text nodes as one.
fn joined(kids: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for k in kids {
        if t(&k) == "text"
            && let Some(prev) = out.last_mut().filter(|p| t(p) == "text")
        {
            let s = [&*prev, &k].map(|n| n["text"].as_str().unwrap_or(""));
            prev["text"] = json!(collapse(&s.concat()));
        } else {
            out.push(k);
        }
    }
    out
}

/// The text of a paragraph or heading: no whitespace or line breaks at its
/// ends, and no whitespace around line breaks. `None` if Markdown would not
/// read its emphasis.
fn trimmed(kids: Vec<Value>) -> Option<Vec<Value>> {
    let mut out: Vec<Value> = Vec::new();
    for mut k in joined(kids) {
        let at_start = out.last().is_none_or(|p| t(p) == "hard_break");
        if t(&k) == "text" && at_start {
            k["text"] = json!(k["text"].as_str().unwrap_or("").trim_start());
            if k["text"] == "" {
                continue;
            }
        } else if t(&k) == "hard_break" {
            if out.is_empty() {
                continue;
            }
            trim_last(&mut out);
        }
        out.push(k);
    }
    while out.last().is_some_and(|k| t(k) == "hard_break") {
        out.pop();
    }
    trim_last(&mut out);
    emphasis_works(&out).then_some(out)
}

fn emphasis_works(nodes: &[Value]) -> bool {
    nodes.iter().enumerate().all(|(i, n)| {
        let prev = i.checked_sub(1).map(|p| &nodes[p]);
        delimiters_work(prev, n, nodes.get(i + 1))
            && n.get("children")
                .and_then(Value::as_array)
                .is_none_or(|c| emphasis_works(c))
    })
}

/// Write the line breaks in a heading as widgets.
fn one_line(nodes: &mut [Value]) {
    for n in nodes {
        if t(n) == "hard_break" {
            *n = line_break(true, range(n));
        } else if let Some(Value::Array(kids)) = n.get_mut("children") {
            one_line(kids);
        }
    }
}

fn trim_last(out: &mut Vec<Value>) {
    if let Some(last) = out.last_mut().filter(|k| t(k) == "text") {
        let s = last["text"].as_str().unwrap_or("").trim_end().to_string();
        if s.is_empty() {
            out.pop();
        } else {
            last["text"] = json!(s);
        }
    }
}

/// The text of a `<summary>`; `None` if it holds more than text and simple
/// formatting.
fn plain_text(kids: &[Value]) -> Option<String> {
    let mut out = String::new();
    for k in kids {
        match t(k) {
            "text" | "code_span" => out.push_str(k["text"].as_str()?),
            "strong" | "em" | "del" | "sub" | "sup" | "widget" => {
                out.push_str(&plain_text(k["children"].as_array()?)?);
            }
            _ => return None,
        }
    }
    Some(collapse(&out).trim().to_string())
}

/// Runs of whitespace as one space, as HTML shows them.
fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if !c.is_ascii_whitespace() {
            out.push(c);
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out
}

/// Resolve character references (`&amp;`).
pub(crate) fn decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        match decode_entity(rest) {
            Some((text, len)) => {
                out.push_str(&text);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}
