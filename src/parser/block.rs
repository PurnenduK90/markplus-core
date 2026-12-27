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

//! Native block parser (TASK-CORE-04 Phase 1).
//!
//! Follows the CommonMark reference strategy ("A parsing strategy", spec
//! appendix): each line first continues the open containers it matches, then
//! may start new blocks, and the rest becomes text of the innermost leaf (or a
//! lazy paragraph continuation). Columns follow 4-column tab stops, including
//! partially consumed tabs, which are recorded as synthetic leading spaces.
//!
//! Output is a [`BlockTree`] arena. Leaf content is kept as source spans
//! ([`Line`]), so the inline parser (Phase 2) can map every byte back to the
//! document. Ranges follow the current AST conventions: a block starts at its
//! first non-space character and ends after the line ending of its last
//! non-blank line (fenced code ends at its closing fence, without the newline).

use super::attrs::{
    ParsedAttrs, attr_key_diagnostics, info_attr_part, is_raw_directive, is_valid_extension_name,
    parse_directive_info, parse_info_and_attrs,
};
use super::scan::{self, RefDef};
use crate::diagnostics::Diagnostic;
use std::collections::{HashMap, HashSet};

/// Maximum directive nesting; a deeper `:::name` opener is literal text.
pub(crate) const MAX_DIRECTIVE_DEPTH: usize = 64;

/// Parses after which still-unclosed directives are dissolved in place instead
/// of re-parsing (see [`parse_blocks`]).
const MAX_DIRECTIVE_PASSES: usize = 8;

/// One content line of a leaf block: `synthetic` spaces (from a partially
/// consumed tab) followed by `src[start..end]` (line ending excluded).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Line {
    pub synthetic: u8,
    /// Columns of indentation skipped before a paragraph line (capped at
    /// 255; 0 for other blocks).
    pub indent: u8,
    pub start: usize,
    pub end: usize,
    /// Where the line's container prefixes (`>`, list indentation) end; for
    /// paragraph lines this is before the paragraph's own indentation. Code
    /// spans and inline HTML continue here after a line break (pulldown-cmark).
    pub prefix: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ListData {
    pub ordered: bool,
    /// Bullet char (`-`, `+`, `*`) or delimiter (`.`, `)`).
    pub marker: u8,
    pub start: u64,
    /// Column of the marker relative to the container.
    pub marker_offset: usize,
    /// Columns from the marker start to the item content.
    pub padding: usize,
    pub tight: bool,
    /// GFM task marker (`[ ]` / `[x]`) right after the list marker: checked,
    /// and its byte range.
    pub task: Option<(bool, usize, usize)>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Fence {
    pub ch: u8,
    pub len: usize,
    /// Indentation of the opening fence (stripped from content lines).
    pub offset: usize,
    /// Info string with escapes and entities resolved.
    pub info: String,
    /// Raw info string as written (trimmed).
    pub raw_info: String,
    /// End of the opener line (without its line ending).
    pub open_end: usize,
    pub closed: bool,
}

impl Fence {
    /// Written as a raw directive (`:::mermaid`), not as a code fence.
    pub(crate) fn is_directive(&self) -> bool {
        self.ch == b':'
    }

    /// First word of the unescaped info string.
    fn name(&self) -> &str {
        let info = self.info.trim();
        let end = info.find(|c: char| c.is_whitespace() || c == '{');
        &info[..end.unwrap_or(info.len())]
    }

    /// Whether `after`, the rest of a line after enough fence characters,
    /// leaves it a closing line: blank, or `/name` for a raw directive.
    fn closes_with(&self, after: &str) -> bool {
        let after = after.trim_matches([' ', '\t']);
        after.is_empty()
            || (self.is_directive()
                && after
                    .strip_prefix('/')
                    .is_some_and(|name| name == self.name()))
    }

    /// The fence's `name` (first word of the unescaped info string) and its
    /// `{ … }` / `k=v` attributes, parsed from the raw text after the name so
    /// backslashes in attribute values stay as written.
    pub(crate) fn name_and_attrs(&self) -> (String, ParsedAttrs) {
        let split = |s: &str| match s.find(|c: char| c.is_whitespace() || c == '{') {
            Some(i) => (s[..i].to_string(), s[i..].trim().to_string()),
            None => (s.to_string(), String::new()),
        };
        let (name, _) = split(self.info.trim());
        let (_, raw_attrs) = split(&self.raw_info);
        if raw_attrs.is_empty() {
            return (name, ParsedAttrs::default());
        }
        let (_, attrs) = parse_info_and_attrs(&format!("{name} {raw_attrs}"));
        (name, attrs)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Kind {
    Document,
    /// Block quote, with the GFM alert kind (`> [!NOTE]`) if any.
    BlockQuote(Option<&'static str>),
    List(ListData),
    Item(ListData),
    Paragraph,
    Heading {
        level: u8,
        /// Underlined (`===` / `---`) rather than `#`.
        setext: bool,
    },
    ThematicBreak,
    CodeBlock(Option<Fence>),
    HtmlBlock(u8),
    /// `:::name` container (MarkPlus).
    Directive(DirectiveData),
    /// `[^label]:` footnote definition (GFM); content is indented 4 columns.
    FootnoteDef(String),
    /// GFM table. `lines` holds the header row, then the body rows.
    Table(TableData),
    /// Definition list: `DefTitle` and `DefBody` children, in order.
    DefList {
        tight: bool,
    },
    /// A term: the paragraph before a `:` line (leaf, closed).
    DefTitle,
    /// `: definition`; content is indented to the column after the marker.
    DefBody {
        indent: usize,
    },
}

/// Maximum number of empty cells added to short table rows in one table
/// (pulldown-cmark's limit against quadratic output); a row that would
/// exceed it ends the table.
const MAX_AUTOCOMPLETED_CELLS: usize = 1 << 18;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TableData {
    /// Column alignments: `left`, `center`, `right` or `none`.
    pub align: Vec<&'static str>,
    /// Line number of the delimiter row (not content).
    delimiter_line: usize,
    /// Empty cells added so far (see [`MAX_AUTOCOMPLETED_CELLS`]).
    filled: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DirectiveData {
    pub name: String,
    /// Opener text after the colons, trimmed (name and attributes).
    pub info: String,
    pub colons: usize,
    /// End of the opener line (without its line ending).
    pub open_end: usize,
    pub closed: bool,
}

impl Kind {
    fn accepts_lines(&self) -> bool {
        matches!(
            self,
            Kind::Paragraph | Kind::CodeBlock(_) | Kind::HtmlBlock(_) | Kind::Table(_)
        )
    }

    fn can_contain(&self, child: &Kind) -> bool {
        match self {
            Kind::Document
            | Kind::BlockQuote(_)
            | Kind::Item(_)
            | Kind::Directive(_)
            | Kind::FootnoteDef(_)
            | Kind::DefBody { .. } => {
                !matches!(child, Kind::Item(_) | Kind::DefTitle | Kind::DefBody { .. })
            }
            Kind::List(_) => matches!(child, Kind::Item(_)),
            // A paragraph after a definition may become the next term.
            Kind::DefList { .. } => {
                matches!(
                    child,
                    Kind::DefTitle | Kind::DefBody { .. } | Kind::Paragraph
                )
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Block {
    pub kind: Kind,
    /// Byte range in the document (see module docs for conventions).
    pub start: usize,
    pub end: usize,
    /// 0-based line numbers of the first line and last non-blank line.
    pub start_line: usize,
    pub end_line: usize,
    pub parent: usize,
    pub children: Vec<usize>,
    /// Content lines of leaf blocks.
    pub lines: Vec<Line>,
    open: bool,
    removed: bool,
}

/// Result of block parsing.
#[derive(Debug)]
pub(crate) struct BlockTree {
    pub nodes: Vec<Block>,
    /// Link reference definitions, first definition of each label wins.
    pub refs: HashMap<String, RefDef>,
    pub diagnostics: Vec<Diagnostic>,
    /// Lines of directive openers rejected by the depth limit.
    depth_rejected: Vec<usize>,
}

impl BlockTree {
    pub const ROOT: usize = 0;

    /// Children of `id` that were not removed (e.g. paragraphs that held only
    /// link reference definitions).
    pub fn children(&self, id: usize) -> impl Iterator<Item = usize> + '_ {
        self.nodes[id]
            .children
            .iter()
            .copied()
            .filter(|c| !self.nodes[*c].removed)
    }

    /// The text of a leaf block's lines joined with `\n`.
    pub fn content(&self, src: &str, id: usize) -> String {
        let mut s = String::new();
        for (i, l) in self.nodes[id].lines.iter().enumerate() {
            if i > 0 {
                s.push('\n');
            }
            for _ in 0..l.synthetic {
                s.push(' ');
            }
            s.push_str(&src[l.start..l.end]);
        }
        s
    }
}

/// Parses `src` into a block tree.
///
/// An unclosed directive is plain text, which is only known once its
/// container ends. Such openers are disabled and the document is parsed
/// again; this repeats while new unclosed directives appear (each pass is
/// linear, normally 1 or 2 passes). Openers rejected by the depth limit stay
/// text in later passes too. After [`MAX_DIRECTIVE_PASSES`] the remaining
/// unclosed directives are dissolved in place: the opener line becomes a
/// paragraph followed by the directive's children. (A raw directive then keeps
/// its verbatim body, like an unclosed code fence.)
pub(crate) fn parse_blocks(src: &str) -> BlockTree {
    let mut disabled = HashSet::new();
    // Diagnostics about lines that later passes no longer see as openers.
    let mut carried = Vec::new();
    let mut pass = 1;
    loop {
        let mut tree = parse_pass(src, &disabled);
        let unclosed = tree.unclosed_directives();
        for &id in &unclosed {
            let n = &tree.nodes[id];
            let (name, open_end) = match &n.kind {
                Kind::Directive(d) => (d.name.clone(), d.open_end),
                Kind::CodeBlock(Some(f)) => (f.name().to_string(), f.open_end),
                _ => continue,
            };
            carried.push(Diagnostic::warning(
                "directive.unclosed",
                format!("unclosed directive `:::{name}`"),
                Some([n.start, open_end]),
            ));
        }
        if unclosed.is_empty() || pass == MAX_DIRECTIVE_PASSES {
            tree.dissolve_directives(&unclosed);
            carried.append(&mut tree.diagnostics);
            carried.sort_by_key(|d| d.range.map(|r| r[0]));
            tree.diagnostics = carried;
            return tree;
        }
        carried.extend(
            tree.diagnostics
                .drain(..)
                .filter(|d| d.code == "directive.max_depth"),
        );
        disabled.extend(unclosed.iter().map(|&id| tree.nodes[id].start_line));
        disabled.extend(tree.depth_rejected.iter().copied());
        pass += 1;
    }
}

/// One parse with every directive opener enabled (unclosed ones stay).
#[cfg(test)]
pub(crate) fn parse_blocks_once_for_tests(src: &str) -> BlockTree {
    parse_pass(src, &HashSet::new())
}

#[cfg(test)]
impl BlockTree {
    pub(crate) fn dissolve_directive_for_tests(&mut self, id: usize) {
        self.dissolve_directives(&[id]);
    }
}

fn parse_pass(src: &str, disabled: &HashSet<usize>) -> BlockTree {
    let mut p = Parser::new(src, disabled);
    let mut line_no = 0;
    let mut pos = 0;
    while pos < src.len() {
        let rest = &src[pos..];
        let (text_len, eol_len) = match rest.find(['\n', '\r']) {
            Some(i) => {
                let eol = if rest[i..].starts_with("\r\n") { 2 } else { 1 };
                (i, eol)
            }
            None => (rest.len(), 0),
        };
        p.incorporate_line(pos, text_len, eol_len, line_no);
        pos += text_len + eol_len;
        line_no += 1;
    }
    while p.tip != BlockTree::ROOT {
        let parent = p.nodes[p.tip].parent;
        p.finalize(p.tip);
        p.tip = parent;
    }
    p.finalize(BlockTree::ROOT);
    BlockTree {
        nodes: p.nodes,
        refs: p.refs,
        diagnostics: p.diagnostics,
        depth_rejected: p.depth_rejected,
    }
}

impl BlockTree {
    /// Directives (not removed) whose closing line never came.
    fn unclosed_directives(&self) -> Vec<usize> {
        (0..self.nodes.len())
            .filter(|&i| {
                !self.nodes[i].removed
                    && match &self.nodes[i].kind {
                        Kind::Directive(d) => !d.closed,
                        Kind::CodeBlock(Some(f)) => f.is_directive() && !f.closed,
                        _ => false,
                    }
            })
            .collect()
    }

    /// Batch-replaces every directive in `unclosed` by a paragraph holding its
    /// opener line followed by its children, in linear O(N) time.
    fn dissolve_directives(&mut self, unclosed: &[usize]) {
        if unclosed.is_empty() {
            return;
        }
        let mut para_for: HashMap<usize, usize> = HashMap::with_capacity(unclosed.len());
        let mut candidate_parents: Vec<usize> = Vec::new();
        for &id in unclosed {
            let Kind::Directive(d) = &self.nodes[id].kind else {
                continue;
            };
            let open_end = d.open_end;
            let start = self.nodes[id].start;
            let line = self.nodes[id].start_line;
            let parent = self.nodes[id].parent;
            let para = self.nodes.len();
            self.nodes.push(Block {
                kind: Kind::Paragraph,
                start,
                end: open_end,
                start_line: line,
                end_line: line,
                parent,
                children: Vec::new(),
                lines: vec![Line {
                    synthetic: 0,
                    indent: 0,
                    start,
                    end: open_end,
                    prefix: start,
                }],
                open: false,
                removed: false,
            });
            para_for.insert(id, para);
            self.nodes[id].removed = true;
            candidate_parents.push(parent);
        }

        let mut seen_parents: HashSet<usize> = HashSet::new();
        let mut stack: Vec<usize> = Vec::new();
        for parent in candidate_parents {
            if para_for.contains_key(&parent) || !seen_parents.insert(parent) {
                continue;
            }
            let old_kids = std::mem::take(&mut self.nodes[parent].children);
            let mut new_kids = Vec::with_capacity(old_kids.len() + 2);
            stack.clear();
            stack.extend(old_kids.into_iter().rev());
            while let Some(child) = stack.pop() {
                if let Some(&para) = para_for.get(&child) {
                    self.nodes[para].parent = parent;
                    new_kids.push(para);
                    let grandkids = std::mem::take(&mut self.nodes[child].children);
                    stack.extend(grandkids.into_iter().rev());
                } else {
                    self.nodes[child].parent = parent;
                    new_kids.push(child);
                }
            }
            self.nodes[parent].children = new_kids;
        }
    }
}

enum Continue {
    Matched,
    Failed,
    /// The line was fully consumed (closing code fence).
    Consumed,
}

enum Start {
    None,
    Container,
    Leaf,
}

struct Parser<'s> {
    src: &'s str,
    nodes: Vec<Block>,
    refs: HashMap<String, RefDef>,
    diagnostics: Vec<Diagnostic>,
    /// Line numbers of directive openers to read as text (unclosed).
    disabled: &'s HashSet<usize>,
    open_directives: usize,
    depth_rejected: Vec<usize>,
    tip: usize,
    old_tip: usize,
    last_matched: usize,
    all_closed: bool,
    // Per-line state.
    line_start: usize,
    line: &'s str,
    line_end_with_eol: usize,
    line_no: usize,
    offset: usize,
    column: usize,
    next_nonspace: usize,
    next_nonspace_column: usize,
    indent: usize,
    indented: bool,
    blank: bool,
    /// The whole line is spaces/tabs (before any container markers).
    line_blank: bool,
    partially_consumed_tab: bool,
    /// Byte index in the line of the list marker just parsed.
    marker_at: usize,
    /// For the current line: a thematic-break character and the line index
    /// of the first character that rules out a break made of it. Lets nested
    /// markers on one line (`- - - … a`) skip rescanning (linear time).
    no_break_from: Option<(u8, usize)>,
    /// Start of the current line's paragraph text before its indentation
    /// (see [`Line::prefix`]).
    text_prefix: Option<usize>,
    /// The current line started a list item with a task marker: the rest of
    /// the line is paragraph text (pulldown-cmark).
    task_line: bool,
    /// A `directive.mismatched_close` was reported for the current line.
    directive_close_reported: bool,
}

impl<'s> Parser<'s> {
    fn new(src: &'s str, disabled: &'s HashSet<usize>) -> Self {
        let root = Block {
            kind: Kind::Document,
            start: 0,
            end: 0,
            start_line: 0,
            end_line: 0,
            parent: 0,
            children: Vec::new(),
            lines: Vec::new(),
            open: true,
            removed: false,
        };
        Self {
            src,
            nodes: vec![root],
            refs: HashMap::new(),
            diagnostics: Vec::new(),
            disabled,
            open_directives: 0,
            depth_rejected: Vec::new(),
            tip: 0,
            old_tip: 0,
            last_matched: 0,
            all_closed: true,
            line_start: 0,
            line: "",
            line_end_with_eol: 0,
            line_no: 0,
            offset: 0,
            column: 0,
            next_nonspace: 0,
            next_nonspace_column: 0,
            indent: 0,
            indented: false,
            blank: false,
            line_blank: false,
            partially_consumed_tab: false,
            marker_at: 0,
            no_break_from: None,
            text_prefix: None,
            task_line: false,
            directive_close_reported: false,
        }
    }

    // ── Line cursor ──────────────────────────────────────────────────────

    fn peek(&self, i: usize) -> Option<u8> {
        self.line.as_bytes().get(i).copied()
    }

    fn find_next_nonspace(&mut self) {
        let b = self.line.as_bytes();
        let mut i = self.offset;
        let mut cols = self.column;
        while let Some(&c) = b.get(i) {
            match c {
                b' ' => {
                    i += 1;
                    cols += 1;
                }
                b'\t' => {
                    i += 1;
                    cols += 4 - (cols % 4);
                }
                _ => break,
            }
        }
        self.blank = i >= b.len();
        self.next_nonspace = i;
        self.next_nonspace_column = cols;
        self.indent = cols - self.column;
        self.indented = self.indent >= 4;
    }

    fn advance_next_nonspace(&mut self) {
        self.offset = self.next_nonspace;
        self.column = self.next_nonspace_column;
        self.partially_consumed_tab = false;
    }

    /// Advances by `count` bytes, or by `count` columns when `columns` is set
    /// (a tab may then be only partially consumed).
    fn advance_offset(&mut self, mut count: usize, columns: bool) {
        let b = self.line.as_bytes();
        while count > 0 {
            let Some(&c) = b.get(self.offset) else { break };
            if c == b'\t' {
                let to_tab = 4 - (self.column % 4);
                if columns {
                    self.partially_consumed_tab = to_tab > count;
                    let adv = to_tab.min(count);
                    self.column += adv;
                    if !self.partially_consumed_tab {
                        self.offset += 1;
                    }
                    count -= adv;
                } else {
                    self.partially_consumed_tab = false;
                    self.column += to_tab;
                    self.offset += 1;
                    count -= 1;
                }
            } else {
                self.partially_consumed_tab = false;
                self.offset += 1;
                self.column += 1;
                count -= 1;
            }
        }
    }

    fn cursor(&self) -> (usize, usize, bool) {
        (self.offset, self.column, self.partially_consumed_tab)
    }

    fn set_cursor(&mut self, (offset, column, partial): (usize, usize, bool)) {
        self.offset = offset;
        self.column = column;
        self.partially_consumed_tab = partial;
    }

    fn rest_from_nonspace(&self) -> &'s str {
        &self.line[self.next_nonspace.min(self.line.len())..]
    }

    // ── Tree operations ─────────────────────────────────────────────────

    fn add_child(&mut self, kind: Kind, at: usize) -> usize {
        while !self.nodes[self.tip].kind.can_contain(&kind) || self.ends_def_list(&kind) {
            let parent = self.nodes[self.tip].parent;
            self.finalize(self.tip);
            self.tip = parent;
        }
        let id = self.nodes.len();
        let start = self.line_start + at.min(self.line.len());
        self.nodes.push(Block {
            kind,
            start,
            end: start,
            start_line: self.line_no,
            end_line: self.line_no,
            parent: self.tip,
            children: Vec::new(),
            lines: Vec::new(),
            open: true,
            removed: false,
        });
        self.nodes[self.tip].children.push(id);
        self.tip = id;
        id
    }

    /// A paragraph in a definition list is a possible next term only right
    /// after a definition; any other one ends the list (pulldown-cmark).
    fn ends_def_list(&self, kind: &Kind) -> bool {
        let tip = &self.nodes[self.tip];
        matches!(tip.kind, Kind::DefList { .. })
            && matches!(kind, Kind::Paragraph)
            && !tip
                .children
                .last()
                .is_some_and(|&c| matches!(self.nodes[c].kind, Kind::DefBody { .. }))
    }

    fn close_unmatched_blocks(&mut self) {
        if !self.all_closed {
            while self.old_tip != self.last_matched {
                let parent = self.nodes[self.old_tip].parent;
                self.finalize(self.old_tip);
                self.old_tip = parent;
            }
            self.all_closed = true;
        }
    }

    fn add_line(&mut self) {
        let mut synthetic = 0u8;
        if self.partially_consumed_tab {
            self.offset += 1;
            synthetic = (4 - (self.column % 4)) as u8;
        }
        let start = self.line_start + self.offset.min(self.line.len());
        let end = self.line_start + self.line.len();
        let tip = &mut self.nodes[self.tip];
        if tip.lines.is_empty() && matches!(tip.kind, Kind::Paragraph) {
            // A paragraph emptied by link reference definitions restarts here.
            // Only the byte start moves: the definitions still belong to this
            // block for list tightness.
            let text = &self.src[start..end];
            tip.start = start + (text.len() - text.trim_start_matches([' ', '\t']).len());
        }
        let indent = if matches!(self.nodes[self.tip].kind, Kind::Paragraph) {
            self.indent.min(255) as u8
        } else {
            0
        };
        let prefix = self.text_prefix.take().unwrap_or(start).min(start);
        self.nodes[self.tip].lines.push(Line {
            synthetic,
            indent,
            start,
            end,
            prefix,
        });
    }

    /// Extends `id` and its ancestors to cover the current (non-blank) line.
    fn extend_to_line(&mut self, mut id: usize) {
        loop {
            let n = &mut self.nodes[id];
            n.end = n.end.max(self.line_end_with_eol);
            n.end_line = n.end_line.max(self.line_no);
            if id == BlockTree::ROOT {
                break;
            }
            id = n.parent;
        }
    }

    /// Closes `id`; the parent becomes the tip (as in the reference algorithm).
    fn finalize(&mut self, id: usize) {
        if id != BlockTree::ROOT {
            self.tip = self.nodes[id].parent;
        }
        if !self.nodes[id].open {
            return;
        }
        self.nodes[id].open = false;
        match &self.nodes[id].kind {
            Kind::Directive(_) => self.open_directives -= 1,
            Kind::Paragraph => {
                if !self.is_task_paragraph(id) {
                    self.extract_ref_defs(id);
                }
                // Emptied by definitions before a setext-like line: no paragraph.
                if self.nodes[id].lines.is_empty() {
                    self.nodes[id].removed = true;
                }
            }
            Kind::CodeBlock(None) => {
                // Indented code: trailing blank lines are not content.
                let src = self.src;
                while let Some(l) = self.nodes[id].lines.last() {
                    if src[l.start..l.end].trim().is_empty() {
                        self.nodes[id].lines.pop();
                    } else {
                        break;
                    }
                }
            }
            Kind::DefList { .. } => self.finish_def_list(id),
            Kind::List(_) => {
                let tight = self.list_is_tight(id);
                if let Kind::List(data) = &mut self.nodes[id].kind {
                    data.tight = tight;
                }
                let child_count = self.nodes[id].children.len();
                for i in 0..child_count {
                    let item = self.nodes[id].children[i];
                    if let Kind::Item(d) = &mut self.nodes[item].kind {
                        d.tight = tight;
                    }
                }
            }
            _ => {}
        }
    }

    /// A list is loose if two items, or two block children of one item, are
    /// separated by a blank line.
    fn list_is_tight(&self, list: usize) -> bool {
        let items = &self.nodes[list].children;
        for (i, &item) in items.iter().enumerate() {
            if let Some(&next) = items.get(i + 1)
                && self.nodes[next].start_line > self.nodes[item].end_line + 1
            {
                return false;
            }
            // Removed paragraphs (link reference definitions) still count as
            // block children here (CommonMark example 317).
            let kids = &self.nodes[item].children;
            for w in kids.windows(2) {
                if self.nodes[w[1]].start_line > self.nodes[w[0]].end_line + 1 {
                    return false;
                }
            }
        }
        true
    }

    /// The paragraph that follows a task marker on its list item's first
    /// line: pulldown-cmark parses it as plain paragraph text, without
    /// reference definitions.
    fn is_task_paragraph(&self, id: usize) -> bool {
        let n = &self.nodes[id];
        let p = &self.nodes[n.parent];
        matches!(&p.kind, Kind::Item(d) if d.task.is_some())
            && p.start_line == n.start_line
            && p.children.first() == Some(&id)
    }

    /// Removes leading link reference definitions from a paragraph.
    fn extract_ref_defs(&mut self, id: usize) {
        let content = {
            let mut s = String::new();
            for (i, l) in self.nodes[id].lines.iter().enumerate() {
                if i > 0 {
                    s.push('\n');
                }
                for _ in 0..l.synthetic {
                    s.push(' ');
                }
                s.push_str(&self.src[l.start..l.end]);
            }
            s
        };
        if !content.starts_with('[') && !content.trim_start_matches(' ').starts_with('[') {
            return;
        }
        let mut consumed = 0;
        while consumed < content.len() {
            match scan::parse_ref_def(&content[consumed..]) {
                Some((def, len)) => {
                    self.refs.entry(def.label.clone()).or_insert(def);
                    consumed += len;
                }
                None => break,
            }
        }
        if consumed == 0 {
            return;
        }
        // Definitions always end at a line boundary: drop whole lines.
        let mut acc = 0;
        let mut drop = 0;
        for l in &self.nodes[id].lines {
            if acc >= consumed {
                break;
            }
            acc += l.synthetic as usize + (l.end - l.start) + 1;
            drop += 1;
        }
        let src = self.src;
        let lines = &mut self.nodes[id].lines;
        lines.drain(..drop.min(lines.len()));
        match lines.first() {
            Some(first) => {
                let text = &src[first.start..first.end];
                let lead = text.len() - text.trim_start_matches([' ', '\t']).len();
                // `start_line` stays: definitions are part of this block for
                // list tightness (no blank line separates them from the text).
                self.nodes[id].start = first.start + lead;
            }
            None => self.nodes[id].removed = true,
        }
    }

    // ── Continuation ────────────────────────────────────────────────────

    fn continue_block(&mut self, id: usize) -> Continue {
        match &self.nodes[id].kind {
            Kind::Document | Kind::List(_) | Kind::Directive(_) | Kind::DefList { .. } => {
                Continue::Matched
            }
            Kind::DefTitle => Continue::Failed,
            Kind::DefBody { indent } => {
                let indent = *indent;
                if self.blank {
                    if self.nodes[id].children.is_empty() {
                        // Like a list item: at most one blank line first.
                        self.extend_empty_item(id);
                        Continue::Failed
                    } else {
                        self.advance_next_nonspace();
                        Continue::Matched
                    }
                } else if self.indent >= indent {
                    self.advance_offset(indent, true);
                    Continue::Matched
                } else {
                    Continue::Failed
                }
            }
            Kind::BlockQuote(_) => {
                if !self.indented && self.peek(self.next_nonspace) == Some(b'>') {
                    self.advance_next_nonspace();
                    self.advance_offset(1, false);
                    if matches!(self.peek(self.offset), Some(b' ' | b'\t')) {
                        self.advance_offset(1, true);
                    }
                    Continue::Matched
                } else {
                    Continue::Failed
                }
            }
            Kind::Item(data) => {
                let required_indent = data.marker_offset + data.padding;
                if self.blank {
                    if self.nodes[id].children.is_empty() {
                        // A list item can begin with at most one blank line.
                        self.extend_empty_item(id);
                        Continue::Failed
                    } else {
                        self.advance_next_nonspace();
                        Continue::Matched
                    }
                } else if self.indent >= required_indent {
                    self.advance_offset(required_indent, true);
                    Continue::Matched
                } else {
                    Continue::Failed
                }
            }
            Kind::FootnoteDef(_) => {
                if self.blank {
                    self.advance_next_nonspace();
                    Continue::Matched
                } else if self.indent >= 4 {
                    self.advance_offset(4, true);
                    Continue::Matched
                } else {
                    Continue::Failed
                }
            }
            Kind::Table(_) => {
                if self.blank {
                    Continue::Failed
                } else {
                    Continue::Matched
                }
            }
            Kind::Heading { .. } | Kind::ThematicBreak => Continue::Failed,
            Kind::CodeBlock(Some(fence)) => {
                let (fence_ch, fence_len, fence_offset) = (fence.ch, fence.len, fence.offset);
                let rest = self.rest_from_nonspace();
                let rb = rest.as_bytes();
                let run = rb.iter().take_while(|&&c| c == fence_ch).count();
                if !self.indented && run >= fence_len && fence.closes_with(&rest[run..]) {
                    // Closing fence: the block ends here, without the newline.
                    let close_end = self.line_start + self.line.len();
                    if let Kind::CodeBlock(Some(f)) = &mut self.nodes[id].kind {
                        f.closed = true;
                    }
                    self.extend_to_line(id);
                    self.nodes[id].end = close_end;
                    let parent = self.nodes[id].parent;
                    self.finalize(id);
                    self.tip = parent;
                    Continue::Consumed
                } else {
                    let mut i = fence_offset;
                    while i > 0 && matches!(self.peek(self.offset), Some(b' ' | b'\t')) {
                        self.advance_offset(1, true);
                        i -= 1;
                    }
                    Continue::Matched
                }
            }
            Kind::CodeBlock(None) => {
                if self.indent >= 4 {
                    self.advance_offset(4, true);
                    Continue::Matched
                } else if self.blank {
                    self.advance_next_nonspace();
                    Continue::Matched
                } else {
                    Continue::Failed
                }
            }
            Kind::HtmlBlock(t) => {
                let t = *t;
                if self.blank && (t == 6 || t == 7) {
                    Continue::Failed
                } else {
                    Continue::Matched
                }
            }
            Kind::Paragraph => {
                if self.blank {
                    Continue::Failed
                } else {
                    Continue::Matched
                }
            }
        }
    }

    // ── Block starts ────────────────────────────────────────────────────

    fn try_starts(&mut self, container: usize) -> Start {
        let rest = self.rest_from_nonspace();
        let first = rest.as_bytes().first().copied();
        let in_paragraph = matches!(self.nodes[container].kind, Kind::Paragraph);

        // Table delimiter row under a header line (before list items and
        // thematic breaks, as in pulldown-cmark).
        if !self.indented
            && in_paragraph
            && matches!(first, Some(b'|' | b':' | b'-'))
            && self.try_table(container, rest)
        {
            return Start::Leaf;
        }

        // Directive opener.
        if !self.indented && first == Some(b':') {
            match self.try_directive_open(rest) {
                Start::None => {}
                opened => return opened,
            }
            self.directive_line_diagnostics(rest);
        }

        // Definition: `:` and whitespace after a paragraph (the term) or
        // after another definition.
        if !self.indented
            && first == Some(b':')
            && matches!(rest.as_bytes().get(1), None | Some(b' ' | b'\t'))
            && self.try_definition(container)
        {
            return Start::Container;
        }

        // Footnote definition.
        if !self.indented
            && first == Some(b'[')
            && let Some((label, len)) = scan::scan_footnote_marker(rest)
        {
            self.close_unmatched_blocks();
            let kind = Kind::FootnoteDef(label);
            while !self.nodes[self.tip].kind.can_contain(&kind) {
                self.finalize(self.tip);
            }
            // Footnote definitions do not nest: a new one ends the open one.
            if matches!(self.nodes[self.tip].kind, Kind::FootnoteDef(_)) {
                // On the same line, the old one ends where the new one starts.
                let tip = self.tip;
                let here = self.line_start + self.next_nonspace;
                self.nodes[tip].end = self.nodes[tip].end.max(here);
                self.finalize(tip);
            }
            let at = self.next_nonspace;
            self.add_child(kind, at);
            self.advance_next_nonspace();
            self.advance_offset(len, false);
            // The content starts after all following whitespace, and its
            // columns (tab stops) count from there, as in pulldown-cmark.
            while matches!(self.peek(self.offset), Some(b' ' | b'\t')) {
                self.advance_offset(1, false);
            }
            self.column = 0;
            return Start::Container;
        }

        // Block quote.
        if !self.indented && first == Some(b'>') {
            self.advance_next_nonspace();
            self.advance_offset(1, false);
            if matches!(self.peek(self.offset), Some(b' ' | b'\t')) {
                self.advance_offset(1, true);
            }
            self.close_unmatched_blocks();
            let at = self.next_nonspace;
            // The rest of a partially consumed tab is skipped, as in
            // pulldown-cmark.
            let from =
                (self.offset + usize::from(self.partially_consumed_tab)).min(self.line.len());
            let alert = alert_tag(&self.line[from..]);
            self.add_child(Kind::BlockQuote(alert), at);
            if alert.is_some() {
                // The tag line acts like a paragraph line (as in
                // pulldown-cmark): the next line may continue it lazily. An
                // empty paragraph that gets no lines is dropped at finalize.
                self.offset = self.line.len();
                let end = self.line.len();
                self.add_child(Kind::Paragraph, end);
            }
            return Start::Container;
        }

        // ATX heading.
        if !self.indented && first == Some(b'#') {
            let hashes = rest.bytes().take_while(|&c| c == b'#').count();
            let after = rest.as_bytes().get(hashes).copied();
            if hashes <= 6 && matches!(after, None | Some(b' ' | b'\t')) {
                self.advance_next_nonspace();
                self.advance_offset(hashes, false);
                self.close_unmatched_blocks();
                let at = self.next_nonspace;
                let id = self.add_child(
                    Kind::Heading {
                        level: hashes as u8,
                        setext: false,
                    },
                    at,
                );
                // Content: strip the optional closing sequence.
                let content_start = self.offset;
                let raw = &self.line[content_start..];
                let trimmed = strip_atx_closing(raw);
                let lead = trimmed.len() - trimmed.trim_start_matches([' ', '\t']).len();
                let s = self.line_start + content_start + lead;
                let e = self.line_start + content_start + trimmed.len();
                if e > s {
                    self.nodes[id].lines.push(Line {
                        synthetic: 0,
                        indent: 0,
                        start: s,
                        end: e,
                        prefix: s,
                    });
                }
                self.offset = self.line.len();
                return Start::Leaf;
            }
        }

        // Fenced code.
        if !self.indented && matches!(first, Some(b'`' | b'~')) {
            let ch = first.unwrap_or(b'`');
            let len = rest.bytes().take_while(|&c| c == ch).count();
            let info = rest[len..].trim_matches([' ', '\t']);
            if len >= 3 && !(ch == b'`' && info.contains('`')) {
                self.close_unmatched_blocks();
                let at = self.next_nonspace;
                let fence = Fence {
                    ch,
                    len,
                    offset: self.indent,
                    info: scan::unescape(info),
                    raw_info: info.to_string(),
                    open_end: self.line_start + self.line.len(),
                    closed: false,
                };
                self.add_child(Kind::CodeBlock(Some(fence)), at);
                self.advance_next_nonspace();
                self.advance_offset(len, false);
                self.offset = self.line.len();
                return Start::Leaf;
            }
        }

        // HTML block.
        if !self.indented && first == Some(b'<') {
            let lazy_paragraph = !self.all_closed
                && !self.blank
                && matches!(self.nodes[self.tip].kind, Kind::Paragraph);
            let no_type7 = in_paragraph || lazy_paragraph;
            if let Some(t) = scan::html_block_start(rest, no_type7) {
                self.close_unmatched_blocks();
                // HTML blocks keep their leading indentation.
                let at = self.offset;
                self.add_child(Kind::HtmlBlock(t), at);
                self.nodes[self.tip].start = self.line_start + self.next_nonspace;
                return Start::Leaf;
            }
        }

        // Setext heading underline.
        if !self.indented
            && in_paragraph
            && matches!(first, Some(b'=' | b'-'))
            && is_setext_underline(rest)
        {
            self.close_unmatched_blocks();
            // Link reference definitions at the start are not heading text.
            if !self.is_task_paragraph(container) {
                self.extract_ref_defs(container);
            }
            if !self.nodes[container].lines.is_empty() {
                let level = if first == Some(b'=') { 1 } else { 2 };
                self.nodes[container].kind = Kind::Heading {
                    level,
                    setext: true,
                };
                self.nodes[container].removed = false;
                self.offset = self.line.len();
                return Start::Leaf;
            }
            // Only definitions: not a heading. The (now empty) paragraph stays
            // open and this line is ordinary text or another block.
            self.nodes[container].removed = false;
        }

        // Thematic break.
        if !self.indented
            && matches!(first, Some(b'*' | b'_' | b'-'))
            && self.thematic_break_here(rest)
        {
            self.close_unmatched_blocks();
            let at = self.next_nonspace;
            self.add_child(Kind::ThematicBreak, at);
            self.offset = self.line.len();
            return Start::Leaf;
        }

        // List item.
        if (!self.indented || matches!(self.nodes[container].kind, Kind::List(_)))
            && let Some(data) = self.parse_list_marker(container)
        {
            self.close_unmatched_blocks();
            let at = self.marker_at;
            let continues = match &self.nodes[self.tip].kind {
                Kind::List(l) => l.ordered == data.ordered && l.marker == data.marker,
                _ => false,
            };
            if !continues {
                self.add_child(Kind::List(data.clone()), at);
            }
            let item = self.add_child(Kind::Item(data), at);
            // GFM task marker: `[ ]`, `[x]` or `[X]` after up to 3 spaces,
            // followed by whitespace (a line ending counts; the end of input
            // does not). The rest of the line is then paragraph text.
            let after = &self.src[self.line_start + self.offset..];
            let sp = after.bytes().take(3).take_while(|&c| c == b' ').count();
            let b = after.as_bytes();
            if b.get(sp) == Some(&b'[')
                && b.get(sp + 2) == Some(&b']')
                && let Some(&mark) = b.get(sp + 1)
                && matches!(mark, b' ' | b'\t' | b'x' | b'X')
                && b.get(sp + 3).is_some_and(|c| c.is_ascii_whitespace())
            {
                let start = self.line_start + self.offset + sp;
                if let Kind::Item(d) = &mut self.nodes[item].kind {
                    d.task = Some((matches!(mark, b'x' | b'X'), start, start + 3));
                }
                self.advance_offset(sp + 3, false);
                self.task_line = true;
            }
            return Start::Container;
        }

        // Indented code.
        if self.indented && !matches!(self.nodes[self.tip].kind, Kind::Paragraph) && !self.blank {
            // The block starts after the 4-column indent (skipping a partially
            // consumed tab), as in the current AST.
            self.advance_offset(4, true);
            let at = self.offset + usize::from(self.partially_consumed_tab);
            self.close_unmatched_blocks();
            self.add_child(Kind::CodeBlock(None), at);
            return Start::Leaf;
        }

        Start::None
    }

    /// Parses a list marker at `next_nonspace`. On success, advances past the
    /// marker and the spaces after it, and records the marker position.
    fn parse_list_marker(&mut self, container: usize) -> Option<ListData> {
        if self.indent >= 4 {
            return None;
        }
        let rest = self.rest_from_nonspace();
        let b = rest.as_bytes();
        let in_paragraph = matches!(self.nodes[container].kind, Kind::Paragraph);
        let (ordered, marker, start, marker_len) = match b.first()? {
            c @ (b'*' | b'+' | b'-') => (false, *c, 0, 1),
            c if c.is_ascii_digit() => {
                let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
                if digits > 9 {
                    return None;
                }
                let delim = *b.get(digits)?;
                if delim != b'.' && delim != b')' {
                    return None;
                }
                let n: u64 = rest[..digits].parse().ok()?;
                if in_paragraph && n != 1 {
                    return None;
                }
                (true, delim, n, digits + 1)
            }
            _ => return None,
        };
        match b.get(marker_len) {
            None | Some(b' ' | b'\t') => {}
            _ => return None,
        }
        if in_paragraph && rest[marker_len..].trim_matches([' ', '\t']).is_empty() {
            // An empty list item cannot interrupt a paragraph.
            return None;
        }
        let marker_offset = self.indent;
        // Lists and items start where the container's content starts, i.e.
        // before the marker's own indentation (current AST convention).
        self.marker_at = self.offset;
        self.advance_next_nonspace();
        self.advance_offset(marker_len, true);
        let spaces_start_col = self.column;
        let spaces_start_offset = self.offset;
        loop {
            self.advance_offset(1, true);
            let next = self.peek(self.offset);
            if !(self.column - spaces_start_col < 5 && matches!(next, Some(b' ' | b'\t'))) {
                break;
            }
        }
        let blank_item = self.peek(self.offset).is_none();
        let spaces_after = self.column - spaces_start_col;
        let padding = if !(1..5).contains(&spaces_after) || blank_item {
            self.column = spaces_start_col;
            self.offset = spaces_start_offset;
            self.partially_consumed_tab = false;
            if matches!(self.peek(self.offset), Some(b' ' | b'\t')) {
                self.advance_offset(1, true);
            }
            marker_len + 1
        } else {
            marker_len + spaces_after
        };
        Some(ListData {
            ordered,
            marker,
            start,
            marker_offset,
            padding,
            tight: true,
            task: None,
        })
    }

    /// Starts a definition (`: text`) if the block before it in `container`
    /// is a paragraph (which becomes the term) or a definition.
    fn try_definition(&mut self, container: usize) -> bool {
        let in_list = matches!(self.nodes[container].kind, Kind::DefList { .. });
        let prev = if matches!(self.nodes[container].kind, Kind::Paragraph) {
            Some(container)
        } else {
            // Paragraphs that held only link reference definitions are
            // skipped, except in a definition list, which they end (as in
            // pulldown-cmark).
            let kids = &self.nodes[container].children;
            kids.iter()
                .rev()
                .copied()
                .find(|&c| in_list || !self.nodes[c].removed)
        };
        let Some(prev) = prev else {
            return false;
        };
        if self.nodes[prev].removed {
            return false;
        }
        match self.nodes[prev].kind {
            Kind::Paragraph => {
                // Link reference definitions are not a term.
                self.extract_ref_defs(prev);
                if self.nodes[prev].lines.is_empty() {
                    self.nodes[prev].removed = false;
                    return false;
                }
            }
            Kind::DefBody { .. } => {}
            _ => return false,
        }
        let at = self.offset;
        self.close_unmatched_blocks();
        let list = if let Kind::DefBody { .. } = self.nodes[prev].kind {
            self.nodes[prev].parent
        } else {
            if self.nodes[prev].open {
                self.finalize(prev);
            }
            let parent = self.nodes[prev].parent;
            self.nodes[prev].kind = Kind::DefTitle;
            if matches!(self.nodes[parent].kind, Kind::DefList { .. }) {
                parent
            } else {
                // The paragraph becomes the first term of a new list.
                let list = self.nodes.len();
                let p = &self.nodes[prev];
                let block = Block {
                    kind: Kind::DefList { tight: true },
                    start: p.start,
                    end: p.end,
                    start_line: p.start_line,
                    end_line: p.end_line,
                    parent,
                    children: vec![prev],
                    lines: Vec::new(),
                    open: true,
                    removed: false,
                };
                self.nodes.push(block);
                self.nodes[prev].parent = list;
                let kids = &mut self.nodes[parent].children;
                if let Some(slot) = kids.iter_mut().find(|c| **c == prev) {
                    *slot = list;
                }
                list
            }
        };
        self.tip = list;
        // Content column: after `:` and up to 4 spaces (1 if 5 or more).
        self.advance_next_nonspace();
        let marker_offset = self.indent;
        self.advance_offset(1, true);
        let col = self.column;
        let (offset, partial) = (self.offset, self.partially_consumed_tab);
        let mut spaces = 0;
        while spaces < 5 && matches!(self.peek(self.offset), Some(b' ' | b'\t')) {
            self.advance_offset(1, true);
            spaces = self.column - col;
        }
        if spaces >= 5 {
            self.offset = offset;
            self.column = col;
            self.partially_consumed_tab = partial;
            if matches!(self.peek(self.offset), Some(b' ' | b'\t')) {
                self.advance_offset(1, true);
            }
            spaces = 1;
        }
        let indent = marker_offset + 1 + spaces;
        self.add_child(Kind::DefBody { indent }, at);
        true
    }

    /// Ends definition list `id`: sets tightness, and moves trailing
    /// paragraphs that did not become terms out after the list.
    fn finish_def_list(&mut self, id: usize) {
        let kids = self.nodes[id].children.clone();
        // Such a paragraph may also have become a table or setext heading.
        let keep = kids
            .iter()
            .position(|&c| {
                !self.nodes[c].removed
                    && !matches!(self.nodes[c].kind, Kind::DefTitle | Kind::DefBody { .. })
            })
            .unwrap_or(kids.len());
        let (inside, outside) = kids.split_at(keep);
        if !outside.is_empty() {
            let parent = self.nodes[id].parent;
            for &c in outside {
                self.nodes[c].parent = parent;
            }
            let pos = self.nodes[parent]
                .children
                .iter()
                .position(|&c| c == id)
                .map_or(0, |p| p + 1);
            let tail: Vec<usize> = outside.to_vec();
            self.nodes[parent].children.splice(pos..pos, tail);
            self.nodes[id].children = inside.to_vec();
            // Blank lines before a possible next term do not loosen an
            // enclosing list (pulldown-cmark), so the list's line span
            // reaches the moved block.
            self.nodes[id].end_line = self.nodes[outside[0]].start_line.saturating_sub(1);
        }
        // The list ends with its last term or definition (not with removed
        // link reference definitions or blocks moved out).
        if let Some(&last) = inside.iter().rev().find(|&&c| !self.nodes[c].removed) {
            self.nodes[id].end = self.nodes[last].end;
        }
        // Loose if a blank line comes before a definition, or between two
        // blocks of one definition (not between a definition and a term).
        let gap = |a: usize, b: usize| self.nodes[b].start_line > self.nodes[a].end_line + 1;
        let mut tight = true;
        for (i, &c) in inside.iter().enumerate() {
            if !matches!(self.nodes[c].kind, Kind::DefBody { .. }) {
                continue;
            }
            if i > 0 && gap(inside[i - 1], c) {
                tight = false;
            }
            if self.nodes[c].children.windows(2).any(|w| gap(w[0], w[1])) {
                tight = false;
            }
        }
        self.nodes[id].kind = Kind::DefList { tight };
    }

    /// Turns paragraph `para` (or its last line, for a header row starting
    /// with `|`) into a table if `rest` is a delimiter row with as many
    /// columns as the header row.
    fn try_table(&mut self, para: usize, rest: &str) -> bool {
        let Some(align) = scan_table_head(rest) else {
            return false;
        };
        // Leading link reference definitions are not part of the header.
        self.extract_ref_defs(para);
        let n = self.nodes[para].lines.len();
        let Some(&header) = self.nodes[para].lines.last() else {
            // Only definitions: the (empty) paragraph stays open.
            self.nodes[para].removed = false;
            return false;
        };
        let text = &self.src[header.start..header.end];
        let heavy = n > 1;
        // A later paragraph line becomes the header only if it starts with
        // `|` and is indented less than 4 columns (it then interrupts the
        // paragraph, as in pulldown-cmark).
        let lead_ws = &text[..text.len() - text.trim_start_matches([' ', '\t']).len()];
        let indented = header.indent >= 4;
        if heavy && (indented || !text[lead_ws.len()..].starts_with('|')) {
            return false;
        }
        // A trailing backslash is a hard line break, not a header row end.
        let backslashes = text.bytes().rev().take_while(|&c| c == b'\\').count();
        if backslashes % 2 == 1 || header_columns(text) != Some(align.len()) {
            return false;
        }
        self.close_unmatched_blocks();
        let data = TableData {
            align,
            delimiter_line: self.line_no,
            filled: 0,
        };
        let lead = text.len() - text.trim_start_matches([' ', '\t']).len();
        let table = if heavy {
            // The header line leaves the paragraph, which ends before it.
            self.nodes[para].lines.pop();
            let line_begin = self.src[..header.start]
                .rfind(['\n', '\r'])
                .map_or(0, |i| i + 1);
            self.nodes[para].end = line_begin;
            self.nodes[para].end_line = self.line_no - 2;
            self.finalize(para);
            let parent = self.tip;
            let id = self.nodes.len();
            self.nodes.push(Block {
                kind: Kind::Table(data),
                start: header.start + lead,
                end: header.end,
                start_line: self.line_no - 1,
                end_line: self.line_no - 1,
                parent,
                children: Vec::new(),
                lines: vec![header],
                open: true,
                removed: false,
            });
            self.nodes[parent].children.push(id);
            self.tip = id;
            id
        } else {
            self.nodes[para].kind = Kind::Table(data);
            para
        };
        self.count_filled_cells(table, header);
        self.offset = self.line.len();
        true
    }

    /// Adds the empty cells row `line` needs; false if the table's limit
    /// would be exceeded.
    fn count_filled_cells(&mut self, table: usize, line: Line) -> bool {
        let Kind::Table(t) = &mut self.nodes[table].kind else {
            return false;
        };
        let cells = row_cells(&self.src[line.start..line.end], t.align.len()).len();
        let need = t.align.len().saturating_sub(cells);
        if t.filled + need > MAX_AUTOCOMPLETED_CELLS {
            return false;
        }
        t.filled += need;
        true
    }

    /// Whether the current line ends table `table` instead of being a row:
    /// with all leading whitespace removed it starts another block (as in
    /// pulldown-cmark), has no cells, or would exceed the empty-cell limit.
    fn ends_table(&mut self, table: usize) -> bool {
        let rest = self.line[self.offset.min(self.line.len())..].trim_start_matches([' ', '\t']);
        let b = rest.as_bytes();
        let first = b.first().copied();
        let starts_block = match first {
            Some(b'*' | b'_' | b'-') if is_thematic_break(rest) => true,
            Some(b'#') => {
                let hashes = b.iter().take_while(|&&c| c == b'#').count();
                hashes <= 6 && matches!(b.get(hashes), None | Some(b' ' | b'\t'))
            }
            Some(c @ (b'`' | b'~')) => {
                let len = b.iter().take_while(|&&x| x == c).count();
                len >= 3 && !(c == b'`' && rest[len..].contains('`'))
            }
            Some(b'>') => true,
            Some(b'<') => scan::html_block_start(rest, true).is_some(),
            Some(b'[') => scan::scan_footnote_marker(rest).is_some(),
            Some(b':') => self.is_directive_opener(rest),
            _ => false,
        } || is_list_marker(rest);
        if starts_block || row_cells(rest, usize::MAX).is_empty() {
            return true;
        }
        let start = self.line_start + self.line.len() - rest.len();
        let line = Line {
            synthetic: 0,
            indent: 0,
            start,
            end: self.line_start + self.line.len(),
            prefix: start,
        };
        !self.count_filled_cells(table, line)
    }

    fn is_directive_opener(&self, rest: &str) -> bool {
        let colons = rest.bytes().take_while(|&c| c == b':').count();
        let info = rest[colons..].trim();
        colons >= 3
            && !info.is_empty()
            && !info.starts_with('/')
            && !self.disabled.contains(&self.line_no)
            && !parse_directive_info(info).0.is_empty()
    }

    /// [`is_thematic_break`] for `rest`, a suffix of the current line,
    /// reusing what earlier checks on this line found.
    fn thematic_break_here(&mut self, rest: &str) -> bool {
        let c = rest.as_bytes()[0];
        let at = self.line.len() - rest.len();
        if let Some((ch, q)) = self.no_break_from
            && ch == c
            && at <= q
        {
            return false;
        }
        let bad = rest.bytes().position(|b| b != c && b != b' ' && b != b'\t');
        match bad {
            Some(i) => {
                self.no_break_from = Some((c, at + i));
                false
            }
            None => is_thematic_break(rest),
        }
    }

    /// A `:::` line that neither opened nor closed a directive: a closer with
    /// nothing to close at its level (`directive.stray_close`) or an opener
    /// with an invalid name (`directive.invalid_name`). The line stays text.
    fn directive_line_diagnostics(&mut self, rest: &str) {
        let colons = rest.bytes().take_while(|&c| c == b':').count();
        if colons < 3 || self.directive_close_reported {
            return;
        }
        let after = rest[colons..].trim();
        let range = Some([self.line_start + self.next_nonspace, self.line_end_with_eol]);
        let closer =
            after.is_empty() || after.strip_prefix('/').is_some_and(is_valid_extension_name);
        if closer {
            self.diagnostics.push(Diagnostic::warning(
                "directive.stray_close",
                format!(
                    "`{}` closes no open directive at this level; kept as text",
                    rest.trim_end()
                ),
                range,
            ));
        } else if !after.starts_with('/') && parse_directive_info(after).0.is_empty() {
            self.diagnostics.push(Diagnostic::warning(
                "directive.invalid_name",
                "directive name must start with a letter or `_` and use letters, digits, `-`, `_`; kept as text",
                range,
            ));
        }
    }

    /// Opens a directive if `rest` is a `:::name` opener (parsing-spec 4.4):
    /// a container, or a leaf for a raw directive.
    fn try_directive_open(&mut self, rest: &str) -> Start {
        let colons = rest.bytes().take_while(|&c| c == b':').count();
        if colons < 3 {
            return Start::None;
        }
        let info = rest[colons..].trim();
        if info.is_empty() || info.starts_with('/') || self.disabled.contains(&self.line_no) {
            return Start::None;
        }
        let (name, attrs) = parse_directive_info(info);
        if name.is_empty() {
            return Start::None;
        }
        let open_end = self.line_start + self.line.len();
        if is_raw_directive(&name, attrs.attrs.get("raw")) {
            self.close_unmatched_blocks();
            let fence = Fence {
                ch: b':',
                len: colons,
                offset: self.indent,
                info: info.to_string(),
                raw_info: info.to_string(),
                open_end,
                closed: false,
            };
            self.add_child(Kind::CodeBlock(Some(fence)), self.next_nonspace);
            self.advance_next_nonspace();
            self.offset = self.line.len();
            return Start::Leaf;
        }
        if self.open_directives >= MAX_DIRECTIVE_DEPTH {
            self.depth_rejected.push(self.line_no);
            self.diagnostics.push(Diagnostic::warning(
                "directive.max_depth",
                format!(
                    "directive nesting depth exceeded limit ({MAX_DIRECTIVE_DEPTH}); treating `:::{name}` as literal text"
                ),
                Some([self.line_start + self.next_nonspace, open_end]),
            ));
            return Start::None;
        }
        self.close_unmatched_blocks();
        let at = self.next_nonspace;
        self.add_child(
            Kind::Directive(DirectiveData {
                name,
                info: info.to_string(),
                colons,
                open_end,
                closed: false,
            }),
            at,
        );
        self.open_directives += 1;
        attr_key_diagnostics(
            info_attr_part(info),
            [self.line_start + at, open_end],
            &mut self.diagnostics,
        );
        self.offset = self.line.len();
        Start::Container
    }

    /// Closes directive `id` if the rest of the line (after the matched
    /// containers) is `:::` or `:::/name` for it. Returns whether it did.
    fn try_directive_close(&mut self, id: usize) -> bool {
        if !matches!(self.nodes[id].kind, Kind::Directive(_)) {
            return false;
        }
        self.find_next_nonspace();
        if self.indented {
            return false;
        }
        let rest = self.rest_from_nonspace();
        let colons = rest.bytes().take_while(|&c| c == b':').count();
        if colons < 3 {
            return false;
        }
        let after = rest[colons..].trim();
        let (closes, mismatch_msg) = {
            let Kind::Directive(d) = &self.nodes[id].kind else {
                return false;
            };
            if after.is_empty() {
                (colons >= d.colons, None)
            } else if let Some(name) = after.strip_prefix('/') {
                let mismatch = if is_valid_extension_name(name) && name != d.name {
                    Some(format!(
                        "closing directive `:::/{name}` does not match open `:::{}`",
                        d.name
                    ))
                } else {
                    None
                };
                (name == d.name && colons >= d.colons, mismatch)
            } else {
                (false, None)
            }
        };
        if let Some(msg) = mismatch_msg {
            self.directive_close_reported = true;
            let at = self.line_start + self.next_nonspace;
            self.diagnostics.push(Diagnostic::warning(
                "directive.mismatched_close",
                msg,
                Some([at, self.line_end_with_eol]),
            ));
        }
        if !closes {
            return false;
        }
        while self.tip != id {
            self.finalize(self.tip);
        }
        if let Kind::Directive(d) = &mut self.nodes[id].kind {
            d.closed = true;
        }
        self.extend_to_line(id);
        self.finalize(id);
        true
    }

    // ── Main loop ───────────────────────────────────────────────────────

    fn incorporate_line(
        &mut self,
        line_start: usize,
        text_len: usize,
        eol_len: usize,
        line_no: usize,
    ) {
        self.line_start = line_start;
        self.line = &self.src[line_start..line_start + text_len];
        self.line_end_with_eol = line_start + text_len + eol_len;
        self.line_no = line_no;
        self.offset = 0;
        self.column = 0;
        self.blank = false;
        self.line_blank = self.line.bytes().all(|c| c == b' ' || c == b'\t');
        self.no_break_from = None;
        self.partially_consumed_tab = false;
        self.text_prefix = None;
        self.task_line = false;
        self.directive_close_reported = false;
        self.old_tip = self.tip;

        // 1. Continue open containers.
        let mut container = BlockTree::ROOT;
        // Innermost matched directive, with the cursor at its level.
        let mut directive = None;
        while let Some(&last) = self.nodes[container].children.last() {
            if !self.nodes[last].open {
                break;
            }
            container = last;
            self.find_next_nonspace();
            match self.continue_block(container) {
                Continue::Matched => {
                    if matches!(self.nodes[container].kind, Kind::Directive(_)) {
                        directive = Some((container, self.cursor()));
                    }
                }
                Continue::Failed => {
                    container = self.nodes[container].parent;
                    break;
                }
                Continue::Consumed => {
                    self.last_matched = container;
                    return;
                }
            }
        }
        self.all_closed = container == self.old_tip;
        self.last_matched = container;

        // 1b. A directive close line, unless a code or HTML block inside the
        // directive takes it. Like a closing code fence, it must be at the
        // directive's own level (after the same container prefixes).
        let verbatim = matches!(
            self.nodes[container].kind,
            Kind::CodeBlock(_) | Kind::HtmlBlock(_)
        );
        if let Some((d, at)) = directive
            && !verbatim
        {
            let here = self.cursor();
            self.set_cursor(at);
            if self.try_directive_close(d) {
                self.old_tip = self.tip;
                self.last_matched = self.tip;
                self.all_closed = true;
                return;
            }
            self.set_cursor(here);
        }

        // A table row that starts another block ends the table first.
        if matches!(self.nodes[container].kind, Kind::Table(_)) && self.ends_table(container) {
            self.finalize(container);
            container = self.tip;
            self.old_tip = self.tip;
            self.last_matched = container;
        }

        // 2. New block starts.
        let mut matched_leaf = !matches!(self.nodes[container].kind, Kind::Paragraph)
            && self.nodes[container].kind.accepts_lines();
        while !matched_leaf {
            self.find_next_nonspace();
            let first = self.peek(self.next_nonspace);
            let maybe_special = matches!(
                first,
                Some(
                    b'#' | b'`'
                        | b'~'
                        | b'*'
                        | b'+'
                        | b'_'
                        | b'='
                        | b'<'
                        | b'>'
                        | b'-'
                        | b':'
                        | b'['
                        | b'|'
                )
            ) || first.is_some_and(|c| c.is_ascii_digit());
            if !self.indented && !maybe_special {
                self.text_prefix =
                    Some(self.line_start + self.offset + usize::from(self.partially_consumed_tab));
                self.advance_next_nonspace();
                break;
            }
            match self.try_starts(container) {
                Start::Container => {
                    container = self.tip;
                    if self.task_line {
                        self.find_next_nonspace();
                        self.advance_next_nonspace();
                        break;
                    }
                }
                Start::Leaf => {
                    container = self.tip;
                    matched_leaf = true;
                }
                Start::None => {
                    self.text_prefix = Some(
                        self.line_start + self.offset + usize::from(self.partially_consumed_tab),
                    );
                    self.advance_next_nonspace();
                    break;
                }
            }
        }

        // 3. The rest of the line is text.
        let lazy =
            !self.all_closed && !self.blank && matches!(self.nodes[self.tip].kind, Kind::Paragraph);
        if lazy {
            self.add_line();
            self.extend_to_line(self.tip);
            return;
        }
        self.close_unmatched_blocks();
        let (is_para, accepts_lines, opened_fence_here, delimiter_row, html_type) = {
            let block = &self.nodes[container];
            let kind = &block.kind;
            (
                matches!(kind, Kind::Paragraph),
                kind.accepts_lines(),
                matches!(kind, Kind::CodeBlock(Some(_))) && block.start_line == line_no,
                matches!(kind, Kind::Table(t) if t.delimiter_line == line_no),
                match kind {
                    Kind::HtmlBlock(t) => Some(*t),
                    _ => None,
                },
            )
        };
        if is_para && self.blank {
            // The empty paragraph after an alert tag (nothing to add).
        } else if accepts_lines {
            // The opening fence line is not content.
            if !opened_fence_here && !delimiter_row {
                self.add_line();
            }
            if let Some(t) = html_type
                && (1..=5).contains(&t)
                && scan::html_block_ends(t, &self.line[self.offset.min(self.line.len())..])
            {
                if !self.line_blank {
                    self.extend_to_line(container);
                }
                let parent = self.nodes[container].parent;
                self.finalize(container);
                self.tip = parent;
                return;
            }
        } else if self.offset < self.line.len() && !self.blank {
            let at = self.next_nonspace;
            self.add_child(Kind::Paragraph, at);
            self.text_prefix =
                Some(self.line_start + self.offset + usize::from(self.partially_consumed_tab));
            self.advance_next_nonspace();
            self.add_line();
        }
        if !self.line_blank {
            self.extend_to_line(self.tip);
        } else if matches!(self.nodes[self.tip].kind, Kind::CodeBlock(Some(_))) {
            // Blank lines inside fenced code do not separate list items or
            // item children (reference algorithm), so they extend the line
            // span used for tightness, but not the byte range.
            self.extend_line_span(self.tip);
        }
    }

    /// An empty item (or definition) ends at a blank line. If that line holds
    /// container markers (`> `), the enclosing list is extended over it, so
    /// the item is too (its range must not end before the list's).
    fn extend_empty_item(&mut self, id: usize) {
        if !self.line_blank {
            let n = &mut self.nodes[id];
            n.end = n.end.max(self.line_end_with_eol);
        }
    }

    /// Like [`Self::extend_to_line`], for `end_line` only.
    fn extend_line_span(&mut self, mut id: usize) {
        loop {
            let n = &mut self.nodes[id];
            n.end_line = n.end_line.max(self.line_no);
            if id == BlockTree::ROOT {
                break;
            }
            id = n.parent;
        }
    }
}

/// Column alignments of a table delimiter row such as `|:--|:-:|--:|`, or
/// `None` (pulldown-cmark's `scan_table_head`: only `|`, `:`, `-` and
/// spaces, at least one `|` and one `-`, no empty column).
pub(crate) fn scan_table_head(rest: &str) -> Option<Vec<&'static str>> {
    let mut b = rest.as_bytes();
    let mut found_pipe = false;
    if b.first() == Some(&b'|') {
        found_pipe = true;
        b = &b[1..];
    }
    let mut cols = Vec::new();
    let mut align = "none";
    let mut start_col = true;
    let mut found_hyphen = false;
    let mut hyphen_in_col = false;
    for &c in b {
        match c {
            b' ' => {}
            b':' => {
                align = match (start_col, align) {
                    (true, "none") => "left",
                    (false, "left") => "center",
                    (false, "none") => "right",
                    (_, a) => a,
                };
                start_col = false;
            }
            b'-' => {
                start_col = false;
                found_hyphen = true;
                hyphen_in_col = true;
            }
            b'|' => {
                if !hyphen_in_col {
                    return None;
                }
                start_col = true;
                found_pipe = true;
                cols.push(align);
                align = "none";
                hyphen_in_col = false;
            }
            _ => return None,
        }
    }
    if !start_col {
        cols.push(align);
    }
    (found_pipe && found_hyphen).then_some(cols)
}

/// A `|` that is not preceded by a backslash (cell boundary).
fn is_cell_pipe(b: &[u8], i: usize) -> bool {
    b[i] == b'|' && (i == 0 || b[i - 1] != b'\\')
}

/// Number of header columns: unescaped pipes, less a leading one, plus one
/// unless the last pipe ends the line (pulldown-cmark's `count_header_cols`).
fn header_columns(text: &str) -> Option<usize> {
    let b = text.as_bytes();
    let pipes: Vec<usize> = (0..b.len()).filter(|&i| is_cell_pipe(b, i)).collect();
    let last = *pipes.last()?;
    let lead = text.len() - text.trim_start_matches([' ', '\t']).len();
    let mut n = pipes.len();
    if b.get(lead) == Some(&b'|') {
        n -= 1;
    }
    if !text[last + 1..].bytes().all(|c| c == b' ' || c == b'\t') {
        n += 1;
    }
    Some(n)
}

/// Cell spans (relative to `text`) of a table row, at most `max` cells. A
/// cell starts after its `|` (including leading whitespace) and ends at the
/// next unescaped `|` or the end of the line.
pub(crate) fn row_cells(text: &str, max: usize) -> Vec<(usize, usize)> {
    let b = text.as_bytes();
    let mut i = text.len() - text.trim_start_matches([' ', '\t']).len();
    let mut cells = Vec::new();
    loop {
        if b.get(i) == Some(&b'|') {
            i += 1;
        }
        let start = i;
        while matches!(b.get(i), Some(b' ' | b'\t')) {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        while i < b.len() && !is_cell_pipe(b, i) {
            i += 1;
        }
        if cells.len() < max {
            cells.push((start, i));
        }
    }
    cells
}

/// A list marker (any bullet, or ordered with any start) followed by a
/// space, a tab or the end of the line.
fn is_list_marker(rest: &str) -> bool {
    let b = rest.as_bytes();
    let len = match b.first() {
        Some(b'-' | b'+' | b'*') => 1,
        Some(c) if c.is_ascii_digit() => {
            let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
            if digits > 9 || !matches!(b.get(digits), Some(b'.' | b')')) {
                return false;
            }
            digits + 1
        }
        _ => return false,
    };
    matches!(b.get(len), None | Some(b' ' | b'\t'))
}

/// The GFM alert kind if `rest` is `[!NOTE]` (case-insensitive, also `TIP`,
/// `IMPORTANT`, `WARNING`, `CAUTION`) followed only by spaces or tabs.
fn alert_tag(rest: &str) -> Option<&'static str> {
    let inner = rest.strip_prefix("[!")?;
    let close = inner.find(']')?;
    if !inner[close + 1..].bytes().all(|c| c == b' ' || c == b'\t') {
        return None;
    }
    ["note", "tip", "important", "warning", "caution"]
        .into_iter()
        .find(|k| inner[..close].eq_ignore_ascii_case(k))
}

fn strip_atx_closing(raw: &str) -> &str {
    let t = raw.trim_end_matches([' ', '\t']);
    let without_hashes = t.trim_end_matches('#');
    if without_hashes.len() == t.len() {
        return t;
    }
    if without_hashes.is_empty() {
        return "";
    }
    if without_hashes.ends_with([' ', '\t']) {
        return without_hashes.trim_end_matches([' ', '\t']);
    }
    t
}

fn is_setext_underline(rest: &str) -> bool {
    let b = rest.as_bytes();
    let ch = b[0];
    let run = b.iter().take_while(|&&c| c == ch).count();
    b[run..].iter().all(|&c| c == b' ' || c == b'\t')
}

fn is_thematic_break(rest: &str) -> bool {
    let b = rest.as_bytes();
    let ch = b[0];
    let mut count = 0;
    for &c in b {
        if c == ch {
            count += 1;
        } else if c != b' ' && c != b'\t' {
            return false;
        }
    }
    count >= 3
}
