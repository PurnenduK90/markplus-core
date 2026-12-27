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

//! AST `v2.0` from the native block tree and inline parser.
//!
//! The tree is walked with an explicit stack, so arbitrarily deep block
//! nesting (64,000 list items on one line) does not recurse; the depth cap
//! (`depth::enforce_max_depth`) is applied to the result afterwards, as for
//! the current parser.
//!
//! Shape conventions kept from the current AST: paragraphs directly inside
//! tight list items and tight definitions are unwrapped (their inline nodes
//! are the item's children); display math `$$…$$` in a paragraph splits it
//! into paragraphs around a `math_block` (and stays `math_inline`, with a
//! warning, in headings, terms, cells and inline containers).

use super::ParseMode;
use super::attrs::{attr_key_diagnostics, info_attr_part, is_raw_directive, parse_directive_info};
use super::block::{self, BlockTree, Kind, Line};
use super::inline::{self, BraceState, Ctx, LeafKind};
use super::scan::normalize_label;
use crate::diagnostics::Diagnostic;
use serde_json::{Map, Value, json};

/// Builds the AST of `src` from its block `tree`.
pub(crate) fn build(
    src: &str,
    tree: &BlockTree,
    mode: ParseMode,
    extensions: bool,
) -> (Vec<Value>, Vec<Diagnostic>) {
    let mut ctx = Ctx::new(src, &tree.refs);
    ctx.wikilinks = extensions;
    ctx.extended_autolinks = extensions;
    ctx.footnotes = tree
        .nodes
        .iter()
        .filter_map(|n| match &n.kind {
            Kind::FootnoteDef(l) => Some(normalize_label(l)),
            _ => None,
        })
        .collect();
    let mut b = Builder {
        src,
        tree,
        ctx,
        mode,
        canonical: Vec::new(),
    };
    let ast = b.walk();
    let mut diagnostics = tree.diagnostics.clone();
    diagnostics.append(&mut b.ctx.diagnostics);
    if mode == ParseMode::Canonical {
        canonical_inline_diagnostics(&ast, &mut b.canonical);
        diagnostics.append(&mut b.canonical);
    }
    diagnostics.sort_by_key(|d| d.range.map(|r| r[0]));
    (ast, diagnostics)
}

struct Builder<'s, 't> {
    src: &'s str,
    tree: &'t BlockTree,
    ctx: Ctx<'s>,
    mode: ParseMode,
    canonical: Vec<Diagnostic>,
}

struct Frame {
    id: usize,
    kids: Vec<usize>,
    i: usize,
    out: Vec<Value>,
}

impl Builder<'_, '_> {
    fn frame(&self, id: usize) -> Frame {
        Frame {
            id,
            kids: self.tree.children(id).collect(),
            i: 0,
            out: Vec::new(),
        }
    }

    fn walk(&mut self) -> Vec<Value> {
        let mut stack = vec![self.frame(BlockTree::ROOT)];
        loop {
            let top = stack.len() - 1;
            if stack[top].i == stack[top].kids.len() {
                let done = stack.pop().expect("frame");
                if stack.is_empty() {
                    return done.out;
                }
                let v = self.container(done.id, done.out);
                stack.last_mut().expect("parent").out.push(v);
                continue;
            }
            let parent = stack[top].id;
            let id = stack[top].kids[stack[top].i];
            stack[top].i += 1;
            let node = &self.tree.nodes[id];
            match &node.kind {
                Kind::BlockQuote(_)
                | Kind::List(_)
                | Kind::Item(_)
                | Kind::Directive(_)
                | Kind::FootnoteDef(_)
                | Kind::DefList { .. }
                | Kind::DefBody { .. } => {
                    let mut f = self.frame(id);
                    if let Kind::Item(d) = &node.kind
                        && let Some((checked, s, e)) = d.task
                        && !self.task_in_paragraph(id)
                    {
                        f.out
                            .push(json!({"t": "task_marker", "checked": checked, "range": [s, e]}));
                    }
                    if let Kind::BlockQuote(Some(_)) = node.kind {
                        self.legacy(
                            node.start,
                            node.end,
                            "canonical.alert",
                            "GFM alert `> [!KIND]`",
                        );
                    }
                    stack.push(f);
                }
                _ => {
                    let vals = self.leaf(id, parent);
                    stack[top].out.extend(vals);
                }
            }
        }
    }

    fn legacy(&mut self, start: usize, end: usize, code: &str, what: &str) {
        if self.mode == ParseMode::Canonical {
            self.canonical.push(Diagnostic::warning(
                code,
                format!(
                    "{what} is Compat syntax; see docs/parsing-spec.md §6 for the canonical form"
                ),
                Some([start, end]),
            ));
        }
    }

    /// The item's task marker is the first inline of its first paragraph
    /// (which starts on the marker line).
    fn task_in_paragraph(&self, item: usize) -> bool {
        let n = &self.tree.nodes[item];
        self.tree.children(item).next().is_some_and(|c| {
            let c = &self.tree.nodes[c];
            // A setext heading made from that paragraph keeps the marker.
            matches!(c.kind, Kind::Paragraph | Kind::Heading { setext: true, .. })
                && c.start_line == n.start_line
        })
    }

    /// The task marker of `parent` if leaf `id` is its first paragraph.
    fn task_for(&self, id: usize, parent: usize) -> Option<(bool, usize, usize)> {
        match &self.tree.nodes[parent].kind {
            Kind::Item(d)
                if self.task_in_paragraph(parent)
                    && self.tree.children(parent).next() == Some(id) =>
            {
                d.task
            }
            _ => None,
        }
    }

    fn tight_parent(&self, parent: usize) -> bool {
        let p = &self.tree.nodes[parent];
        match &p.kind {
            Kind::Item(d) => d.tight,
            Kind::DefBody { .. } => {
                matches!(
                    self.tree.nodes[p.parent].kind,
                    Kind::DefList { tight: true }
                )
            }
            _ => false,
        }
    }

    fn inlines(
        &mut self,
        lines: &[Line],
        kind: LeafKind,
        task: Option<(bool, usize, usize)>,
    ) -> inline::Parsed {
        let mut braces = BraceState::default();
        inline::parse_leaf(&mut self.ctx, lines, kind, task, None, &mut braces)
    }

    fn leaf(&mut self, id: usize, parent: usize) -> Vec<Value> {
        let tree = self.tree;
        let node = &tree.nodes[id];
        let range = json!([node.start, node.end]);
        match &node.kind {
            Kind::Paragraph => {
                let task = self.task_for(id, parent);
                let parsed = self.inlines(&node.lines, LeafKind::Paragraph, task);
                if self.tight_parent(parent) {
                    return parsed.nodes;
                }
                // A paragraph holding the task marker starts at the marker.
                let start = task.map_or(node.start, |(_, s, _)| s.min(node.start));
                split_paragraph(parsed.nodes, start, node.end)
            }
            Kind::Heading { level, setext } => {
                // The heading line without its line ending.
                let atx_end = (!setext).then(|| {
                    let b = self.src.as_bytes();
                    let mut e = node.end;
                    if e > node.start && b[e - 1] == b'\n' {
                        e -= 1;
                    }
                    if e > node.start && b[e - 1] == b'\r' {
                        e -= 1;
                    }
                    e
                });
                let mut braces = BraceState::default();
                let task = self.task_for(id, parent);
                let parsed = inline::parse_leaf(
                    &mut self.ctx,
                    &node.lines,
                    LeafKind::Heading,
                    task,
                    atx_end,
                    &mut braces,
                );
                let mut m = Map::new();
                m.insert("t".into(), json!("heading"));
                m.insert("level".into(), json!(level));
                parsed
                    .attrs
                    .unwrap_or_default()
                    .apply_to_node(&mut m, false);
                m.insert("children".into(), Value::Array(parsed.nodes));
                let start = task.map_or(node.start, |(_, s, _)| s.min(node.start));
                m.insert("range".into(), json!([start, node.end]));
                vec![Value::Object(m)]
            }
            Kind::DefTitle => {
                let parsed = self.inlines(&node.lines, LeafKind::Title, None);
                vec![node_value(
                    "_def_title",
                    [node.start, node.end],
                    vec![("children", Value::Array(parsed.nodes))],
                )]
            }
            Kind::ThematicBreak => vec![json!({"t": "hr", "range": range})],
            Kind::CodeBlock(fence) => {
                let mut m = Map::new();
                m.insert("t".into(), json!("fenced"));
                let (name, attrs) = fence
                    .as_ref()
                    .map(|f| f.name_and_attrs())
                    .unwrap_or_default();
                m.insert("name".into(), json!(name));
                attrs.apply_to_node(&mut m, false);
                let raw = tree.content(self.src, id);
                m.insert("raw".into(), json!(raw.trim_end()));
                let raw_directive =
                    is_raw_directive(&name, m.get("attrs").and_then(|a| a.get("raw")));
                m.insert("range".into(), range);
                match fence {
                    None => self.legacy(
                        node.start,
                        node.end,
                        "canonical.indented_code",
                        "Indented code",
                    ),
                    Some(f) => {
                        if raw_directive && !f.is_directive() {
                            self.legacy(
                                node.start,
                                node.end,
                                "canonical.plugin_fence",
                                &format!("A `{name}` code fence (use `:::{name}`)"),
                            );
                        }
                        let line_end = self.src[node.start..]
                            .find(['\n', '\r'])
                            .map_or(self.src.len(), |i| node.start + i);
                        attr_key_diagnostics(
                            info_attr_part(&f.raw_info),
                            [node.start, line_end],
                            &mut self.ctx.diagnostics,
                        );
                    }
                }
                vec![Value::Object(m)]
            }
            Kind::HtmlBlock(_) => {
                let mut html = tree.content(self.src, id);
                let ends_with_eol = node
                    .lines
                    .last()
                    .is_some_and(|l| matches!(self.src.as_bytes().get(l.end), Some(b'\n' | b'\r')));
                if ends_with_eol {
                    html.push('\n');
                }
                self.legacy(node.start, node.end, "canonical.raw_html", "Raw HTML");
                vec![json!({"t": "html_block", "range": range, "html": html})]
            }
            Kind::Table(t) => {
                let cols = t.align.len();
                let mut braces = BraceState::default();
                let mut rows = Vec::new();
                for l in &node.lines {
                    rows.push(self.table_row(l, cols, &mut braces));
                }
                let mut rows = rows.into_iter();
                let headers = rows.next().unwrap_or_default();
                vec![node_value(
                    "table",
                    [node.start, node.end],
                    vec![
                        ("align", json!(t.align)),
                        ("headers", Value::Array(headers)),
                        ("rows", Value::Array(rows.map(Value::Array).collect())),
                    ],
                )]
            }
            // Containers are handled by the walk.
            _ => Vec::new(),
        }
    }

    fn table_row(&mut self, l: &Line, cols: usize, braces: &mut BraceState) -> Vec<Value> {
        let src = self.src;
        let text = &src[l.start..l.end];
        let mut cells = Vec::new();
        for (a, b) in block::row_cells(text, cols) {
            let (cs, ce) = (l.start + a, l.start + b);
            let lead = src[cs..ce].len() - src[cs..ce].trim_start_matches([' ', '\t']).len();
            let line = Line {
                synthetic: 0,
                indent: 0,
                start: cs + lead,
                end: ce,
                prefix: cs + lead,
            };
            let parsed =
                inline::parse_leaf(&mut self.ctx, &[line], LeafKind::Cell, None, None, braces);
            cells.push(node_value(
                "_cell",
                [cs, ce],
                vec![("children", Value::Array(parsed.nodes))],
            ));
        }
        // Missing cells are empty, placed after the row's line ending.
        let b = src.as_bytes();
        let eol = match b.get(l.end) {
            Some(b'\r') if b.get(l.end + 1) == Some(&b'\n') => 2,
            Some(b'\n' | b'\r') => 1,
            _ => 0,
        };
        let at = l.end + eol;
        while cells.len() < cols {
            cells.push(json!({"t": "_cell", "range": [at, at], "children": []}));
        }
        cells
    }

    fn container(&mut self, id: usize, out: Vec<Value>) -> Value {
        let node = &self.tree.nodes[id];
        let mut m = Map::new();
        let (t, field) = match &node.kind {
            Kind::BlockQuote(kind) => {
                if let Some(k) = kind {
                    m.insert("kind".into(), json!(k));
                }
                ("blockquote", "children")
            }
            Kind::List(d) => {
                m.insert("ordered".into(), json!(d.ordered));
                if d.ordered {
                    m.insert("start".into(), json!(d.start));
                }
                ("list", "items")
            }
            Kind::Item(_) => ("list_item", "children"),
            Kind::Directive(d) => {
                m.insert("name".into(), json!(d.name));
                let (_, attrs) = parse_directive_info(&d.info);
                attrs.apply_to_node(&mut m, false);
                ("directive", "children")
            }
            Kind::FootnoteDef(label) => {
                m.insert("label".into(), json!(label));
                ("footnote_def", "children")
            }
            Kind::DefList { .. } => ("definition_list", "items"),
            Kind::DefBody { .. } => ("_def_body", "children"),
            _ => ("paragraph", "children"),
        };
        m.insert("t".into(), json!(t));
        m.insert("range".into(), json!([node.start, node.end]));
        m.insert(field.into(), Value::Array(out));
        Value::Object(m)
    }
}

/// `{"t": t, "range": range, …fields}`, with the field values moved in:
/// `json!` would copy nested children by recursive serialization, which
/// overflows the stack on deep input before the depth cap applies.
fn node_value(t: &str, range: [usize; 2], fields: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    m.insert("t".into(), Value::String(t.into()));
    m.insert("range".into(), json!(range));
    for (k, v) in fields {
        m.insert(k.into(), v);
    }
    Value::Object(m)
}

/// A paragraph's inline nodes, split into paragraphs around display math.
fn split_paragraph(nodes: Vec<Value>, start: usize, end: usize) -> Vec<Value> {
    let is_math = |v: &Value| v["t"] == "math_block";
    if !nodes.iter().any(is_math) {
        return vec![node_value(
            "paragraph",
            [start, end],
            vec![("children", Value::Array(nodes))],
        )];
    }
    let mut out = Vec::new();
    let mut run: Vec<Value> = Vec::new();
    let flush = |run: &mut Vec<Value>, out: &mut Vec<Value>| {
        if run.is_empty() {
            return;
        }
        let s = run[0]["range"][0].as_u64().unwrap_or(start as u64);
        let e = run[run.len() - 1]["range"][1]
            .as_u64()
            .unwrap_or(end as u64);
        let (s, e) = (s as usize, e as usize);
        out.push(node_value(
            "paragraph",
            [s, e],
            vec![("children", Value::Array(std::mem::take(run)))],
        ));
    };
    for v in nodes {
        if is_math(&v) {
            flush(&mut run, &mut out);
            out.push(v);
        } else {
            run.push(v);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// Canonical mode: inline raw HTML and wikilinks are Compat syntax.
fn canonical_inline_diagnostics(ast: &[Value], out: &mut Vec<Diagnostic>) {
    let mut stack: Vec<&Value> = ast.iter().rev().collect();
    while let Some(v) = stack.pop() {
        let range = v["range"]
            .as_array()
            .and_then(|r| Some([r.first()?.as_u64()? as usize, r.get(1)?.as_u64()? as usize]));
        if v["t"] == "raw_html" {
            out.push(Diagnostic::warning(
                "canonical.raw_html",
                "Raw HTML is Compat syntax; see docs/parsing-spec.md §6 for the canonical form",
                range,
            ));
        } else if (v["t"] == "link" || v["t"] == "image") && v["attrs"]["wikilink"] == true {
            out.push(Diagnostic::warning(
                "canonical.wikilink",
                "`[[wikilink]]` is Compat syntax; see docs/parsing-spec.md §6 for the canonical form",
                range,
            ));
        }
        for key in ["children", "items", "headers"] {
            if let Some(c) = v[key].as_array() {
                stack.extend(c.iter().rev());
            }
        }
        if let Some(rows) = v["rows"].as_array() {
            for r in rows.iter().rev() {
                if let Some(c) = r.as_array() {
                    stack.extend(c.iter().rev());
                }
            }
        }
    }
}
