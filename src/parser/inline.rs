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

//! Native inline parser (TASK-CORE-04 Phase 2).
//!
//! The algorithm follows pulldown-cmark 0.13 (MIT; `punct.rs` carries the
//! licence) so that existing documents keep their AST, ranges included:
//!
//! 1. **Tokenize** each line of a leaf block: special bytes become candidate
//!    items (delimiter runs, brackets, backticks, `$`, `<`, entities, line
//!    breaks); everything else is text. Items keep source byte ranges.
//! 2. **Resolve** in one left-to-right pass: code spans, math, inline HTML,
//!    autolinks, then links, images, footnote references and wikilinks at
//!    each `]`. MarkPlus widgets `:[…]{name}` are brackets too, so they bind
//!    tighter than emphasis and win over reference links (ARCHITECTURE_REVIEW
//!    A2). `{…}` attributes after a link or image are consumed here as well.
//! 3. **Emphasis** with the CommonMark delimiter algorithm, separately for
//!    each nesting level (link, image and widget contents are their own
//!    level).
//!
//! Items live in a flat arena linked by `next` / `child` indices, and every
//! pass is a loop, so deep nesting never recurses.

use super::attrs::{
    ParsedAttrs, attr_key_diagnostics, find_closing_brace, parse_attr_block_v2, parse_widget_info,
};
use super::block::Line;
use super::punct::is_punctuation;
use super::scan::{RefDef, decode_entity, normalize_label};
use crate::diagnostics::Diagnostic;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};

const NIL: usize = usize::MAX;
const LINK_MAX_NESTED_PARENS: usize = 32;
const MATH_BRACE_CONTEXT_MAX_NESTING: usize = 25;
/// Maximum nesting of inline widgets `:[ :[ … ] ]`; a deeper `:[` is an
/// ordinary bracket (docs/parsing-spec.md §1.5).
const MAX_WIDGET_DEPTH: usize = 32;

// ── Document-wide context ───────────────────────────────────────────────

/// What inline parsing needs from the whole document.
pub(crate) struct Ctx<'a> {
    pub src: &'a str,
    /// Link reference definitions by normalized label.
    pub refs: &'a HashMap<String, RefDef>,
    /// Normalized labels of footnote definitions (GFM: only defined
    /// references are references).
    pub footnotes: HashSet<String>,
    /// Parse `[[wikilinks]]` (Compat mode).
    pub wikilinks: bool,
    /// GFM extended autolinks (`www.`, `https://…`, emails in text).
    pub extended_autolinks: bool,
    /// Remaining bytes reference links may expand to (pulldown-cmark's
    /// `link_ref_expansion_limit`, against exponential output).
    pub expansion_limit: usize,
    pub diagnostics: Vec<Diagnostic>,
}

impl<'a> Ctx<'a> {
    pub fn new(src: &'a str, refs: &'a HashMap<String, RefDef>) -> Self {
        Self {
            src,
            refs,
            footnotes: HashSet::new(),
            wikilinks: true,
            extended_autolinks: true,
            expansion_limit: src.len().max(100_000),
            diagnostics: Vec::new(),
        }
    }
}

/// The kind of leaf block whose text is parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeafKind {
    /// Paragraph (or tight paragraph): display math becomes a block.
    Paragraph,
    /// Heading: `{…}` attributes at the end; display math stays inline.
    Heading,
    /// Definition term: display math stays inline.
    Title,
    /// Table cell: `\|` is a pipe; display math stays inline.
    Cell,
}

/// Brace nesting used to match `$` math delimiters (pulldown-cmark): a
/// math span's delimiters must be in the same brace context. Shared by all
/// cells of a table.
#[derive(Default)]
pub(crate) struct BraceState {
    stack: Vec<u8>,
    next: usize,
}

/// Result of parsing one leaf: inline AST nodes, plus heading attributes.
pub(crate) struct Parsed {
    pub nodes: Vec<Value>,
    pub attrs: Option<ParsedAttrs>,
}

/// Parses the inline content of a leaf block given by its `lines`.
pub(crate) fn parse_leaf(
    ctx: &mut Ctx<'_>,
    lines: &[Line],
    kind: LeafKind,
    task: Option<(bool, usize, usize)>,
    atx_end: Option<usize>,
    braces: &mut BraceState,
) -> Parsed {
    let mut p = Inline::new(ctx, lines, kind);
    if let Some((checked, s, e)) = task {
        p.append(s, e, Body::TaskListMarker(checked));
    }
    p.tokenize(braces);
    if let Some(raw_end) = atx_end {
        p.atx_trailing(raw_end);
    }
    let head = p.head;
    // As in pulldown-cmark, a chain is processed from its first candidate
    // item on (which matters for a backslash break that ends it).
    let first = p.first_candidate(head);
    if first != NIL {
        p.resolve(first);
        p.emphasis(first);
    }
    p.nested_emphasis(head);
    if p.ctx.extended_autolinks {
        p.extended_autolinks();
    }
    let attrs = if kind == LeafKind::Heading {
        p.heading_attrs()
    } else {
        None
    };
    let head = p.head;
    let nodes = p.build_values(head);
    Parsed { nodes, attrs }
}

// ── Items ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum Body {
    // Candidates, resolved by the passes.
    /// Delimiter run: remaining length, can open, can close.
    MaybeEmphasis(usize, bool, bool),
    /// `$`: can open, can close, brace context.
    MaybeMath(bool, bool, u8),
    /// Backtick run: length, preceded by a backslash.
    MaybeCode(usize, bool),
    MaybeHtml,
    /// `[`; `true` when a `:` item right before it makes it a widget opener.
    MaybeLinkOpen(bool),
    /// `]`; `false` once tried as the label of `[text][label]`.
    MaybeLinkClose(bool),
    MaybeImage,

    // Resolved inline nodes.
    Emphasis,
    Strong,
    Strikethrough,
    Superscript,
    Subscript,
    /// Math source; `true` for display (`$$`).
    Math(String, bool),
    Code(String),
    Link(Box<LinkData>),
    Image(Box<LinkData>),
    Widget(Box<(String, ParsedAttrs)>),
    FootnoteReference(String),
    TaskListMarker(bool),
    /// Inline HTML, the source slice.
    InlineHtml,
    /// Inline HTML with container prefixes removed.
    OwnedInlineHtml(String),
    /// Text that is not the source slice (entities, `!`, `\`).
    SynthesizeText(String),
    /// Text: the source slice.
    Text,
    /// The `:` of a widget opener (text unless a widget forms).
    Colon,
    SoftBreak,
    /// `true` for a backslash break.
    HardBreak(bool),
}

#[derive(Debug, Clone, PartialEq, Default)]
struct LinkData {
    href: String,
    title: String,
    attrs: ParsedAttrs,
}

#[derive(Debug, Clone)]
struct Node {
    start: usize,
    end: usize,
    body: Body,
    next: usize,
    child: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LinkTy {
    Link,
    Image,
    Disabled,
}

#[derive(Clone, Copy, Debug)]
struct LinkEl {
    node: usize,
    ty: LinkTy,
    /// The `:` item of a widget opener, or `NIL`.
    colon: usize,
}

#[derive(Default)]
struct LinkStack {
    inner: Vec<LinkEl>,
    disabled_ix: usize,
}

impl LinkStack {
    fn push(&mut self, el: LinkEl) {
        self.inner.push(el);
    }
    fn pop(&mut self) -> Option<LinkEl> {
        let el = self.inner.pop();
        self.disabled_ix = self.disabled_ix.min(self.inner.len());
        el
    }
    fn clear(&mut self) {
        self.inner.clear();
        self.disabled_ix = 0;
    }
    fn disable_all_links(&mut self) {
        for el in &mut self.inner[self.disabled_ix..] {
            if el.ty == LinkTy::Link {
                el.ty = LinkTy::Disabled;
            }
        }
        self.disabled_ix = self.inner.len();
    }
}

#[derive(Clone, Copy)]
struct InlineEl {
    start: usize,
    count: usize,
    run_length: usize,
    c: u8,
    both: bool,
}

#[derive(Default)]
struct InlineStack {
    stack: Vec<InlineEl>,
    lower_bounds: [usize; 9],
}

impl InlineStack {
    const UNDERSCORE_NOT_BOTH: usize = 0;
    const ASTERISK_NOT_BOTH: usize = 1;
    const ASTERISK_BASE: usize = 2;
    const TILDES: usize = 5;
    const UNDERSCORE_BASE: usize = 6;

    fn get_lowerbound(&self, c: u8, count: usize, both: bool) -> usize {
        if c == b'_' {
            let mod3 = self.lower_bounds[Self::UNDERSCORE_BASE + count % 3];
            if both {
                mod3
            } else {
                mod3.min(self.lower_bounds[Self::UNDERSCORE_NOT_BOTH])
            }
        } else if c == b'*' {
            let mod3 = self.lower_bounds[Self::ASTERISK_BASE + count % 3];
            if both {
                mod3
            } else {
                mod3.min(self.lower_bounds[Self::ASTERISK_NOT_BOTH])
            }
        } else {
            self.lower_bounds[Self::TILDES]
        }
    }

    fn set_lowerbound(&mut self, c: u8, count: usize, both: bool, new_bound: usize) {
        if c == b'_' {
            self.lower_bounds[Self::UNDERSCORE_BASE + count % 3] = new_bound;
            if !both {
                self.lower_bounds[Self::UNDERSCORE_NOT_BOTH] = new_bound;
            }
        } else if c == b'*' {
            self.lower_bounds[Self::ASTERISK_BASE + count % 3] = new_bound;
            if !both {
                self.lower_bounds[Self::ASTERISK_NOT_BOTH] = new_bound;
            }
        } else {
            self.lower_bounds[Self::TILDES] = new_bound;
        }
    }

    fn truncate(&mut self, new_bound: usize) {
        self.stack.truncate(new_bound);
        for lb in &mut self.lower_bounds {
            if *lb > new_bound {
                *lb = new_bound;
            }
        }
    }

    fn push(&mut self, el: InlineEl) {
        if el.c == b'~' {
            self.lower_bounds[Self::TILDES] = self.lower_bounds[Self::TILDES].min(self.stack.len());
        }
        self.stack.push(el);
    }
}

/// Code span delimiters by length, for amortized constant-time matching.
#[derive(Default)]
struct CodeDelims {
    inner: HashMap<usize, VecDeque<usize>>,
    seen_first: bool,
}

impl CodeDelims {
    fn insert(&mut self, count: usize, ix: usize) {
        if self.seen_first {
            self.inner.entry(count).or_default().push_back(ix);
        } else {
            // The first one is always an opener.
            self.seen_first = true;
        }
    }
    fn is_populated(&self) -> bool {
        !self.inner.is_empty()
    }
    fn find(&mut self, open_ix: usize, count: usize) -> Option<usize> {
        while let Some(ix) = self.inner.get_mut(&count)?.pop_front() {
            if ix > open_ix {
                return Some(ix);
            }
        }
        None
    }
    fn clear(&mut self) {
        self.inner.clear();
        self.seen_first = false;
    }
}

/// Math delimiters by brace context: (node, can close, is display).
#[derive(Default)]
struct MathDelims {
    inner: HashMap<u8, VecDeque<(usize, bool, bool)>>,
}

/// Positions where an inline HTML scan already failed (linear time).
#[derive(Default)]
struct HtmlGuard {
    cdata: usize,
    processing: usize,
    declaration: usize,
    comment: usize,
}

enum RefScan {
    LinkLabel(String, usize),
    Collapsed(usize),
    UnexpectedFootnote,
    Failed,
}

enum Label {
    Link(String),
    Footnote(String),
}

// ── Parser state for one leaf ───────────────────────────────────────────

struct Inline<'c, 'a, 'l> {
    ctx: &'c mut Ctx<'a>,
    src: &'a str,
    b: &'a [u8],
    lines: &'l [Line],
    kind: LeafKind,
    /// End of the block for scanners (after the last line's ending; the
    /// cell end for table cells).
    limit: usize,
    nodes: Vec<Node>,
    head: usize,
    tail: usize,
    link_stack: LinkStack,
    wikilink_stack: LinkStack,
    code_delims: CodeDelims,
    math_delims: MathDelims,
    html_guard: HtmlGuard,
    /// Open widget openers on the link stack.
    widget_depth: usize,
}

fn eol_len(b: &[u8], at: usize) -> usize {
    match b.get(at) {
        Some(b'\r') if b.get(at + 1) == Some(&b'\n') => 2,
        Some(b'\n' | b'\r') => 1,
        _ => 0,
    }
}

fn is_ws(c: u8) -> bool {
    (0x09..=0x0d).contains(&c) || c == b' '
}

fn is_ws_no_nl(c: u8) -> bool {
    matches!(c, b'\t' | 0x0b | 0x0c | b' ')
}

fn scan_while(b: &[u8], f: impl Fn(u8) -> bool) -> usize {
    b.iter().take_while(|&&c| f(c)).count()
}

fn scan_rev_while(b: &[u8], f: impl Fn(u8) -> bool) -> usize {
    b.iter().rev().take_while(|&&c| f(c)).count()
}

/// Line ending at the start of `b`: its length, `Some(0)` at the end of input.
fn scan_eol(b: &[u8]) -> Option<usize> {
    match b {
        [] => Some(0),
        [b'\n', ..] => Some(1),
        [b'\r', b'\n', ..] => Some(2),
        [b'\r', ..] => Some(1),
        _ => None,
    }
}

impl<'c, 'a, 'l> Inline<'c, 'a, 'l> {
    fn new(ctx: &'c mut Ctx<'a>, lines: &'l [Line], kind: LeafKind) -> Self {
        let src = ctx.src;
        let b = src.as_bytes();
        let limit = match lines.last() {
            Some(l) if kind == LeafKind::Cell => l.end,
            Some(l) => l.end + eol_len(b, l.end),
            None => 0,
        };
        Self {
            ctx,
            src,
            b,
            lines,
            kind,
            limit,
            nodes: Vec::new(),
            head: NIL,
            tail: NIL,
            link_stack: LinkStack::default(),
            wikilink_stack: LinkStack::default(),
            code_delims: CodeDelims::default(),
            math_delims: MathDelims::default(),
            html_guard: HtmlGuard::default(),
            widget_depth: 0,
        }
    }

    fn in_table(&self) -> bool {
        self.kind == LeafKind::Cell
    }

    /// The first item of the chain at `n` that the passes act on.
    fn first_candidate(&self, mut n: usize) -> usize {
        while n != NIL {
            if matches!(
                self.nodes[n].body,
                Body::MaybeEmphasis(..)
                    | Body::MaybeMath(..)
                    | Body::MaybeCode(..)
                    | Body::MaybeHtml
                    | Body::MaybeLinkOpen(_)
                    | Body::MaybeLinkClose(_)
                    | Body::MaybeImage
                    | Body::Colon
            ) {
                return n;
            }
            n = self.nodes[n].next;
        }
        NIL
    }

    /// pulldown-cmark trims an ATX heading's content of spaces and line
    /// endings only (and the closing sequence), then sets the end of the last
    /// item there, so trailing tabs stay in the text. `raw_end` is the end
    /// of the heading line without its line ending.
    fn atx_trailing(&mut self, raw_end: usize) {
        let (Some(first), true) = (self.lines.first(), self.tail != NIL) else {
            return;
        };
        let start = first.start;
        let text = &self.b[start..raw_end.max(start)];
        let mut limit = text
            .iter()
            .rposition(|&c| !matches!(c, b'\n' | b'\r' | b' '))
            .map_or(0, |i| i + 1);
        let closer = text[..limit]
            .iter()
            .rposition(|&c| c != b'#')
            .map_or(0, |i| i + 1);
        if closer == 0 {
            limit = 0;
        } else {
            let spaces = scan_rev_while(&text[..closer], |c| c == b' ');
            if spaces > 0 {
                limit = closer - spaces;
            }
        }
        let tail = self.tail;
        self.nodes[tail].end = start + limit;
    }

    fn create(&mut self, start: usize, end: usize, body: Body) -> usize {
        self.nodes.push(Node {
            start,
            end,
            body,
            next: NIL,
            child: NIL,
        });
        self.nodes.len() - 1
    }

    fn append(&mut self, start: usize, end: usize, body: Body) -> usize {
        let ix = self.create(start, end, body);
        if self.tail == NIL {
            self.head = ix;
        } else {
            self.nodes[self.tail].next = ix;
        }
        self.tail = ix;
        ix
    }

    fn append_text(&mut self, start: usize, end: usize) {
        if end > start {
            if self.tail != NIL
                && self.nodes[self.tail].body == Body::Text
                && self.nodes[self.tail].end == start
            {
                self.nodes[self.tail].end = end;
                return;
            }
            self.append(start, end, Body::Text);
        }
    }

    /// Bytes to skip after a line ending at `pos` (the start of the next
    /// source line) to get past that line's container prefixes.
    fn skip_prefix(&self, pos: usize) -> usize {
        // The line starting at `pos` follows the last line ending before it.
        let k = self.lines.partition_point(|l| l.end < pos);
        if k == 0 || k >= self.lines.len() {
            return 0;
        }
        let prev = &self.lines[k - 1];
        if prev.end + eol_len(self.b, prev.end) == pos {
            self.lines[k].prefix.saturating_sub(pos)
        } else {
            0
        }
    }

    // ── 1. Tokenizer ────────────────────────────────────────────────────

    fn tokenize(&mut self, braces: &mut BraceState) {
        let lines = self.lines;
        let table = self.in_table();
        for (i, line) in lines.iter().enumerate() {
            let last = i + 1 == lines.len();
            self.parse_line(line.start, line.end, table, last, braces);
        }
    }

    /// Tokenizes `src[start..end]` (one line or one cell), then the line's
    /// soft or hard break unless it is the `last` line.
    fn parse_line(
        &mut self,
        start: usize,
        end: usize,
        table: bool,
        last: bool,
        braces: &mut BraceState,
    ) {
        let b = self.b;
        let src = self.src;
        let mut begin_text = start;
        // Index of the last backslash-escaped character (a `\:` is no
        // widget opener).
        let mut escaped_at = NIL;
        let mut ix = start;
        let last_line = last || table;
        while ix < end {
            let c = b[ix];
            let mut skip = 0;
            match c {
                b'\\' => {
                    if ix + 1 < end && b[ix + 1].is_ascii_punctuation() {
                        self.append_text(begin_text, ix);
                        if b[ix + 1] == b'`' {
                            let count = 1 + scan_while(&b[ix + 2..end], |x| x == b'`');
                            self.append(ix + 1, ix + count + 1, Body::MaybeCode(count, true));
                            begin_text = ix + 1 + count;
                            skip = count;
                        } else if b[ix + 1] == b'|' && table {
                            begin_text = ix + 1;
                            skip = 1;
                        } else if ix + 2 < end && b[ix + 1] == b'\\' && b[ix + 2] == b'|' && table {
                            begin_text = ix + 2;
                            skip = 2;
                        } else {
                            begin_text = ix + 1;
                            escaped_at = ix + 1;
                            skip = 1;
                        }
                    }
                }
                b'*' | b'_' | b'~' | b'^' => {
                    let count = 1 + scan_while(&b[ix + 1..end], |x| x == c);
                    let line = &src[start..];
                    let suffix = &src[ix..];
                    let can_open = delim_run_can_open(line, suffix, count, ix - start, table);
                    let can_close = delim_run_can_close(line, suffix, count, ix - start, table);
                    let is_valid_seq = c != b'~' || count <= 2;
                    if (can_open || can_close) && is_valid_seq {
                        self.append_text(begin_text, ix);
                        for i in 0..count {
                            self.append(
                                ix + i,
                                ix + i + 1,
                                Body::MaybeEmphasis(count - i, can_open, can_close),
                            );
                        }
                        begin_text = ix + count;
                    }
                    skip = count - 1;
                }
                b'$' => {
                    let can_open = !b.get(ix + 1).copied().is_none_or(is_ws);
                    let can_close = ix > start && !is_ws(b[ix - 1]);
                    let ctx = if braces.stack.len() > MATH_BRACE_CONTEXT_MAX_NESTING {
                        braces.next as u8
                    } else {
                        match braces.stack.last() {
                            Some(&c) => c,
                            None => {
                                braces.stack.push(!0);
                                !0
                            }
                        }
                    };
                    self.append_text(begin_text, ix);
                    self.append(ix, ix + 1, Body::MaybeMath(can_open, can_close, ctx));
                    begin_text = ix + 1;
                }
                b'{' => {
                    if braces.stack.len() == MATH_BRACE_CONTEXT_MAX_NESTING {
                        braces.stack.push(braces.next as u8);
                        braces.next = MATH_BRACE_CONTEXT_MAX_NESTING;
                    } else if braces.stack.len() > MATH_BRACE_CONTEXT_MAX_NESTING {
                        braces.next += 1;
                    } else if !braces.stack.is_empty() {
                        braces.stack.push(braces.next as u8);
                        braces.next += 1;
                    }
                }
                b'}' => {
                    if let [top] = &mut braces.stack[..] {
                        *top = top.wrapping_sub(1);
                    } else if braces.stack.len() > MATH_BRACE_CONTEXT_MAX_NESTING {
                        if braces.next <= MATH_BRACE_CONTEXT_MAX_NESTING {
                            braces.stack.pop();
                        } else {
                            braces.next -= 1;
                        }
                    } else {
                        braces.stack.pop();
                    }
                }
                b'`' => {
                    self.append_text(begin_text, ix);
                    let count = 1 + scan_while(&b[ix + 1..end], |x| x == b'`');
                    self.append(ix, ix + count, Body::MaybeCode(count, false));
                    begin_text = ix + count;
                    skip = count - 1;
                }
                b'<' if b.get(ix + 1) != Some(&b'\\') => {
                    self.append_text(begin_text, ix);
                    self.append(ix, ix + 1, Body::MaybeHtml);
                    begin_text = ix + 1;
                }
                b'!' => {
                    if ix + 1 < end && b[ix + 1] == b'[' {
                        self.append_text(begin_text, ix);
                        self.append(ix, ix + 2, Body::MaybeImage);
                        begin_text = ix + 2;
                        skip = 1;
                    }
                }
                b'[' => {
                    // `:[` opens a widget (MarkPlus) unless the `:` is escaped.
                    let widget =
                        ix > start && b[ix - 1] == b':' && escaped_at != ix - 1 && begin_text < ix;
                    if widget {
                        self.append_text(begin_text, ix - 1);
                        self.append(ix - 1, ix, Body::Colon);
                    } else {
                        self.append_text(begin_text, ix);
                    }
                    self.append(ix, ix + 1, Body::MaybeLinkOpen(widget));
                    begin_text = ix + 1;
                }
                b']' => {
                    self.append_text(begin_text, ix);
                    self.append(ix, ix + 1, Body::MaybeLinkClose(true));
                    begin_text = ix + 1;
                }
                b'&' => {
                    if let Some((value, n)) = decode_entity(&src[ix..end]) {
                        self.append_text(begin_text, ix);
                        self.append(ix, ix + n, Body::SynthesizeText(value));
                        begin_text = ix + n;
                        skip = n - 1;
                    }
                }
                // End of the cell (an escaped `\|` is text).
                b'|' if table && (ix == 0 || b[ix - 1] != b'\\') => {
                    let trailing = scan_rev_while(&b[begin_text..ix], is_ws_no_nl);
                    self.append_text(begin_text, ix - trailing);
                    return;
                }
                _ => {}
            }
            ix += 1 + skip;
        }
        // End of the line: the text before trailing whitespace, then the
        // break (unless this is the last line).
        let ix = end;
        if last_line {
            let trailing = scan_rev_while(&b[begin_text.min(ix)..ix], is_ws_no_nl);
            self.append_text(begin_text, ix - trailing);
            return;
        }
        let end_ix = ix + eol_len(b, ix);
        let backslashes = scan_rev_while(&b[start..ix], |x| x == b'\\');
        if backslashes % 2 == 1 {
            self.append_text(begin_text, ix - 1);
            self.append(ix - 1, end_ix, Body::HardBreak(true));
            return;
        }
        let trailing = scan_rev_while(&b[start..ix], is_ws_no_nl);
        if trailing >= 2 {
            self.append_text(begin_text, ix - trailing);
            self.append(ix - trailing, end_ix, Body::HardBreak(false));
            return;
        }
        self.append_text(begin_text, ix - trailing);
        self.append(ix, end_ix, Body::SoftBreak);
    }

    // ── 2. Code, math, HTML, links, widgets ─────────────────────────────

    fn scan_nodes_to_ix(&self, mut node: usize, ix: usize) -> usize {
        while node != NIL {
            if self.nodes[node].end <= ix {
                node = self.nodes[node].next;
            } else {
                break;
            }
        }
        node
    }

    fn set_start_at_least(&mut self, node: usize, ix: usize) {
        if node != NIL {
            self.nodes[node].start = self.nodes[node].start.max(ix);
        }
    }

    fn resolve(&mut self, head: usize) {
        let mut cur = head;
        let mut prev = NIL;
        while cur != NIL {
            let cur_ix = cur;
            match self.nodes[cur_ix].body.clone() {
                Body::MaybeHtml => {
                    let next = self.nodes[cur_ix].next;
                    let from = if next != NIL {
                        self.nodes[next].start
                    } else {
                        NIL
                    };
                    if from != NIL
                        && let Some((ix, uri, email)) = self.scan_autolink(from)
                    {
                        let node = self.scan_nodes_to_ix(next, ix);
                        let start = self.nodes[cur_ix].start;
                        let text = self.create(start + 1, ix - 1, Body::Text);
                        let href = if email { format!("mailto:{uri}") } else { uri };
                        self.nodes[cur_ix].body = Body::Link(Box::new(LinkData {
                            href,
                            ..LinkData::default()
                        }));
                        self.nodes[cur_ix].end = ix;
                        self.nodes[cur_ix].next = node;
                        self.nodes[cur_ix].child = text;
                        let skip = self.take_link_attrs(cur_ix, ix);
                        let node = self.scan_nodes_to_ix(node, skip);
                        self.nodes[cur_ix].next = node;
                        self.set_start_at_least(node, skip);
                        prev = cur_ix;
                        cur = node;
                        continue;
                    }
                    if from != NIL
                        && let Some((span, ix)) = self.scan_inline_html(from)
                    {
                        let node = self.scan_nodes_to_ix(next, ix);
                        self.nodes[cur_ix].body = match span {
                            Some(s) => Body::OwnedInlineHtml(s),
                            None => Body::InlineHtml,
                        };
                        self.nodes[cur_ix].end = ix;
                        self.nodes[cur_ix].next = node;
                        self.set_start_at_least(node, ix);
                        prev = cur_ix;
                        cur = node;
                        continue;
                    }
                    self.nodes[cur_ix].body = Body::Text;
                }
                Body::MaybeMath(can_open, _, brace) => {
                    if !can_open {
                        self.nodes[cur_ix].body = Body::Text;
                    } else {
                        let is_display = self.is_math(self.nodes[cur_ix].next);
                        let result = if !self.math_delims.inner.is_empty() {
                            self.find_math(cur_ix, is_display, brace)
                        } else {
                            let mut scan = self.nodes[cur_ix].next;
                            if is_display {
                                scan = self.nodes[scan].next;
                            }
                            let mut invalid = false;
                            while scan != NIL {
                                if let Body::MaybeMath(_, can_close, delim_brace) =
                                    self.nodes[scan].body
                                {
                                    let delim_is_display = self.is_math(self.nodes[scan].next);
                                    if !invalid && delim_brace == brace {
                                        if (!is_display && can_close)
                                            || (is_display && delim_is_display)
                                        {
                                            self.math_delims.inner.clear();
                                            break;
                                        }
                                        invalid = true;
                                    }
                                    self.math_delims
                                        .inner
                                        .entry(delim_brace)
                                        .or_default()
                                        .push_back((scan, can_close, delim_is_display));
                                }
                                scan = self.nodes[scan].next;
                            }
                            scan
                        };
                        if result != NIL {
                            self.make_math_span(cur_ix, result);
                        } else {
                            self.nodes[cur_ix].body = Body::Text;
                        }
                    }
                }
                Body::MaybeCode(mut search_count, backslash) => {
                    let mut done = false;
                    if backslash {
                        search_count -= 1;
                        if search_count == 0 {
                            self.nodes[cur_ix].body = Body::Text;
                            done = true;
                        }
                    }
                    if !done {
                        if self.code_delims.is_populated() {
                            match self.code_delims.find(cur_ix, search_count) {
                                Some(close) => self.make_code_span(cur_ix, close, backslash),
                                None => self.nodes[cur_ix].body = Body::Text,
                            }
                        } else {
                            let mut scan = if search_count > 0 {
                                self.nodes[cur_ix].next
                            } else {
                                NIL
                            };
                            while scan != NIL {
                                if let Body::MaybeCode(delim_count, _) = self.nodes[scan].body {
                                    if search_count == delim_count {
                                        self.make_code_span(cur_ix, scan, backslash);
                                        self.code_delims.clear();
                                        break;
                                    }
                                    self.code_delims.insert(delim_count, scan);
                                }
                                scan = self.nodes[scan].next;
                            }
                            if scan == NIL {
                                self.nodes[cur_ix].body = Body::Text;
                            }
                        }
                    }
                }
                Body::MaybeLinkOpen(widget) => {
                    self.nodes[cur_ix].body = Body::Text;
                    let next = self.nodes[cur_ix].next;
                    let doubled =
                        next != NIL && self.nodes[next].body == Body::MaybeLinkOpen(false);
                    // A widget opener is the `:` item right before.
                    let widget = widget && prev != NIL && self.nodes[prev].body == Body::Colon;
                    let colon = if widget && self.widget_depth < MAX_WIDGET_DEPTH {
                        self.widget_depth += 1;
                        prev
                    } else {
                        if widget && prev != NIL {
                            // Too deep: the `:` is plain text.
                            self.nodes[prev].body = Body::Text;
                        }
                        NIL
                    };
                    let el = LinkEl {
                        node: cur_ix,
                        ty: LinkTy::Link,
                        colon,
                    };
                    if self.ctx.wikilinks && doubled {
                        self.wikilink_stack.push(el);
                    }
                    self.link_stack.push(el);
                }
                Body::MaybeImage => {
                    self.nodes[cur_ix].body = Body::Text;
                    let next = self.nodes[cur_ix].next;
                    let doubled =
                        next != NIL && self.nodes[next].body == Body::MaybeLinkOpen(false);
                    let el = LinkEl {
                        node: cur_ix,
                        ty: LinkTy::Image,
                        colon: NIL,
                    };
                    if self.ctx.wikilinks && doubled {
                        self.wikilink_stack.push(el);
                    }
                    self.link_stack.push(el);
                }
                Body::MaybeLinkClose(could_be_ref) => {
                    self.nodes[cur_ix].body = Body::Text;
                    let tos = self.link_stack.pop();
                    if let Some(t) = tos
                        && t.colon != NIL
                    {
                        self.widget_depth -= 1;
                    }
                    let next = self.nodes[cur_ix].next;
                    if self.ctx.wikilinks
                        && next != NIL
                        && matches!(self.nodes[next].body, Body::MaybeLinkClose(_))
                        && let Some(node) = self.handle_wikilink(cur_ix, prev)
                    {
                        prev = node;
                        cur = self.nodes[node].next;
                        continue;
                    }
                    if let Some(tos) = tos {
                        if tos.colon != NIL
                            && let Some(w) = self.try_widget(tos, cur_ix, prev)
                        {
                            prev = w;
                            cur = self.nodes[w].next;
                            continue;
                        }
                        if tos.ty != LinkTy::Disabled
                            && let Some((p, c)) = self.close_link(tos, cur_ix, prev, could_be_ref)
                        {
                            prev = p;
                            cur = c;
                            continue;
                        }
                    }
                }
                _ => {}
            }
            prev = cur;
            cur = self.nodes[cur].next;
        }
        for el in std::mem::take(&mut self.link_stack.inner) {
            if el.colon != NIL {
                self.unclosed_widget(el.colon);
            }
        }
        self.link_stack.clear();
        self.wikilink_stack.clear();
        self.code_delims.clear();
        self.math_delims.inner.clear();
        self.widget_depth = 0;
    }

    fn unclosed_widget(&mut self, colon: usize) {
        let start = self.nodes[colon].start;
        self.ctx.diagnostics.push(Diagnostic::warning(
            "widget.unclosed",
            "unclosed inline widget `:[...]` fell back to literal text",
            Some([start, start + 2]),
        ));
    }

    fn is_math(&self, node: usize) -> bool {
        node != NIL && matches!(self.nodes[node].body, Body::MaybeMath(..))
    }

    fn find_math(&mut self, open_ix: usize, is_display: bool, brace: u8) -> usize {
        loop {
            let Some(queue) = self.math_delims.inner.get_mut(&brace) else {
                return NIL;
            };
            let Some((ix, can_close, delim_is_display)) = queue.pop_front() else {
                return NIL;
            };
            if ix <= open_ix || (is_display && self.nodes[open_ix].next == ix) {
                continue;
            }
            let can_close = can_close && self.nodes[open_ix].end != self.nodes[ix].start;
            if (!is_display && can_close) || (is_display && delim_is_display) {
                return ix;
            }
            // Leave it as a tombstone for the next opener.
            if let Some(q) = self.math_delims.inner.get_mut(&brace) {
                q.push_front((ix, can_close, delim_is_display));
            }
            return NIL;
        }
    }

    fn make_math_span(&mut self, open: usize, mut close: usize) {
        let start_is_display = {
            let n = self.nodes[open].next;
            n != NIL && n != close && self.is_math(n)
        };
        let end_is_display = self.is_math(self.nodes[close].next);
        let is_display = start_is_display && end_is_display;
        if is_display {
            close = self.nodes[close].next;
            self.nodes[open].next = close;
            self.nodes[open].end += 1;
            self.nodes[close].start -= 1;
        } else {
            if self.nodes[open].end == self.nodes[close].start {
                // Inline math cannot be empty.
                self.nodes[open].body = Body::Text;
                return;
            }
            self.nodes[open].next = close;
        }
        let span_start = self.nodes[open].end;
        let span_end = self.nodes[close].start;
        let text = self.spanned_text(span_start, span_end, false);
        self.nodes[open].body = Body::Math(text, is_display);
        self.nodes[open].end = self.nodes[close].end;
        self.nodes[open].next = self.nodes[close].next;
    }

    /// The text between delimiters with container prefixes removed after line
    /// endings (code spans turn line endings into spaces).
    fn spanned_text(&self, start: usize, end: usize, code: bool) -> String {
        let b = self.b;
        let src = self.src;
        let mut buf = String::new();
        let mut mark = start;
        let mut ix = start;
        while ix < end {
            let c = b[ix];
            if c == b'\r' || c == b'\n' {
                if code {
                    buf.push_str(&src[mark..ix]);
                    buf.push(' ');
                    ix += 1;
                } else {
                    ix += 1;
                    buf.push_str(&src[mark..ix]);
                }
                ix += self.skip_prefix_from(ix);
                mark = ix;
            } else if c == b'\\' && b.get(ix + 1) == Some(&b'|') && self.in_table() {
                buf.push_str(&src[mark..ix]);
                buf.push('|');
                ix += 2;
                mark = ix;
            } else {
                ix += 1;
            }
        }
        buf.push_str(&src[mark..end.max(mark)]);
        buf
    }

    /// Like [`Self::skip_prefix`] for a position just after a `\r` or `\n`
    /// byte (`\r\n` counts once, after its `\n`).
    fn skip_prefix_from(&self, ix: usize) -> usize {
        if ix > 0 && self.b[ix - 1] == b'\r' && self.b.get(ix) == Some(&b'\n') {
            return 0;
        }
        self.skip_prefix(ix)
    }

    fn make_code_span(&mut self, open: usize, close: usize, backslash: bool) {
        let span_start = self.nodes[open].end;
        let span_end = self.nodes[close].start;
        let mut s = self.spanned_text(span_start, span_end, true);
        let opening = s.as_bytes().first() == Some(&b' ');
        let closing = s.as_bytes().last() == Some(&b' ');
        let all_spaces = s.bytes().all(|c| c == b' ');
        if !all_spaces && opening && closing && !s.is_empty() {
            s.remove(0);
            s.pop();
        }
        if backslash {
            self.nodes[open].body = Body::Text;
            self.nodes[open].end = self.nodes[open].start + 1;
            self.nodes[open].next = close;
            self.nodes[close].body = Body::Code(s);
            self.nodes[close].start = self.nodes[open].start + 1;
        } else {
            self.nodes[open].body = Body::Code(s);
            self.nodes[open].end = self.nodes[close].end;
            self.nodes[open].next = self.nodes[close].next;
        }
    }

    // ── Inline HTML and autolinks ───────────────────────────────────────

    fn scan_autolink(&self, start: usize) -> Option<(usize, String, bool)> {
        let text = &self.src[..self.limit];
        scan_uri(text, start)
            .map(|(e, u)| (e, u, false))
            .or_else(|| scan_email(text, start).map(|(e, u)| (e, u, true)))
    }

    /// Inline HTML starting after `<` at `ix`: the HTML (owned when container
    /// prefixes were removed) and the end position.
    fn scan_inline_html(&mut self, ix: usize) -> Option<(Option<String>, usize)> {
        let bytes = &self.b[..self.limit];
        let c = *bytes.get(ix)?;
        if c == b'!' {
            let end = scan_inline_html_comment(bytes, ix + 1, &mut self.html_guard)?;
            Some((None, end))
        } else if c == b'?' {
            let end = scan_inline_html_processing(bytes, ix + 1, &mut self.html_guard)?;
            Some((None, end))
        } else {
            let (buf, end) = self.scan_html_tag(ix - 1)?;
            Some((buf, end))
        }
    }

    /// Open or closing tag at `start` (`<`). Container prefixes after line
    /// endings are skipped (and removed from the returned HTML).
    fn scan_html_tag(&self, start: usize) -> Option<(Option<String>, usize)> {
        let data = &self.b[..self.limit];
        let mut buffer: Vec<u8> = Vec::new();
        let mut last = start;
        let close = usize::from(data.get(start + 1) == Some(&b'/'));
        let l = scan_while(&data[start + 1 + close..], |c| c.is_ascii_alphabetic());
        if l == 0 {
            return None;
        }
        let mut i = start + 1 + close + l;
        i += scan_while(&data[i..], |c| c.is_ascii_alphanumeric() || c == b'-');
        if close == 0 {
            loop {
                let old_i = i;
                loop {
                    i += scan_while(&data[i..], is_ws_no_nl);
                    match scan_eol(&data[i..]) {
                        Some(0) => return None,
                        Some(n) => {
                            i += n;
                            let skipped = self.skip_prefix(i);
                            if skipped > 0 {
                                buffer.extend(&data[last..i]);
                                i += skipped;
                                last = i;
                            }
                        }
                        None => break,
                    }
                }
                if matches!(data.get(i), Some(b'/' | b'>')) {
                    break;
                }
                if old_i == i {
                    return None;
                }
                i = self.scan_attribute(data, i, &mut buffer, &mut last)?;
            }
        }
        i += scan_while(&data[i..], is_ws_no_nl);
        if close == 0 && data.get(i) == Some(&b'/') {
            i += 1;
        }
        if data.get(i) != Some(&b'>') {
            return None;
        }
        i += 1;
        if buffer.is_empty() {
            Some((None, i))
        } else {
            buffer.extend(&data[last..i]);
            Some((Some(String::from_utf8_lossy(&buffer).into_owned()), i))
        }
    }

    fn scan_ws_nl(
        &self,
        data: &[u8],
        mut i: usize,
        buffer: Option<(&mut Vec<u8>, &mut usize)>,
    ) -> usize {
        let mut buffer = buffer;
        while i < data.len() {
            if !is_ws(data[i]) {
                return i;
            }
            match scan_eol(&data[i..]) {
                Some(n) if n > 0 => {
                    i += n;
                    let skipped = self.skip_prefix(i);
                    if skipped > 0
                        && let Some((buf, last)) = buffer.as_mut()
                    {
                        buf.extend(&data[**last..i]);
                        **last = i + skipped;
                    }
                    i += skipped;
                }
                _ => i += 1,
            }
        }
        i
    }

    fn scan_attribute(
        &self,
        data: &[u8],
        mut ix: usize,
        buffer: &mut Vec<u8>,
        last: &mut usize,
    ) -> Option<usize> {
        // Name.
        let c = *data.get(ix)?;
        if !(c.is_ascii_alphabetic() || c == b'_' || c == b':') {
            return None;
        }
        ix += 1 + scan_while(&data[ix + 1..], |c| {
            c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b':' | b'-')
        });
        let after_name = ix;
        ix = self.scan_ws_nl(data, ix, None);
        if data.get(ix) != Some(&b'=') {
            return Some(after_name);
        }
        let mut i = self.scan_ws_nl(data, after_name, Some((buffer, last)));
        i += 1;
        i = self.scan_ws_nl(data, i, Some((buffer, last)));
        match *data.get(i)? {
            q @ (b'"' | b'\'') => {
                i += 1;
                while i < data.len() {
                    if data[i] == q {
                        return Some(i + 1);
                    }
                    match scan_eol(&data[i..]) {
                        Some(n) if n > 0 => {
                            i += n;
                            let skipped = self.skip_prefix(i);
                            if skipped > 0 {
                                buffer.extend(&data[*last..i]);
                                *last = i + skipped;
                            }
                            i += skipped;
                        }
                        _ => i += 1,
                    }
                }
                None
            }
            b' ' | b'=' | b'>' | b'<' | b'`' | b'\n' | b'\r' => None,
            _ => {
                i += scan_while(&data[i..], |c| {
                    !matches!(
                        c,
                        b'\'' | b'"' | b' ' | b'=' | b'>' | b'<' | b'`' | b'\n' | b'\r'
                    )
                });
                Some(i)
            }
        }
    }

    // ── Links ───────────────────────────────────────────────────────────

    /// Tries to close the link or image opened by `tos` at the `]` item
    /// `close`. Returns the new (prev, cur) on success.
    fn close_link(
        &mut self,
        tos: LinkEl,
        close: usize,
        prev: usize,
        could_be_ref: bool,
    ) -> Option<(usize, usize)> {
        let next = self.nodes[close].next;
        let close_end = self.nodes[close].end;
        if let Some((next_ix, href, title)) = self.scan_inline_link(close_end, next) {
            let next_node = self.scan_nodes_to_ix(next, next_ix);
            if prev != NIL {
                self.nodes[prev].next = NIL;
            }
            let node = tos.node;
            let data = Box::new(LinkData {
                href,
                title,
                attrs: ParsedAttrs::default(),
            });
            self.nodes[node].body = if tos.ty == LinkTy::Image {
                Body::Image(data)
            } else {
                Body::Link(data)
            };
            self.nodes[node].child = self.nodes[node].next;
            self.nodes[node].next = next_node;
            self.nodes[node].end = next_ix;
            self.set_start_at_least(next_node, next_ix);
            self.after_link(node, next_ix);
            if tos.ty == LinkTy::Link {
                self.disable_all_links();
            }
            return Some((node, self.nodes[node].next));
        }

        // A reference: `[text][label]`, `[label][]` or `[label]`.
        let scan = self.scan_reference(next);
        let (node_after_link, label) = match scan {
            RefScan::LinkLabel(label, end_ix) => {
                let ref_close = self.scan_nodes_to_ix(next, end_ix - 1);
                if ref_close == NIL {
                    return None;
                }
                self.nodes[ref_close].body = Body::MaybeLinkClose(false);
                (
                    self.nodes[ref_close].next,
                    Some((Label::Link(label), end_ix)),
                )
            }
            RefScan::Collapsed(after) => {
                if !could_be_ref {
                    return None;
                }
                (after, None)
            }
            RefScan::Failed | RefScan::UnexpectedFootnote => {
                if !could_be_ref {
                    return None;
                }
                (next, None)
            }
        };
        let label = match label {
            Some(l) => Some(l),
            None => {
                let label_start = self.nodes[tos.node].end - 1;
                let label_end = close_end;
                self.scan_link_label(label_start, label_end)
                    .filter(|(_, end)| *end == label_end)
            }
        };
        match label {
            Some((Label::Footnote(l), end)) => {
                if !self.ctx.footnotes.contains(&normalize_label(&l)) {
                    return None;
                }
                let footnote_ix = if tos.ty == LinkTy::Image {
                    let n = tos.node;
                    self.nodes[n].next = close;
                    self.nodes[n].child = NIL;
                    self.nodes[n].body = Body::SynthesizeText("!".into());
                    self.nodes[close].start = self.nodes[n].start + 1;
                    self.nodes[n].end = self.nodes[n].start + 1;
                    close
                } else {
                    tos.node
                };
                self.nodes[footnote_ix].next = next;
                self.nodes[footnote_ix].child = NIL;
                self.nodes[footnote_ix].body = Body::FootnoteReference(l);
                self.nodes[footnote_ix].end = end;
                // pulldown-cmark drops all open brackets here; widget openers
                // stay (as widgets only), so a widget can hold a reference.
                self.link_stack.inner.retain_mut(|el| {
                    el.ty = LinkTy::Disabled;
                    el.colon != NIL
                });
                self.link_stack.disabled_ix = self.link_stack.inner.len();
                Some((footnote_ix, next))
            }
            Some((Label::Link(l), end)) => {
                let (href, title) = self.fetch_ref(&l)?;
                let node = tos.node;
                let data = Box::new(LinkData {
                    href,
                    title,
                    attrs: ParsedAttrs::default(),
                });
                self.nodes[node].body = if tos.ty == LinkTy::Image {
                    Body::Image(data)
                } else {
                    Body::Link(data)
                };
                let label_node = self.nodes[node].next;
                self.nodes[node].next = node_after_link;
                if label_node != close {
                    self.nodes[node].child = label_node;
                    if prev != NIL {
                        self.nodes[prev].next = NIL;
                    }
                }
                self.nodes[node].end = end;
                self.after_link(node, end);
                if tos.ty == LinkTy::Link {
                    self.disable_all_links();
                }
                Some((node, self.nodes[node].next))
            }
            None => None,
        }
    }

    /// MarkPlus: `{…}` right after a link or image sets its attributes; the
    /// block is consumed (even when empty).
    fn after_link(&mut self, node: usize, end: usize) {
        let skip = self.take_link_attrs(node, end);
        if skip > end {
            let next = self.scan_nodes_to_ix(self.nodes[node].next, skip);
            self.nodes[node].next = next;
            self.set_start_at_least(next, skip);
        }
    }

    /// Parses a `{…}` block at `end` into the attributes of link/image
    /// `node`. Returns the position after the block (or `end`).
    fn take_link_attrs(&mut self, node: usize, end: usize) -> usize {
        let src = &self.src[..self.limit];
        let Some(rest) = src.get(end..) else {
            return end;
        };
        if !rest.starts_with('{') {
            return end;
        }
        let Some(close) = find_closing_brace(rest) else {
            return end;
        };
        let parsed = parse_attr_block_v2(&rest[1..close]);
        attr_key_diagnostics(
            &rest[1..close],
            [end, end + close + 1],
            &mut self.ctx.diagnostics,
        );
        if let Body::Link(d) | Body::Image(d) = &mut self.nodes[node].body {
            d.attrs.merge_from(parsed);
        }
        end + close + 1
    }

    fn disable_all_links(&mut self) {
        self.link_stack.disable_all_links();
        self.wikilink_stack.disable_all_links();
    }

    fn fetch_ref(&mut self, label: &str) -> Option<(String, String)> {
        if self.ctx.expansion_limit == 0 {
            return None;
        }
        let def = self.ctx.refs.get(&normalize_label(label))?;
        let (href, title) = (def.dest.clone(), def.title.clone());
        self.ctx.expansion_limit = self
            .ctx
            .expansion_limit
            .saturating_sub(href.len() + title.len());
        Some((href, title))
    }

    fn scan_reference(&self, cur: usize) -> RefScan {
        if cur == NIL {
            return RefScan::Failed;
        }
        let start = self.nodes[cur].start;
        let tail = &self.b[start..self.limit.max(start)];
        if tail.starts_with(b"[]") {
            let closing = self.nodes[cur].next;
            let after = if closing == NIL {
                NIL
            } else {
                self.nodes[closing].next
            };
            return RefScan::Collapsed(after);
        }
        match self.scan_link_label(start, self.limit) {
            Some((Label::Link(l), ix)) => RefScan::LinkLabel(l, ix),
            Some((Label::Footnote(_), _)) => RefScan::UnexpectedFootnote,
            None => RefScan::Failed,
        }
    }

    /// Link label `[…]` at `start` (bounded by `end`); returns the label and
    /// the position after `]`. `[^…]` is a footnote label (GFM: one line).
    fn scan_link_label(&self, start: usize, end: usize) -> Option<(Label, usize)> {
        let b = &self.b[..end.min(self.limit).max(start)];
        if b.len() < start + 2 || b[start] != b'[' {
            return None;
        }
        if b[start + 1] == b'^'
            && b.get(start + 2) != Some(&b']')
            && let Some((ix, l)) = self.scan_link_label_rest(start + 2, b.len(), false)
        {
            return Some((Label::Footnote(l), ix));
        }
        let (ix, l) = self.scan_link_label_rest(start + 1, b.len(), true)?;
        Some((Label::Link(l), ix))
    }

    /// The rest of a link label after `[`, at `start`. Line breaks are allowed
    /// when `multiline` (at most one, container prefixes skipped).
    fn scan_link_label_rest(
        &self,
        start: usize,
        end: usize,
        multiline: bool,
    ) -> Option<(usize, String)> {
        let text = &self.src[..end];
        let bytes = text.as_bytes();
        let in_table = self.in_table();
        let mut ix = start;
        let mut only_ws = true;
        let mut codepoints = 0;
        let mut label = String::new();
        let mut mark = start;
        loop {
            if codepoints >= 1000 {
                return None;
            }
            match *bytes.get(ix)? {
                b'[' => return None,
                b']' => break,
                b'|' if in_table && ix != start && bytes.get(ix - 1) == Some(&b'\\') => {
                    label.push_str(&text[mark..ix - 1]);
                    label.push('|');
                    ix += 1;
                    only_ws = false;
                    mark = ix;
                }
                b'\\' if in_table && bytes.get(ix + 1) == Some(&b'|') => {
                    label.push_str(&text[mark..ix]);
                    label.push('|');
                    ix += 2;
                    codepoints += 1;
                    only_ws = false;
                    mark = ix;
                }
                b'\\' if bytes.get(ix + 1)?.is_ascii_punctuation() => {
                    ix += 2;
                    codepoints += 2;
                    only_ws = false;
                }
                c if is_ws(c) => {
                    let mut whitespaces = 0;
                    let mut linebreaks = 0;
                    let ws_start = ix;
                    while ix < bytes.len() && is_ws(bytes[ix]) {
                        if let Some(n) = scan_eol(&bytes[ix..])
                            && n > 0
                        {
                            linebreaks += 1;
                            if linebreaks > 1 || !multiline {
                                return None;
                            }
                            ix += n;
                            ix += self.skip_prefix(ix);
                            whitespaces += 2;
                        } else {
                            whitespaces += if bytes[ix] == b' ' { 1 } else { 2 };
                            ix += 1;
                        }
                    }
                    if whitespaces > 1 {
                        label.push_str(&text[mark..ws_start]);
                        label.push(' ');
                        mark = ix;
                        codepoints += ix - ws_start;
                    } else {
                        codepoints += 1;
                    }
                }
                c => {
                    only_ws = false;
                    ix += 1;
                    if c & 0x80 != 0 {
                        codepoints += 1;
                    }
                }
            }
        }
        if only_ws {
            return None;
        }
        let trim: &[char] = &[' ', '\r', '\n', '\t'];
        let cow = if mark == start {
            text[start..ix].trim_matches(trim).to_string()
        } else {
            label.push_str(&text[mark..ix]);
            label.trim_matches(trim).to_string()
        };
        Some((ix + 1, cow))
    }

    /// `(dest "title")` after `]`, at `ix`. Returns the end, destination and
    /// title.
    fn scan_inline_link(&self, mut ix: usize, node: usize) -> Option<(usize, String, String)> {
        let text = &self.src[..self.limit];
        let b = text.as_bytes();
        if b.get(ix) != Some(&b'(') {
            return None;
        }
        ix += 1;
        let sep = |ix: &mut usize| {
            *ix += scan_while(&b[*ix..], is_ws_no_nl);
            if let Some(n) = scan_eol(&b[*ix..]) {
                *ix += n;
                *ix += self.skip_prefix(*ix);
            }
            *ix += scan_while(&b[*ix..], is_ws_no_nl);
        };
        sep(&mut ix);
        let (len, dest) = scan_link_dest(text, ix, LINK_MAX_NESTED_PARENS)?;
        let dest = unescape(dest, self.in_table());
        ix += len;
        sep(&mut ix);
        let title = match self.scan_link_title(ix, node) {
            Some((n, t)) => {
                ix += n;
                sep(&mut ix);
                t
            }
            None => String::new(),
        };
        if b.get(ix) != Some(&b')') {
            return None;
        }
        Some((ix + 1, dest, title))
    }

    fn scan_link_title(&self, start: usize, node: usize) -> Option<(usize, String)> {
        let text = &self.src[..self.limit];
        let bytes = text.as_bytes();
        let open = match bytes.get(start) {
            Some(&c @ (b'\'' | b'"' | b'(')) => c,
            _ => return None,
        };
        let close = if open == b'(' { b')' } else { open };
        let mut title = String::new();
        let mut mark = start + 1;
        let mut i = start + 1;
        // Positions only grow, so the item search resumes where it stopped.
        let mut cursor = node;
        while i < bytes.len() {
            let c = bytes[i];
            if c == close {
                title.push_str(&text[mark..i]);
                return Some((i - start + 1, title));
            }
            if c == open {
                return None;
            }
            if c == b'\n' || c == b'\r' {
                cursor = self.scan_nodes_to_ix(cursor, i + 1);
                let n = cursor;
                if n != NIL && self.nodes[n].start > i {
                    title.push_str(&text[mark..i]);
                    title.push('\n');
                    i = self.nodes[n].start;
                    mark = i;
                    continue;
                }
            }
            if c == b'&'
                && let Some((value, n)) = decode_entity(&text[i..])
            {
                title.push_str(&text[mark..i]);
                title.push_str(&value);
                i += n;
                mark = i;
                continue;
            }
            if self.in_table()
                && c == b'\\'
                && i + 2 < bytes.len()
                && bytes[i + 1] == b'\\'
                && bytes[i + 2] == b'|'
            {
                title.push_str(&text[mark..i]);
                i += 2;
                mark = i;
            }
            if c == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
                title.push_str(&text[mark..i]);
                i += 1;
                mark = i;
            }
            i += 1;
        }
        None
    }

    /// `[[Page]]`, `[[Page|text]]`, `![[image.png]]` (Compat mode; as in
    /// pulldown-cmark's wikilinks). `close` is the first `]` of `]]`.
    fn handle_wikilink(&mut self, close: usize, prev: usize) -> Option<usize> {
        let next_ix = self.nodes[close].next;
        let tos = self.wikilink_stack.pop()?;
        if tos.ty == LinkTy::Disabled {
            return None;
        }
        // A widget `:[[…]]{name}` is not a wikilink.
        if tos.colon != NIL
            && self.src[..self.limit]
                .get(self.nodes[next_ix].end..)
                .is_some_and(|r| r.starts_with('{'))
        {
            return None;
        }
        let second = self.nodes[tos.node].next;
        if second == NIL {
            return None;
        }
        let body_node = self.nodes[second].next;
        if body_node == NIL {
            return None;
        }
        let start_ix = self.nodes[body_node].start;
        let end_ix = self.nodes[close].start;
        if end_ix <= start_ix {
            return None;
        }
        let text = &self.src[..self.limit];
        let pipe = text[start_ix..end_ix].find('|').map(|p| start_ix + p);
        let (child, target) = match pipe {
            Some(p) => {
                let target = text[start_ix..p].to_string();
                if target.is_empty() {
                    return None;
                }
                let rest = p + 1;
                if rest >= end_ix {
                    (self.create(rest, rest, Body::Text), target)
                } else {
                    let n = self.scan_nodes_to_ix(body_node, rest);
                    if n == NIL {
                        return None;
                    }
                    self.nodes[n].start = rest;
                    (n, target)
                }
            }
            None => {
                let target = text[start_ix..end_ix].to_string();
                if target.is_empty() {
                    return None;
                }
                (self.create(start_ix, end_ix, Body::Text), target)
            }
        };
        if prev != NIL {
            self.nodes[prev].next = NIL;
        }
        let mut attrs = ParsedAttrs::default();
        attrs.attrs.insert("wikilink".into(), Value::Bool(true));
        let data = Box::new(LinkData {
            href: target,
            title: String::new(),
            attrs,
        });
        self.nodes[tos.node].body = if tos.ty == LinkTy::Image {
            Body::Image(data)
        } else {
            Body::Link(data)
        };
        self.nodes[tos.node].child = child;
        self.nodes[tos.node].next = self.nodes[next_ix].next;
        self.nodes[tos.node].end = end_ix + 2;
        self.after_link(tos.node, end_ix + 2);
        self.disable_all_links();
        self.wikilink_stack.clear();
        Some(tos.node)
    }

    /// MarkPlus widget `:[content]{name attrs}` closed at `]` item `close`.
    fn try_widget(&mut self, tos: LinkEl, close: usize, prev: usize) -> Option<usize> {
        let close_end = self.nodes[close].end;
        let rest = self.src[..self.limit].get(close_end..)?;
        if !rest.starts_with('{') {
            return None;
        }
        let parsed = find_closing_brace(rest).map(|c| (c, parse_widget_info(&rest[1..c])));
        let Some((brace, (name, attrs))) = parsed.filter(|(_, (n, _))| !n.is_empty()) else {
            self.ctx.diagnostics.push(Diagnostic::warning(
                "widget.invalid_attrs",
                "inline widget had missing/invalid name or unclosed `{...}` block",
                Some([close_end, close_end + 1]),
            ));
            return None;
        };
        let end = close_end + brace + 1;
        let colon = tos.colon;
        let info = rest[1..brace].trim();
        let attr_text = info.find(char::is_whitespace).map_or("", |i| &info[i..]);
        let at = self.nodes[colon].start;
        attr_key_diagnostics(attr_text, [at, end], &mut self.ctx.diagnostics);
        let open = tos.node;
        let first_child = self.nodes[open].next;
        if prev != NIL {
            self.nodes[prev].next = NIL;
        }
        let next = self.scan_nodes_to_ix(self.nodes[close].next, end);
        self.set_start_at_least(next, end);
        self.nodes[colon].body = Body::Widget(Box::new((name, attrs)));
        self.nodes[colon].end = end;
        self.nodes[colon].child = if first_child == close {
            NIL
        } else {
            first_child
        };
        self.nodes[colon].next = next;
        Some(colon)
    }

    // ── 3. Emphasis ─────────────────────────────────────────────────────

    fn emphasis(&mut self, head: usize) {
        let mut stack = InlineStack::default();
        let mut prev = NIL;
        let mut cur = head;
        while cur != NIL {
            let mut cur_ix = cur;
            match self.nodes[cur_ix].body {
                Body::MaybeEmphasis(mut count, can_open, can_close) => {
                    let run_length = count;
                    let c = self.b[self.nodes[cur_ix].start];
                    let both = can_open && can_close;
                    if can_close {
                        while let Some(el) = self.find_match(&mut stack, c, run_length, both) {
                            if prev != NIL {
                                self.nodes[prev].next = NIL;
                            }
                            let match_count = count.min(el.count);
                            let mut end = cur_ix - 1;
                            let mut start = el.start + el.count;
                            while start > el.start + el.count - match_count {
                                let inc = if start > el.start + el.count - match_count + 1 {
                                    2
                                } else {
                                    1
                                };
                                let ty = match (c, inc) {
                                    (b'~', 2) => Body::Strikethrough,
                                    (b'~', _) => Body::Subscript,
                                    (b'^', _) => Body::Superscript,
                                    (_, 2) => Body::Strong,
                                    _ => Body::Emphasis,
                                };
                                let root = start - inc;
                                end += inc;
                                self.nodes[root].body = ty;
                                self.nodes[root].end = self.nodes[end].end;
                                self.nodes[root].child = start;
                                self.nodes[root].next = NIL;
                                start = root;
                            }
                            let p = el.start + el.count - match_count;
                            prev = p;
                            cur = self.nodes[cur_ix + match_count - 1].next;
                            self.nodes[p].next = cur;
                            if el.count > match_count {
                                stack.push(InlineEl {
                                    count: el.count - match_count,
                                    ..el
                                });
                            }
                            count -= match_count;
                            if count > 0 {
                                cur_ix = cur;
                            } else {
                                break;
                            }
                        }
                    }
                    if count > 0 {
                        if can_open {
                            stack.push(InlineEl {
                                start: cur_ix,
                                run_length,
                                count,
                                c,
                                both,
                            });
                        } else {
                            for i in 0..count {
                                self.nodes[cur_ix + i].body = Body::Text;
                            }
                        }
                        prev = cur_ix + count - 1;
                        cur = self.nodes[prev].next;
                    }
                }
                Body::HardBreak(true) => {
                    if self.nodes[cur_ix].next == NIL {
                        self.nodes[cur_ix].body = Body::SynthesizeText("\\".into());
                    }
                    prev = cur;
                    cur = self.nodes[cur_ix].next;
                }
                _ => {
                    prev = cur;
                    cur = self.nodes[cur_ix].next;
                }
            }
        }
        for el in stack.stack.drain(..) {
            for i in 0..el.count {
                self.nodes[el.start + i].body = Body::Text;
            }
        }
    }

    fn find_match(
        &mut self,
        st: &mut InlineStack,
        c: u8,
        run_length: usize,
        both: bool,
    ) -> Option<InlineEl> {
        let lowerbound = st.stack.len().min(st.get_lowerbound(c, run_length, both));
        let res = st.stack[lowerbound..]
            .iter()
            .copied()
            .enumerate()
            .rfind(|(_, el)| {
                if c == b'~' && run_length != el.run_length {
                    return false;
                }
                el.c == c
                    && (!both && !el.both
                        || !(run_length + el.run_length).is_multiple_of(3)
                        || run_length.is_multiple_of(3))
            });
        if let Some((i, el)) = res {
            let matching_ix = i + lowerbound;
            for e in &st.stack[matching_ix + 1..] {
                for k in 0..e.count {
                    self.nodes[e.start + k].body = Body::Text;
                }
            }
            st.truncate(matching_ix);
            Some(el)
        } else {
            st.set_lowerbound(c, run_length, both, st.stack.len());
            None
        }
    }

    /// Runs emphasis on every nested chain (link, image and widget contents
    /// are their own level), iteratively, from each chain's first delimiter.
    fn nested_emphasis(&mut self, head: usize) {
        let mut chains = vec![head];
        while let Some(mut n) = chains.pop() {
            while n != NIL {
                let child = self.nodes[n].child;
                if child != NIL {
                    let first = self.first_candidate(child);
                    if first != NIL {
                        self.emphasis(first);
                    }
                    chains.push(child);
                }
                n = self.nodes[n].next;
            }
        }
    }

    // ── GFM extended autolinks ──────────────────────────────────────────

    /// Turns `www.…`, `http(s)://…`, `ftp://…` and email addresses in text
    /// items into links (GFM 0.29 §6.9), outside link and image text.
    fn extended_autolinks(&mut self) {
        let mut chains = vec![self.head];
        while let Some(mut n) = chains.pop() {
            let mut prev = NIL;
            while n != NIL {
                let node = &self.nodes[n];
                let (child, next) = (node.child, node.next);
                if child != NIL && !matches!(node.body, Body::Link(_) | Body::Image(_)) {
                    chains.push(child);
                }
                if node.body == Body::Text
                    && let Some((s, e, href)) = self.find_autolink(node.start, node.end)
                {
                    // Split: [text before] link [text after], then rescan the rest.
                    let end = node.end;
                    let link_text = self.create(s, e, Body::Text);
                    let link = self.create(
                        s,
                        e,
                        Body::Link(Box::new(LinkData {
                            href,
                            ..LinkData::default()
                        })),
                    );
                    self.nodes[link].child = link_text;
                    let after = if e < end {
                        let a = self.create(e, end, Body::Text);
                        self.nodes[a].next = next;
                        a
                    } else {
                        next
                    };
                    self.nodes[link].next = after;
                    if s > self.nodes[n].start {
                        self.nodes[n].end = s;
                        self.nodes[n].next = link;
                    } else if prev == NIL {
                        // `n` was the chain head: reuse its slot for the link.
                        self.nodes[n] = self.nodes[link].clone();
                        prev = n;
                        n = self.nodes[n].next;
                        continue;
                    } else {
                        self.nodes[prev].next = link;
                    }
                    prev = link;
                    n = after;
                    continue;
                }
                prev = n;
                n = next;
            }
        }
    }

    /// The first extended autolink in `src[start..end]`: its span and href.
    fn find_autolink(&self, start: usize, end: usize) -> Option<(usize, usize, String)> {
        let b = self.b;
        let mut i = start;
        while i < end {
            let c = b[i];
            let boundary = i == 0 || {
                let p = b[i - 1];
                p.is_ascii_whitespace() || matches!(p, b'*' | b'_' | b'~' | b'(')
            };
            if boundary
                && matches!(c, b'w' | b'h' | b'f')
                && let Some((e, href)) = self.url_at(i, end)
            {
                return Some((i, e, href));
            }
            if c == b'@'
                && let Some((s, e)) = email_at(b, start, i, end)
            {
                return Some((s, e, format!("mailto:{}", &self.src[s..e])));
            }
            i += 1;
        }
        None
    }

    /// `www.` or `http://` / `https://` / `ftp://` autolink at `i`.
    fn url_at(&self, i: usize, end: usize) -> Option<(usize, String)> {
        let s = &self.src[i..end];
        let (domain_start, prefix) = if s.starts_with("www.") {
            (i, "http://")
        } else {
            let n = ["http://", "https://", "ftp://"]
                .iter()
                .find(|p| s.starts_with(**p))?
                .len();
            (i + n, "")
        };
        let domain_end = valid_domain(self.b, domain_start, end)?;
        let mut e = domain_end;
        while e < end && !self.b[e].is_ascii_whitespace() && self.b[e] != b'<' {
            e += 1;
        }
        let e = trim_autolink_path(self.b, i, e);
        if e <= domain_start {
            return None;
        }
        Some((e, format!("{prefix}{}", &self.src[i..e])))
    }

    // ── Heading attributes ──────────────────────────────────────────────

    fn is_escaped(&self, floor: usize, pos: usize) -> bool {
        let mut n = 0;
        let mut cur = pos;
        while cur > floor && self.b[cur - 1] == b'\\' {
            n += 1;
            cur -= 1;
        }
        n % 2 == 1
    }

    /// `{ #id .class key=val }` at the end of a heading, in top-level text:
    /// parsed and removed with the whitespace before it.
    fn heading_attrs(&mut self) -> Option<ParsedAttrs> {
        let first = self.lines.first()?;
        let last = self.lines.last()?;
        let floor = first.start;
        let mut end = last.end;
        while end > floor && matches!(self.b[end - 1], b' ' | b'\t') {
            end -= 1;
        }
        if end <= floor || self.b[end - 1] != b'}' {
            return None;
        }
        let close = end - 1;
        if self.is_escaped(floor, close) {
            return None;
        }
        let mut open = NIL;
        let mut n = self.head;
        'outer: while n != NIL {
            let node = &self.nodes[n];
            if node.body == Body::Text {
                let (s, e) = (node.start.max(floor), node.end.min(close + 1));
                let mut i = s;
                while i < e {
                    if self.b[i] == b'{'
                        && !self.is_escaped(floor, i)
                        && find_closing_brace(&self.src[i..end]) == Some(close - i)
                    {
                        open = i;
                        break 'outer;
                    }
                    i += 1;
                }
            }
            n = node.next;
        }
        if open == NIL {
            return None;
        }
        let parsed = parse_attr_block_v2(&self.src[open + 1..close]);
        if parsed.is_empty() {
            return None;
        }
        attr_key_diagnostics(
            &self.src[open + 1..close],
            [open, close + 1],
            &mut self.ctx.diagnostics,
        );
        let mut strip = open;
        while strip > floor && matches!(self.b[strip - 1], b' ' | b'\t') {
            strip -= 1;
        }
        // Drop the items from `strip` on; cut a text item that straddles it.
        let mut prev = NIL;
        let mut n = self.head;
        while n != NIL {
            let node = &self.nodes[n];
            if node.end <= strip {
                prev = n;
                n = node.next;
                continue;
            }
            if node.start < strip && node.body == Body::Text {
                self.nodes[n].end = strip;
                self.nodes[n].next = NIL;
            } else if prev == NIL {
                self.head = NIL;
            } else {
                self.nodes[prev].next = NIL;
            }
            break;
        }
        Some(parsed)
    }

    // ── Output ──────────────────────────────────────────────────────────

    /// Converts the chain at `head` to AST nodes. Adjacent text items become
    /// one `text` node spanning them (soft breaks are `\n`).
    fn build_values(&mut self, head: usize) -> Vec<Value> {
        struct Frame {
            node: usize,
            out: Vec<Value>,
            cur: usize,
            text: Option<(String, usize, usize)>,
        }
        fn flush(f: &mut Frame) {
            if let Some((s, a, b)) = f.text.take()
                && !s.is_empty()
            {
                f.out.push(json!({"t": "text", "text": s, "range": [a, b]}));
            }
        }
        let inline_only_leaf = self.kind != LeafKind::Paragraph;
        let mut stack = vec![Frame {
            node: NIL,
            out: Vec::new(),
            cur: head,
            text: None,
        }];
        loop {
            let depth = stack.len();
            let f = stack.last_mut().expect("frame");
            if f.cur == NIL {
                flush(f);
                let done = stack.pop().expect("frame");
                if done.node == NIL {
                    return done.out;
                }
                let v = self.container_value(done.node, done.out);
                let parent = stack.last_mut().expect("parent");
                parent.out.push(v);
                continue;
            }
            let n = f.cur;
            f.cur = self.nodes[n].next;
            let node = &self.nodes[n];
            let (start, end) = (node.start, node.end);
            let piece: Option<std::borrow::Cow<'_, str>> = match &node.body {
                Body::Text
                | Body::MaybeEmphasis(..)
                | Body::MaybeMath(..)
                | Body::MaybeCode(..)
                | Body::MaybeHtml
                | Body::MaybeLinkOpen(_)
                | Body::MaybeLinkClose(_)
                | Body::MaybeImage => Some(self.src[start..end.max(start)].into()),
                Body::Colon => Some(":".into()),
                Body::SynthesizeText(s) => Some(s.as_str().into()),
                Body::SoftBreak => Some("\n".into()),
                _ => None,
            };
            if let Some(p) = piece {
                match &mut f.text {
                    Some((s, _, b)) => {
                        s.push_str(&p);
                        *b = end;
                    }
                    None => f.text = Some((p.into_owned(), start, end)),
                }
                continue;
            }
            flush(f);
            let range = json!([start, end]);
            let v = match &node.body {
                Body::Code(s) => json!({"t": "code_span", "text": s, "range": range}),
                Body::Math(s, display) => {
                    if *display && (inline_only_leaf || depth > 1) {
                        self.ctx.diagnostics.push(Diagnostic::warning(
                            "math.inline_fallback",
                            "display math `$$...$$` inside inline context normalized to `math_inline`",
                            Some([start, end]),
                        ));
                        json!({"t": "math_inline", "src": s, "range": range})
                    } else if *display {
                        json!({"t": "math_block", "src": s, "range": range})
                    } else {
                        json!({"t": "math_inline", "src": s, "range": range})
                    }
                }
                Body::InlineHtml => {
                    json!({"t": "raw_html", "html": &self.src[start..end], "range": range})
                }
                Body::OwnedInlineHtml(s) => json!({"t": "raw_html", "html": s, "range": range}),
                Body::FootnoteReference(l) => {
                    json!({"t": "footnote_ref", "label": l, "range": range})
                }
                Body::TaskListMarker(c) => {
                    json!({"t": "task_marker", "checked": c, "range": range})
                }
                Body::HardBreak(_) => json!({"t": "hard_break", "range": range}),
                _ => {
                    // A container: descend.
                    let child = node.child;
                    stack.push(Frame {
                        node: n,
                        out: Vec::new(),
                        cur: child,
                        text: None,
                    });
                    continue;
                }
            };
            f.out.push(v);
        }
    }

    fn container_value(&self, n: usize, children: Vec<Value>) -> Value {
        let node = &self.nodes[n];
        let mut m = Map::new();
        let t = match &node.body {
            Body::Emphasis => "em",
            Body::Strong => "strong",
            Body::Strikethrough => "del",
            Body::Superscript => "sup",
            Body::Subscript => "sub",
            Body::Link(d) => {
                m.insert("href".into(), json!(d.href));
                m.insert("title".into(), json!(d.title));
                d.attrs.apply_to_node(&mut m, false);
                "link"
            }
            Body::Image(d) => {
                m.insert("src".into(), json!(d.href));
                m.insert("title".into(), json!(d.title));
                d.attrs.apply_to_node(&mut m, false);
                "image"
            }
            Body::Widget(w) => {
                m.insert("name".into(), json!(w.0));
                w.1.apply_to_node(&mut m, true);
                "widget"
            }
            _ => "text",
        };
        m.insert("t".into(), json!(t));
        m.insert("range".into(), json!([node.start, node.end]));
        m.insert("children".into(), Value::Array(children));
        Value::Object(m)
    }
}

// ── Free scanners ───────────────────────────────────────────────────────

/// End of a valid domain at `start`: segments of alphanumerics, `_` and `-`
/// separated by `.`, at least one `.`, no `_` in the last two segments.
fn valid_domain(b: &[u8], start: usize, end: usize) -> Option<usize> {
    let mut i = start;
    let mut periods = 0;
    // Underscores seen in the current and previous segment.
    let (mut seg_underscore, mut prev_underscore) = (false, false);
    while i < end {
        match b[i] {
            b'.' => {
                if i + 1 >= end
                    || !(b[i + 1].is_ascii_alphanumeric() || matches!(b[i + 1], b'_' | b'-'))
                {
                    break;
                }
                periods += 1;
                prev_underscore = seg_underscore;
                seg_underscore = false;
            }
            b'_' => seg_underscore = true,
            c if c.is_ascii_alphanumeric() || c == b'-' => {}
            _ => break,
        }
        i += 1;
    }
    if i == start || periods == 0 || seg_underscore || prev_underscore {
        return None;
    }
    Some(i)
}

/// Extended autolink path validation: drops trailing punctuation, unmatched
/// trailing `)` and a trailing entity-like `&name;`.
fn trim_autolink_path(b: &[u8], start: usize, mut e: usize) -> usize {
    // Parentheses in `b[start..e]`, kept up to date as `e` moves back.
    let mut parens = [
        b[start..e].iter().filter(|&&c| c == b'(').count(),
        b[start..e].iter().filter(|&&c| c == b')').count(),
    ];
    fn retreat(b: &[u8], e: &mut usize, to: usize, parens: &mut [usize; 2]) {
        for &c in &b[to..*e] {
            match c {
                b'(' => parens[0] -= 1,
                b')' => parens[1] -= 1,
                _ => {}
            }
        }
        *e = to;
    }
    loop {
        let before = e;
        let mut to = e;
        while to > start
            && matches!(
                b[to - 1],
                b'?' | b'!' | b'.' | b',' | b':' | b'*' | b'_' | b'~'
            )
        {
            to -= 1;
        }
        retreat(b, &mut e, to, &mut parens);
        if e > start && b[e - 1] == b')' && parens[1] > parens[0] {
            let to = e - 1;
            retreat(b, &mut e, to, &mut parens);
        }
        if e > start && b[e - 1] == b';' {
            let mut k = e - 1;
            while k > start && b[k - 1].is_ascii_alphanumeric() {
                k -= 1;
            }
            if k < e - 1 && k > start && b[k - 1] == b'&' {
                retreat(b, &mut e, k - 1, &mut parens);
            }
        }
        if e == before {
            return e;
        }
    }
}

/// Email autolink around the `@` at `at`, within `src[start..end]`.
fn email_at(b: &[u8], start: usize, at: usize, end: usize) -> Option<(usize, usize)> {
    let local = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b'+');
    let mut s = at;
    while s > start && local(b[s - 1]) {
        s -= 1;
    }
    // The address must start the word: not right after an escape or other
    // address characters outside this text item.
    if s == at || (s > 0 && (local(b[s - 1]) || b[s - 1] == b'\\')) {
        return None;
    }
    let mut e = at + 1;
    let mut periods = 0;
    while e < end {
        match b[e] {
            c if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_') => {}
            b'.' if e + 1 < end
                && (b[e + 1].is_ascii_alphanumeric() || matches!(b[e + 1], b'-' | b'_')) =>
            {
                periods += 1;
            }
            _ => break,
        }
        e += 1;
    }
    // The domain may only seem to end here because a `_` or `-` after it is a
    // separate item (an emphasis delimiter).
    let continues = b.get(e).is_some_and(|&c| matches!(c, b'-' | b'_'));
    if periods == 0 || e == at + 1 || matches!(b[e - 1], b'-' | b'_') || continues {
        return None;
    }
    Some((s, e))
}

fn delim_run_can_open(s: &str, suffix: &str, run_len: usize, ix: usize, table: bool) -> bool {
    let Some(next_char) = suffix[run_len..].chars().next() else {
        return false;
    };
    if next_char.is_whitespace() {
        return false;
    }
    if ix == 0 {
        return true;
    }
    if table {
        if s.as_bytes()[..ix].ends_with(b"|") && !s.as_bytes()[..ix].ends_with(br"\|") {
            return true;
        }
        if next_char == '|' {
            return false;
        }
    }
    let delim = suffix.as_bytes()[0];
    // `*`, `^` and a single `~` (sub/superscript) may open inside a word,
    // like `H~2~O` and `2^10^`; `_` may not.
    if intraword_delim(delim, run_len) && !is_punctuation(next_char) {
        return true;
    }
    if delim == b'~' && run_len > 1 {
        return true;
    }
    let prev_char = s[..ix].chars().last().unwrap_or(' ');
    if delim == b'~' && prev_char == '~' && !is_punctuation(next_char) {
        return true;
    }
    prev_char.is_whitespace() || is_punctuation(prev_char)
}

fn delim_run_can_close(s: &str, suffix: &str, run_len: usize, ix: usize, table: bool) -> bool {
    if ix == 0 {
        return false;
    }
    let prev_char = s[..ix].chars().last().unwrap_or(' ');
    if prev_char.is_whitespace() {
        return false;
    }
    let Some(next_char) = suffix[run_len..].chars().next() else {
        return true;
    };
    if table {
        if s.as_bytes()[..ix].ends_with(b"|") && !s.as_bytes()[..ix].ends_with(br"\|") {
            return false;
        }
        if next_char == '|' {
            return true;
        }
    }
    let delim = suffix.as_bytes()[0];
    if (intraword_delim(delim, run_len) || (delim == b'~' && run_len > 1))
        && !is_punctuation(prev_char)
    {
        return true;
    }
    if delim == b'~' && prev_char == '~' {
        return true;
    }
    next_char.is_whitespace() || is_punctuation(next_char)
}

/// Delimiters that open and close inside a word: `*`, `^` (superscript) and a
/// single `~` (subscript).
fn intraword_delim(delim: u8, run_len: usize) -> bool {
    delim == b'*' || delim == b'^' || (delim == b'~' && run_len == 1)
}

/// Absolute URI autolink body at `start`; returns the end (after `>`) and
/// the URI.
fn scan_uri(text: &str, start: usize) -> Option<(usize, String)> {
    let b = &text.as_bytes()[start..];
    if b.is_empty() || !b[0].is_ascii_alphabetic() {
        return None;
    }
    let mut i = 1;
    while i < b.len() {
        let c = b[i];
        i += 1;
        match c {
            c if c.is_ascii_alphanumeric() => {}
            b'.' | b'-' | b'+' => {}
            b':' => break,
            _ => return None,
        }
    }
    if !(3..=33).contains(&i) {
        return None;
    }
    while i < b.len() {
        match b[i] {
            b'>' => return Some((start + i + 1, text[start..start + i].to_string())),
            b'\0'..=b' ' | b'<' => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

fn scan_email(text: &str, start: usize) -> Option<(usize, String)> {
    let b = &text.as_bytes()[start..];
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        i += 1;
        match c {
            c if c.is_ascii_alphanumeric() => {}
            b'.' | b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'/' | b'=' | b'?'
            | b'^' | b'_' | b'`' | b'{' | b'|' | b'}' | b'~' | b'-' => {}
            b'@' if i > 1 => break,
            _ => return None,
        }
    }
    loop {
        let label_start = i;
        let mut fresh = true;
        while i < b.len() {
            match b[i] {
                c if c.is_ascii_alphanumeric() => {}
                b'-' if fresh => return None,
                b'-' => {}
                _ => break,
            }
            fresh = false;
            i += 1;
        }
        if i == label_start || i - label_start > 63 || b[i - 1] == b'-' {
            return None;
        }
        if b.get(i) != Some(&b'.') {
            break;
        }
        i += 1;
    }
    if b.get(i) != Some(&b'>') {
        return None;
    }
    Some((start + i + 1, text[start..start + i].to_string()))
}

fn scan_inline_html_comment(bytes: &[u8], mut ix: usize, guard: &mut HtmlGuard) -> Option<usize> {
    let c = *bytes.get(ix)?;
    ix += 1;
    match c {
        b'-' if ix > guard.comment => {
            if *bytes.get(ix)? != b'-' {
                return None;
            }
            ix -= 1;
            while let Some(x) = bytes[ix..].iter().position(|&c| c == b'-') {
                ix += x + 1;
                guard.comment = ix;
                if bytes.get(ix) == Some(&b'-') && bytes.get(ix + 1) == Some(&b'>') {
                    return Some(ix + 2);
                }
            }
            None
        }
        b'[' if bytes[ix..].starts_with(b"CDATA[") && ix > guard.cdata => {
            ix += b"CDATA[".len();
            ix = bytes[ix..]
                .iter()
                .position(|&c| c == b']')
                .map_or(bytes.len(), |x| ix + x);
            let close = scan_while(&bytes[ix..], |c| c == b']');
            ix += close;
            if close == 0 || bytes.get(ix) != Some(&b'>') {
                guard.cdata = ix;
                None
            } else {
                Some(ix + 1)
            }
        }
        _ if c.is_ascii_alphabetic() && ix > guard.declaration => {
            ix = bytes[ix..]
                .iter()
                .position(|&c| c == b'>')
                .map_or(bytes.len(), |x| ix + x);
            if bytes.get(ix) != Some(&b'>') {
                guard.declaration = ix;
                None
            } else {
                Some(ix + 1)
            }
        }
        _ => None,
    }
}

fn scan_inline_html_processing(
    bytes: &[u8],
    mut ix: usize,
    guard: &mut HtmlGuard,
) -> Option<usize> {
    if ix <= guard.processing {
        return None;
    }
    while let Some(off) = bytes[ix..].iter().position(|&c| c == b'?') {
        ix += off + 1;
        if bytes.get(ix) == Some(&b'>') {
            return Some(ix + 1);
        }
    }
    guard.processing = ix;
    None
}

/// Link destination at `start` (raw, still escaped): bytes scanned and text.
fn scan_link_dest(data: &str, start: usize, max_next: usize) -> Option<(usize, &str)> {
    let b = &data.as_bytes()[start..];
    let mut i = usize::from(b.first() == Some(&b'<'));
    if i != 0 {
        while i < b.len() {
            match b[i] {
                b'\n' | b'\r' | b'<' => return None,
                b'>' => return Some((i + 1, &data[start + 1..start + i])),
                b'\\' if i + 1 < b.len() && b[i + 1].is_ascii_punctuation() => i += 1,
                _ => {}
            }
            i += 1;
        }
        None
    } else {
        let mut nest = 0;
        while i < b.len() {
            match b[i] {
                0x0..=0x20 => break,
                b'(' => {
                    if nest > max_next {
                        return None;
                    }
                    nest += 1;
                }
                b')' => {
                    if nest == 0 {
                        break;
                    }
                    nest -= 1;
                }
                b'\\' if i + 1 < b.len() && b[i + 1].is_ascii_punctuation() => i += 1,
                _ => {}
            }
            i += 1;
        }
        if nest != 0 {
            return None;
        }
        Some((i, &data[start..start + i]))
    }
}

/// Resolves backslash escapes and entities; drops `\r`. In tables `\\|` is
/// `|` (the cell split already removed one level of escaping).
fn unescape(input: &str, in_table: bool) -> String {
    let b = input.as_bytes();
    let mut out = String::new();
    let mut mark = 0;
    let mut i = 0;
    while i < b.len() {
        match &b[i..] {
            [b'\\', b'\\', b'|', ..] if in_table => {
                out.push_str(&input[mark..i]);
                mark = i + 2;
                i += 3;
            }
            [b'\\', c, ..] if c.is_ascii_punctuation() => {
                out.push_str(&input[mark..i]);
                mark = i + 1;
                i += 2;
            }
            [b'&', ..] => match decode_entity(&input[i..]) {
                Some((v, n)) => {
                    out.push_str(&input[mark..i]);
                    out.push_str(&v);
                    i += n;
                    mark = i;
                }
                None => i += 1,
            },
            [b'\r', ..] => {
                out.push_str(&input[mark..i]);
                i += 1;
                mark = i;
            }
            _ => i += 1,
        }
    }
    out.push_str(&input[mark..]);
    out
}
