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

//! Stack-based Markdown AST builder.
//!
//! [`build_ast`] converts a flat pulldown-cmark event stream into a nested
//! JSON block tree. Every node carries a `"t"` field (type discriminant).
//! Block nodes appear at the top level; inline nodes nest inside `"children"`
//! arrays of their parent block.

use pulldown_cmark::{Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Tag, TagEnd};
use serde_json::{Map, Value, json};
use std::ops::Range;

use crate::diagnostics::Diagnostic;
use crate::event_filter::{DirectiveTable, ParsedAttrs, RichEvent, parse_info_and_attrs};

// ---------------------------------------------------------------------------
// Internal entry point
// ---------------------------------------------------------------------------

/// Convert a transformed event stream + directive table into the MarkPlus AST (`Vec<Value>`).
pub(crate) fn build_ast(
    rich_events: Vec<RichEvent<'_>>,
    directives: DirectiveTable,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<Value> {
    AstBuilder::new(rich_events, directives, diagnostics).build()
}

// ---------------------------------------------------------------------------
// Builder internals
// ---------------------------------------------------------------------------

/// One frame on the builder stack — each open block/inline tag gets a frame.
struct Frame {
    /// The AST node being assembled.
    node: Map<String, Value>,
    /// Inline (or nested block) children being accumulated inside this frame.
    inline: Vec<Value>,
    /// Raw text buffer used by code blocks / HTML blocks.
    text: String,
    /// Document-relative byte span for this frame.
    range: Range<usize>,
}

impl Frame {
    /// Create a new frame for a node with the given type tag.
    fn new(t: &str, range: Range<usize>) -> Self {
        let mut node = Map::new();
        node.insert("t".into(), Value::String(t.to_owned()));
        node.insert("range".into(), json!([range.start, range.end]));
        Self {
            node,
            inline: Vec::new(),
            text: String::new(),
            range,
        }
    }

    /// Insert an additional field into the node being assembled.
    fn with(mut self, key: &str, val: Value) -> Self {
        self.node.insert(key.into(), val);
        self
    }
}

struct AstBuilder<'a, 'd> {
    events: std::vec::IntoIter<RichEvent<'a>>,
    directives: DirectiveTable,
    diagnostics: &'d mut Vec<Diagnostic>,
    blocks: Vec<Value>,
    stack: Vec<Frame>,
    in_table_head: bool,
    table_headers: Vec<Value>,
    table_rows: Vec<Value>,
    current_row: Vec<Value>,
}

impl<'a, 'd> AstBuilder<'a, 'd> {
    fn new(
        events: Vec<RichEvent<'a>>,
        directives: DirectiveTable,
        diagnostics: &'d mut Vec<Diagnostic>,
    ) -> Self {
        Self {
            events: events.into_iter(),
            directives,
            diagnostics,
            blocks: Vec::new(),
            stack: Vec::new(),
            in_table_head: false,
            table_headers: Vec::new(),
            table_rows: Vec::new(),
            current_row: Vec::new(),
        }
    }

    fn build(mut self) -> Vec<Value> {
        while let Some(event) = self.events.next() {
            self.handle(event);
        }
        merge_directives(self.blocks, self.directives)
    }

    fn in_inline_only_container(&self) -> bool {
        self.stack.iter().any(|f| {
            matches!(
                f.node.get("t").and_then(Value::as_str),
                Some(
                    "heading"
                        | "em"
                        | "strong"
                        | "del"
                        | "sup"
                        | "sub"
                        | "link"
                        | "image"
                        | "widget"
                        | "_cell"
                        | "_def_title"
                )
            )
        })
    }

    fn apply_attrs_to_top(&mut self, parsed: ParsedAttrs) {
        if let Some(f) = self.stack.last_mut() {
            if let Some(id) = parsed.id {
                f.node.insert("id".into(), Value::String(id));
            }
            if !parsed.classes.is_empty() {
                let mut classes = match f.node.remove("classes") {
                    Some(Value::Array(existing)) => existing,
                    _ => Vec::new(),
                };
                for c in parsed.classes {
                    classes.push(Value::String(c));
                }
                f.node.insert("classes".into(), Value::Array(classes));
            }
            if !parsed.attrs.is_empty() {
                let mut node_attrs = match f.node.remove("attrs") {
                    Some(Value::Object(existing)) => existing,
                    _ => Map::new(),
                };
                for (k, v) in parsed.attrs {
                    node_attrs.insert(k, v);
                }
                f.node.insert("attrs".into(), Value::Object(node_attrs));
            }
        }
    }

    fn handle(&mut self, rich_event: RichEvent<'_>) {
        match rich_event {
            RichEvent::WidgetStart { name, attrs, range } => {
                let mut f = Frame::new("widget", range);
                f.node.insert("name".into(), json!(name));
                attrs.apply_to_node(&mut f.node, true);
                self.stack.push(f);
            }
            RichEvent::WidgetEnd => {
                if let Some(mut f) = self.stack.pop() {
                    f.node.insert(
                        "children".into(),
                        Value::Array(std::mem::take(&mut f.inline)),
                    );
                    let node = Value::Object(f.node);
                    self.push_inline(node);
                }
            }
            RichEvent::LinkImageAttrs(parsed) | RichEvent::HeadingAttrs(parsed) => {
                self.apply_attrs_to_top(parsed);
            }
            RichEvent::Cmark(event, range) => match event {
                // ── Block open tags ───────────────────────────────────────────
                Event::Start(tag) => self.open(tag, range),

                // ── Block close tags ──────────────────────────────────────────
                Event::End(end) => self.close(end),

                // ── Leaf events (no paired End) ───────────────────────────────
                Event::Rule => {
                    self.flush_block(json!({"t": "hr", "range": [range.start, range.end]}));
                }

                Event::TaskListMarker(checked) => {
                    self.push_inline(json!({"t": "task_marker", "checked": checked, "range": [range.start, range.end]}));
                }

                Event::Text(t) => {
                    self.push_inline(
                        json!({"t": "text", "text": t.as_ref(), "range": [range.start, range.end]}),
                    );
                }

                Event::Code(t) => {
                    self.push_inline(json!({"t": "code_span", "text": t.as_ref(), "range": [range.start, range.end]}));
                }

                Event::InlineMath(t) => {
                    self.push_inline(json!({"t": "math_inline", "src": t.as_ref(), "range": [range.start, range.end]}));
                }

                Event::DisplayMath(t) => {
                    if self.in_inline_only_container() {
                        self.diagnostics.push(Diagnostic::warning(
                            "math.inline_fallback",
                            "display math `$$...$$` inside inline context normalized to `math_inline`",
                            Some([range.start, range.end]),
                        ));
                        self.push_inline(json!({
                            "t": "math_inline",
                            "src": t.as_ref(),
                            "range": [range.start, range.end]
                        }));
                    } else {
                        self.flush_block(json!({
                            "t": "math_block",
                            "src": t.as_ref(),
                            "range": [range.start, range.end]
                        }));
                    }
                }

                Event::Html(t) | Event::InlineHtml(t) => {
                    let s = t.as_ref();
                    if self.stack.is_empty() {
                        self.flush_block(
                            json!({"t": "raw_html", "html": s, "range": [range.start, range.end]}),
                        );
                    } else {
                        self.push_inline(
                            json!({"t": "raw_html", "html": s, "range": [range.start, range.end]}),
                        );
                    }
                }

                Event::FootnoteReference(label) => {
                    self.push_inline(json!({"t": "footnote_ref", "label": label.as_ref(), "range": [range.start, range.end]}));
                }

                Event::SoftBreak => {
                    self.push_inline(
                        json!({"t": "text", "text": "\n", "range": [range.start, range.end]}),
                    );
                }

                Event::HardBreak => {
                    self.push_inline(json!({"t": "hard_break", "range": [range.start, range.end]}));
                }
            },
        }
    }

    // ── Stack operations ──────────────────────────────────────────────────

    fn open(&mut self, tag: Tag<'_>, range: Range<usize>) {
        match tag {
            Tag::Paragraph => self.stack.push(Frame::new("paragraph", range)),

            Tag::Heading { level, .. } => {
                let mut f = Frame::new("heading", range);
                f.node.insert("level".into(), json!(heading_level(level)));
                self.stack.push(f);
            }

            Tag::BlockQuote(kind) => {
                let mut f = Frame::new("blockquote", range);
                if let Some(k) = kind {
                    f.node.insert("kind".into(), json!(blockquote_kind(k)));
                }
                self.stack.push(f);
            }

            Tag::CodeBlock(CodeBlockKind::Fenced(info)) => {
                let (name, parsed) = parse_info_and_attrs(info.as_ref());
                let mut f = Frame::new("fenced", range);
                f.node.insert("name".into(), json!(name));
                parsed.apply_to_node(&mut f.node, false);
                self.stack.push(f);
            }

            Tag::CodeBlock(CodeBlockKind::Indented) => {
                let mut f = Frame::new("fenced", range);
                f.node.insert("name".into(), json!(""));
                self.stack.push(f);
            }

            Tag::HtmlBlock => self.stack.push(Frame::new("html_block", range)),

            Tag::List(start) => {
                let mut f = Frame::new("list", range);
                if let Some(n) = start {
                    f.node.insert("ordered".into(), json!(true));
                    f.node.insert("start".into(), json!(n));
                } else {
                    f.node.insert("ordered".into(), json!(false));
                }
                self.stack.push(f);
            }

            Tag::Item => self.stack.push(Frame::new("list_item", range)),

            Tag::FootnoteDefinition(label) => {
                let f = Frame::new("footnote_def", range).with("label", json!(label.as_ref()));
                self.stack.push(f);
            }

            Tag::Table(alignments) => {
                let aligns: Vec<Value> = alignments.iter().map(|a| json!(col_align(*a))).collect();
                let mut f = Frame::new("table", range);
                f.node.insert("align".into(), Value::Array(aligns));
                self.table_headers.clear();
                self.table_rows.clear();
                self.stack.push(f);
            }
            Tag::TableHead => {
                self.in_table_head = true;
            }
            Tag::TableRow => {
                self.current_row.clear();
            }
            Tag::TableCell => self.stack.push(Frame::new("_cell", range)),

            Tag::DefinitionList => self.stack.push(Frame::new("definition_list", range)),
            Tag::DefinitionListTitle => self.stack.push(Frame::new("_def_title", range)),
            Tag::DefinitionListDefinition => self.stack.push(Frame::new("_def_body", range)),

            Tag::Emphasis => self.stack.push(Frame::new("em", range)),
            Tag::Strong => self.stack.push(Frame::new("strong", range)),
            Tag::Strikethrough => self.stack.push(Frame::new("del", range)),
            Tag::Superscript => self.stack.push(Frame::new("sup", range)),
            Tag::Subscript => self.stack.push(Frame::new("sub", range)),

            Tag::Link {
                dest_url, title, ..
            } => {
                let f = Frame::new("link", range)
                    .with("href", json!(dest_url.as_ref()))
                    .with("title", json!(title.as_ref()));
                self.stack.push(f);
            }

            Tag::Image {
                dest_url, title, ..
            } => {
                let f = Frame::new("image", range)
                    .with("src", json!(dest_url.as_ref()))
                    .with("title", json!(title.as_ref()));
                self.stack.push(f);
            }

            Tag::MetadataBlock(_) => {} // handled in event_filter before reaching here
        }
    }

    fn flush_paragraph_run(&mut self, run: Vec<Value>, fallback: &Range<usize>) {
        if run.is_empty() {
            return;
        }
        let start = run
            .first()
            .and_then(|n| n.get("range"))
            .and_then(|r| r.as_array())
            .and_then(|a| a.first())
            .and_then(Value::as_u64)
            .unwrap_or(fallback.start as u64);
        let end = run
            .last()
            .and_then(|n| n.get("range"))
            .and_then(|r| r.as_array())
            .and_then(|a| a.get(1))
            .and_then(Value::as_u64)
            .unwrap_or(fallback.end as u64);
        self.flush_block(json!({
            "t": "paragraph",
            "range": [start, end],
            "children": run
        }));
    }

    fn close(&mut self, end: TagEnd) {
        match end {
            // ── Inline span closes: pop frame, attach as inline child of parent ──
            TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Superscript
            | TagEnd::Subscript => {
                if let Some(mut f) = self.stack.pop() {
                    f.node.insert(
                        "children".into(),
                        Value::Array(std::mem::take(&mut f.inline)),
                    );
                    let node = Value::Object(f.node);
                    self.push_inline(node);
                }
            }

            TagEnd::Link | TagEnd::Image => {
                if let Some(mut f) = self.stack.pop() {
                    // For image, inline children are the alt text
                    f.node.insert(
                        "children".into(),
                        Value::Array(std::mem::take(&mut f.inline)),
                    );
                    let node = Value::Object(f.node);
                    self.push_inline(node);
                }
            }

            // ── Block span closes: pop frame, flush to parent or top ──────
            TagEnd::Paragraph => {
                if let Some(mut f) = self.stack.pop() {
                    let children = std::mem::take(&mut f.inline);
                    let has_math_block = children
                        .iter()
                        .any(|c| c.get("t").and_then(Value::as_str) == Some("math_block"));
                    if !has_math_block {
                        f.node.insert("children".into(), Value::Array(children));
                        let node = Value::Object(f.node);
                        self.flush_block(node);
                    } else {
                        let mut inline_run: Vec<Value> = Vec::new();
                        for child in children {
                            if child.get("t").and_then(Value::as_str) == Some("math_block") {
                                self.flush_paragraph_run(std::mem::take(&mut inline_run), &f.range);
                                self.flush_block(child);
                            } else {
                                inline_run.push(child);
                            }
                        }
                        self.flush_paragraph_run(inline_run, &f.range);
                    }
                }
            }

            TagEnd::Heading(_)
            | TagEnd::BlockQuote(_)
            | TagEnd::Item
            | TagEnd::FootnoteDefinition => {
                if let Some(mut f) = self.stack.pop() {
                    let children = std::mem::take(&mut f.inline);
                    f.node.insert("children".into(), Value::Array(children));
                    let node = Value::Object(f.node);
                    self.flush_block(node);
                }
            }

            TagEnd::CodeBlock => {
                if let Some(mut f) = self.stack.pop() {
                    f.node.insert("raw".into(), json!(f.text.trim_end()));
                    let node = Value::Object(f.node);
                    self.flush_block(node);
                }
            }

            TagEnd::HtmlBlock => {
                if let Some(mut f) = self.stack.pop() {
                    if f.text.trim_start().starts_with("<!--")
                        && let Some(pos) = self.directives.iter().position(|(start_byte, _)| {
                            *start_byte >= f.range.start && *start_byte < f.range.end
                        })
                    {
                        let (_, directive_node) = self.directives.remove(pos);
                        self.flush_block(directive_node);
                        return;
                    }
                    f.node.insert("html".into(), json!(f.text));
                    let node = Value::Object(f.node);
                    self.flush_block(node);
                }
            }

            TagEnd::List(_) => {
                if let Some(mut f) = self.stack.pop() {
                    // children were accumulated as block children
                    f.node
                        .insert("items".into(), Value::Array(std::mem::take(&mut f.inline)));
                    let node = Value::Object(f.node);
                    self.flush_block(node);
                }
            }

            // ── Table handling ────────────────────────────────────────────
            TagEnd::TableCell => {
                if let Some(mut f) = self.stack.pop() {
                    f.node.insert(
                        "children".into(),
                        Value::Array(std::mem::take(&mut f.inline)),
                    );
                    let cell = Value::Object(f.node);
                    if self.in_table_head {
                        self.table_headers.push(cell);
                    } else {
                        self.current_row.push(cell);
                    }
                }
            }
            TagEnd::TableHead => {
                self.in_table_head = false;
            }
            TagEnd::TableRow => {
                if !self.current_row.is_empty() {
                    let row = Value::Array(std::mem::take(&mut self.current_row));
                    self.table_rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(mut f) = self.stack.pop() {
                    f.node.insert(
                        "headers".into(),
                        Value::Array(std::mem::take(&mut self.table_headers)),
                    );
                    f.node.insert(
                        "rows".into(),
                        Value::Array(std::mem::take(&mut self.table_rows)),
                    );
                    let node = Value::Object(f.node);
                    self.flush_block(node);
                }
            }

            // ── Definition list ───────────────────────────────────────────
            TagEnd::DefinitionListTitle | TagEnd::DefinitionListDefinition => {
                if let Some(mut f) = self.stack.pop() {
                    f.node.insert(
                        "children".into(),
                        Value::Array(std::mem::take(&mut f.inline)),
                    );
                    let node = Value::Object(f.node);
                    self.push_inline(node);
                }
            }
            TagEnd::DefinitionList => {
                if let Some(mut f) = self.stack.pop() {
                    // pulldown-cmark extends a definition list's range over a following
                    // paragraph it looked ahead into; end the list at its last item instead.
                    if let Some(last_end) = f
                        .inline
                        .last()
                        .and_then(|n| n.get("range"))
                        .and_then(|r| r.get(1))
                        .and_then(Value::as_u64)
                        && (last_end as usize) < f.range.end
                    {
                        f.range.end = last_end as usize;
                        f.node
                            .insert("range".into(), json!([f.range.start, f.range.end]));
                    }
                    f.node
                        .insert("items".into(), Value::Array(std::mem::take(&mut f.inline)));
                    let node = Value::Object(f.node);
                    self.flush_block(node);
                }
            }

            TagEnd::MetadataBlock(_) => {} // already stripped in event_filter
        }
    }

    // ── Routing helpers ───────────────────────────────────────────────────

    /// Push an inline node into the innermost open frame, or to blocks if no frame.
    fn push_inline(&mut self, node: Value) {
        // Fenced/html_block frames accumulate raw text, not inline children.
        if let Some(f) = self.stack.last_mut() {
            match f.node.get("t").and_then(|v| v.as_str()) {
                Some("fenced") => {
                    if let Value::Object(ref obj) = node
                        && let Some(Value::String(s)) = obj.get("text")
                    {
                        f.text.push_str(s);
                        return;
                    }
                    if let Value::Object(ref obj) = node
                        && let Some(Value::String(t)) = obj.get("t")
                        && t == "hard_break"
                    {
                        f.text.push('\n');
                        return;
                    }
                }
                Some("html_block") => {
                    if let Value::Object(ref obj) = node
                        && let Some(Value::String(s)) = obj.get("html").or_else(|| obj.get("text"))
                    {
                        f.text.push_str(s);
                        return;
                    }
                }
                _ => {}
            }
            f.inline.push(node);
        } else {
            self.blocks.push(node);
        }
    }

    /// Flush a completed block node into the parent frame's inline list
    /// (for nested blocks like list items) or into the top-level block list.
    fn flush_block(&mut self, node: Value) {
        if let Some(f) = self.stack.last_mut() {
            f.inline.push(node);
        } else {
            self.blocks.push(node);
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn blockquote_kind(k: BlockQuoteKind) -> &'static str {
    match k {
        BlockQuoteKind::Note => "note",
        BlockQuoteKind::Tip => "tip",
        BlockQuoteKind::Important => "important",
        BlockQuoteKind::Warning => "warning",
        BlockQuoteKind::Caution => "caution",
    }
}

fn col_align(a: Alignment) -> &'static str {
    match a {
        Alignment::Left => "left",
        Alignment::Right => "right",
        Alignment::Center => "center",
        Alignment::None => "none",
    }
}

#[cfg(test)]
pub(crate) fn parse_fence_info(info: &str) -> (String, std::collections::HashMap<String, Value>) {
    let (name, parsed) = parse_info_and_attrs(info);
    (name, parsed.attrs.into_iter().collect())
}

fn merge_directives(mut blocks: Vec<Value>, directives: DirectiveTable) -> Vec<Value> {
    for (start_byte, node) in directives {
        let idx = blocks
            .iter()
            .position(|b| {
                if let Some(arr) = b.get("range").and_then(|v| v.as_array())
                    && let Some(start) = arr.first().and_then(|v| v.as_u64())
                {
                    return start as usize >= start_byte;
                }
                false
            })
            .unwrap_or(blocks.len());
        blocks.insert(idx, node);
    }
    blocks
}
