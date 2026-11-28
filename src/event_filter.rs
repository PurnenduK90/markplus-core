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

//! Pre-passes and event stream transformations.
//!
//! 1. `frontmatter_prepass`: extracts YAML from leading `---` blocks (handling optional UTF-8 BOM).
//! 2. `directive_prepass`: extracts `:::name` / `::::name` blocks in a single $O(N)$ pass and masks them.
//! 3. `parse`: pulldown-cmark run on the masked source, with false `:x` definition markers guarded
//!    by a same-length placeholder so they stay ordinary paragraph text.
//! 4. `transform_events`: restores raw fenced info attributes, scans rich inline widgets (outside
//!    raw blocks), and absorbs unified `{ #id .class key=val }` attributes for headings, links, and images.

use pulldown_cmark::{CodeBlockKind, CowStr, Event, Parser, Tag, TagEnd};
use serde_json::{Map, Value, json};
#[cfg(test)]
use std::collections::HashMap;
use std::ops::Range;

use crate::config::parser_options;
use crate::diagnostics::Diagnostic;

pub(crate) type DirectiveTable = Vec<(usize, Value)>;

const MAX_DIRECTIVE_DEPTH: usize = 64;

/// Structured attributes extracted from `{ #id .class key=val }` syntax.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct ParsedAttrs {
    pub(crate) id: Option<String>,
    pub(crate) classes: Vec<String>,
    pub(crate) attrs: Map<String, Value>,
}

impl ParsedAttrs {
    pub(crate) fn is_empty(&self) -> bool {
        self.id.is_none() && self.classes.is_empty() && self.attrs.is_empty()
    }

    pub(crate) fn merge_from(&mut self, other: ParsedAttrs) {
        if other.id.is_some() {
            self.id = other.id;
        }
        self.classes.extend(other.classes);
        for (k, v) in other.attrs {
            self.attrs.insert(k, v);
        }
    }

    /// Apply optional `id`, `classes`, and `attrs` onto an AST node map.
    /// When `always_include_attrs` is `true` (e.g. `widget`), `"attrs"` is always emitted.
    pub(crate) fn apply_to_node(&self, node: &mut Map<String, Value>, always_include_attrs: bool) {
        if let Some(ref id) = self.id {
            node.insert("id".into(), Value::String(id.clone()));
        }
        if !self.classes.is_empty() {
            let arr = self
                .classes
                .iter()
                .map(|c| Value::String(c.clone()))
                .collect();
            node.insert("classes".into(), Value::Array(arr));
        }
        if always_include_attrs || !self.attrs.is_empty() {
            node.insert("attrs".into(), Value::Object(self.attrs.clone()));
        }
    }
}

pub(crate) enum RichEvent<'a> {
    Cmark(Event<'a>, Range<usize>),
    WidgetStart {
        name: String,
        attrs: ParsedAttrs,
        range: Range<usize>,
    },
    WidgetEnd,
    LinkImageAttrs(ParsedAttrs),
    HeadingAttrs(ParsedAttrs),
}

impl<'a> RichEvent<'a> {
    fn remap_range(&mut self, map: &BodyOffsetMap) {
        match self {
            RichEvent::Cmark(_, range) => *range = map.map_range(range.clone()),
            RichEvent::WidgetStart { range, .. } => *range = map.map_range(range.clone()),
            RichEvent::WidgetEnd | RichEvent::LinkImageAttrs(_) | RichEvent::HeadingAttrs(_) => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Frontmatter pre-pass (zero-copy slice, BOM-aware)
// ---------------------------------------------------------------------------

/// Strip optional UTF-8 BOM and leading YAML frontmatter block (`---` ... `---`/`...`).
/// Returns `(body_slice, Some(raw_yaml_string), had_bom)` or `(bom_stripped_slice, None, had_bom)`.
pub(crate) fn frontmatter_prepass(raw: &str) -> (&str, Option<String>, bool) {
    let (src, had_bom) = match raw.strip_prefix('\u{FEFF}') {
        Some(rest) => (rest, true),
        None => (raw, false),
    };

    let mut offset = if let Some(suffix) = src.strip_prefix("---\n") {
        src.len() - suffix.len()
    } else if let Some(suffix) = src.strip_prefix("---\r\n") {
        src.len() - suffix.len()
    } else {
        return (src, None, had_bom);
    };

    let mut frontmatter = String::new();

    while offset < src.len() {
        let remaining = &src[offset..];
        let line_len = remaining.find('\n').map_or(remaining.len(), |idx| idx + 1);
        let line = &remaining[..line_len];
        let trimmed = line.trim_end_matches(['\r', '\n']);

        if trimmed == "---" || trimmed == "..." {
            return (&src[offset + line_len..], Some(frontmatter), had_bom);
        }

        frontmatter.push_str(line);
        offset += line_len;
    }

    (src, None, had_bom)
}

// ---------------------------------------------------------------------------
// Container-prefix & CommonMark tab-column helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContainerLayer {
    Blockquote,
    ListItem(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HtmlGuard {
    Until(&'static str),
    UntilAsciiCase(&'static str),
    UntilBlank,
}

#[derive(Debug, Clone)]
struct BodySeg {
    text: String,
    doc_start: usize,
    doc_end: usize,
    is_synthetic: bool,
}

/// Maps local offsets in a stripped directive body back to document-relative UTF-8 offsets.
#[derive(Debug, Clone)]
pub(crate) struct BodyOffsetMap {
    segments: Vec<(usize, usize, usize, usize, bool)>,
}

impl BodyOffsetMap {
    fn from_segments(segs: &[BodySeg]) -> (String, Self) {
        let total_len: usize = segs.iter().map(|s| s.text.len()).sum();
        let mut body = String::with_capacity(total_len);
        let mut mapped = Vec::with_capacity(segs.len());
        for seg in segs {
            let start = body.len();
            body.push_str(&seg.text);
            let end = body.len();
            mapped.push((start, end, seg.doc_start, seg.doc_end, seg.is_synthetic));
        }
        (body, Self { segments: mapped })
    }

    fn map_offset(&self, pos: usize) -> usize {
        if self.segments.is_empty() {
            return pos;
        }
        let idx = self
            .segments
            .partition_point(|&(s_start, _, _, _, _)| s_start <= pos);
        if idx == 0 {
            return self.segments[0].2;
        }
        let (s_start, s_end, doc_start, doc_end, is_synthetic) = self.segments[idx - 1];
        if is_synthetic {
            if pos <= s_start { doc_start } else { doc_end }
        } else {
            let clamped = pos.min(s_end);
            (doc_start + (clamped - s_start)).min(doc_end)
        }
    }

    fn map_range(&self, r: Range<usize>) -> Range<usize> {
        let start = self.map_offset(r.start);
        let end = self.map_offset(r.end);
        start..end.max(start)
    }
}

struct Cursor {
    byte_pos: usize,
    col: usize,
    virtual_spaces: usize,
}

impl Cursor {
    fn new() -> Self {
        Self {
            byte_pos: 0,
            col: 0,
            virtual_spaces: 0,
        }
    }

    /// Consume horizontal spaces/tabs up to `target` columns.
    /// Returns `(consumed_cols, crossed_tab_spaces)`.
    fn consume_cols_up_to(&mut self, line: &str, target: usize) -> usize {
        let mut consumed = 0usize;
        if self.virtual_spaces > 0 && consumed < target {
            let take = self.virtual_spaces.min(target - consumed);
            self.virtual_spaces -= take;
            self.col += take;
            consumed += take;
        }
        let bytes = line.as_bytes();
        while consumed < target && self.byte_pos < bytes.len() {
            match bytes[self.byte_pos] {
                b' ' => {
                    self.byte_pos += 1;
                    self.col += 1;
                    consumed += 1;
                }
                b'\t' => {
                    let tab_w = 4 - (self.col % 4);
                    let need = target - consumed;
                    self.byte_pos += 1;
                    self.col += tab_w;
                    if tab_w <= need {
                        consumed += tab_w;
                    } else {
                        self.virtual_spaces = tab_w - need;
                        consumed += need;
                    }
                }
                _ => break,
            }
        }
        consumed
    }

    /// Measure remaining leading indentation (spaces/tabs) without consuming past the first non-ws char.
    fn leading_indent(&self, line: &str) -> (usize, usize) {
        let mut cols = self.virtual_spaces;
        let mut col = self.col + self.virtual_spaces;
        let mut pos = self.byte_pos;
        let bytes = line.as_bytes();
        while pos < bytes.len() {
            match bytes[pos] {
                b' ' => {
                    cols += 1;
                    col += 1;
                    pos += 1;
                }
                b'\t' => {
                    let tab_w = 4 - (col % 4);
                    cols += tab_w;
                    col += tab_w;
                    pos += 1;
                }
                _ => break,
            }
        }
        (cols, pos)
    }

    fn is_rest_blank(&self, line: &str) -> bool {
        line[self.byte_pos..].trim().is_empty()
    }
}

fn strip_one_blockquote(line: &str, cur: &mut Cursor) -> bool {
    let saved_pos = cur.byte_pos;
    let saved_col = cur.col;
    let saved_vs = cur.virtual_spaces;

    let (indent, non_ws_pos) = cur.leading_indent(line);
    if indent >= 4 || !line[non_ws_pos..].starts_with('>') {
        return false;
    }

    // Move right onto '>'
    cur.consume_cols_up_to(line, indent);
    if cur.byte_pos != non_ws_pos || cur.virtual_spaces > 0 {
        cur.byte_pos = saved_pos;
        cur.col = saved_col;
        cur.virtual_spaces = saved_vs;
        return false;
    }

    // Consume '>'
    cur.byte_pos += 1;
    cur.col += 1;

    // Optional single column of whitespace after '>'
    let bytes = line.as_bytes();
    if cur.byte_pos < bytes.len() {
        if bytes[cur.byte_pos] == b' ' {
            cur.byte_pos += 1;
            cur.col += 1;
        } else if bytes[cur.byte_pos] == b'\t' {
            let tab_w = 4 - (cur.col % 4);
            cur.byte_pos += 1;
            cur.col += tab_w;
            cur.virtual_spaces = tab_w - 1;
        }
    }

    true
}

fn detect_list_marker_cols(line: &str, cur: &mut Cursor) -> Option<usize> {
    let (indent, non_ws_pos) = cur.leading_indent(line);
    if indent >= 4 {
        return None;
    }

    let after = &line[non_ws_pos..];
    let marker_chars = if (after.starts_with("- ")
        || after.starts_with("-\t")
        || after.starts_with("* ")
        || after.starts_with("*\t")
        || after.starts_with("+ ")
        || after.starts_with("+\t"))
        && after.len() >= 2
    {
        1usize
    } else {
        let digits = after
            .bytes()
            .take(9)
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits > 0 {
            let rest = after.as_bytes().get(digits..)?;
            if rest.len() >= 2
                && (rest[0] == b'.' || rest[0] == b')')
                && (rest[1] == b' ' || rest[1] == b'\t')
            {
                digits + 1
            } else {
                return None;
            }
        } else {
            return None;
        }
    };

    // Consume leading indent up to marker start
    cur.consume_cols_up_to(line, indent);
    let marker_start_col = cur.col;
    // Consume marker glyph(s)
    cur.byte_pos += marker_chars;
    cur.col += marker_chars;

    // Measure post-marker spaces/tabs in CommonMark columns
    let post_start_pos = cur.byte_pos;
    let post_start_col = cur.col;
    let (post_spaces, _) = cur.leading_indent(line);

    // If post-marker spacing >= 5 columns (indented code block inside item), CommonMark takes 1 column
    let content_space_cols = if post_spaces >= 5 || line[post_start_pos..].trim().is_empty() {
        1
    } else {
        post_spaces.max(1)
    };

    cur.byte_pos = post_start_pos;
    cur.col = post_start_col;
    cur.consume_cols_up_to(line, content_space_cols);

    Some(cur.col - marker_start_col + indent)
}

enum LayerStrip {
    Matched(Cursor),
    Exited(usize, Cursor),
}

fn strip_layers(line: &str, layers: &[ContainerLayer]) -> LayerStrip {
    let mut cur = Cursor::new();
    for (idx, layer) in layers.iter().enumerate() {
        match *layer {
            ContainerLayer::Blockquote => {
                if !strip_one_blockquote(line, &mut cur) {
                    return LayerStrip::Exited(idx, cur);
                }
            }
            ContainerLayer::ListItem(req) => {
                let saved_pos = cur.byte_pos;
                let saved_col = cur.col;
                let saved_vs = cur.virtual_spaces;
                let consumed = cur.consume_cols_up_to(line, req);
                if consumed < req {
                    if cur.is_rest_blank(line) {
                        continue;
                    }
                    cur.byte_pos = saved_pos;
                    cur.col = saved_col;
                    cur.virtual_spaces = saved_vs;
                    return LayerStrip::Exited(idx, cur);
                }
            }
        }
    }
    LayerStrip::Matched(cur)
}

fn push_stripped_line(segs: &mut Vec<BodySeg>, line: &str, line_doc_start: usize, cur: &Cursor) {
    if cur.virtual_spaces > 0 {
        let vstart = line_doc_start + cur.byte_pos;
        segs.push(BodySeg {
            text: " ".repeat(cur.virtual_spaces),
            doc_start: vstart,
            doc_end: vstart,
            is_synthetic: true,
        });
    }
    let slice = &line[cur.byte_pos..];
    let ds = line_doc_start + cur.byte_pos;
    segs.push(BodySeg {
        text: slice.to_owned(),
        doc_start: ds,
        doc_end: ds + slice.len(),
        is_synthetic: false,
    });
}

// ---------------------------------------------------------------------------
// HTML Block & Fence Guard Detection (CommonMark §4.5 & §4.6)
// ---------------------------------------------------------------------------

const CM_HTML_TYPE6_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "base",
    "basefont",
    "blockquote",
    "body",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "iframe",
    "legend",
    "li",
    "link",
    "main",
    "menu",
    "menuitem",
    "nav",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "p",
    "param",
    "search",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
];

fn starts_with_tag_boundary(rest: &str) -> bool {
    match rest.as_bytes().first() {
        None | Some(b' ' | b'\t' | b'\r' | b'\n' | b'>') => true,
        Some(b'/') => rest.as_bytes().get(1) == Some(&b'>'),
        _ => false,
    }
}

fn detect_html_block_start(trimmed: &str, in_paragraph: bool) -> Option<HtmlGuard> {
    if !trimmed.starts_with('<') {
        return None;
    }

    // Type 2: <!-- ... -->
    if trimmed.starts_with("<!--") {
        return if trimmed.contains("-->") {
            None
        } else {
            Some(HtmlGuard::Until("-->"))
        };
    }

    // Type 3: <? ... ?>
    if trimmed.starts_with("<?") {
        return if trimmed.contains("?>") {
            None
        } else {
            Some(HtmlGuard::Until("?>"))
        };
    }

    // Type 5: <![CDATA[ ... ]]>
    if trimmed.starts_with("<![CDATA[") {
        return if trimmed.contains("]]>") {
            None
        } else {
            Some(HtmlGuard::Until("]]>"))
        };
    }

    // Type 4: <!A... >
    if trimmed.starts_with("<!")
        && trimmed
            .as_bytes()
            .get(2)
            .is_some_and(|b| b.is_ascii_alphabetic())
    {
        return if trimmed.contains('>') {
            None
        } else {
            Some(HtmlGuard::Until(">"))
        };
    }

    // Type 1: <pre>, <script>, <style>, <textarea> (case-insensitive)
    let lower_prefix: String = trimmed
        .chars()
        .take(16)
        .collect::<String>()
        .to_ascii_lowercase();
    for (open, close) in [
        ("<pre", "</pre>"),
        ("<script", "</script>"),
        ("<style", "</style>"),
        ("<textarea", "</textarea>"),
    ] {
        if let Some(after) = lower_prefix.strip_prefix(open)
            && matches!(
                after.as_bytes().first(),
                None | Some(b' ' | b'\t' | b'\r' | b'\n' | b'>')
            )
        {
            return if trimmed.to_ascii_lowercase().contains(close) {
                None
            } else {
                Some(HtmlGuard::UntilAsciiCase(close))
            };
        }
    }

    // Type 6: standard block tag <tag ...> or </tag ...> ending at blank line
    let after_angle = trimmed.strip_prefix("</").unwrap_or(&trimmed[1..]);
    let tag_len = after_angle
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
        .count();
    if tag_len > 0 {
        let tag_lower = after_angle[..tag_len].to_ascii_lowercase();
        let rest = &after_angle[tag_len..];
        if CM_HTML_TYPE6_TAGS.contains(&tag_lower.as_str()) && starts_with_tag_boundary(rest) {
            return Some(HtmlGuard::UntilBlank);
        }
    }

    // Type 7: a complete open or closing tag alone on the line; cannot interrupt a paragraph
    if !in_paragraph && is_type7_html_tag_line(trimmed) {
        return Some(HtmlGuard::UntilBlank);
    }

    None
}

fn is_html_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

fn skip_html_ws(b: &[u8], mut i: usize) -> usize {
    while b.get(i).copied().is_some_and(is_html_ws) {
        i += 1;
    }
    i
}

/// Parse one `name[=value]` HTML attribute at `i`; returns the index after it.
fn scan_html_attribute(s: &str, mut i: usize) -> Option<usize> {
    let b = s.as_bytes();
    if !b
        .get(i)
        .is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, b'_' | b':'))
    {
        return None;
    }
    i += 1;
    while b
        .get(i)
        .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b':' | b'-'))
    {
        i += 1;
    }
    let after_name = i;
    let j = skip_html_ws(b, i);
    if b.get(j) != Some(&b'=') {
        return Some(after_name);
    }
    let j = skip_html_ws(b, j + 1);
    match b.get(j) {
        Some(&q @ (b'"' | b'\'')) => {
            let rel = s[j + 1..].find(q as char)?;
            Some(j + rel + 2)
        }
        Some(_) => {
            let mut k = j;
            while b.get(k).is_some_and(|c| {
                !is_html_ws(*c) && !matches!(c, b'"' | b'\'' | b'=' | b'<' | b'>' | b'`')
            }) {
                k += 1;
            }
            (k > j).then_some(k)
        }
        None => None,
    }
}

/// CommonMark HTML block type 7 start condition: the line (minus trailing whitespace) is exactly
/// one complete open tag `<name attr="v" ...>` / `<name/>` or closing tag `</name>`.
///
/// Type-1 openers (`<pre`, `<script`, ...) are matched before this is called; like
/// pulldown-cmark, no tag name is excluded here, so a lone `</pre>` line is a type-7 block.
fn is_type7_html_tag_line(s: &str) -> bool {
    let b = s.as_bytes();
    if b.first() != Some(&b'<') {
        return false;
    }
    let closing = b.get(1) == Some(&b'/');
    let name_start = if closing { 2 } else { 1 };
    let mut i = name_start;
    if !b.get(i).is_some_and(u8::is_ascii_alphabetic) {
        return false;
    }
    while b
        .get(i)
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'-')
    {
        i += 1;
    }
    if closing {
        i = skip_html_ws(b, i);
        if b.get(i) != Some(&b'>') {
            return false;
        }
        i += 1;
    } else {
        loop {
            let ws_end = skip_html_ws(b, i);
            match b.get(ws_end) {
                Some(b'>') => {
                    i = ws_end + 1;
                    break;
                }
                Some(b'/') if b.get(ws_end + 1) == Some(&b'>') => {
                    i = ws_end + 2;
                    break;
                }
                Some(_) if ws_end > i => match scan_html_attribute(s, ws_end) {
                    Some(next) => i = next,
                    None => return false,
                },
                _ => return false,
            }
        }
    }
    s[i..].trim().is_empty()
}

/// Lines that start a non-paragraph block (so the following line is not a paragraph
/// continuation): ATX headings and thematic breaks. Fences, HTML blocks and directives are
/// tracked separately by the caller.
fn starts_non_paragraph_block(trimmed: &str) -> bool {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes)
        && matches!(trimmed.as_bytes().get(hashes), None | Some(b' ' | b'\t'))
    {
        return true;
    }
    let mut chars = trimmed.chars().filter(|c| !matches!(c, ' ' | '\t'));
    if let Some(first) = chars.next()
        && matches!(first, '-' | '*' | '_')
    {
        let mut count = 1usize;
        for c in chars {
            if c != first {
                return false;
            }
            count += 1;
        }
        return count >= 3;
    }
    false
}

fn check_html_guard_end(guard: HtmlGuard, trimmed: &str, is_blank: bool) -> (bool, bool) {
    // Returns (still_active_on_this_line, cleared_after_this_line)
    match guard {
        HtmlGuard::Until(needle) => (true, trimmed.contains(needle)),
        HtmlGuard::UntilAsciiCase(needle) => (true, trimmed.to_ascii_lowercase().contains(needle)),
        HtmlGuard::UntilBlank => {
            if is_blank {
                (false, true)
            } else {
                (true, false)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Directive pre-pass (single-pass O(N), depth-bounded, container/tab/HTML aware)
// ---------------------------------------------------------------------------

struct ScopeState {
    containers: Vec<ContainerLayer>,
    fence: Option<(char, usize)>,
    html_guard: Option<HtmlGuard>,
    /// Previous line in this scope was paragraph text (type-7 HTML blocks cannot interrupt it).
    in_paragraph: bool,
}

impl ScopeState {
    fn new() -> Self {
        Self {
            containers: Vec::new(),
            fence: None,
            html_guard: None,
            in_paragraph: false,
        }
    }
}

struct DirectiveFrame {
    start_byte: usize,
    open_line_doc_start: usize,
    open_line_end_doc: usize,
    mask_start_offset: usize,
    colon_len: usize,
    name: String,
    attrs: ParsedAttrs,
    outer_containers: Vec<ContainerLayer>,
    scope: ScopeState,
    body_segments: Vec<BodySeg>,
    inner_directives: Vec<(usize, Value)>,
    open_line_prefix_in_parent: String,
}

/// Extract `:::name ... :::` / `::::name ... ::::` directives in a single linear pass,
/// guarding code fences & HTML blocks/comments and replacing outer spans with length-preserving
/// `<!-- ... -->` masks so `pulldown-cmark` sees exact container boundaries.
pub(crate) fn directive_prepass(
    src: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> (String, DirectiveTable) {
    let mut masked = String::with_capacity(src.len());
    let mut directives: DirectiveTable = Vec::new();
    let mut stack: Vec<DirectiveFrame> = Vec::new();
    let mut root_scope = ScopeState::new();

    let mut offset = 0usize;
    for line in src.split_inclusive('\n') {
        let line_len = line.len();
        let line_doc_start = offset;
        let line_doc_end = offset + line_len;

        // 1. Verify active frame's outer_containers still match on this line; unwind if exited.
        while let Some(top) = stack.last() {
            if let LayerStrip::Exited(failed_idx, _) = strip_layers(line, &top.outer_containers) {
                let unwind_to = stack
                    .iter()
                    .position(|f| f.outer_containers.len() > failed_idx)
                    .unwrap_or(stack.len() - 1);
                unwind_frames(
                    src,
                    &mut stack,
                    unwind_to,
                    offset,
                    &mut masked,
                    &mut directives,
                    diagnostics,
                );
                // Reset scope containers at parent / root beyond failed_idx
                let target_scope = stack
                    .last_mut()
                    .map(|f| &mut f.scope)
                    .unwrap_or(&mut root_scope);
                target_scope.fence = None;
                target_scope.html_guard = None;
                target_scope.containers.clear();
            } else {
                break;
            }
        }

        // 2. Strip outer containers belonging strictly outside the current frame.
        let base_cur = if let Some(top) = stack.last() {
            match strip_layers(line, &top.outer_containers) {
                LayerStrip::Matched(c) => c,
                LayerStrip::Exited(_, c) => c,
            }
        } else {
            Cursor::new()
        };

        let active_scope = if let Some(top) = stack.last_mut() {
            &mut top.scope
        } else {
            &mut root_scope
        };

        // 3. Inside active scope, match local containers (blockquotes + lists); open new ones if not fenced/html
        let mut cur = Cursor {
            byte_pos: base_cur.byte_pos,
            col: base_cur.col,
            virtual_spaces: base_cur.virtual_spaces,
        };

        // Walk local containers inside current scope. This runs even inside a fence or HTML
        // block: neither continues lazily, so a line that leaves an enclosing blockquote/list
        // item also ends the fence / HTML block (CommonMark container semantics).
        {
            let mut matched_local = 0usize;
            for layer in &active_scope.containers {
                match *layer {
                    ContainerLayer::Blockquote => {
                        if strip_one_blockquote(line, &mut cur) {
                            matched_local += 1;
                        } else {
                            break;
                        }
                    }
                    ContainerLayer::ListItem(req) => {
                        let saved_pos = cur.byte_pos;
                        let saved_col = cur.col;
                        let saved_vs = cur.virtual_spaces;
                        let consumed = cur.consume_cols_up_to(line, req);
                        if consumed >= req || cur.is_rest_blank(line) {
                            matched_local += 1;
                        } else {
                            cur.byte_pos = saved_pos;
                            cur.col = saved_col;
                            cur.virtual_spaces = saved_vs;
                            break;
                        }
                    }
                }
            }
            if matched_local < active_scope.containers.len() {
                active_scope.containers.truncate(matched_local);
                active_scope.fence = None;
                active_scope.html_guard = None;
            }
        }

        if active_scope.fence.is_none() && active_scope.html_guard.is_none() {
            // Parse new blockquote / list markers opened on this line
            if !cur.is_rest_blank(line) {
                loop {
                    let (ind, _) = cur.leading_indent(line);
                    if ind >= 4 {
                        break;
                    }
                    if strip_one_blockquote(line, &mut cur) {
                        active_scope.containers.push(ContainerLayer::Blockquote);
                        active_scope.in_paragraph = false;
                    } else if let Some(marker_cols) = detect_list_marker_cols(line, &mut cur) {
                        active_scope
                            .containers
                            .push(ContainerLayer::ListItem(marker_cols));
                        active_scope.in_paragraph = false;
                    } else {
                        break;
                    }
                }
            }
        }

        let (rel_indent, first_non_ws_pos) = cur.leading_indent(line);
        let is_blank = first_non_ws_pos >= line.len()
            || line[first_non_ws_pos..]
                .trim_end_matches(['\r', '\n'])
                .is_empty();
        let trimmed = line[first_non_ws_pos..].trim_end_matches(['\r', '\n']);

        // 4. Evaluate HTML block guard & code fence guard
        let mut line_guarded = false;
        if let Some((fch, flen)) = active_scope.fence {
            line_guarded = true;
            if rel_indent < 4 && trimmed.starts_with(fch) {
                let end_len = trimmed.bytes().take_while(|&b| b == fch as u8).count();
                if end_len >= flen && trimmed[end_len..].trim().is_empty() {
                    active_scope.fence = None;
                }
            }
        } else if let Some(guard) = active_scope.html_guard {
            let (active_now, cleared_after) = check_html_guard_end(guard, trimmed, is_blank);
            if active_now {
                line_guarded = true;
            }
            if cleared_after {
                active_scope.html_guard = None;
            }
        }

        if !line_guarded && rel_indent < 4 && !is_blank {
            if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                let fch = trimmed.chars().next().unwrap();
                let flen = trimmed.bytes().take_while(|&b| b == fch as u8).count();
                // Backtick info strings cannot contain backticks in CommonMark
                let rest_info = &trimmed[flen..];
                if fch == '~' || !rest_info.contains('`') {
                    active_scope.fence = Some((fch, flen));
                    line_guarded = true;
                }
            } else if let Some(guard) = detect_html_block_start(trimmed, active_scope.in_paragraph)
            {
                active_scope.html_guard = Some(guard);
                line_guarded = true;
            }
        }

        // Track paragraph continuation for the next line (approximate CommonMark block starts).
        active_scope.in_paragraph = !is_blank
            && !line_guarded
            && !(rel_indent >= 4 && !active_scope.in_paragraph)
            && !starts_non_paragraph_block(trimmed);

        // 5. Check directive open / close (only when unguarded and rel_indent < 4)
        let mut handled = false;
        let mut masked_written = false;
        if !line_guarded && rel_indent < 4 && trimmed.starts_with(":::") {
            let colon_len = trimmed.bytes().take_while(|&b| b == b':').count();
            let rest = &trimmed[colon_len..];
            let rest_trimmed = rest.trim();

            if rest_trimmed.is_empty() || rest_trimmed.starts_with('/') {
                let is_valid_close = if rest_trimmed.is_empty() {
                    stack.last().is_some_and(|f| colon_len >= f.colon_len)
                } else {
                    let close_name = &rest_trimmed[1..];
                    is_valid_extension_name(close_name)
                        && stack
                            .last()
                            .is_some_and(|f| f.name == close_name && colon_len >= f.colon_len)
                };

                if is_valid_close {
                    let frame = stack.pop().unwrap();
                    let end_byte = line_doc_end;
                    let children = if frame.body_segments.is_empty() {
                        Vec::new()
                    } else {
                        let (body_str, body_map) =
                            BodyOffsetMap::from_segments(&frame.body_segments);
                        let raw_events = parse(&body_str);
                        let mut inner_rich =
                            transform_events(&body_str, raw_events, diagnostics, Some(&body_map));
                        for ev in &mut inner_rich {
                            ev.remap_range(&body_map);
                        }
                        crate::ast::build_ast(inner_rich, frame.inner_directives, diagnostics)
                    };

                    let mut node_map = Map::new();
                    node_map.insert("t".into(), json!("directive"));
                    node_map.insert("name".into(), json!(frame.name));
                    frame.attrs.apply_to_node(&mut node_map, false);
                    node_map.insert("children".into(), Value::Array(children));
                    node_map.insert("range".into(), json!([frame.start_byte, end_byte]));
                    let dir_node = Value::Object(node_map);

                    if let Some(parent) = stack.last_mut() {
                        if !frame.open_line_prefix_in_parent.is_empty() {
                            parent.body_segments.push(BodySeg {
                                text: frame.open_line_prefix_in_parent,
                                doc_start: frame.open_line_doc_start,
                                doc_end: frame.start_byte,
                                is_synthetic: true,
                            });
                        }
                        parent.body_segments.push(BodySeg {
                            text: "<!--mp-->\n".to_owned(),
                            doc_start: frame.start_byte,
                            doc_end: end_byte,
                            is_synthetic: true,
                        });
                        parent.inner_directives.push((frame.start_byte, dir_node));
                    } else {
                        directives.push((frame.start_byte, dir_node));
                        masked.push_str(&mask_comment_token(line, first_non_ws_pos, "-->"));
                        masked_written = true;
                    }
                    handled = true;
                } else if rest_trimmed.starts_with('/') && !stack.is_empty() {
                    let close_name = &rest_trimmed[1..];
                    if is_valid_extension_name(close_name) {
                        diagnostics.push(Diagnostic::warning(
                            "directive.mismatched_close",
                            format!(
                                "closing directive `:::/{close_name}` does not match open `:::{}`",
                                stack.last().unwrap().name
                            ),
                            Some([offset + first_non_ws_pos, line_doc_end]),
                        ));
                    }
                }
            } else {
                let (name, attrs) = parse_directive_info(rest_trimmed);
                if !name.is_empty() {
                    if stack.len() >= MAX_DIRECTIVE_DEPTH {
                        diagnostics.push(Diagnostic::warning(
                            "directive.max_depth",
                            format!(
                                "directive nesting depth exceeded limit ({MAX_DIRECTIVE_DEPTH}); treating `:::{name}` as literal text"
                            ),
                            Some([offset + first_non_ws_pos, line_doc_end]),
                        ));
                    } else {
                        let opening_is_outer = stack.is_empty();
                        let frame_start_byte = offset + first_non_ws_pos;
                        let mut full_outer = stack
                            .last()
                            .map(|f| f.outer_containers.clone())
                            .unwrap_or_default();
                        let active_local = if let Some(parent) = stack.last_mut() {
                            std::mem::take(&mut parent.scope.containers)
                        } else {
                            std::mem::take(&mut root_scope.containers)
                        };
                        full_outer.extend(active_local);

                        let open_line_prefix_in_parent = if !opening_is_outer {
                            line[base_cur.byte_pos..first_non_ws_pos].to_owned()
                        } else {
                            String::new()
                        };

                        stack.push(DirectiveFrame {
                            start_byte: frame_start_byte,
                            open_line_doc_start: line_doc_start,
                            open_line_end_doc: line_doc_end,
                            mask_start_offset: offset,
                            colon_len,
                            name,
                            attrs,
                            outer_containers: full_outer,
                            scope: ScopeState::new(),
                            body_segments: Vec::new(),
                            inner_directives: Vec::new(),
                            open_line_prefix_in_parent,
                        });

                        if opening_is_outer {
                            masked.push_str(&mask_comment_token(line, first_non_ws_pos, "<!--"));
                            masked_written = true;
                        }
                        handled = true;
                    }
                }
            }
        }

        if handled && !masked_written {
            // Nested open/close lines live inside the outermost directive's masked span: blank
            // them like any other body line so `masked` stays byte-for-byte as long as `src`.
            let keep = stack.first().map_or(0, |outer| {
                match strip_layers(line, &outer.outer_containers) {
                    LayerStrip::Matched(c) | LayerStrip::Exited(_, c) => c.byte_pos,
                }
            });
            masked.push_str(&mask_body_line(line, keep));
        }

        if handled {
            // A directive is masked as an HTML comment block, which always ends a paragraph.
            root_scope.in_paragraph = false;
            for f in &mut stack {
                f.scope.in_paragraph = false;
            }
        }

        // 6. Regular line (not a matched directive open/close)
        if !handled {
            if let Some(top) = stack.last_mut() {
                push_stripped_line(&mut top.body_segments, line, line_doc_start, &base_cur);
                // Keep length-preserving mask ONLY at outermost level
                let outer0 = &stack[0].outer_containers;
                let keep = match strip_layers(line, outer0) {
                    LayerStrip::Matched(c) | LayerStrip::Exited(_, c) => c.byte_pos,
                };
                masked.push_str(&mask_body_line(line, keep));
            } else {
                masked.push_str(line);
            }
        }

        offset = line_doc_end;
    }

    // 7. Unwind any unclosed directive frames remaining at EOF
    if !stack.is_empty() {
        unwind_frames(
            src,
            &mut stack,
            0,
            src.len(),
            &mut masked,
            &mut directives,
            diagnostics,
        );
    }

    // Every range downstream is computed on `masked` but reported against `src`.
    debug_assert_eq!(
        masked.len(),
        src.len(),
        "directive mask must be length-preserving"
    );
    (masked, directives)
}

fn unwind_frames(
    src: &str,
    stack: &mut Vec<DirectiveFrame>,
    unwind_to: usize,
    current_offset: usize,
    masked: &mut String,
    root_directives: &mut DirectiveTable,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let mut rescued: Vec<(usize, Value)> = Vec::new();
    let drained: Vec<DirectiveFrame> = stack.drain(unwind_to..).collect();
    if drained.is_empty() {
        return;
    }

    for f in &drained {
        diagnostics.push(Diagnostic::warning(
            "directive.unclosed",
            format!("unclosed directive `:::{}`", f.name),
            Some([f.start_byte, f.open_line_end_doc]),
        ));
    }

    let first = &drained[0];
    let first_open_start = first.open_line_doc_start;
    let first_open_end = first.open_line_end_doc;
    let first_mask_start = first.mask_start_offset;
    let first_outer = first.outer_containers.clone();

    for f in drained {
        rescued.extend(f.inner_directives);
    }
    rescued.sort_by_key(|(s, _)| *s);

    if let Some(parent) = stack.last_mut() {
        // Unwinding into an enclosing DirectiveFrame: push opener verbatim + replay span [first_open_end..current_offset]
        let open_line = &src[first_open_start..first_open_end];
        let open_cur = match strip_layers(open_line, &parent.outer_containers) {
            LayerStrip::Matched(c) | LayerStrip::Exited(_, c) => c,
        };
        push_stripped_line(
            &mut parent.body_segments,
            open_line,
            first_open_start,
            &open_cur,
        );

        let mut cursor = first_open_end;
        for (r_start, r_node) in rescued {
            let r_end = r_node
                .get("range")
                .and_then(|v| v.as_array())
                .and_then(|a| a.get(1))
                .and_then(Value::as_u64)
                .unwrap_or(r_start as u64) as usize;
            if r_start > cursor {
                push_raw_span_into_parent(
                    &src[cursor..r_start],
                    cursor,
                    &parent.outer_containers,
                    &mut parent.body_segments,
                );
            }
            // Extract prefix before r_start on its opening line within parent
            let line_start = src[cursor..r_start]
                .rfind('\n')
                .map_or(cursor, |i| cursor + i + 1);
            let open_slice = &src[line_start..r_start];
            let pcur = match strip_layers(open_slice, &parent.outer_containers) {
                LayerStrip::Matched(c) | LayerStrip::Exited(_, c) => c,
            };
            let prefix = &open_slice[pcur.byte_pos..];
            if !prefix.is_empty() {
                parent.body_segments.push(BodySeg {
                    text: prefix.to_owned(),
                    doc_start: line_start + pcur.byte_pos,
                    doc_end: r_start,
                    is_synthetic: true,
                });
            }
            parent.body_segments.push(BodySeg {
                text: "<!--mp-->\n".to_owned(),
                doc_start: r_start,
                doc_end: r_end,
                is_synthetic: true,
            });
            parent.inner_directives.push((r_start, r_node));
            cursor = r_end.max(cursor);
        }
        if cursor < current_offset {
            push_raw_span_into_parent(
                &src[cursor..current_offset],
                cursor,
                &parent.outer_containers,
                &mut parent.body_segments,
            );
        }
        parent.scope.fence = None;
        parent.scope.html_guard = None;
    } else {
        // Unwinding at root level: truncate masked back to first_mask_start, emit raw + mask rescued spans
        masked.truncate(first_mask_start);
        masked.push_str(&src[first_open_start..first_open_end]);

        let mut cursor = first_open_end;
        for (r_start, r_node) in rescued {
            let r_end = r_node
                .get("range")
                .and_then(|v| v.as_array())
                .and_then(|a| a.get(1))
                .and_then(Value::as_u64)
                .unwrap_or(r_start as u64) as usize;
            if r_start > cursor {
                masked.push_str(&src[cursor..r_start]);
            }
            if r_end > r_start {
                mask_completed_span_in_root(src, r_start, r_end, &first_outer, masked);
            }
            root_directives.push((r_start, r_node));
            cursor = r_end.max(cursor);
        }
        if cursor < current_offset {
            masked.push_str(&src[cursor..current_offset]);
        }
    }
}

fn push_raw_span_into_parent(
    span: &str,
    span_doc_start: usize,
    outer_containers: &[ContainerLayer],
    segs: &mut Vec<BodySeg>,
) {
    let mut off = span_doc_start;
    for line in span.split_inclusive('\n') {
        let cur = match strip_layers(line, outer_containers) {
            LayerStrip::Matched(c) | LayerStrip::Exited(_, c) => c,
        };
        push_stripped_line(segs, line, off, &cur);
        off += line.len();
    }
}

fn mask_completed_span_in_root(
    src: &str,
    r_start: usize,
    r_end: usize,
    outer_containers: &[ContainerLayer],
    out: &mut String,
) {
    let lines: Vec<&str> = src[r_start..r_end].split_inclusive('\n').collect();
    let total = lines.len();
    for (idx, line) in lines.into_iter().enumerate() {
        if idx == 0 {
            out.push_str(&mask_comment_token(line, 0, "<!--"));
        } else if idx + 1 == total {
            let trimmed_start = line
                .bytes()
                .take_while(|&b| b == b' ' || b == b'\t')
                .count();
            // Keep container prefix before closing delimiter (`>`, indent) if line has prefix
            let close_pos = line.rfind(":::").unwrap_or(trimmed_start);
            let safe_pos = line
                .char_indices()
                .map(|(i, _)| i)
                .find(|&i| i >= close_pos.min(line.len()))
                .unwrap_or(0);
            out.push_str(&mask_comment_token(line, safe_pos, "-->"));
        } else {
            let mut cur = match strip_layers(line, outer_containers) {
                LayerStrip::Matched(c) | LayerStrip::Exited(_, c) => c,
            };
            while strip_one_blockquote(line, &mut cur) {}
            out.push_str(&mask_body_line(line, cur.byte_pos));
        }
    }
}

fn line_eol_len(line: &str) -> usize {
    if line.ends_with("\r\n") {
        2
    } else if line.ends_with('\n') {
        1
    } else {
        0
    }
}

fn mask_comment_token(line: &str, token_offset: usize, token: &str) -> String {
    let eol_len = line_eol_len(line);
    let content_end = line.len() - eol_len;
    let safe_off = token_offset.min(content_end);
    let mut s = String::with_capacity(line.len().max(safe_off + token.len() + eol_len));
    s.push_str(&line[..safe_off]);
    s.push_str(token);
    let written = safe_off + token.len();
    if content_end > written {
        s.extend(std::iter::repeat_n(' ', content_end - written));
    }
    s.push_str(&line[content_end..]);
    s
}

fn mask_body_line(line: &str, keep_prefix: usize) -> String {
    let eol_len = line_eol_len(line);
    let content_end = line.len() - eol_len;
    let keep = keep_prefix.min(content_end);
    let mut s = String::with_capacity(line.len());
    s.push_str(&line[..keep]);
    if content_end > keep {
        s.extend(std::iter::repeat_n(' ', content_end - keep));
    }
    s.push_str(&line[content_end..]);
    s
}

fn clamp_range_to_char_boundaries(src: &str, range: Range<usize>) -> Range<usize> {
    let len = src.len();
    let mut start = range.start.min(len);
    while start < len && !src.is_char_boundary(start) {
        start += 1;
    }
    let mut end = range.end.min(len);
    while end > start && !src.is_char_boundary(end) {
        end -= 1;
    }
    start..end.max(start)
}

pub(crate) fn parse<'a>(raw: &'a str) -> Vec<(Event<'a>, Range<usize>)> {
    if let Some((guarded, placeholder)) = guard_false_definition_markers(raw) {
        // The guarded copy is byte-for-byte the same length, so ranges stay valid for `raw`;
        // events are made owned and the placeholder is restored to `:` in every string payload.
        let parser = Parser::new_ext(&guarded, parser_options());
        return parser
            .into_offset_iter()
            .map(|(ev, r)| {
                (
                    restore_placeholder_in_event(ev, placeholder),
                    clamp_range_to_char_boundaries(raw, r),
                )
            })
            .collect();
    }
    let parser = Parser::new_ext(raw, parser_options());
    parser
        .into_offset_iter()
        .map(|(ev, r)| (ev, clamp_range_to_char_boundaries(raw, r)))
        .collect()
}

// ---------------------------------------------------------------------------
// False definition-list guard
// ---------------------------------------------------------------------------
//
// pulldown-cmark accepts `:` followed by *zero* spaces as a definition marker, so lines such as
// `:[x]{kbd}`, `:: odd`, or an unclosed `:::name` turn the preceding paragraph into a
// `definition_list`. MarkPlus only treats `:` followed by whitespace as a definition marker.
// Instead of repairing the event stream afterwards (which cannot reproduce CommonMark paragraph
// continuation exactly), the colon is swapped for a 1-byte control-character placeholder before
// parsing and swapped back in every event payload, so the parser simply never sees a marker.

/// Control characters usable as a 1-byte placeholder (NUL is excluded: CommonMark replaces it).
const PLACEHOLDER_CANDIDATES: &[char] = &[
    '\u{1}', '\u{2}', '\u{3}', '\u{4}', '\u{5}', '\u{6}', '\u{7}', '\u{8}', '\u{e}', '\u{f}',
    '\u{10}', '\u{11}', '\u{12}', '\u{13}', '\u{14}', '\u{15}', '\u{16}', '\u{17}', '\u{18}',
    '\u{19}', '\u{1a}', '\u{1b}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{1f}',
];

/// Byte offsets of `:` characters that pulldown-cmark would wrongly read as definition markers:
/// the first character of a line (after indentation and `>` markers) followed by a
/// non-whitespace character. GFM table delimiter rows (`:---|---:`) are left alone.
fn false_definition_marker_positions(src: &str) -> Vec<usize> {
    let mut positions = Vec::new();
    let mut offset = 0usize;
    for line in src.split_inclusive('\n') {
        let bytes = line.as_bytes();
        let lead = bytes
            .iter()
            .take_while(|&&b| matches!(b, b' ' | b'\t' | b'>'))
            .count();
        if bytes.get(lead) == Some(&b':')
            && !matches!(
                bytes.get(lead + 1),
                None | Some(b' ' | b'\t' | b'\r' | b'\n')
            )
        {
            let content = line[lead..].trim_end_matches(['\r', '\n']);
            let is_table_delimiter = content.contains('-')
                && content
                    .bytes()
                    .all(|b| matches!(b, b'|' | b':' | b'-' | b' ' | b'\t'));
            if !is_table_delimiter {
                positions.push(offset + lead);
            }
        }
        offset += line.len();
    }
    positions
}

/// Returns a same-length copy of `src` with false definition markers replaced by a placeholder,
/// or `None` when no line needs guarding (or no placeholder character is free in `src`).
fn guard_false_definition_markers(src: &str) -> Option<(String, char)> {
    let positions = false_definition_marker_positions(src);
    if positions.is_empty() {
        return None;
    }
    let placeholder = *PLACEHOLDER_CANDIDATES.iter().find(|&&c| !src.contains(c))?;
    let mut bytes = src.as_bytes().to_vec();
    for pos in positions {
        bytes[pos] = placeholder as u8;
    }
    // Only ASCII `:` bytes were replaced with ASCII control bytes, so UTF-8 stays valid.
    String::from_utf8(bytes).ok().map(|s| (s, placeholder))
}

fn restore_cow(s: CowStr<'_>, placeholder: char) -> CowStr<'static> {
    if s.contains(placeholder) {
        CowStr::from(s.replace(placeholder, ":"))
    } else {
        s.into_static()
    }
}

fn restore_placeholder_in_tag(tag: Tag<'_>, ph: char) -> Tag<'static> {
    match tag {
        Tag::CodeBlock(CodeBlockKind::Fenced(info)) => {
            Tag::CodeBlock(CodeBlockKind::Fenced(restore_cow(info, ph)))
        }
        Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        } => Tag::Link {
            link_type,
            dest_url: restore_cow(dest_url, ph),
            title: restore_cow(title, ph),
            id: restore_cow(id, ph),
        },
        Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        } => Tag::Image {
            link_type,
            dest_url: restore_cow(dest_url, ph),
            title: restore_cow(title, ph),
            id: restore_cow(id, ph),
        },
        Tag::FootnoteDefinition(label) => Tag::FootnoteDefinition(restore_cow(label, ph)),
        other => other.into_static(),
    }
}

fn restore_placeholder_in_event(ev: Event<'_>, ph: char) -> Event<'static> {
    match ev {
        Event::Start(tag) => Event::Start(restore_placeholder_in_tag(tag, ph)),
        Event::Text(s) => Event::Text(restore_cow(s, ph)),
        Event::Code(s) => Event::Code(restore_cow(s, ph)),
        Event::InlineMath(s) => Event::InlineMath(restore_cow(s, ph)),
        Event::DisplayMath(s) => Event::DisplayMath(restore_cow(s, ph)),
        Event::Html(s) => Event::Html(restore_cow(s, ph)),
        Event::InlineHtml(s) => Event::InlineHtml(restore_cow(s, ph)),
        Event::FootnoteReference(s) => Event::FootnoteReference(restore_cow(s, ph)),
        other => other.into_static(),
    }
}

// ---------------------------------------------------------------------------
// Raw fenced info strings
// ---------------------------------------------------------------------------

/// pulldown-cmark resolves backslash escapes and entities in fenced info strings before we see
/// them, so `title="a\"b"` arrives as `title="a"b"` and loses the quote. Widgets, links, and
/// headings read attributes from the raw source; fences do the same here: the name keeps
/// pulldown-cmark's resolved first token, while the attribute part is taken verbatim from `src`.
fn restore_raw_fence_info<'a>(
    src: &str,
    events: Vec<(Event<'a>, Range<usize>)>,
) -> Vec<(Event<'a>, Range<usize>)> {
    events
        .into_iter()
        .map(|(ev, range)| match ev {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                let info = match raw_fence_attr_part(src, range.start) {
                    Some(raw_attrs) => {
                        let (name, _) = split_info_name(info.as_ref());
                        CowStr::from(format!("{name} {raw_attrs}"))
                    }
                    None => info,
                };
                (
                    Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))),
                    range,
                )
            }
            other => (other, range),
        })
        .collect()
}

/// Split an info string into `(name, rest)` at the first whitespace or `{`.
fn split_info_name(info: &str) -> (&str, &str) {
    let info = info.trim();
    match info.find(|c: char| c.is_whitespace() || c == '{') {
        Some(idx) => (&info[..idx], info[idx..].trim()),
        None => (info, ""),
    }
}

/// Raw (unescaped) attribute part of the fence opening line starting at `start`, if it has one.
fn raw_fence_attr_part(src: &str, start: usize) -> Option<&str> {
    let line = src.get(start..)?;
    let line = &line[..line.find('\n').unwrap_or(line.len())];
    let line = line.trim_start_matches([' ', '\t']);
    let fch = line.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let info = line.trim_start_matches(fch).trim_end_matches('\r');
    let (_, rest) = split_info_name(info);
    if rest.is_empty() { None } else { Some(rest) }
}

// ---------------------------------------------------------------------------
// Event Transforms
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PieceMap {
    pieces: Vec<(usize, usize, Range<usize>)>,
}

impl PieceMap {
    fn single(buf_len: usize, range: Range<usize>) -> Self {
        Self {
            pieces: vec![(0, buf_len, range)],
        }
    }

    fn map_pos(&self, pos: usize) -> usize {
        if self.pieces.is_empty() {
            return pos;
        }
        let total_buf = self.pieces.last().unwrap().1;
        if pos >= total_buf {
            return self.pieces.last().unwrap().2.end;
        }
        let idx = self.pieces.partition_point(|&(a, _, _)| a <= pos);
        if idx == 0 {
            return self.pieces[0].2.start;
        }
        let (a, b, ref r) = self.pieces[idx - 1];
        if pos >= b {
            r.end
        } else if b - a == r.end - r.start {
            r.start + (pos - a)
        } else if pos == a {
            r.start
        } else {
            r.end
        }
    }

    fn map_slice(&self, a: usize, b: usize) -> Range<usize> {
        let start = self.map_pos(a);
        let end = self.map_pos(b);
        start..end.max(start)
    }

    fn end_byte(&self) -> usize {
        self.pieces.last().map_or(0, |p| p.2.end)
    }
}

enum Pass1Item<'a> {
    CoalescedText(String, Range<usize>, PieceMap),
    Other(Event<'a>, Range<usize>),
}

pub(crate) fn transform_events<'a>(
    src: &'a str,
    events: Vec<(Event<'a>, Range<usize>)>,
    diagnostics: &mut Vec<Diagnostic>,
    offset_map: Option<&BodyOffsetMap>,
) -> Vec<RichEvent<'a>> {
    // Pass 0: Restore escape-sensitive fenced info strings from raw source
    let events = restore_raw_fence_info(src, events);

    // Pass 1: Coalesce adjacent Text and SoftBreak while tracking exact source byte ranges
    let pass1 = coalesce_text_and_softbreaks(events);

    // Pass 2: Stream-based inline widget scanner (`:[children]{name #id .class attrs}`)
    let pass2 = scan_widgets_stream(src, pass1, diagnostics, offset_map);

    // Pass 3: Unified `{ #id .class attrs }` for Links, Images, and Headings
    extract_link_image_and_heading_attrs(src, pass2)
}

fn coalesce_text_and_softbreaks<'a>(events: Vec<(Event<'a>, Range<usize>)>) -> Vec<Pass1Item<'a>> {
    let mut pass1: Vec<Pass1Item<'a>> = Vec::with_capacity(events.len());
    let mut text_buf = String::new();
    let mut current_start: Option<usize> = None;
    let mut current_end: Option<usize> = None;
    let mut pieces: Vec<(usize, usize, Range<usize>)> = Vec::new();

    let flush = |buf: &mut String,
                 start_off: &mut Option<usize>,
                 end_off: &mut Option<usize>,
                 pcs: &mut Vec<(usize, usize, Range<usize>)>,
                 out: &mut Vec<Pass1Item<'a>>| {
        if !buf.is_empty() {
            let start = start_off.take().unwrap();
            let end = end_off.take().unwrap();
            let map = PieceMap {
                pieces: std::mem::take(pcs),
            };
            out.push(Pass1Item::CoalescedText(
                std::mem::take(buf),
                start..end,
                map,
            ));
        }
    };

    for (event, range) in events {
        match event {
            Event::Text(ref t) => {
                if current_start.is_none() {
                    current_start = Some(range.start);
                }
                current_end = Some(range.end);
                let before = text_buf.len();
                text_buf.push_str(t.as_ref());
                let after = text_buf.len();
                pieces.push((before, after, range));
            }
            Event::SoftBreak => {
                if current_start.is_none() {
                    current_start = Some(range.start);
                }
                current_end = Some(range.end);
                let before = text_buf.len();
                text_buf.push('\n');
                let after = text_buf.len();
                pieces.push((before, after, range));
            }
            other => {
                flush(
                    &mut text_buf,
                    &mut current_start,
                    &mut current_end,
                    &mut pieces,
                    &mut pass1,
                );
                pass1.push(Pass1Item::Other(other, range));
            }
        }
    }
    flush(
        &mut text_buf,
        &mut current_start,
        &mut current_end,
        &mut pieces,
        &mut pass1,
    );
    pass1
}

struct WidgetCapture<'a> {
    open_range: Range<usize>,
    bracket_depth: usize,
    inline_tag_depth: usize,
    events: Vec<RichEvent<'a>>,
}

fn is_inline_container_tag(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::Emphasis
            | Tag::Strong
            | Tag::Strikethrough
            | Tag::Superscript
            | Tag::Subscript
            | Tag::Link { .. }
            | Tag::Image { .. }
    )
}

fn is_inline_container_end(end: &TagEnd) -> bool {
    matches!(
        end,
        TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::Link
            | TagEnd::Image
    )
}

fn push_rich_merged<'a>(out: &mut Vec<RichEvent<'a>>, ev: RichEvent<'a>) {
    if let RichEvent::Cmark(Event::Text(ref new_t), ref new_r) = ev
        && let Some(RichEvent::Cmark(Event::Text(prev_t), prev_r)) = out.last_mut()
        && prev_r.end == new_r.start
    {
        let mut combined = String::with_capacity(prev_t.len() + new_t.len());
        combined.push_str(prev_t.as_ref());
        combined.push_str(new_t.as_ref());
        *prev_t = combined.into();
        prev_r.end = new_r.end;
        return;
    }
    out.push(ev);
}

fn emit_to_target<'a>(
    captures: &mut [WidgetCapture<'a>],
    out: &mut Vec<RichEvent<'a>>,
    ev: RichEvent<'a>,
) {
    if let Some(cap) = captures.last_mut() {
        push_rich_merged(&mut cap.events, ev);
    } else {
        push_rich_merged(out, ev);
    }
}

fn cancel_captures<'a>(
    captures: &mut Vec<WidgetCapture<'a>>,
    unwind_from: usize,
    out: &mut Vec<RichEvent<'a>>,
    diagnostics: Option<(&mut Vec<Diagnostic>, Option<&BodyOffsetMap>)>,
) {
    let mut diag = diagnostics;
    while captures.len() > unwind_from {
        let cap = captures.pop().unwrap();
        if let Some((ref mut diags, omap)) = diag {
            let doc_range = match omap {
                Some(m) => m.map_range(cap.open_range.clone()),
                None => cap.open_range.clone(),
            };
            diags.push(Diagnostic::warning(
                "widget.unclosed",
                "unclosed inline widget `:[...]` fell back to literal text",
                Some([doc_range.start, doc_range.end]),
            ));
        }
        emit_to_target(
            captures,
            out,
            RichEvent::Cmark(Event::Text(":[".into()), cap.open_range),
        );
        for ev in cap.events {
            emit_to_target(captures, out, ev);
        }
    }
}

fn swallowed_end_literal<'a>(
    src: &'a str,
    end: &TagEnd,
    range: &Range<usize>,
    after_byte: usize,
) -> Option<&'a str> {
    match end {
        TagEnd::Emphasis => {
            if src.get(..range.end).is_some_and(|s| s.ends_with('_')) {
                Some("_")
            } else {
                Some("*")
            }
        }
        TagEnd::Strong => {
            if src.get(..range.end).is_some_and(|s| s.ends_with("__")) {
                Some("__")
            } else {
                Some("**")
            }
        }
        TagEnd::Strikethrough => {
            if src.get(..range.end).is_some_and(|s| s.ends_with("~~")) {
                Some("~~")
            } else {
                Some("~")
            }
        }
        TagEnd::Superscript => Some("^"),
        TagEnd::Subscript => Some("~"),
        TagEnd::Link | TagEnd::Image => {
            let search_from = after_byte.min(range.end);
            src.get(search_from..range.end)
                .and_then(|tail| tail.find("](").map(|pos| &tail[pos..]))
        }
        _ => None,
    }
}

fn scan_widgets_stream<'a>(
    src: &'a str,
    items: Vec<Pass1Item<'a>>,
    diagnostics: &mut Vec<Diagnostic>,
    offset_map: Option<&BodyOffsetMap>,
) -> Vec<RichEvent<'a>> {
    let mut out = Vec::with_capacity(items.len());
    let mut captures: Vec<WidgetCapture<'a>> = Vec::new();
    let mut raw_block_depth = 0usize;
    let mut skip_until_byte: Option<usize> = None;
    let mut swallowed_tags: Vec<(TagEnd, usize, usize)> = Vec::new();

    for item in items {
        match item {
            Pass1Item::CoalescedText(s, range, pm) => {
                let pm = if pm.pieces.is_empty() {
                    PieceMap::single(s.len(), range.clone())
                } else {
                    pm
                };

                if let Some(target_byte) = skip_until_byte {
                    if range.end <= target_byte {
                        continue;
                    }
                    // Slice starting cleanly at target_byte
                    skip_until_byte = None;
                    let start_in_s = find_pos_for_doc_byte(&s, &pm, target_byte);
                    if start_in_s < s.len() {
                        if raw_block_depth > 0 {
                            let r = pm.map_slice(start_in_s, s.len());
                            push_rich_merged(
                                &mut out,
                                RichEvent::Cmark(Event::Text(s[start_in_s..].to_owned().into()), r),
                            );
                        } else {
                            let skip_next = scan_text_for_widgets(
                                src,
                                &s,
                                start_in_s,
                                &pm,
                                &mut captures,
                                &mut out,
                                diagnostics,
                                offset_map,
                            );
                            if skip_next.is_some() {
                                skip_until_byte = skip_next;
                            }
                        }
                    }
                    continue;
                }

                if raw_block_depth > 0 {
                    push_rich_merged(&mut out, RichEvent::Cmark(Event::Text(s.into()), range));
                    continue;
                }

                let skip_next = scan_text_for_widgets(
                    src,
                    &s,
                    0,
                    &pm,
                    &mut captures,
                    &mut out,
                    diagnostics,
                    offset_map,
                );
                if skip_next.is_some() {
                    skip_until_byte = skip_next;
                }
            }
            Pass1Item::Other(event, range) => {
                if let Some(target_byte) = skip_until_byte {
                    if range.end <= target_byte {
                        continue;
                    }
                    if range.start < target_byte {
                        if let Event::Start(ref tag) = event
                            && is_inline_container_tag(tag)
                        {
                            swallowed_tags.push((tag.to_end(), range.end, target_byte));
                            continue;
                        }
                        if matches!(event, Event::Start(_) | Event::End(_)) {
                            skip_until_byte = None;
                        } else {
                            continue;
                        }
                    } else {
                        skip_until_byte = None;
                    }
                }

                if let Event::End(ref end) = event
                    && let Some(&(sw_end, sw_range_end, sw_target)) = swallowed_tags.last()
                    && sw_end == *end
                    && sw_range_end == range.end
                {
                    swallowed_tags.pop();
                    if let Some(lit) = swallowed_end_literal(src, end, &range, sw_target) {
                        let lit_start = range.end - lit.len().min(range.end - range.start);
                        emit_to_target(
                            &mut captures,
                            &mut out,
                            RichEvent::Cmark(
                                Event::Text(lit.to_owned().into()),
                                lit_start..range.end,
                            ),
                        );
                    }
                    continue;
                }

                match &event {
                    Event::Start(Tag::CodeBlock(_)) | Event::Start(Tag::HtmlBlock) => {
                        if !captures.is_empty() {
                            cancel_captures(
                                &mut captures,
                                0,
                                &mut out,
                                Some((diagnostics, offset_map)),
                            );
                        }
                        raw_block_depth += 1;
                        push_rich_merged(&mut out, RichEvent::Cmark(event, range));
                    }
                    Event::End(TagEnd::CodeBlock) | Event::End(TagEnd::HtmlBlock) => {
                        raw_block_depth = raw_block_depth.saturating_sub(1);
                        push_rich_merged(&mut out, RichEvent::Cmark(event, range));
                    }
                    Event::Start(tag) if raw_block_depth == 0 && is_inline_container_tag(tag) => {
                        if let Some(cap) = captures.last_mut() {
                            cap.inline_tag_depth += 1;
                        }
                        emit_to_target(&mut captures, &mut out, RichEvent::Cmark(event, range));
                    }
                    Event::End(end) if raw_block_depth == 0 && is_inline_container_end(end) => {
                        while let Some(top) = captures.last() {
                            if top.inline_tag_depth == 0 {
                                let from = captures.len() - 1;
                                cancel_captures(
                                    &mut captures,
                                    from,
                                    &mut out,
                                    Some((diagnostics, offset_map)),
                                );
                            } else {
                                break;
                            }
                        }
                        if let Some(cap) = captures.last_mut() {
                            cap.inline_tag_depth -= 1;
                        }
                        emit_to_target(&mut captures, &mut out, RichEvent::Cmark(event, range));
                    }
                    Event::Start(_) | Event::End(_) => {
                        if !captures.is_empty() {
                            cancel_captures(
                                &mut captures,
                                0,
                                &mut out,
                                Some((diagnostics, offset_map)),
                            );
                        }
                        push_rich_merged(&mut out, RichEvent::Cmark(event, range));
                    }
                    _ => {
                        if raw_block_depth > 0 {
                            push_rich_merged(&mut out, RichEvent::Cmark(event, range));
                        } else {
                            emit_to_target(&mut captures, &mut out, RichEvent::Cmark(event, range));
                        }
                    }
                }
            }
        }
    }

    if !captures.is_empty() {
        cancel_captures(&mut captures, 0, &mut out, Some((diagnostics, offset_map)));
    }

    out
}

fn find_pos_for_doc_byte(s: &str, pm: &PieceMap, target_byte: usize) -> usize {
    for (idx, _) in s.char_indices() {
        if pm.map_pos(idx) >= target_byte {
            return idx;
        }
    }
    s.len()
}

#[allow(clippy::too_many_arguments)]
fn scan_text_for_widgets<'a>(
    src: &'a str,
    s: &str,
    start_pos: usize,
    pm: &PieceMap,
    captures: &mut Vec<WidgetCapture<'a>>,
    out: &mut Vec<RichEvent<'a>>,
    diagnostics: &mut Vec<Diagnostic>,
    offset_map: Option<&BodyOffsetMap>,
) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start_pos;
    let mut literal_start = start_pos;

    let flush_lit = |from: usize,
                     to: usize,
                     caps: &mut [WidgetCapture<'a>],
                     output: &mut Vec<RichEvent<'a>>| {
        if to > from {
            let chunk = &s[from..to];
            let r = pm.map_slice(from, to);
            emit_to_target(
                caps,
                output,
                RichEvent::Cmark(Event::Text(chunk.to_string().into()), r),
            );
        }
    };

    while i < bytes.len() {
        if captures.is_empty() {
            if let Some(rel) = s[i..].find(":[") {
                let pos = i + rel;
                flush_lit(literal_start, pos, captures, out);
                let open_range = pm.map_slice(pos, pos + 2);
                captures.push(WidgetCapture {
                    open_range,
                    bracket_depth: 1,
                    inline_tag_depth: 0,
                    events: Vec::new(),
                });
                i = pos + 2;
                literal_start = i;
            } else {
                break;
            }
        } else if s[i..].starts_with(":[") {
            flush_lit(literal_start, i, captures, out);
            let open_range = pm.map_slice(i, i + 2);
            captures.push(WidgetCapture {
                open_range,
                bracket_depth: 1,
                inline_tag_depth: 0,
                events: Vec::new(),
            });
            i += 2;
            literal_start = i;
        } else if bytes[i] == b'[' {
            captures.last_mut().unwrap().bracket_depth += 1;
            i += 1;
        } else if bytes[i] == b']' {
            let depth_now = {
                let top = captures.last_mut().unwrap();
                top.bracket_depth -= 1;
                top.bracket_depth
            };
            if depth_now == 0 {
                let balanced_tags = captures.last().unwrap().inline_tag_depth == 0;
                let bracket_byte_end = pm.map_pos(i + 1);
                let raw_after = src.get(bracket_byte_end..).unwrap_or("");
                if balanced_tags
                    && raw_after.starts_with('{')
                    && let Some(close_rel) = find_closing_brace(raw_after)
                {
                    let inner = &raw_after[1..close_rel];
                    let brace_abs_end = bracket_byte_end + close_rel + 1;
                    let (name, parsed_attrs) = parse_widget_info(inner);
                    if !name.is_empty() {
                        flush_lit(literal_start, i, captures, out);
                        let cap = captures.pop().unwrap();
                        let widget_range =
                            cap.open_range.start..brace_abs_end.max(cap.open_range.start);

                        emit_to_target(
                            captures,
                            out,
                            RichEvent::WidgetStart {
                                name,
                                attrs: parsed_attrs,
                                range: widget_range,
                            },
                        );
                        for ev in cap.events {
                            emit_to_target(captures, out, ev);
                        }
                        emit_to_target(captures, out, RichEvent::WidgetEnd);

                        if brace_abs_end <= pm.end_byte() {
                            i = find_pos_for_doc_byte(s, pm, brace_abs_end);
                            literal_start = i;
                            continue;
                        }
                        // Attributes span beyond this CoalescedText into following markdown events
                        return Some(brace_abs_end);
                    }
                }

                // Did not form a valid widget — unwind top capture to literal text + `]`
                if raw_after.starts_with('{') {
                    let (b_start, b_end) = match offset_map {
                        Some(m) => (
                            m.map_offset(bracket_byte_end),
                            m.map_offset(bracket_byte_end + 1),
                        ),
                        None => (bracket_byte_end, (bracket_byte_end + 1).min(src.len())),
                    };
                    diagnostics.push(Diagnostic::warning(
                        "widget.invalid_attrs",
                        "inline widget had missing/invalid name or unclosed `{...}` block",
                        Some([b_start, b_end.max(b_start)]),
                    ));
                }
                flush_lit(literal_start, i, captures, out);
                let top_idx = captures.len() - 1;
                cancel_captures(captures, top_idx, out, None);
                let bracket_range = pm.map_slice(i, i + 1);
                emit_to_target(
                    captures,
                    out,
                    RichEvent::Cmark(Event::Text("]".into()), bracket_range),
                );
                i += 1;
                literal_start = i;
            } else {
                i += 1;
            }
        } else {
            let ch_len = s[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
        }
    }

    flush_lit(literal_start, bytes.len(), captures, out);
    None
}

fn extract_link_image_and_heading_attrs<'a>(
    src: &'a str,
    events: Vec<RichEvent<'a>>,
) -> Vec<RichEvent<'a>> {
    // Sub-pass A: Link/Image trailing `{ #id .cls k=v }` inspected on raw `src`
    let mut after_links = Vec::with_capacity(events.len());
    let mut skip_until_byte: Option<usize> = None;
    let mut swallowed_tags: Vec<(TagEnd, usize, usize)> = Vec::new();

    for rich in events {
        if let Some(target_byte) = skip_until_byte {
            match &rich {
                RichEvent::Cmark(Event::Text(_), r) => {
                    let r_end = r.end;
                    let r_start = r.start;
                    if r_end <= target_byte {
                        continue;
                    }
                    skip_until_byte = None;
                    if r_start < target_byte {
                        if let Some(tail) = src.get(target_byte..r_end)
                            && !tail.is_empty()
                        {
                            push_rich_merged(
                                &mut after_links,
                                RichEvent::Cmark(
                                    Event::Text(tail.to_owned().into()),
                                    target_byte..r_end,
                                ),
                            );
                        }
                        continue;
                    }
                }
                RichEvent::Cmark(ev, r) => {
                    if r.end <= target_byte {
                        continue;
                    }
                    if r.start < target_byte {
                        if let Event::Start(tag) = ev
                            && is_inline_container_tag(tag)
                        {
                            swallowed_tags.push((tag.to_end(), r.end, target_byte));
                            continue;
                        }
                        skip_until_byte = None;
                        if matches!(ev, Event::Start(_) | Event::End(_)) {
                            after_links.push(rich);
                        }
                        continue;
                    }
                    skip_until_byte = None;
                }
                _ => {
                    skip_until_byte = None;
                }
            }
        }

        if let RichEvent::Cmark(Event::End(ref end), ref r) = rich
            && let Some(&(sw_end, sw_range_end, sw_target)) = swallowed_tags.last()
            && sw_end == *end
            && sw_range_end == r.end
        {
            swallowed_tags.pop();
            if let Some(lit) = swallowed_end_literal(src, end, r, sw_target) {
                let lit_start = r.end - lit.len().min(r.end - r.start);
                push_rich_merged(
                    &mut after_links,
                    RichEvent::Cmark(Event::Text(lit.to_owned().into()), lit_start..r.end),
                );
            }
            continue;
        }

        if let RichEvent::Cmark(Event::End(TagEnd::Link), ref range)
        | RichEvent::Cmark(Event::End(TagEnd::Image), ref range) = rich
        {
            let after_pos = range.end;
            if let Some(raw_after) = src.get(after_pos..)
                && raw_after.starts_with('{')
                && let Some(close_rel) = find_closing_brace(raw_after)
            {
                let inner = &raw_after[1..close_rel];
                let parsed = parse_attr_block_v2(inner);
                if !parsed.is_empty() {
                    after_links.push(RichEvent::LinkImageAttrs(parsed));
                }
                skip_until_byte = Some(after_pos + close_rel + 1);
                after_links.push(rich);
                continue;
            }
        }

        push_rich_merged(&mut after_links, rich);
    }

    // Sub-pass B: Unified Heading trailing `{ #id .cls k=v }` inspected on raw `src`
    let mut final_out = Vec::with_capacity(after_links.len());
    let mut in_heading: Option<(Range<usize>, Vec<RichEvent<'a>>)> = None;

    for rich in after_links {
        if let Some((head_range, mut buf)) = in_heading.take() {
            if let RichEvent::Cmark(Event::End(TagEnd::Heading(_)), _) = &rich {
                process_heading_attrs(src, &head_range, &mut buf);
                final_out.extend(buf);
                final_out.push(rich);
            } else {
                buf.push(rich);
                in_heading = Some((head_range, buf));
            }
        } else if let RichEvent::Cmark(Event::Start(Tag::Heading { .. }), ref r) = rich {
            let head_range = r.clone();
            final_out.push(rich);
            in_heading = Some((head_range, Vec::new()));
        } else {
            final_out.push(rich);
        }
    }

    if let Some((_, buf)) = in_heading {
        final_out.extend(buf);
    }

    final_out
}

fn process_heading_attrs<'a>(
    src: &'a str,
    head_range: &Range<usize>,
    buf: &mut Vec<RichEvent<'a>>,
) {
    let Some(raw_head) = src.get(head_range.start..head_range.end) else {
        return;
    };

    // Trim trailing newline and horizontal whitespace
    let mut trimmed_end =
        head_range.start + raw_head.trim_end_matches(['\r', '\n', ' ', '\t']).len();
    // Handle optional CommonMark ATX closing hashes (` ##`)
    if let Some(before_ws) = src[head_range.start..trimmed_end].strip_suffix(|c: char| c == '#') {
        let stripped = before_ws.trim_end_matches('#');
        if stripped.ends_with([' ', '\t']) {
            trimmed_end = head_range.start + stripped.trim_end_matches([' ', '\t']).len();
        }
    }

    if trimmed_end <= head_range.start || !src[..trimmed_end].ends_with('}') {
        return;
    }
    let close_brace_abs = trimmed_end - 1;
    if is_backslash_escaped(src, head_range.start, close_brace_abs) {
        return;
    }

    // Collect top-level Text byte ranges (outside Widget, Link, Image, Code, InlineMath, etc.)
    let mut text_ranges: Vec<Range<usize>> = Vec::new();
    let mut nested_depth = 0usize;
    for ev in buf.iter() {
        match ev {
            RichEvent::WidgetStart { .. } => nested_depth += 1,
            RichEvent::WidgetEnd => nested_depth = nested_depth.saturating_sub(1),
            RichEvent::Cmark(Event::Start(_), _) => nested_depth += 1,
            RichEvent::Cmark(Event::End(_), _) => nested_depth = nested_depth.saturating_sub(1),
            RichEvent::Cmark(Event::Text(_), r) if nested_depth == 0 => {
                text_ranges.push(r.clone());
            }
            _ => {}
        }
    }

    // Find opening `{` inside top-level heading Text ranges whose matching `}` is close_brace_abs
    let mut found_open: Option<usize> = None;
    'outer: for r in &text_ranges {
        let start = r.start.max(head_range.start);
        let end = r.end.min(close_brace_abs + 1);
        if end <= start {
            continue;
        }
        for (rel, ch) in src[start..end].char_indices() {
            if ch == '{' {
                let abs = start + rel;
                if !is_backslash_escaped(src, head_range.start, abs)
                    && let Some(close_rel) = find_closing_brace(&src[abs..trimmed_end])
                    && abs + close_rel == close_brace_abs
                {
                    found_open = Some(abs);
                    break 'outer;
                }
            }
        }
    }

    let Some(open_abs) = found_open else {
        return;
    };

    let parsed = parse_attr_block_v2(&src[open_abs + 1..close_brace_abs]);
    if parsed.is_empty() {
        return;
    }

    // Also trim horizontal spaces right before `{`
    let mut strip_from = open_abs;
    while strip_from > head_range.start && matches!(src.as_bytes()[strip_from - 1], b' ' | b'\t') {
        strip_from -= 1;
    }

    // Rebuild heading inline events excluding `[strip_from .. trimmed_end]`
    let mut new_buf = Vec::with_capacity(buf.len() + 1);
    for ev in buf.drain(..) {
        match ev {
            RichEvent::Cmark(Event::Text(t), r) => {
                if r.end <= strip_from || r.start >= trimmed_end {
                    new_buf.push(RichEvent::Cmark(Event::Text(t), r));
                } else if r.start < strip_from {
                    let prefix_end = strip_from;
                    if let Some(prefix) = src.get(r.start..prefix_end)
                        && !prefix.is_empty()
                    {
                        new_buf.push(RichEvent::Cmark(
                            Event::Text(prefix.to_owned().into()),
                            r.start..prefix_end,
                        ));
                    }
                }
            }
            other => {
                let keep = match &other {
                    RichEvent::Cmark(_, r) => r.end <= strip_from || r.start >= trimmed_end,
                    RichEvent::WidgetStart { range, .. } => {
                        range.end <= strip_from || range.start >= trimmed_end
                    }
                    _ => true,
                };
                if keep {
                    new_buf.push(other);
                }
            }
        }
    }
    new_buf.push(RichEvent::HeadingAttrs(parsed));
    *buf = new_buf;
}

fn is_backslash_escaped(src: &str, floor: usize, pos: usize) -> bool {
    let mut backslashes = 0usize;
    let mut cur = pos;
    let bytes = src.as_bytes();
    while cur > floor && bytes[cur - 1] == b'\\' {
        backslashes += 1;
        cur -= 1;
    }
    backslashes % 2 == 1
}

/// Find the byte index of the closing `}` matching the opening `{` at byte 0,
/// respecting `'...'`, `"..."`, backslash escapes, and nested `{...}`.
pub(crate) fn find_closing_brace(s: &str) -> Option<usize> {
    if !s.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escape = false;

    for (idx, ch) in s.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        if let Some(q) = quote {
            if ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\\' => escape = true,
            '"' | '\'' => quote = Some(ch),
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Unified Attribute Tokenizer & Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct RawAttrToken {
    text: String,
    value_quoted: bool,
    any_quoted: bool,
}

fn tokenize_attr_items(s: &str) -> Vec<RawAttrToken> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut bracket_depth = 0usize;
    let mut escape = false;
    let mut saw_eq = false;
    let mut has_token = false;
    let mut value_quoted = false;
    let mut any_quoted = false;

    for ch in s.chars() {
        if escape {
            current.push(ch);
            escape = false;
            has_token = true;
            continue;
        }

        if let Some(q) = quote {
            if ch == '\\' {
                if bracket_depth > 0 {
                    current.push(ch);
                }
                escape = true;
            } else if ch == q {
                if bracket_depth > 0 {
                    current.push(ch);
                }
                quote = None;
            } else {
                current.push(ch);
                has_token = true;
            }
            continue;
        }

        match ch {
            '\\' => {
                if bracket_depth > 0 {
                    current.push(ch);
                } else {
                    escape = true;
                }
                has_token = true;
            }
            '"' | '\'' => {
                if bracket_depth > 0 {
                    current.push(ch);
                    quote = Some(ch);
                } else {
                    quote = Some(ch);
                    any_quoted = true;
                    if saw_eq {
                        value_quoted = true;
                    }
                }
                has_token = true;
            }
            '[' if saw_eq => {
                bracket_depth += 1;
                current.push('[');
                has_token = true;
            }
            ']' if bracket_depth > 0 => {
                bracket_depth -= 1;
                current.push(']');
                has_token = true;
            }
            ' ' | '\t' | '\n' | '\r' | ',' if bracket_depth == 0 => {
                if has_token {
                    tokens.push(RawAttrToken {
                        text: std::mem::take(&mut current),
                        value_quoted,
                        any_quoted,
                    });
                    saw_eq = false;
                    has_token = false;
                    value_quoted = false;
                    any_quoted = false;
                }
            }
            '=' if !saw_eq => {
                saw_eq = true;
                current.push('=');
                has_token = true;
            }
            other => {
                current.push(other);
                has_token = true;
            }
        }
    }

    if has_token {
        tokens.push(RawAttrToken {
            text: current,
            value_quoted,
            any_quoted,
        });
    }

    tokens
}

#[cfg(test)]
pub(crate) fn tokenize_attrs(s: &str) -> Vec<String> {
    tokenize_attr_items(s).into_iter().map(|t| t.text).collect()
}

fn parse_string_array_items(inner: &str) -> Vec<Value> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escape = false;
    let mut was_quoted = false;
    let mut has_item = false;

    for ch in inner.chars() {
        if escape {
            current.push(ch);
            escape = false;
            has_item = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '\\' => {
                escape = true;
                has_item = true;
            }
            '"' | '\'' => {
                if !was_quoted && current.trim().is_empty() {
                    current.clear();
                }
                quote = Some(ch);
                was_quoted = true;
                has_item = true;
            }
            ',' => {
                let val = if was_quoted {
                    std::mem::take(&mut current)
                } else {
                    std::mem::take(&mut current).trim().to_owned()
                };
                if was_quoted || !val.is_empty() {
                    items.push(Value::String(val));
                }
                was_quoted = false;
                has_item = false;
            }
            other => {
                if !(was_quoted && other.is_whitespace()) {
                    current.push(other);
                    has_item = true;
                }
            }
        }
    }

    if has_item || was_quoted {
        let val = if was_quoted {
            current
        } else {
            current.trim().to_owned()
        };
        if was_quoted || !val.is_empty() {
            items.push(Value::String(val));
        }
    }

    items
}

/// Lossless coercion of an attribute value token into typed JSON
/// (`string | number | boolean | string[]`). Numbers only coerce when round-tripping
/// preserves the exact source text (`02134`, `1.10`, and 20-digit ints stay strings).
pub(crate) fn parse_typed_attr_value(raw: &str, value_quoted: bool) -> Value {
    if value_quoted {
        return Value::String(raw.to_owned());
    }
    if raw == "true" {
        return Value::Bool(true);
    }
    if raw == "false" {
        return Value::Bool(false);
    }
    if raw.starts_with('[') && raw.ends_with(']') && raw.len() >= 2 {
        let inner = &raw[1..raw.len() - 1];
        return Value::Array(parse_string_array_items(inner));
    }
    if let Ok(n) = raw.parse::<i64>()
        && n.to_string() == raw
    {
        return Value::Number(n.into());
    }
    if let Ok(f) = raw.parse::<f64>()
        && f.is_finite()
        && let Some(num) = serde_json::Number::from_f64(f)
        && num.to_string() == raw
    {
        return Value::Number(num);
    }
    Value::String(raw.to_owned())
}

/// Parse `{ #id .class key=val flag }` contents into structured [`ParsedAttrs`].
pub(crate) fn parse_attr_block_v2(s: &str) -> ParsedAttrs {
    let mut parsed = ParsedAttrs::default();
    for token in tokenize_attr_items(s) {
        if let Some((k, v)) = token.text.split_once('=') {
            if !k.is_empty() {
                parsed
                    .attrs
                    .insert(k.to_owned(), parse_typed_attr_value(v, token.value_quoted));
            }
        } else if !token.any_quoted
            && let Some(id) = token.text.strip_prefix('#')
        {
            if !id.is_empty() {
                parsed.id = Some(id.to_owned());
            }
        } else if !token.any_quoted
            && let Some(cls) = token.text.strip_prefix('.')
        {
            if !cls.is_empty() {
                parsed.classes.push(cls.to_owned());
            }
        } else if !token.text.is_empty() {
            parsed.attrs.insert(token.text, Value::Bool(true));
        }
    }
    parsed
}

/// Legacy flat map wrapper for unit tests.
#[cfg(test)]
pub(crate) fn parse_attr_block(s: &str) -> HashMap<String, Value> {
    parse_attr_block_v2(s).attrs.into_iter().collect()
}

pub(crate) fn is_valid_extension_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn split_info_head_and_attrs(info: &str) -> (&str, ParsedAttrs) {
    let info = info.trim();
    if info.is_empty() {
        return ("", ParsedAttrs::default());
    }

    let split_idx = info.find(|c: char| c.is_whitespace() || c == '{');
    let (name, mut rest) = match split_idx {
        Some(idx) => (&info[..idx], info[idx..].trim()),
        None => (info, ""),
    };

    if rest.starts_with('{')
        && let Some(end) = find_closing_brace(rest)
    {
        let trailing = rest[end + 1..].trim();
        let inner = &rest[1..end];
        let mut parsed = parse_attr_block_v2(inner);
        if !trailing.is_empty() {
            parsed.merge_from(parse_attr_block_v2(trailing));
        }
        return (name, parsed);
    }

    if rest.starts_with('{') && rest.ends_with('}') && rest.len() >= 2 {
        rest = rest[1..rest.len() - 1].trim();
    }

    (name, parse_attr_block_v2(rest))
}

/// Parse fenced info string (`<name> [attrs]` or `<name>{attrs}`).
/// Language tags like `c++`, `c#` remain valid for fenced code blocks.
pub(crate) fn parse_info_and_attrs(info: &str) -> (String, ParsedAttrs) {
    let (name, attrs) = split_info_head_and_attrs(info);
    (name.to_owned(), attrs)
}

/// Parse directive opening info string, requiring a valid extension identifier name.
fn parse_directive_info(info: &str) -> (String, ParsedAttrs) {
    let (name, attrs) = split_info_head_and_attrs(info);
    if !is_valid_extension_name(name) {
        return (String::new(), ParsedAttrs::default());
    }
    (name.to_owned(), attrs)
}

/// Parse inline widget `{name #id .cls key=val}`, requiring a valid unquoted widget identifier.
fn parse_widget_info(inner: &str) -> (String, ParsedAttrs) {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return (String::new(), ParsedAttrs::default());
    }
    let (name, rest) = match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
        None => (trimmed, ""),
    };
    if !is_valid_extension_name(name) {
        return (String::new(), ParsedAttrs::default());
    }
    (name.to_owned(), parse_attr_block_v2(rest))
}
