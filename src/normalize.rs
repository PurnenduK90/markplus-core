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

//! Compat → Canonical AST normalization (TASK-CORE-05, docs/parsing-spec.md §6).
//!
//! [`normalize_asset`] rewrites the legacy constructs that `ParseMode::Compat`
//! accepts into canonical MarkPlus nodes, in place:
//!
//! | Compat node | Canonical node |
//! |---|---|
//! | `blockquote` with `kind` (`> [!NOTE]`) | `directive` `callout` with `attrs.kind` |
//! | `fenced` with an empty `name` (indented code) | `fenced` named `text` |
//! | `link` / `image` with `attrs.wikilink` | plain `link` / `image` to `page-slug.md#section-slug` |
//! | `<kbd>…</kbd>`, `<mark>…</mark>` | `widget` `kbd` / `mark` |
//! | `<span style="color:X">…</span>` | `widget` `color` with `attrs.value = X` |
//! | `<b>`/`<strong>`, `<i>`/`<em>`, `<s>`/`<del>`/`<strike>`, `<sub>`, `<sup>` | `strong`, `em`, `del`, `sub`, `sup` |
//! | `<u>` | `widget` `u` |
//! | `<code>`, `<a href>`, `<img>` | `code_span`, `link`, `image` |
//! | `<br>` | `hard_break` (`widget` `br` in headings and table cells) |
//! | aligned blocks, `<details>`, `<video>`, headings | see the `html` module |
//! | `<hr>` block | `hr` |
//! | loose `list` of one item holding one paragraph | the same list, tight |
//! | adjacent `definition_list`s (both tight or both loose) | one `definition_list` |
//!
//! The last two rows are shapes Markdown cannot write: a blank line that made
//! such a list loose came from a reference definition the AST does not keep,
//! and two definition lists in a row are read back as one.
//!
//! Any other HTML is kept and reported (`normalize.html_kept`). An HTML block
//! always ends with a line break (it lacks one only at the end of a document
//! without a final newline), and one of CommonMark types 1–5 that never meets
//! its end condition (`<!-- …` without `-->`) gets its end marker on a line of
//! its own: unterminated, it would take everything after it, both in the
//! canonical text (where a directive's closing line is kept inside HTML) and
//! in rendered HTML. Leading whitespace on an HTML block's first line is
//! dropped (it is insignificant in HTML; in a container it could turn the
//! block into indented code). New nodes take
//! the range of the source they replace, so ranges still point into the
//! original document. The pass first applies the §1.5 depth cap, so its
//! recursion is bounded.

use crate::canonical::is_punct;
use crate::depth::MAX_NESTING_DEPTH;
use serde_json::{Map, Value, json};

use crate::diagnostics::Diagnostic;
use crate::json::SiteAsset;

/// What [`normalize_asset`] could not convert.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NormalizeReport {
    /// Warnings: `normalize.html_kept` for HTML with no canonical form, and
    /// `nesting.max_depth` if the asset was deeper than the §1.5 cap.
    pub diagnostics: Vec<Diagnostic>,
}

/// Settings for [`normalize_asset_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizeOptions {
    /// Extension given to a wikilink page that has none (`[[My Page]]` →
    /// `my-page` + this). Default `".md"`; `""` gives extension-less links.
    pub wikilink_ext: String,
}

impl Default for NormalizeOptions {
    fn default() -> Self {
        Self {
            wikilink_ext: ".md".to_string(),
        }
    }
}

impl NormalizeOptions {
    /// Set [`wikilink_ext`](Self::wikilink_ext). A missing leading `.` is
    /// added (`"html"` → `".html"`).
    pub fn with_wikilink_ext(mut self, ext: &str) -> Self {
        self.wikilink_ext = match ext {
            "" => String::new(),
            e if e.starts_with('.') => e.to_string(),
            e => format!(".{e}"),
        };
        self
    }
}

/// Rewrite the Compat constructs in `asset` into canonical MarkPlus nodes
/// (see the module documentation). Idempotent: a normalized asset is unchanged
/// by a second call.
pub fn normalize_asset(asset: &mut SiteAsset) -> NormalizeReport {
    normalize_asset_with(asset, &NormalizeOptions::default())
}

/// [`normalize_asset`] with `options`.
pub fn normalize_asset_with(asset: &mut SiteAsset, options: &NormalizeOptions) -> NormalizeReport {
    let mut report = NormalizeReport::default();
    crate::depth::enforce_max_depth(&mut asset.ast, &mut report.diagnostics);
    crate::html::convert_blocks(&mut asset.ast);
    normalize_nodes(&mut asset.ast, &mut report.diagnostics, options, false, 1);
    report
}

const CHILD_ARRAYS: [&str; 3] = ["children", "items", "headers"];

pub(crate) fn t(v: &Value) -> &str {
    v.get("t").and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn range(v: &Value) -> Option<[u64; 2]> {
    let r = v.get("range")?.as_array()?;
    Some([r.first()?.as_u64()?, r.get(1)?.as_u64()?])
}

/// `one_line`: the nodes are in a heading or table cell, whose text cannot
/// hold a line break.
fn normalize_nodes(
    nodes: &mut Vec<Value>,
    diagnostics: &mut Vec<Diagnostic>,
    options: &NormalizeOptions,
    one_line: bool,
    depth: usize,
) {
    pair_inline_html(nodes, one_line, depth);
    merge_definition_lists(nodes);
    for node in nodes.iter_mut() {
        normalize_node(node, diagnostics, options, one_line, depth);
    }
    move_edge_breaks_out(nodes);
    // A paragraph of only `<br>` has nothing left.
    nodes.retain(|n| t(n) != "paragraph" || n["children"].as_array().is_none_or(|c| !c.is_empty()));
}

/// Move line breaks at the edges of emphasis and widgets outside them
/// (`*a<br>*`), where Markdown can write them.
fn move_edge_breaks_out(nodes: &mut Vec<Value>) {
    let is_break = |n: Option<&Value>| n.is_some_and(|n| t(n) == "hard_break");
    let edge_break = |n: &Value| {
        matches!(t(n), "em" | "strong" | "del" | "sub" | "sup" | "widget")
            && n["children"]
                .as_array()
                .is_some_and(|c| is_break(c.first()) || is_break(c.last()))
    };
    if !nodes.iter().any(edge_break) {
        return;
    }
    let mut out = Vec::with_capacity(nodes.len() + 1);
    for mut n in std::mem::take(nodes) {
        if !edge_break(&n) {
            out.push(n);
            continue;
        }
        let mut after = Vec::new();
        if let Some(Value::Array(kids)) = n.get_mut("children") {
            while is_break(kids.first()) {
                out.push(kids.remove(0));
            }
            while is_break(kids.last()) {
                after.extend(kids.pop());
            }
        }
        if t(&n) == "widget" || n["children"].as_array().is_some_and(|c| !c.is_empty()) {
            out.push(n);
        }
        out.append(&mut after);
    }
    *nodes = out;
    tidy(nodes);
}

/// Drop line breaks that end a block's text: they show nothing, and Markdown
/// cannot write them.
fn drop_final_breaks(nodes: &mut Vec<Value>) {
    let mut i = nodes.len();
    while i > 0 {
        i -= 1;
        if t(&nodes[i]) == "hard_break" && nodes.get(i + 1).is_none_or(|n| !is_inline(n)) {
            nodes.remove(i);
        }
    }
}

fn is_inline(node: &Value) -> bool {
    crate::canonical::INLINE.contains(&t(node))
}

/// Merge each `definition_list` into the one before it when both are tight
/// or both loose (loose: a definition holds a paragraph).
fn merge_definition_lists(nodes: &mut Vec<Value>) {
    let loose = |dl: &Value| {
        dl["items"].as_array().is_some_and(|items| {
            items.iter().any(|it| {
                t(it) == "_def_body"
                    && it["children"]
                        .as_array()
                        .is_some_and(|c| c.iter().any(|n| t(n) == "paragraph"))
            })
        })
    };
    let mut i = 1;
    while i < nodes.len() {
        if t(&nodes[i]) == "definition_list"
            && t(&nodes[i - 1]) == "definition_list"
            && loose(&nodes[i]) == loose(&nodes[i - 1])
        {
            let next = nodes.remove(i);
            let end = range(&next).map(|r| r[1]);
            let prev = &mut nodes[i - 1];
            if let (Some(Value::Array(items)), Some(Value::Array(more))) = (
                prev.get_mut("items").map(Value::take),
                next.get("items").cloned(),
            ) {
                let mut items = items;
                items.extend(more);
                prev["items"] = Value::Array(items);
            }
            if let (Some([start, _]), Some(end)) = (range(prev), end) {
                prev["range"] = json!([start, end]);
            }
        } else {
            i += 1;
        }
    }
}

fn normalize_node(
    node: &mut Value,
    diagnostics: &mut Vec<Diagnostic>,
    options: &NormalizeOptions,
    one_line: bool,
    depth: usize,
) {
    match t(node) {
        "blockquote" if node.get("kind").is_some() => {
            let obj = node.as_object_mut().expect("node object");
            let kind = obj.remove("kind").unwrap_or(Value::Null);
            obj.insert("t".into(), json!("directive"));
            obj.insert("name".into(), json!("callout"));
            obj.insert("attrs".into(), json!({ "kind": kind }));
        }
        "fenced" if node["name"] == "" => {
            node["name"] = json!("text");
        }
        "html_block" => {
            let html = node["html"].as_str().unwrap_or("");
            if matches!(parse_tag(html.trim()), Some(Tag::Open { ref name, ref attrs, .. }) if name == "hr" && attrs.is_empty())
            {
                let mut hr = Map::new();
                hr.insert("t".into(), json!("hr"));
                if let Some(r) = node.get("range") {
                    hr.insert("range".into(), r.clone());
                }
                *node = Value::Object(hr);
            } else {
                let missing = missing_html_end(html);
                let what = match missing {
                    Some(end) => format!("HTML block (missing end `{end}` added)"),
                    None => "HTML block".to_string(),
                };
                diagnostics.push(html_kept(node, &what));
                if let Some(Value::String(html)) = node.get_mut("html") {
                    let lead = html.len() - html.trim_start_matches([' ', '\t']).len();
                    html.drain(..lead);
                    if !html.ends_with('\n') {
                        html.push('\n');
                    }
                    if let Some(end) = missing {
                        html.push_str(end);
                        html.push('\n');
                    }
                }
            }
        }
        "raw_html" => diagnostics.push(html_kept(node, "inline HTML")),
        "list" => {
            // A single item holding a single paragraph can only be tight.
            if let Some(Value::Array(items)) = node.get_mut("items")
                && let [item] = items.as_mut_slice()
                && let Some(Value::Array(kids)) = item.get_mut("children")
                && let [para] = kids.as_mut_slice()
                && t(para) == "paragraph"
            {
                let inner = para
                    .get_mut("children")
                    .map(Value::take)
                    .unwrap_or(Value::Array(Vec::new()));
                if let Value::Array(inner) = inner {
                    *kids = inner;
                }
            }
        }
        "link" | "image" if is_wikilink(node) => {
            let obj = node.as_object_mut().expect("node object");
            if let Some(Value::Object(attrs)) = obj.get_mut("attrs") {
                attrs.remove("wikilink");
                if attrs.is_empty() {
                    obj.remove("attrs");
                }
            }
            let key = if obj.get("t") == Some(&json!("link")) {
                "href"
            } else {
                "src"
            };
            if let Some(Value::String(target)) = obj.get(key) {
                let rewritten = wikilink_target(target, &options.wikilink_ext);
                obj.insert(key.into(), json!(rewritten));
            }
        }
        _ => {}
    }
    let one_line = one_line || t(node) == "heading";
    let holds_text_block = !is_inline(node);
    if let Some(obj) = node.as_object_mut() {
        for key in CHILD_ARRAYS {
            if let Some(Value::Array(kids)) = obj.get_mut(key) {
                normalize_nodes(
                    kids,
                    diagnostics,
                    options,
                    one_line || key == "headers",
                    depth + 1,
                );
                if holds_text_block {
                    drop_final_breaks(kids);
                }
            }
        }
        if let Some(Value::Array(rows)) = obj.get_mut("rows") {
            for row in rows {
                if let Value::Array(cells) = row {
                    normalize_nodes(cells, diagnostics, options, true, depth + 1);
                }
            }
        }
    }
}

fn is_wikilink(node: &Value) -> bool {
    node.get("attrs")
        .and_then(|a| a.get("wikilink"))
        .is_some_and(|w| w == &json!(true))
}

fn html_kept(node: &Value, what: &str) -> Diagnostic {
    Diagnostic::warning(
        "normalize.html_kept",
        format!("{what} has no canonical MarkPlus form and is kept as HTML"),
        range(node).map(|[a, b]| [a as usize, b as usize]),
    )
}

/// Whether an HTML block is of CommonMark types 1–5, which end at a marker
/// (`-->`, `</pre>`, …) rather than at a blank line (types 6–7).
pub(crate) fn html_ends_at_marker(html: &str) -> bool {
    let lower = html.trim_start().to_ascii_lowercase();
    ["<pre", "<script", "<style", "<textarea"]
        .iter()
        .any(|tag| {
            lower.starts_with(tag)
                && (lower.len() == tag.len()
                    || lower[tag.len()..].starts_with(|c: char| c.is_whitespace() || c == '>'))
        })
        || lower.starts_with("<!--")
        || lower.starts_with("<?")
        || lower.starts_with("<![cdata[")
        || (lower.starts_with("<!") && lower[2..].starts_with(|c: char| c.is_ascii_alphabetic()))
}

/// The end marker an HTML block of CommonMark types 1–5 lacks (`-->` for
/// `<!-- …`), if it never meets its end condition. Such a block runs to the
/// end of its container.
pub(crate) fn missing_html_end(html: &str) -> Option<&'static str> {
    let lower = html.trim_start().to_ascii_lowercase();
    for (tag, end) in [
        ("<pre", "</pre>"),
        ("<script", "</script>"),
        ("<style", "</style>"),
        ("<textarea", "</textarea>"),
    ] {
        if lower.starts_with(tag)
            && lower[tag.len()..].starts_with(|c: char| c.is_whitespace() || c == '>')
        {
            let closed = ["</pre>", "</script>", "</style>", "</textarea>"]
                .iter()
                .any(|e| lower.contains(e));
            return (!closed).then_some(end);
        }
    }
    let open = |start: &str, end: &'static str| {
        (lower.starts_with(start) && !lower[start.len()..].contains(end)).then_some(end)
    };
    if lower.starts_with("<!--") {
        return open("<!--", "-->");
    }
    if lower.starts_with("<?") {
        return open("<?", "?>");
    }
    if lower.starts_with("<![cdata[") {
        return open("<![cdata[", "]]>");
    }
    if lower.starts_with("<!") && lower[2..].starts_with(|c: char| c.is_ascii_alphabetic()) {
        return open("<!", ">");
    }
    None
}

// ── Wikilink targets ─────────────────────────────────────────────────────

/// `Design Notes#Mixer` → `design-notes.md#mixer` (with `ext = ".md"`). A
/// page with a file extension (`diagram.png`, `notes.md`) keeps its name; a
/// page-less target (`#Section`) links within the document.
fn wikilink_target(target: &str, ext: &str) -> String {
    let (page, fragment) = match target.split_once('#') {
        Some((p, f)) => (p.trim(), Some(f)),
        None => (target.trim(), None),
    };
    let mut out = if page.is_empty() {
        String::new()
    } else if has_extension(page) {
        page.to_string()
    } else {
        let segments: Vec<String> = page.split('/').map(slug).collect();
        format!("{}{ext}", segments.join("/"))
    };
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(&slug(f));
    }
    // A target spanning lines has no Markdown form; encode its line breaks
    // and other control characters.
    out.chars()
        .map(|c| {
            if c.is_control() {
                format!("%{:02X}", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}

fn has_extension(page: &str) -> bool {
    let last = page.rsplit('/').next().unwrap_or(page);
    last.rsplit_once('.').is_some_and(|(base, ext)| {
        !base.is_empty()
            && !ext.is_empty()
            && ext.len() <= 5
            && ext.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

/// Lower-case, words joined by `-`, other punctuation dropped (GitHub-style
/// heading anchors).
fn slug(s: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in s.trim().chars() {
        if c.is_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.extend(c.to_lowercase());
        } else if c.is_whitespace() || c == '-' || c == '_' {
            dash = true;
        }
    }
    out
}

// ── Inline HTML pairs ────────────────────────────────────────────────────

#[derive(Debug, PartialEq)]
pub(crate) enum Tag {
    Open {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    Close(String),
}

/// Parse one HTML tag (`<name a="v">`, `</name>`, `<br/>`); `None` for
/// anything else (comments, several tags, text).
pub(crate) fn parse_tag(html: &str) -> Option<Tag> {
    let inner = html.strip_prefix('<')?.strip_suffix('>')?;
    if let Some(name) = inner.strip_prefix('/') {
        let name = name.trim_end();
        return (!name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric()))
            .then(|| Tag::Close(name.to_ascii_lowercase()));
    }
    let (inner, self_closing) = match inner.strip_suffix('/') {
        Some(rest) => (rest, true),
        None => (inner, false),
    };
    let name_len = inner
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric())
        .count();
    if name_len == 0 || !inner.as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    let name = inner[..name_len].to_ascii_lowercase();
    let mut rest = &inner[name_len..];
    let mut attrs = Vec::new();
    loop {
        let trimmed = rest.trim_start();
        if trimmed.is_empty() {
            break;
        }
        if trimmed.len() == rest.len() {
            return None; // attributes must be separated by whitespace
        }
        let key_len = trimmed
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(trimmed.len());
        if key_len == 0 {
            return None;
        }
        let key = trimmed[..key_len].to_ascii_lowercase();
        let after = trimmed[key_len..].trim_start();
        if let Some(v) = after.strip_prefix('=') {
            let v = v.trim_start();
            let (value, tail) = match v.chars().next() {
                Some(q @ ('"' | '\'')) => {
                    let end = v[1..].find(q)?;
                    (&v[1..1 + end], &v[2 + end..])
                }
                _ => {
                    let end = v.find(char::is_whitespace).unwrap_or(v.len());
                    (&v[..end], &v[end..])
                }
            };
            attrs.push((key, value.to_string()));
            rest = tail;
        } else {
            attrs.push((key, String::new()));
            rest = &trimmed[key_len..];
        }
    }
    Some(Tag::Open {
        name,
        attrs,
        self_closing,
    })
}

/// The canonical node (without `range`) for a simple inline element, or its
/// children back if it has none.
pub(crate) fn inline_node(
    name: &str,
    attrs: &[(String, String)],
    children: Vec<Value>,
) -> Result<Map<String, Value>, Vec<Value>> {
    let plain = attrs.is_empty();
    let mut m = Map::new();
    let kind = match name {
        "b" | "strong" if plain => "strong",
        "i" | "em" if plain => "em",
        "s" | "del" | "strike" if plain => "del",
        "sub" if plain => "sub",
        "sup" if plain => "sup",
        "kbd" | "mark" | "u" if plain => {
            m.insert("name".into(), json!(name));
            m.insert("attrs".into(), json!({}));
            "widget"
        }
        "span" => {
            let Some(color) = span_color(attrs) else {
                return Err(children);
            };
            m.insert("name".into(), json!("color"));
            m.insert("attrs".into(), json!({ "value": color }));
            "widget"
        }
        "code" if plain => {
            let [only] = children.as_slice() else {
                return Err(children);
            };
            let text = only["text"].as_str().unwrap_or("");
            // A code span's text is one line without outer spaces.
            if t(only) != "text" || text.is_empty() || text.trim() != text || text.contains('\n') {
                return Err(children);
            }
            m.insert("t".into(), json!("code_span"));
            m.insert("text".into(), json!(text));
            return Ok(m);
        }
        "a" => {
            let Some(fields) = link_fields(attrs, "href", &["target", "rel"]) else {
                return Err(children);
            };
            // Links do not nest, and an empty one shows nothing.
            if children.is_empty() || contains_link(&children) {
                return Err(children);
            }
            m = fields;
            "link"
        }
        _ => return Err(children),
    };
    m.insert("t".into(), json!(kind));
    m.insert("children".into(), Value::Array(children));
    Ok(m)
}

/// The canonical `image` node (without `range`) for an `<img>` tag.
pub(crate) fn image_node(attrs: &[(String, String)]) -> Option<Map<String, Value>> {
    let rest: Vec<(String, String)> = attrs.iter().filter(|(k, _)| k != "alt").cloned().collect();
    let mut m = link_fields(&rest, "src", &["width", "height", "loading"])?;
    let alt = attrs
        .iter()
        .find(|(k, _)| k == "alt")
        .map(|(_, v)| crate::html::decode(v))
        .unwrap_or_default();
    let alt = alt.split_whitespace().collect::<Vec<_>>().join(" ");
    let children = if alt.is_empty() {
        json!([])
    } else {
        json!([{ "t": "text", "text": alt }])
    };
    m.insert("t".into(), json!("image"));
    m.insert("children".into(), children);
    Some(m)
}

/// `url_key` (required), `title` and the `extra` attributes of a link or
/// image tag; `None` if it has any other attribute.
fn link_fields(
    attrs: &[(String, String)],
    url_key: &str,
    extra: &[&str],
) -> Option<Map<String, Value>> {
    let mut m = Map::new();
    m.insert("title".into(), json!(""));
    let mut more = Map::new();
    for (k, v) in attrs {
        let v = crate::html::decode(v);
        let v = v.trim();
        if v.chars().any(char::is_control) {
            return None;
        }
        if k == url_key {
            m.insert(url_key.into(), json!(v));
        } else if k == "title" {
            m.insert("title".into(), json!(v));
        } else if extra.contains(&k.as_str()) && !v.is_empty() {
            let number = v
                .parse::<u32>()
                .ok()
                .filter(|n| n.to_string() == v)
                .map(|n| json!(n));
            more.insert(k.clone(), number.unwrap_or_else(|| json!(v)));
        } else {
            return None;
        }
    }
    if m.get(url_key)?.as_str()?.is_empty() {
        return None;
    }
    if !more.is_empty() {
        m.insert("attrs".into(), Value::Object(more));
    }
    Some(m)
}

fn contains_link(nodes: &[Value]) -> bool {
    nodes.iter().any(|n| {
        t(n) == "link"
            || n.get("children")
                .and_then(Value::as_array)
                .is_some_and(|c| contains_link(c))
    })
}

/// The color of `<span style="color: X">`, if that is all it sets.
fn span_color(attrs: &[(String, String)]) -> Option<&str> {
    let [(key, style)] = attrs else { return None };
    if key != "style" {
        return None;
    }
    let (prop, value) = style.trim().trim_end_matches(';').split_once(':')?;
    let value = value.trim();
    (prop.trim() == "color" && !value.is_empty() && !value.contains(';')).then_some(value)
}

/// Whether whitespace just inside this element keeps Markdown from reading
/// its delimiters (`** x **`).
fn uses_delimiters(name: &str) -> bool {
    matches!(
        name,
        "b" | "strong" | "i" | "em" | "s" | "del" | "strike" | "sub" | "sup"
    )
}

/// The nodes for an inline element: [`inline_node`], with whitespace and line
/// breaks at the edges of emphasis moved outside it.
pub(crate) fn inline_nodes(
    name: &str,
    attrs: &[(String, String)],
    mut children: Vec<Value>,
    at: Option<[u64; 2]>,
) -> Result<Vec<Value>, Vec<Value>> {
    let (mut before, mut after) = (Vec::new(), Vec::new());
    if uses_delimiters(name) && attrs.is_empty() {
        while let Some(first) = children.first_mut() {
            if t(first) == "hard_break" {
                before.push(children.remove(0));
                continue;
            }
            let text = first["text"].as_str().unwrap_or("").to_string();
            let rest = text.trim_start();
            if t(first) != "text" || rest.len() == text.len() {
                break;
            }
            let mut space = first.clone();
            space["text"] = json!(text[..text.len() - rest.len()]);
            before.push(space);
            first["text"] = json!(rest);
            if rest.is_empty() {
                children.remove(0);
            }
        }
        while let Some(last) = children.last_mut() {
            if t(last) == "hard_break" {
                after.extend(children.pop());
                continue;
            }
            let text = last["text"].as_str().unwrap_or("").to_string();
            let rest = text.trim_end();
            if t(last) != "text" || rest.len() == text.len() {
                break;
            }
            let mut space = last.clone();
            space["text"] = json!(text[rest.len()..]);
            after.push(space);
            last["text"] = json!(rest);
            if rest.is_empty() {
                children.pop();
            }
        }
        after.reverse();
        if children.is_empty() {
            before.append(&mut after);
            return Ok(before);
        }
    }
    let mut m = inline_node(name, attrs, children)?;
    if let Some(r) = at {
        m.insert("range".into(), json!(r));
    }
    before.push(Value::Object(m));
    before.append(&mut after);
    Ok(before)
}

/// Whether the delimiters of emphasis `node` are read as such between its
/// neighbours: a letter outside with punctuation inside (`a**(b)**`) is not.
pub(crate) fn delimiters_work(prev: Option<&Value>, node: &Value, next: Option<&Value>) -> bool {
    if !matches!(t(node), "em" | "strong" | "del") {
        return true;
    }
    let edge = |n: Option<&Value>, end: bool| -> Option<char> {
        let s = n.filter(|n| t(n) == "text")?["text"].as_str()?;
        if end {
            s.chars().last()
        } else {
            s.chars().next()
        }
    };
    let word = |c: Option<char>| c.is_some_and(|c| !c.is_whitespace() && !is_punct(c));
    let kids = node["children"].as_array().map_or(&[][..], Vec::as_slice);
    (!word(edge(prev, true)) || word(edge(kids.first(), false)))
        && (!word(edge(next, false)) || word(edge(kids.last(), true)))
}

/// A line break; in one-line text a `br` widget.
pub(crate) fn line_break(one_line: bool, at: Option<[u64; 2]>) -> Value {
    let mut node = if one_line {
        json!({ "t": "widget", "name": "br", "attrs": {}, "children": [] })
    } else {
        json!({ "t": "hard_break" })
    };
    if let Some(r) = at {
        node["range"] = json!(r);
    }
    node
}

/// Join neighbouring text nodes, and drop the whitespace around line breaks
/// (`a<br>` at a line end is followed by a newline).
fn tidy(nodes: &mut Vec<Value>) {
    let mut out: Vec<Value> = Vec::with_capacity(nodes.len());
    for mut n in std::mem::take(nodes) {
        match t(&n) {
            "text" => {
                let s = n["text"].as_str().unwrap_or("").to_string();
                match out.last_mut() {
                    Some(p) if t(p) == "hard_break" => n["text"] = json!(s.trim_start()),
                    Some(p) if t(p) == "text" => {
                        p["text"] = json!(format!("{}{s}", p["text"].as_str().unwrap_or("")));
                        if let (Some([a, _]), Some([_, b])) = (range(p), range(&n)) {
                            p["range"] = json!([a, b]);
                        }
                        continue;
                    }
                    _ => {}
                }
                if n["text"] != "" {
                    out.push(n);
                }
            }
            "hard_break" => {
                if let Some(p) = out.last_mut().filter(|p| t(p) == "text") {
                    p["text"] = json!(p["text"].as_str().unwrap_or("").trim_end());
                    if p["text"] == "" {
                        out.pop();
                    }
                }
                out.push(n);
            }
            _ => out.push(n),
        }
    }
    *nodes = out;
}

/// Replace `raw_html` open/close pairs, `<br>` and `<img>` in one sibling
/// list with canonical nodes. The nodes between a pair become the new node's
/// children. `depth` is the depth of `nodes` in the AST; pairs that would
/// exceed the depth cap stay HTML.
fn pair_inline_html(nodes: &mut Vec<Value>, one_line: bool, depth: usize) {
    if !nodes.iter().any(|n| t(n) == "raw_html") {
        return;
    }
    let mut tags: Vec<Option<(Tag, Option<usize>)>> = nodes
        .iter()
        .map(|n| match t(n) {
            "raw_html" => Some((parse_tag(n["html"].as_str()?)?, None)),
            _ => None,
        })
        .collect();
    // Find each closing tag's partner: the last open tag of that name.
    let mut open: std::collections::HashMap<String, Vec<usize>> = Default::default();
    for i in 0..tags.len() {
        match &tags[i] {
            Some((
                Tag::Open {
                    name,
                    self_closing: false,
                    ..
                },
                _,
            )) => {
                open.entry(name.clone()).or_default().push(i);
            }
            Some((Tag::Close(name), _)) => {
                if let Some(o) = open.get_mut(name).and_then(Vec::pop)
                    && let Some((_, close)) = &mut tags[o]
                {
                    *close = Some(i);
                }
            }
            _ => {}
        }
    }
    *nodes = pair_slice(std::mem::take(nodes), &tags, 0, one_line, depth);
}

/// [`pair_inline_html`] for `nodes`, a slice starting at `first` of the list
/// `tags` describes: each node's tag, and the index of its closing tag.
fn pair_slice(
    nodes: Vec<Value>,
    tags: &[Option<(Tag, Option<usize>)>],
    first: usize,
    one_line: bool,
    depth: usize,
) -> Vec<Value> {
    let end = first + nodes.len();
    let mut out: Vec<Value> = Vec::with_capacity(nodes.len());
    let mut changed = false;
    let mut nodes = nodes.into_iter();
    let mut i = first;
    while let Some(node) = nodes.next() {
        let at = range(&node);
        let k = i;
        i += 1;
        match &tags[k] {
            Some((Tag::Open { name, attrs, .. }, _)) if name == "br" && attrs.is_empty() => {
                out.push(line_break(one_line, at));
                changed = true;
            }
            Some((Tag::Open { name, attrs, .. }, _)) if name == "img" => {
                out.push(match image_node(attrs) {
                    Some(mut m) => {
                        if let Some(r) = at {
                            m.insert("range".into(), json!(r));
                        }
                        Value::Object(m)
                    }
                    None => node,
                });
            }
            Some((Tag::Open { name, attrs, .. }, Some(close)))
                if *close < end && depth < MAX_NESTING_DEPTH && has_inline_form(name, attrs) =>
            {
                let children: Vec<Value> = nodes.by_ref().take(close - k - 1).collect();
                let closing = nodes.next();
                i = close + 1;
                let at = at
                    .zip(closing.as_ref().and_then(range))
                    .map(|(a, b)| [a[0], b[1]]);
                // Inner tags first: what an element may hold depends on what
                // they become.
                let children = pair_slice(children, tags, k + 1, one_line, depth + 1);
                let next = nodes.as_slice().first();
                let new = inline_nodes(name, attrs, children.clone(), at)
                    .ok()
                    .filter(|new| {
                        (0..new.len()).all(|n| {
                            let prev = n.checked_sub(1).map(|p| &new[p]).or(out.last());
                            delimiters_work(prev, &new[n], new.get(n + 1).or(next))
                        })
                    });
                match new {
                    Some(new) => {
                        changed = true;
                        out.extend(new);
                    }
                    None => {
                        out.push(node);
                        out.extend(children);
                        out.extend(closing);
                    }
                }
            }
            _ => out.push(node),
        }
    }
    if changed {
        tidy(&mut out);
    }
    out
}

/// Whether [`inline_node`] can succeed for this tag, with suitable children.
fn has_inline_form(name: &str, attrs: &[(String, String)]) -> bool {
    match name {
        "span" => span_color(attrs).is_some(),
        "a" => link_fields(attrs, "href", &["target", "rel"]).is_some(),
        "b" | "strong" | "i" | "em" | "s" | "del" | "strike" | "sub" | "sup" | "kbd" | "mark"
        | "u" | "code" => attrs.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::SiteAsset;

    #[test]
    fn wikilink_targets_become_markdown_paths() {
        assert_eq!(
            wikilink_target("Design Notes#Mixer", ".md"),
            "design-notes.md#mixer"
        );
        assert_eq!(wikilink_target("diagram.png", ".md"), "diagram.png");
        assert_eq!(wikilink_target("#Local Section", ".md"), "#local-section");
        assert_eq!(
            wikilink_target("Folder/My Page", ".md"),
            "folder/my-page.md"
        );
        assert_eq!(wikilink_target("v1.2 release", ".md"), "v12-release.md");
        assert_eq!(wikilink_target("a\nb.png", ".md"), "a%0Ab.png");
        assert_eq!(wikilink_target("My Page#Top", ".html"), "my-page.html#top");
        assert_eq!(wikilink_target("My Page", ""), "my-page");
        assert_eq!(wikilink_target("notes.md", ".html"), "notes.md");

        let ext = |e: &str| {
            NormalizeOptions::default()
                .with_wikilink_ext(e)
                .wikilink_ext
        };
        assert_eq!(NormalizeOptions::default().wikilink_ext, ".md");
        assert_eq!(ext("html"), ".html");
        assert_eq!(ext(".htm"), ".htm");
        assert_eq!(ext(""), "");
        assert_eq!(slug("  Hello,  World_again "), "hello-world-again");
    }

    #[test]
    fn html_end_markers() {
        assert_eq!(missing_html_end("<!-- c\n"), Some("-->"));
        assert_eq!(missing_html_end("<!-- c -->\n"), None);
        assert_eq!(missing_html_end("<?x\n"), Some("?>"));
        assert_eq!(missing_html_end("<![CDATA[x\n"), Some("]]>"));
        assert_eq!(missing_html_end("<!DOCTYPE html\n"), Some(">"));
        assert_eq!(missing_html_end("<pre>\nx\n"), Some("</pre>"));
        assert_eq!(missing_html_end("<script src=x>\n</script>\n"), None);
        assert_eq!(missing_html_end("<div>\n"), None);
        assert!(html_ends_at_marker("<style>"));
        assert!(html_ends_at_marker("<pre"));
        assert!(!html_ends_at_marker("<prefix>"));
        assert!(!html_ends_at_marker("<div>"));
    }

    fn normalized(ast: Value) -> (Vec<Value>, Vec<Diagnostic>) {
        let mut asset = SiteAsset::new(None, ast.as_array().cloned().unwrap_or_default());
        let report = normalize_asset(&mut asset);
        (asset.ast, report.diagnostics)
    }

    #[test]
    fn unwritable_shapes_become_canonical() {
        // A loose single-item, single-paragraph list becomes tight.
        let (ast, _) = normalized(json!([{"t": "list", "ordered": false, "items": [
            {"t": "list_item", "children": [{"t": "paragraph", "children": [{"t": "text", "text": "a"}]}]}
        ]}]));
        assert_eq!(
            ast[0]["items"][0]["children"],
            json!([{"t": "text", "text": "a"}])
        );

        // Adjacent definition lists of the same looseness merge; ranges join.
        let dl = |title: &str, range: [u64; 2]| {
            json!({"t": "definition_list", "range": range, "items": [
                {"t": "_def_title", "children": [{"t": "text", "text": title}]},
                {"t": "_def_body", "children": [{"t": "text", "text": "d"}]}
            ]})
        };
        let (ast, _) = normalized(json!([dl("a", [0, 5]), dl("b", [6, 10])]));
        assert_eq!(ast.len(), 1);
        assert_eq!(ast[0]["items"].as_array().map(Vec::len), Some(4));
        assert_eq!(ast[0]["range"], json!([0, 10]));
        let loose = json!({"t": "definition_list", "items": [
            {"t": "_def_title", "children": [{"t": "text", "text": "c"}]},
            {"t": "_def_body", "children": [{"t": "paragraph", "children": []}]}
        ]});
        let (ast, _) = normalized(json!([dl("a", [0, 5]), loose]));
        assert_eq!(ast.len(), 2, "a tight and a loose list stay apart");

        // Unterminated HTML blocks get their end marker and a warning;
        // leading whitespace on the first line goes.
        let (ast, d) =
            normalized(json!([{"t": "html_block", "html": "  <!-- c", "range": [0, 8]}]));
        assert_eq!(ast[0]["html"], "<!-- c\n-->\n");
        assert!(d[0].message.contains("-->"), "{d:?}");
        assert_eq!(d[0].range, Some([0, 8]));
    }

    #[test]
    fn tags_parse() {
        assert_eq!(parse_tag("</kbd>"), Some(Tag::Close("kbd".into())));
        assert_eq!(
            parse_tag("<span style=\"color: red\">"),
            Some(Tag::Open {
                name: "span".into(),
                attrs: vec![("style".into(), "color: red".into())],
                self_closing: false
            })
        );
        assert_eq!(
            parse_tag("<br />"),
            Some(Tag::Open {
                name: "br".into(),
                attrs: vec![],
                self_closing: true
            })
        );
        assert_eq!(
            parse_tag("<input disabled>"),
            Some(Tag::Open {
                name: "input".into(),
                attrs: vec![("disabled".into(), String::new())],
                self_closing: false
            })
        );
        assert_eq!(parse_tag("<!-- c -->"), None);
        assert_eq!(parse_tag("<a\"b>"), None);
        assert_eq!(parse_tag("<a x='1>"), None);
        assert_eq!(parse_tag("</>"), None);
        assert_eq!(parse_tag("<a=1>"), None);
        let attrs = |k: &str, v: &str| vec![(k.to_string(), v.to_string())];
        assert!(!has_inline_form(
            "span",
            &attrs("style", "color:red; font-weight:bold")
        ));
        assert!(!has_inline_form("span", &attrs("class", "x")));
        assert!(!has_inline_form("kbd", &attrs("class", "x")));
    }
}
