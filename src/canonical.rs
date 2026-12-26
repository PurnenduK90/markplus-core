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

//! Canonical MarkPlus emitter (TASK-CORE-05, docs/parsing-spec.md §6).
//!
//! [`to_canonical_markdown`] writes an AST back as MarkPlus text in one fixed
//! style: ATX headings (setext only for multi-line headings), `-` bullets,
//! backtick fences, `*` emphasis, `---` breaks, `{…}` attributes, and
//! backslash escapes for every character that could start syntax. Parsing the
//! output gives the same AST, ranges aside (`tests/canonical.rs` checks this
//! on every spec example, the samples, and random input).
//!
//! Run [`normalize_asset`] first to turn Compat nodes
//! into canonical ones; without it, the emitter writes them in their Compat
//! form (`> [!NOTE]`, `[[…]]` as plain links, raw HTML).
//!
//! Frontmatter is written as the YAML subset the frontmatter parser reads:
//! nested mappings and lists of scalars. A list item that is itself a list or
//! mapping is written as a JSON string.

use serde_json::{Map, Value};

use crate::json::SiteAsset;
use crate::parser::attrs::parse_typed_attr_value;

pub(crate) const INLINE: &[&str] = &[
    "text",
    "em",
    "strong",
    "del",
    "sup",
    "sub",
    "code_span",
    "math_inline",
    "link",
    "image",
    "widget",
    "footnote_ref",
    "task_marker",
    "hard_break",
    "raw_html",
];

/// Recursion guard for hand-built assets; parser output is capped at
/// [`MAX_NESTING_DEPTH`](crate::depth::MAX_NESTING_DEPTH).
const MAX_DEPTH: usize = 4 * crate::depth::MAX_NESTING_DEPTH;

/// Write `asset` (frontmatter and AST) as canonical MarkPlus text.
pub fn to_canonical_markdown(asset: &SiteAsset) -> String {
    let mut out = String::new();
    if let Some(Value::Object(meta)) = &asset.meta
        && !meta.is_empty()
    {
        out.push_str("---\n");
        yaml_map(meta, 0, &mut out);
        out.push_str("---\n");
        if !asset.ast.is_empty() {
            out.push('\n');
        }
    }
    let mut lines = body(&asset.ast, false, 0);
    // Without frontmatter, a leading `---` would open a frontmatter block.
    if out.is_empty() && lines.first().is_some_and(|l| l == "---") {
        lines[0] = "***".into();
    }
    for line in lines {
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn t(v: &Value) -> &str {
    v.get("t").and_then(Value::as_str).unwrap_or("")
}

fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn is_inline(v: &Value) -> bool {
    INLINE.contains(&t(v))
}

// ── Blocks ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum Seg {
    /// A paragraph, or an inline run in a tight container.
    Text,
    Math,
    List {
        ordered: bool,
        alt: bool,
    },
    Other,
}

/// Lines of a sequence of blocks (and, in tight list items and definitions,
/// inline runs). Loose sequences put a blank line between blocks.
fn body(nodes: &[Value], tight: bool, depth: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut prev: Option<Seg> = None;
    let mut prev_ends_ws = false;
    let mut prev_open_html = false;
    let mut prev_html_block = false;
    let mut i = 0;
    while i < nodes.len() {
        if depth > MAX_DEPTH {
            break;
        }
        let node = &nodes[i];
        let open_html = !is_inline(node) && ends_in_open_html(node, depth);
        let (lines, seg, starts_ws, ends_ws) = if is_inline(node) {
            let j = i + nodes[i..].iter().take_while(|n| is_inline(n)).count();
            let run = &nodes[i..j];
            i = j;
            let lines = split_lines(&inline_string(run, Mode::Text, depth));
            (lines, Seg::Text, starts_ws(run), ends_ws(run))
        } else {
            i += 1;
            match t(node) {
                "paragraph" => {
                    let kids = arr(node, "children");
                    let lines = split_lines(&inline_string(kids, Mode::Text, depth));
                    (lines, Seg::Text, starts_ws(kids), ends_ws(kids))
                }
                "math_block" => {
                    let lines = split_lines(&format!("$${}$$", str_of(node, "src")));
                    (lines, Seg::Math, false, false)
                }
                "list" => {
                    let ordered = node["ordered"] == true;
                    let alt = matches!(prev, Some(Seg::List { ordered: o, alt: a }) if o == ordered && !a);
                    (
                        list(node, ordered, alt, depth),
                        Seg::List { ordered, alt },
                        false,
                        false,
                    )
                }
                "hr" => {
                    // Right after a paragraph line, `---` would underline it.
                    let after_text = tight && prev == Some(Seg::Text);
                    let hr = if after_text { "***" } else { "---" };
                    (vec![hr.to_string()], Seg::Other, false, false)
                }
                _ => (block(node, depth), Seg::Other, false, false),
            }
        };
        // Display math splits a paragraph (parsing-spec §4.9); text that
        // touches it with whitespace, or any text in a tight container,
        // was part of the same paragraph, so it is written back joined.
        let glue = match (prev, seg) {
            (Some(Seg::Text), Seg::Math) => tight || prev_ends_ws,
            (Some(Seg::Math), Seg::Text) => tight || starts_ws,
            (Some(Seg::Math), Seg::Math) => tight,
            _ => false,
        };
        if glue && !out.is_empty() && !lines.is_empty() {
            let mut it = lines.into_iter();
            out.last_mut()
                .expect("non-empty")
                .push_str(&it.next().expect("non-empty"));
            out.extend(it);
        } else {
            // An HTML block of types 6–7 ends only at a blank line, so one
            // follows it even in a tight container.
            let after_html = prev_html_block;
            if !out.is_empty() && (!tight || after_html) && !prev_open_html {
                out.push(String::new());
            }
            out.extend(lines);
        }
        prev = Some(seg);
        prev_ends_ws = ends_ws;
        prev_open_html = open_html;
        prev_html_block = !is_inline(node)
            && t(node) == "html_block"
            && !crate::normalize::html_ends_at_marker(str_of(node, "html"));
    }
    out
}

/// Whether `node` ends with an HTML block of types 1–5 that has no end
/// condition (`<!-- …` without `-->`). Such a block runs to the end of its
/// container, so a blank line after the container would become part of it.
fn ends_in_open_html(node: &Value, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    match t(node) {
        "html_block" => crate::normalize::missing_html_end(str_of(node, "html")).is_some(),
        _ => ["children", "items"].iter().any(|key| {
            arr(node, key)
                .last()
                .is_some_and(|last| ends_in_open_html(last, depth + 1))
        }),
    }
}

fn split_lines(s: &str) -> Vec<String> {
    s.split('\n').map(String::from).collect()
}

fn starts_ws(run: &[Value]) -> bool {
    run.first().is_some_and(|n| {
        t(n) == "hard_break"
            || (t(n) == "text" && str_of(n, "text").starts_with(|c: char| c.is_whitespace()))
    })
}

fn ends_ws(run: &[Value]) -> bool {
    run.last().is_some_and(|n| {
        t(n) == "hard_break"
            || (t(n) == "text" && str_of(n, "text").ends_with(|c: char| c.is_whitespace()))
    })
}

/// Prefix `lines` with `first` on the first line and `rest` on the others
/// (blank lines stay empty). A first line that starts with whitespace (an
/// indented HTML block) goes on the next line, after the bare marker: on the
/// marker line its indentation would be taken as padding after the marker.
fn prefixed(out: &mut Vec<String>, first: &str, rest: &str, mut lines: Vec<String>) {
    if lines.first().is_some_and(|l| l.starts_with([' ', '\t'])) {
        lines.insert(0, String::new());
    }
    if lines.is_empty() {
        out.push(first.trim_end().to_string());
        return;
    }
    for (n, l) in lines.into_iter().enumerate() {
        if n == 0 {
            if l.is_empty() {
                out.push(first.trim_end().to_string());
            } else {
                out.push(format!("{first}{l}"));
            }
        } else if l.is_empty() {
            out.push(String::new());
        } else {
            out.push(format!("{rest}{l}"));
        }
    }
}

fn block(node: &Value, depth: usize) -> Vec<String> {
    match t(node) {
        "heading" => heading(node, depth),
        "fenced" => fenced(node),
        "html_block" => {
            let html = str_of(node, "html");
            split_lines(html.strip_suffix('\n').unwrap_or(html))
        }
        "blockquote" => {
            let mut inner = Vec::new();
            if let Some(kind) = node.get("kind").and_then(Value::as_str) {
                inner.push(format!("[!{}]", kind.to_ascii_uppercase()));
            }
            inner.extend(body(arr(node, "children"), false, depth + 1));
            if inner.is_empty() {
                return vec![">".into()];
            }
            inner
                .into_iter()
                .map(|l| {
                    if l.is_empty() {
                        ">".into()
                    } else {
                        format!("> {l}")
                    }
                })
                .collect()
        }
        "directive" => {
            let colons = ":".repeat(3 + directive_depth(arr(node, "children"), depth));
            let mut lines = vec![format!(
                "{colons}{}{}",
                str_of(node, "name"),
                attrs_block(node)
            )];
            let children = arr(node, "children");
            lines.extend(body(children, false, depth + 1));
            // An HTML block (types 6–7) ends only at a blank line; without
            // one it would take the closing line.
            if children.last().is_some_and(|c| t(c) == "html_block") {
                lines.push(String::new());
            }
            lines.push(colons);
            lines
        }
        "footnote_def" => {
            let mut out = Vec::new();
            let first = format!("[^{}]: ", str_of(node, "label"));
            prefixed(
                &mut out,
                &first,
                "    ",
                body(arr(node, "children"), false, depth + 1),
            );
            out
        }
        "table" => table(node, depth),
        "definition_list" => definition_list(node, depth),
        "list" => list(node, node["ordered"] == true, false, depth),
        "paragraph" | "math_block" | "hr" => body(std::slice::from_ref(node), false, depth),
        _ => Vec::new(),
    }
}

/// Levels of directives nested inside `nodes`, so an enclosing directive can
/// use more colons than any inner one.
fn directive_depth(nodes: &[Value], depth: usize) -> usize {
    if depth > MAX_DEPTH {
        return 0;
    }
    let mut best = 0;
    for n in nodes {
        let own = usize::from(t(n) == "directive" || (t(n) == "fenced" && is_raw(n)));
        for key in ["children", "items"] {
            best = best.max(own + directive_depth(arr(n, key), depth + 1));
        }
        best = best.max(own);
    }
    best
}

fn heading(node: &Value, depth: usize) -> Vec<String> {
    let level = node["level"].as_u64().unwrap_or(1).clamp(1, 6) as usize;
    let text = inline_string(arr(node, "children"), Mode::Heading, depth);
    let attrs = attrs_block(node);
    if text.contains('\n') && level <= 2 {
        let mut lines = split_lines(&text);
        if let Some(last) = lines.last_mut() {
            last.push_str(&attrs);
        }
        lines.push(if level == 1 { "===" } else { "---" }.into());
        return lines;
    }
    // ATX: the text follows `## ` on one line, so `1.`, `-`, `>` … at its
    // start cannot open a block and need no escape (`## 1. Intro`).
    let mut text =
        inline_string_with(arr(node, "children"), Mode::Heading, depth, false).replace('\n', " ");
    // A trailing `#` run would be read as the closing sequence.
    if text.ends_with('#') && !ends_escaped(&text[..text.len() - 1]) {
        text.insert(text.len() - 1, '\\');
    }
    let hashes = "#".repeat(level);
    if text.is_empty() {
        vec![format!("{hashes}{attrs}")]
    } else {
        vec![format!("{hashes} {text}{attrs}")]
    }
}

/// Whether a `fenced` node is written as a raw directive (parsing-spec 4.4).
fn is_raw(node: &Value) -> bool {
    let flag = node.get("attrs").and_then(|a| a.get("raw"));
    crate::parser::is_raw_directive(str_of(node, "name"), flag)
}

fn fenced(node: &Value) -> Vec<String> {
    let name = str_of(node, "name");
    let raw = str_of(node, "raw");
    let attrs = attrs_block(node);
    if is_raw(node) {
        // More colons than any line of the body starts with.
        let longest = split_lines(raw)
            .iter()
            .map(|l| l.trim_start().bytes().take_while(|&c| c == b':').count())
            .max()
            .unwrap_or(0);
        let colons = ":".repeat((longest + 1).max(3));
        let mut lines = vec![format!("{colons}{name}{attrs}")];
        if !raw.is_empty() {
            lines.extend(split_lines(raw));
        }
        lines.push(colons);
        return lines;
    }
    let ch = if name.contains('`') || attrs.contains('`') {
        '~'
    } else {
        '`'
    };
    let longest = longest_run(raw, ch);
    let fence = ch.to_string().repeat((longest + 1).max(3));
    // The name is read from the unescaped info string.
    let mut escaped = String::new();
    let chars: Vec<char> = name.chars().collect();
    for (k, &c) in chars.iter().enumerate() {
        let entity = c == '&'
            && chars
                .get(k + 1)
                .is_some_and(|n| n.is_ascii_alphanumeric() || *n == '#');
        if c == '\\' || entity {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    let mut lines = vec![format!("{fence}{escaped}{attrs}")];
    if !raw.is_empty() {
        lines.extend(split_lines(raw));
    }
    lines.push(fence);
    lines
}

fn longest_run(s: &str, ch: char) -> usize {
    let (mut best, mut cur) = (0, 0);
    for c in s.chars() {
        if c == ch {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best
}

fn list(node: &Value, ordered: bool, alt: bool, depth: usize) -> Vec<String> {
    let start = node["start"].as_u64().unwrap_or(1);
    let items = arr(node, "items");
    // Loose list items keep their paragraphs; tight ones hold inlines.
    let loose = items
        .iter()
        .any(|it| arr(it, "children").iter().any(|c| t(c) == "paragraph"));
    let bodies: Vec<Vec<String>> = items
        .iter()
        .map(|item| {
            let mut lines = body(arr(item, "children"), !loose, depth + 1);
            // `- ---` would be one thematic break, not an item holding one.
            if lines.first().is_some_and(|l| l == "---" || l == "***") {
                lines[0] = "___".into();
            }
            lines
        })
        .collect();
    let mut bullet = if alt { "*" } else { "-" };
    // Nested bullets on one line (`- - -`) would read as a thematic break;
    // `+` (used nowhere else) keeps the line mixed.
    if !ordered
        && bodies.iter().any(|lines| {
            lines
                .first()
                .is_some_and(|l| is_thematic_break(&format!("{bullet} {l}")))
        })
    {
        bullet = "+";
    }
    let mut out = Vec::new();
    for (k, lines) in bodies.into_iter().enumerate() {
        let marker = if ordered {
            format!("{}{}", start + k as u64, if alt { ')' } else { '.' })
        } else {
            bullet.to_string()
        };
        if loose && k > 0 && !ends_in_open_html(&items[k - 1], depth) {
            out.push(String::new());
        }
        let indent = " ".repeat(marker.len() + 1);
        prefixed(&mut out, &format!("{marker} "), &indent, lines);
    }
    out
}

/// Three or more of one of `-`, `*`, `_`, and nothing else but spaces and tabs.
fn is_thematic_break(line: &str) -> bool {
    let mut chars = line.chars().filter(|c| !matches!(c, ' ' | '\t'));
    let Some(first) = chars.next() else {
        return false;
    };
    matches!(first, '-' | '*' | '_') && chars.clone().all(|c| c == first) && chars.count() >= 2
}

fn table(node: &Value, depth: usize) -> Vec<String> {
    let row = |cells: &[Value]| -> String {
        let texts: Vec<String> = cells
            .iter()
            .map(|c| escape_pipes(&inline_string(arr(c, "children"), Mode::Cell, depth)))
            .collect();
        format!("| {} |", texts.join(" | "))
    };
    let align: Vec<&str> = arr(node, "align")
        .iter()
        .map(|a| match a.as_str() {
            Some("left") => ":--",
            Some("center") => ":-:",
            Some("right") => "--:",
            _ => "---",
        })
        .collect();
    let mut lines = vec![
        row(arr(node, "headers")),
        format!("| {} |", align.join(" | ")),
    ];
    for r in arr(node, "rows") {
        lines.push(row(r.as_array().map_or(&[][..], Vec::as_slice)));
    }
    lines
}

fn definition_list(node: &Value, depth: usize) -> Vec<String> {
    let items = arr(node, "items");
    let loose = items
        .iter()
        .any(|it| t(it) == "_def_body" && arr(it, "children").iter().any(|c| t(c) == "paragraph"));
    let mut out = Vec::new();
    let mut prev_open_html = false;
    for item in items {
        let open_html = ends_in_open_html(item, depth);
        if t(item) == "_def_body" {
            if loose {
                out.push(String::new());
            }
            let lines = body(arr(item, "children"), !loose, depth + 1);
            prefixed(&mut out, ": ", "  ", lines);
        } else {
            if !out.is_empty() && !prev_open_html {
                out.push(String::new());
            }
            out.extend(split_lines(&inline_string(
                arr(item, "children"),
                Mode::Text,
                depth,
            )));
        }
        prev_open_html = open_html;
    }
    out
}

// ── Inlines ──────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Paragraph text: line starts are escaped.
    Text,
    /// Heading text: like `Text`, and `{` is escaped (a trailing `{…}` would
    /// be the heading's attributes).
    Heading,
    /// Table cell: one line; every `|` gets a backslash afterwards
    /// ([`escape_pipes`]).
    Cell,
}

/// The emphasis delimiter run a node's children would join: its character,
/// and whether the run touches a letter or digit outside, on each side.
#[derive(Clone, Copy)]
struct Run {
    ch: char,
    left_alnum: bool,
    right_alnum: bool,
}

struct Inl {
    out: String,
    line_start: bool,
    mode: Mode,
    /// Inside `_…_` / `__…__`: a `_` that could close must be escaped too.
    underscore: usize,
    /// Escape block markers (`#`, `>`, `-`, `1.`, …) at line starts. Off for
    /// ATX heading text, which follows `## ` and cannot start a block.
    block_markers: bool,
}

fn inline_string(nodes: &[Value], mode: Mode, depth: usize) -> String {
    inline_string_with(nodes, mode, depth, true)
}

fn inline_string_with(nodes: &[Value], mode: Mode, depth: usize, block_markers: bool) -> String {
    let mut w = Inl {
        out: String::new(),
        line_start: true,
        mode,
        underscore: 0,
        block_markers,
    };
    w.seq(nodes, None, depth, true);
    w.out
}

/// Whether `s` ends with an odd number of backslashes (so its next
/// character is escaped).
fn ends_escaped(s: &str) -> bool {
    s.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

/// GFM table cells drop the backslash right before every `|` (even inside
/// code spans and math), so each `|` gets exactly one more.
fn escape_pipes(s: &str) -> String {
    s.replace('|', "\\|")
}

pub(crate) fn is_punct(c: char) -> bool {
    c.is_ascii_punctuation() || (!c.is_ascii() && !c.is_alphanumeric() && !c.is_whitespace())
}

/// Where an emphasis node sits among its siblings.
struct Place {
    first: bool,
    last: bool,
    /// The previous / next sibling is text ending / starting with a letter or digit.
    prev_alnum: bool,
    next_alnum: bool,
    /// Delimiter of the previous sibling, if it is an emphasis node.
    prev_emphasis: Option<char>,
}

/// The delimiter run for an emphasis node. Nested emphasis alternates `*`
/// and `_` (`**_a_**`: `***a***` would be em(strong)), and so do adjacent
/// siblings (`*a*_b_`: `*a**b*` would merge), so that runs never merge or
/// close each other. `_` is used only where it can open and close: it cannot
/// touch a letter or digit outside, and an enclosing `*` run that touches one
/// must not be followed by it.
fn emphasis_run(parent: Option<Run>, at: &Place) -> Run {
    let outside_ok =
        |edge: bool, parent_alnum: Option<bool>, sibling_alnum: bool| match (edge, parent_alnum) {
            (true, Some(alnum)) => !alnum,
            _ => !sibling_alnum,
        };
    let star_parent = |side: fn(&Run) -> bool| parent.filter(|p| p.ch == '*').map(|p| side(&p));
    let left_ok = outside_ok(at.first, star_parent(|p| p.left_alnum), at.prev_alnum)
        && !(at.first && parent.is_none() && at.prev_alnum);
    let right_ok = outside_ok(at.last, star_parent(|p| p.right_alnum), at.next_alnum);
    let mut ch = match parent {
        Some(p) if p.ch == '*' => '_',
        _ => '*',
    };
    if at.prev_emphasis == Some(ch) {
        ch = if ch == '*' { '_' } else { '*' };
    }
    if ch == '_' && !(left_ok && right_ok) {
        ch = '*';
    }
    // With the parent's character the runs merge and share its outside;
    // otherwise the parent's delimiter (punctuation) is the outside.
    let side = |edge: bool, parent_side: Option<bool>, sibling: bool| match (edge, parent) {
        (true, Some(p)) if p.ch == ch => parent_side.unwrap_or(false),
        (true, Some(_)) => false,
        _ => sibling,
    };
    Run {
        ch,
        left_alnum: side(at.first, parent.map(|p| p.left_alnum), at.prev_alnum),
        right_alnum: side(at.last, parent.map(|p| p.right_alnum), at.next_alnum),
    }
}

impl Inl {
    fn seq(&mut self, nodes: &[Value], parent: Option<Run>, depth: usize, block_end: bool) {
        let text_edge = |n: Option<&Value>, end: bool| {
            n.filter(|n| t(n) == "text").and_then(|n| {
                let s = str_of(n, "text");
                if end {
                    s.chars().last()
                } else {
                    s.chars().next()
                }
            })
        };
        let mut prev_emphasis = None;
        for (k, n) in nodes.iter().enumerate() {
            let last = k + 1 == nodes.len();
            let place = Place {
                first: k == 0,
                last,
                // An `_` in the neighbouring text would join an `_` run too.
                prev_alnum: text_edge(k.checked_sub(1).and_then(|p| nodes.get(p)), true)
                    .is_some_and(|c| c.is_alphanumeric() || c == '_'),
                next_alnum: text_edge(nodes.get(k + 1), false)
                    .is_some_and(|c| c.is_alphanumeric() || c == '_'),
                prev_emphasis,
            };
            let run = emphasis_run(parent, &place);
            prev_emphasis = matches!(t(n), "em" | "strong").then_some(run.ch);
            self.node(n, run, depth, block_end && last);
        }
    }

    fn raw(&mut self, s: &str) {
        if !s.is_empty() {
            self.out.push_str(s);
            self.line_start = s.ends_with('\n');
        }
    }

    /// Before a `[`: a preceding `:` or `!` would make a widget or an image.
    fn before_bracket(&mut self) {
        if (self.out.ends_with(':') || self.out.ends_with('!'))
            && !ends_escaped(&self.out[..self.out.len() - 1])
        {
            self.out.insert(self.out.len() - 1, '\\');
        }
    }

    fn node(&mut self, n: &Value, run: Run, depth: usize, block_end: bool) {
        if depth > MAX_DEPTH {
            return;
        }
        let kids = arr(n, "children");
        match t(n) {
            "text" => self.text(str_of(n, "text"), block_end),
            kind @ ("em" | "strong") => {
                let width = if kind == "em" { 1 } else { 2 };
                let d = run.ch.to_string().repeat(width);
                let underscore = usize::from(run.ch == '_');
                self.raw(&d);
                self.underscore += underscore;
                self.seq(kids, Some(run), depth + 1, false);
                self.underscore -= underscore;
                self.raw(&d);
            }
            kind @ ("del" | "sub" | "sup") => {
                let d = match kind {
                    "del" => "~~",
                    "sub" => "~",
                    _ => "^",
                };
                self.raw(d);
                self.seq(kids, None, depth + 1, false);
                self.raw(d);
            }
            "code_span" => self.raw(&code_span(str_of(n, "text"))),
            "math_inline" => {
                // `$ x $` is not math; such a source came from `$$…$$` in an
                // inline-only container, which reads back as inline math.
                let src = str_of(n, "src");
                let display = src.is_empty()
                    || src.starts_with(char::is_whitespace)
                    || src.ends_with(char::is_whitespace);
                let d = if display { "$$" } else { "$" };
                self.raw(&format!("{d}{src}{d}"));
            }
            "link" if autolink(n).is_some() => {
                let target = autolink(n).unwrap_or_default();
                self.raw(&format!("<{target}>"));
            }
            kind @ ("link" | "image") => {
                if kind == "image" {
                    self.raw("![");
                } else {
                    self.before_bracket();
                    self.raw("[");
                }
                self.seq(kids, None, depth + 1, false);
                let target = str_of(n, if kind == "image" { "src" } else { "href" });
                let mut tail = format!("]({}", destination(target));
                let title = str_of(n, "title");
                if !title.is_empty() {
                    tail.push_str(&format!(" \"{}\"", escape_title(title)));
                }
                tail.push(')');
                let tokens = attr_tokens(n);
                if !tokens.is_empty() {
                    tail.push_str(&format!("{{{}}}", tokens.join(" ")));
                }
                self.raw(&tail);
            }
            "widget" => {
                self.raw(":[");
                self.seq(kids, None, depth + 1, false);
                let mut tokens = vec![str_of(n, "name").to_string()];
                tokens.extend(attr_tokens(n));
                self.raw(&format!("]{{{}}}", tokens.join(" ")));
            }
            "footnote_ref" => {
                self.before_bracket();
                self.raw(&format!("[^{}]", str_of(n, "label")));
            }
            "task_marker" => self.raw(if n["checked"] == true { "[x] " } else { "[ ] " }),
            "hard_break" => {
                if self.mode != Mode::Cell {
                    self.raw("\\\n");
                }
            }
            "raw_html" => self.raw(str_of(n, "html")),
            _ => {}
        }
    }

    fn text(&mut self, s: &str, block_end: bool) {
        let segments: Vec<&str> = s.split('\n').collect();
        let count = segments.len();
        for (k, seg) in segments.into_iter().enumerate() {
            if k > 0 {
                // A real line break must not leave an empty line (a blank line
                // ends the paragraph) or end the block (it would be trimmed).
                let line_empty = self.out.is_empty() || self.out.ends_with('\n');
                let blank_next = seg.is_empty() && (k + 1 < count || block_end);
                if line_empty || blank_next {
                    self.out.push_str("&#10;");
                    self.line_start = false;
                } else {
                    self.out.push('\n');
                    self.line_start = true;
                }
            }
            // Whitespace before a line break or at the end of the block would
            // be dropped (or make a hard break); write it as entities.
            let keep = if k + 1 < count || block_end {
                seg.trim_end_matches([' ', '\t'])
            } else {
                seg
            };
            self.segment(keep);
            for c in seg[keep.len()..].chars() {
                self.out.push_str(if c == '\t' { "&#9;" } else { "&#32;" });
                self.line_start = false;
            }
        }
    }

    fn segment(&mut self, seg: &str) {
        let chars: Vec<char> = seg.chars().collect();
        let mut escape_at = vec![false; chars.len()];
        let mut i = 0;
        if self.line_start {
            while i < chars.len() && matches!(chars[i], ' ' | '\t') {
                self.out
                    .push_str(if chars[i] == '\t' { "&#9;" } else { "&#32;" });
                i += 1;
            }
            if i < chars.len() {
                if self.mode != Mode::Cell && self.block_markers {
                    match chars[i] {
                        '#' | '>' | '-' | '+' | '=' | ':' => escape_at[i] = true,
                        d if d.is_ascii_digit() => {
                            let digits =
                                chars[i..].iter().take_while(|c| c.is_ascii_digit()).count();
                            if digits <= 9
                                && matches!(chars.get(i + digits), Some('.' | ')'))
                                && matches!(chars.get(i + digits + 1), None | Some(' ' | '\t'))
                            {
                                escape_at[i + digits] = true;
                            }
                        }
                        _ => {}
                    }
                }
                self.line_start = false;
            }
        } else if !chars.is_empty() {
            let after = |c: char| self.out.ends_with(c);
            // `[^a]` + `: x` would be a footnote definition; `]` + `(…)` a
            // link; `)` or `>` + `{…}` the link's attributes.
            // Check ASCII suffixes BEFORE slicing `self.out[..len - 1]` so a
            // preceding multi-byte UTF-8 character never panics on a mid-char index.
            if ((matches!(chars[0], ':' | '(') && after(']'))
                || (chars[0] == '{' && (after(')') || after('>'))))
                && !ends_escaped(&self.out[..self.out.len() - 1])
            {
                escape_at[0] = true;
            }
        }
        mark_autolinks(&chars, &mut escape_at);
        for j in i..chars.len() {
            let c = chars[j];
            let prev = j.checked_sub(1).map(|p| chars[p]);
            let next = chars.get(j + 1).copied();
            let escape = escape_at[j]
                || match c {
                    '\\' | '`' | '*' | '[' | ']' | '<' | '~' | '^' | '$' => true,
                    '|' => self.mode != Mode::Cell,
                    '{' => self.mode == Mode::Heading,
                    '_' => {
                        // CommonMark flanking: escape a `_` that could open
                        // emphasis (or close one inside `_…_`). Past the ends
                        // of the text is a delimiter, bracket or line edge,
                        // taken as punctuation (the cautious choice).
                        let space = |c: Option<char>| c.is_some_and(char::is_whitespace);
                        let punct = |c: Option<char>| c.is_none_or(is_punct);
                        let left = !space(next) && (!punct(next) || space(prev) || punct(prev));
                        let right = !space(prev) && (!punct(prev) || space(next) || punct(next));
                        let can_open = left && (!right || punct(prev));
                        let can_close = right && (!left || punct(next));
                        can_open || (self.underscore > 0 && can_close)
                    }
                    '&' => next.is_some_and(|n| n.is_ascii_alphanumeric() || n == '#'),
                    _ => false,
                };
            if escape {
                self.out.push('\\');
            }
            self.out.push(c);
        }
        if !chars.is_empty() {
            self.line_start = false;
        }
    }
}

/// Mark one punctuation character in every span the parser would turn into a
/// GFM extended autolink (`www.`, `http://`, `https://`, `ftp://`, `a@b.c`);
/// an escape splits the text, so the span is no longer one.
fn mark_autolinks(chars: &[char], escape_at: &mut [bool]) {
    let starts = |j: usize, s: &str| {
        s.chars()
            .enumerate()
            .all(|(k, c)| chars.get(j + k) == Some(&c))
    };
    for j in 0..chars.len() {
        let boundary = j == 0 || {
            let p = chars[j - 1];
            p.is_whitespace() || matches!(p, '*' | '_' | '~' | '(')
        };
        if boundary {
            if starts(j, "www.") {
                escape_at[j + 3] = true;
            }
            for scheme in ["http://", "https://", "ftp://"] {
                if starts(j, scheme) {
                    escape_at[j + scheme.len() - 3] = true;
                }
            }
        }
        if chars[j] == '@'
            && j > 0
            && (chars[j - 1].is_ascii_alphanumeric()
                || matches!(chars[j - 1], '.' | '_' | '+' | '-'))
            && chars.get(j + 1).is_some_and(char::is_ascii_alphanumeric)
        {
            escape_at[j] = true;
        }
    }
}

/// The `<…>` form of a link that is a CommonMark autolink: no attributes or
/// title, and its text is its URI (`scheme:…`) or, for `mailto:`, its email.
fn autolink(n: &Value) -> Option<String> {
    if n.get("id").is_some() || n.get("classes").is_some() || n.get("attrs").is_some() {
        return None;
    }
    if !str_of(n, "title").is_empty() {
        return None;
    }
    let [text] = arr(n, "children") else {
        return None;
    };
    if t(text) != "text" {
        return None;
    }
    let (text, href) = (str_of(text, "text"), str_of(n, "href"));
    let clean = |s: &str| {
        !s.is_empty()
            && !s
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || c == '<' || c == '>')
    };
    if href == text && clean(text) {
        let (scheme, _) = text.split_once(':')?;
        let ok = (2..=32).contains(&scheme.len())
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
        return ok.then(|| text.to_string());
    }
    let email = href.strip_prefix("mailto:")?;
    let (local, domain) = email.split_once('@')?;
    let local_ok = !local.is_empty()
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".!#$%&'*+/=?^_`{|}~-".contains(c));
    let domain_ok = domain.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    });
    (email == text && local_ok && domain_ok).then(|| email.to_string())
}

fn code_span(text: &str) -> String {
    // Backtick run lengths present in the text (`runs[n]`).
    let mut runs = vec![false; text.len() + 2];
    let mut cur = 0;
    for c in text.chars().chain(std::iter::once('\0')) {
        if c == '`' {
            cur += 1;
        } else if cur > 0 {
            runs[cur] = true;
            cur = 0;
        }
    }
    let n = (1..).find(|&n| !runs[n]).expect("a free run length");
    let fence = "`".repeat(n);
    let pad = text.starts_with('`')
        || text.ends_with('`')
        || (text.starts_with(' ') && text.ends_with(' ') && text.chars().any(|c| c != ' '));
    if pad {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

fn destination(url: &str) -> String {
    let angle = url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control());
    let mut out = String::new();
    if angle {
        out.push('<');
    }
    for c in url.chars() {
        let escape = if angle {
            matches!(c, '<' | '>' | '\\' | '&')
        } else {
            matches!(c, '<' | '>' | '\\' | '&' | '(' | ')')
        };
        if escape {
            out.push('\\');
        }
        out.push(c);
    }
    if angle {
        out.push('>');
    }
    out
}

fn escape_title(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if matches!(c, '"' | '\\' | '&') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

// ── Attributes ───────────────────────────────────────────────────────────

/// ` {…}` for a heading, fence or directive, or `""` without attributes.
fn attrs_block(node: &Value) -> String {
    let tokens = attr_tokens(node);
    if tokens.is_empty() {
        String::new()
    } else {
        format!(" {{{}}}", tokens.join(" "))
    }
}

fn attr_tokens(node: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(id) = node.get("id").and_then(Value::as_str) {
        out.push(format!("#{}", escape_token(id)));
    }
    for c in arr(node, "classes") {
        if let Some(c) = c.as_str() {
            out.push(format!(".{}", escape_token(c)));
        }
    }
    if let Some(Value::Object(attrs)) = node.get("attrs") {
        for (k, v) in attrs {
            let k = &if bare(k) { k.clone() } else { quoted(k) };
            match v {
                Value::Bool(true) if !k.starts_with(['#', '.']) => out.push(k.clone()),
                Value::Bool(b) => out.push(format!("{k}={b}")),
                Value::Number(n) => out.push(format!("{k}={n}")),
                Value::String(s) => out.push(format!("{k}={}", attr_string(s))),
                Value::Array(items) => {
                    let items: Vec<String> = items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|s| if bare(s) { s.to_string() } else { quoted(s) })
                        .collect();
                    out.push(format!("{k}=[{}]", items.join(",")));
                }
                _ => {}
            }
        }
    }
    out
}

/// Backslash-escape the characters that end or split an unquoted token.
fn escape_token(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_whitespace() || "\\{}[]\"',=".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn bare(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| !c.is_whitespace() && !"\"'\\{}[],=".contains(c))
}

fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A string value, bare when the parser would read it back as the same string.
fn attr_string(s: &str) -> String {
    if bare(s) && parse_typed_attr_value(s, false) == Value::String(s.to_string()) {
        s.to_string()
    } else {
        quoted(s)
    }
}

// ── Frontmatter ──────────────────────────────────────────────────────────

fn yaml_map(m: &Map<String, Value>, indent: usize, out: &mut String) {
    if indent / 2 > MAX_DEPTH {
        return;
    }
    let pad = " ".repeat(indent);
    for (k, v) in m {
        let key = yaml_key(k);
        match v {
            Value::Object(o) if !o.is_empty() => {
                out.push_str(&format!("{pad}{key}:\n"));
                yaml_map(o, indent + 2, out);
            }
            Value::Array(items) if !items.is_empty() => {
                out.push_str(&format!("{pad}{key}:\n"));
                yaml_items(items, indent + 2, out);
            }
            Value::Array(_) => out.push_str(&format!("{pad}{key}: []\n")),
            Value::Object(_) => out.push_str(&format!("{pad}{key}: {{}}\n")),
            Value::Null => out.push_str(&format!("{pad}{key}:\n")),
            scalar => out.push_str(&format!("{pad}{key}: {}\n", yaml_scalar(scalar))),
        }
    }
}

/// Block list items at `indent`; a non-empty map or list item goes on the
/// lines after a bare `-`, indented further.
fn yaml_items(items: &[Value], indent: usize, out: &mut String) {
    if indent / 2 > MAX_DEPTH {
        return;
    }
    let pad = " ".repeat(indent);
    for item in items {
        match item {
            Value::Object(o) if !o.is_empty() => {
                out.push_str(&format!("{pad}-\n"));
                yaml_map(o, indent + 2, out);
            }
            Value::Array(a) if !a.is_empty() => {
                out.push_str(&format!("{pad}-\n"));
                yaml_items(a, indent + 2, out);
            }
            Value::Array(_) => out.push_str(&format!("{pad}- []\n")),
            Value::Object(_) => out.push_str(&format!("{pad}- {{}}\n")),
            scalar => out.push_str(&format!("{pad}- {}\n", yaml_scalar(scalar))),
        }
    }
}

/// Characters that give a plain YAML scalar or key a special meaning when
/// they start it.
const YAML_INDICATORS: [char; 18] = [
    '[', ']', '"', '\'', '-', '#', '{', '}', '&', '*', '!', '|', '>', '%', '@', '`', '?', ':',
];

fn yaml_key(k: &str) -> String {
    let plain = !k.is_empty()
        && k.trim() == k
        && !k.contains(['\n', '\r', '\t', ':', '"', '\'', '#'])
        && !k.starts_with(YAML_INDICATORS);
    if plain {
        k.to_string()
    } else {
        escape_yaml_double_quoted(k)
    }
}

fn escape_yaml_double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn yaml_scalar(v: &Value) -> String {
    match v {
        Value::String(s) => {
            let plain = !s.is_empty()
                && s.trim() == s
                && !s.contains(['\n', '\r', '\t', '"', '\\'])
                && !s.contains(": ")
                && !s.contains(" #")
                && !s.ends_with(':')
                && !matches!(s.as_str(), "true" | "false" | "null" | "~")
                && s.parse::<f64>().is_err()
                && !s.starts_with(YAML_INDICATORS);
            if plain {
                s.clone()
            } else {
                escape_yaml_double_quoted(s)
            }
        }
        Value::Bool(_) | Value::Number(_) => v.to_string(),
        Value::Null => "null".to_string(),
        nested => escape_yaml_double_quoted(&nested.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thematic_breaks_are_recognised() {
        assert!(is_thematic_break("- - -"));
        assert!(is_thematic_break("***"));
        assert!(is_thematic_break("_ _\t_"));
        assert!(!is_thematic_break("- * -"));
        assert!(!is_thematic_break("--"));
        assert!(!is_thematic_break("+ + +"));
        assert!(!is_thematic_break(""));
    }

    #[test]
    fn code_spans_pick_a_free_fence_and_pad() {
        assert_eq!(code_span("a"), "`a`");
        assert_eq!(code_span("a`b"), "``a`b``");
        assert_eq!(code_span("`a"), "`` `a ``");
        assert_eq!(code_span(" a "), "`  a  `");
        assert_eq!(code_span("  "), "`  `");
        assert_eq!(code_span("``"), "` `` `");
    }

    #[test]
    fn destinations_and_titles_escape() {
        assert_eq!(destination("/u"), "/u");
        assert_eq!(destination(""), "<>");
        assert_eq!(destination("a b"), "<a b>");
        assert_eq!(destination("a(b)"), "a\\(b\\)");
        assert_eq!(destination("a&amp;"), "a\\&amp;");
        assert_eq!(escape_title("say \"hi\""), "say \\\"hi\\\"");
    }

    #[test]
    fn attribute_values_quote_only_when_needed() {
        assert_eq!(attr_string("plain"), "plain");
        assert_eq!(attr_string("42"), "\"42\"");
        assert_eq!(attr_string("true"), "\"true\"");
        assert_eq!(attr_string("a b"), "\"a b\"");
        assert_eq!(attr_string("q\"\\"), "\"q\\\"\\\\\"");
        assert_eq!(attr_string("[x]"), "\"[x]\"");
        assert_eq!(attr_string(""), "\"\"");
    }

    #[test]
    fn yaml_scalars_quote_what_would_change_type() {
        assert_eq!(yaml_scalar(&Value::String("note".into())), "note");
        assert_eq!(yaml_scalar(&Value::String("12".into())), "\"12\"");
        assert_eq!(yaml_scalar(&Value::String("true".into())), "\"true\"");
        assert_eq!(yaml_scalar(&Value::String("null".into())), "\"null\"");
        assert_eq!(yaml_scalar(&Value::String(" x".into())), "\" x\"");
        assert_eq!(yaml_scalar(&Value::String("- x".into())), "\"- x\"");
        assert_eq!(yaml_scalar(&Value::String("a: b".into())), "\"a: b\"");
        assert_eq!(
            yaml_scalar(&Value::String("say \"hi\"\nnext".into())),
            "\"say \\\"hi\\\"\\nnext\""
        );
        assert_eq!(yaml_scalar(&serde_json::json!(1.5)), "1.5");
        assert_eq!(yaml_scalar(&Value::Null), "null");
        assert_eq!(
            yaml_scalar(&serde_json::json!({"a": 1})),
            "\"{\\\"a\\\":1}\""
        );
    }

    #[test]
    fn adjacent_multibyte_text_nodes_and_escaped_frontmatter_round_trip() {
        let meta = serde_json::json!({
            "title": "He said \"hello: world\"\nline 2",
            "literal_null": "null",
            "path": "C:\\temp\\note.md"
        });
        let asset = SiteAsset::new(
            Some(meta.clone()),
            vec![serde_json::json!({
                "t": "paragraph",
                "children": [
                    { "t": "text", "text": "café" },
                    { "t": "text", "text": "(x)" },
                    { "t": "text", "text": "日本" },
                    { "t": "text", "text": "{k}" }
                ]
            })],
        );
        let md = to_canonical_markdown(&asset);
        let parsed = crate::parse_document(&md).expect("canonical YAML must reparse");
        assert_eq!(parsed.meta, Some(meta));
    }

    #[test]
    fn frontmatter_keys_and_nested_values_round_trip() {
        let metas = [
            serde_json::json!({ "- a": 1, "[k]": 2, "&x": 3, "?": 4, "-": 5 }),
            serde_json::json!({ "empty": {}, "list": [], "nil": null }),
            serde_json::json!({ "authors": [{ "name": "A", "tags": ["x"] }, { "name": "B" }] }),
            serde_json::json!({ "grid": [[1, 2], [], [[3]], {}, null, "s"] }),
            serde_json::json!({ "deep": { "a": [{ "b": { "c": [1] } }] } }),
        ];
        for meta in metas {
            let md = to_canonical_markdown(&SiteAsset::new(Some(meta.clone()), vec![]));
            let parsed =
                crate::parse_document(&md).unwrap_or_else(|e| panic!("{md:?} must reparse: {e}"));
            assert_eq!(parsed.meta, Some(meta), "{md:?}");
        }
    }
}
