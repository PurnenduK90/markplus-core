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
//! | `<br>` | `hard_break` |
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
    normalize_nodes(&mut asset.ast, &mut report.diagnostics, options);
    report
}

const CHILD_ARRAYS: [&str; 3] = ["children", "items", "headers"];

fn t(v: &Value) -> &str {
    v.get("t").and_then(Value::as_str).unwrap_or("")
}

fn range(v: &Value) -> Option<[u64; 2]> {
    let r = v.get("range")?.as_array()?;
    Some([r.first()?.as_u64()?, r.get(1)?.as_u64()?])
}

fn normalize_nodes(
    nodes: &mut Vec<Value>,
    diagnostics: &mut Vec<Diagnostic>,
    options: &NormalizeOptions,
) {
    pair_inline_html(nodes);
    merge_definition_lists(nodes);
    for node in nodes.iter_mut() {
        normalize_node(node, diagnostics, options);
    }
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

fn normalize_node(node: &mut Value, diagnostics: &mut Vec<Diagnostic>, options: &NormalizeOptions) {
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
    if let Some(obj) = node.as_object_mut() {
        for key in CHILD_ARRAYS {
            if let Some(Value::Array(kids)) = obj.get_mut(key) {
                normalize_nodes(kids, diagnostics, options);
            }
        }
        if let Some(Value::Array(rows)) = obj.get_mut("rows") {
            for row in rows {
                if let Value::Array(cells) = row {
                    normalize_nodes(cells, diagnostics, options);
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
enum Tag {
    Open {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    Close(String),
}

/// Parse one HTML tag (`<name a="v">`, `</name>`, `<br/>`); `None` for
/// anything else (comments, several tags, text).
fn parse_tag(html: &str) -> Option<Tag> {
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

/// What an opening tag becomes, if it has a canonical form.
enum Pair {
    Widget(&'static str, Map<String, Value>),
    Node(&'static str),
}

fn pair_for(name: &str, attrs: &[(String, String)]) -> Option<Pair> {
    let plain = attrs.is_empty();
    match name {
        "kbd" if plain => Some(Pair::Widget("kbd", Map::new())),
        "mark" if plain => Some(Pair::Widget("mark", Map::new())),
        "span" => {
            let [(key, style)] = attrs else { return None };
            if key != "style" {
                return None;
            }
            let (prop, value) = style.trim().trim_end_matches(';').split_once(':')?;
            let value = value.trim();
            if prop.trim() != "color" || value.is_empty() || value.contains(';') {
                return None;
            }
            let mut m = Map::new();
            m.insert("value".into(), json!(value));
            Some(Pair::Widget("color", m))
        }
        "b" | "strong" if plain => Some(Pair::Node("strong")),
        "i" | "em" if plain => Some(Pair::Node("em")),
        "s" | "del" | "strike" if plain => Some(Pair::Node("del")),
        "sub" if plain => Some(Pair::Node("sub")),
        "sup" if plain => Some(Pair::Node("sup")),
        _ => None,
    }
}

/// Replace `raw_html` open/close pairs (and `<br>`) in one sibling list with
/// canonical nodes. The nodes between a pair become the new node's children.
fn pair_inline_html(nodes: &mut Vec<Value>) {
    let mut i = 0;
    while i < nodes.len() {
        if t(&nodes[i]) != "raw_html" {
            i += 1;
            continue;
        }
        let tag = nodes[i]["html"].as_str().and_then(parse_tag);
        match tag {
            Some(Tag::Open { name, attrs, .. }) if name == "br" && attrs.is_empty() => {
                let mut m = Map::new();
                m.insert("t".into(), json!("hard_break"));
                if let Some(r) = nodes[i].get("range") {
                    m.insert("range".into(), r.clone());
                }
                nodes[i] = Value::Object(m);
            }
            Some(Tag::Open {
                name,
                attrs,
                self_closing: false,
            }) => {
                if let Some(pair) = pair_for(&name, &attrs)
                    && let Some(j) = matching_close(nodes, i, &name)
                {
                    let start = range(&nodes[i]).map(|r| r[0]);
                    let end = range(&nodes[j]).map(|r| r[1]);
                    let children: Vec<Value> = nodes.drain(i + 1..j).collect();
                    let mut m = Map::new();
                    match pair {
                        Pair::Widget(widget, wattrs) => {
                            m.insert("t".into(), json!("widget"));
                            m.insert("name".into(), json!(widget));
                            m.insert("attrs".into(), Value::Object(wattrs));
                        }
                        Pair::Node(kind) => {
                            m.insert("t".into(), json!(kind));
                        }
                    }
                    m.insert("children".into(), Value::Array(children));
                    if let (Some(a), Some(b)) = (start, end) {
                        m.insert("range".into(), json!([a, b]));
                    }
                    nodes[i] = Value::Object(m);
                    nodes.remove(i + 1); // the closing tag
                }
            }
            _ => {}
        }
        i += 1;
    }
}

/// Index of the `</name>` that closes the `<name>` at `open`, counting nested
/// tags of the same name.
fn matching_close(nodes: &[Value], open: usize, name: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (j, n) in nodes.iter().enumerate().skip(open + 1) {
        if t(n) != "raw_html" {
            continue;
        }
        match n["html"].as_str().and_then(parse_tag) {
            Some(Tag::Open {
                name: other,
                self_closing: false,
                ..
            }) if other == name => depth += 1,
            Some(Tag::Close(other)) if other == name => {
                if depth == 0 {
                    return Some(j);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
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
        assert!(
            pair_for(
                "span",
                &[("style".into(), "color:red; font-weight:bold".into())]
            )
            .is_none()
        );
        assert!(pair_for("span", &[("class".into(), "x".into())]).is_none());
        assert!(pair_for("kbd", &[("class".into(), "x".into())]).is_none());
    }
}
