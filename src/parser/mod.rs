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

//! Native MarkPlus parser behind every `parse_*` function.
//!
//! - `block`: CommonMark blocks plus directives, alerts, footnote
//!   definitions, tables, definition lists, fence attributes, task markers.
//! - `inline`: CommonMark/GFM inlines, MarkPlus widgets and `{…}`
//!   attributes on links, images and headings, `$…$` / `$$…$$` math,
//!   footnote references, `[[wikilinks]]`, GFM extended autolinks.
//! - `ast`: iterative AST v2.0 builder (no call-stack recursion).
//! - `attrs`, `frontmatter`: unified `{ #id .class k=v }` / info-string
//!   parsers and the zero-copy BOM / frontmatter split.
//!
//! Normative grammar, resource limits, and intentional deviations from
//! CommonMark and `pulldown-cmark` are specified in `docs/parsing-spec.md`.

mod ast;
pub(crate) mod attrs;
pub(crate) use attrs::is_raw_directive;
pub(crate) use scan::decode_entity;
pub(crate) mod block;
pub(crate) mod entities;
pub(crate) mod frontmatter;
pub(crate) mod inline;
pub(crate) mod punct;
pub(crate) mod scan;

use crate::diagnostics::Diagnostic;
#[cfg(test)]
use block::{BlockTree, Kind};
use serde_json::Value;
#[cfg(test)]
use serde_json::{Map, json};

/// Block skeleton of `src`, in the AST's shape but without inline content:
/// `paragraph` / `heading` have no `children`; `fenced` has `name` and `raw`;
/// `html_block` has `html` (block parser unit tests).
#[cfg(test)]
fn block_skeleton(src: &str) -> Vec<Value> {
    let tree = block::parse_blocks(src);
    tree.children(BlockTree::ROOT)
        .map(|id| skeleton(&tree, src, id))
        .collect()
}

/// Which syntax diagnostics the parser emits (`docs/parsing-spec.md` §1.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ParseMode {
    /// Full CommonMark/GFM plus MarkPlus, including legacy forms
    /// (`[[wikilink]]`, `> [!NOTE]`, indented code, raw HTML).
    #[default]
    Compat,
    /// Produces the exact same AST, plus a `canonical.*` warning for each legacy form.
    Canonical,
}

/// Parse a frontmatter-stripped body.
pub(crate) fn parse_body(src: &str, mode: ParseMode) -> (Vec<Value>, Vec<Diagnostic>) {
    parse_body_inner(src, mode, true)
}

/// Parse without the inline syntax `pulldown-cmark` lacks (`[[wikilinks]]`,
/// GFM extended autolinks), for unit tests that compare with it.
#[cfg(test)]
pub(crate) fn parse_body_plain(src: &str) -> (Vec<Value>, Vec<Diagnostic>) {
    parse_body_inner(src, ParseMode::Compat, false)
}

fn parse_body_inner(src: &str, mode: ParseMode, extensions: bool) -> (Vec<Value>, Vec<Diagnostic>) {
    let tree = block::parse_blocks(src);
    let (mut ast, mut diagnostics) = ast::build(src, &tree, mode, extensions);
    crate::depth::enforce_max_depth(&mut ast, &mut diagnostics);
    (ast, diagnostics)
}

/// Parse a whole document: BOM and YAML frontmatter are split off first, and
/// every range refers to the body after them.
pub(crate) fn parse_document(
    raw: &str,
    mode: ParseMode,
) -> Result<crate::ParseOutput, crate::CompileError> {
    let (body, frontmatter, had_bom) = frontmatter::frontmatter_prepass(raw);
    let meta = crate::yaml::parse_yaml_frontmatter(frontmatter)?;
    let mut diagnostics = Vec::new();
    if had_bom {
        diagnostics.push(Diagnostic::warning(
            "frontmatter.bom_stripped",
            "stripped leading UTF-8 BOM (U+FEFF) from document",
            None,
        ));
    }
    let (ast, mut body_diagnostics) = parse_body(body, mode);
    diagnostics.append(&mut body_diagnostics);
    Ok(crate::ParseOutput {
        asset: crate::json::SiteAsset::new(meta, ast),
        diagnostics,
    })
}

#[cfg(test)]
fn skeleton(tree: &BlockTree, src: &str, id: usize) -> Value {
    let node = &tree.nodes[id];
    let mut m = Map::new();
    let range = json!([node.start, node.end]);
    let kids = |m: &mut Map<String, Value>, key: &str| {
        let v: Vec<Value> = tree.children(id).map(|c| skeleton(tree, src, c)).collect();
        m.insert(key.into(), Value::Array(v));
    };
    match &node.kind {
        Kind::Document => {
            m.insert("t".into(), json!("document"));
        }
        Kind::BlockQuote(alert) => {
            m.insert("t".into(), json!("blockquote"));
            if let Some(k) = alert {
                m.insert("kind".into(), json!(k));
            }
            kids(&mut m, "children");
        }
        Kind::List(data) => {
            m.insert("t".into(), json!("list"));
            m.insert("tight".into(), json!(data.tight));
            m.insert("ordered".into(), json!(data.ordered));
            if data.ordered {
                m.insert("start".into(), json!(data.start));
            }
            kids(&mut m, "items");
        }
        Kind::Item(_) => {
            m.insert("t".into(), json!("list_item"));
            kids(&mut m, "children");
        }
        Kind::Paragraph => {
            m.insert("t".into(), json!("paragraph"));
        }
        Kind::Heading { level, .. } => {
            m.insert("t".into(), json!("heading"));
            m.insert("level".into(), json!(level));
        }
        Kind::ThematicBreak => {
            m.insert("t".into(), json!("hr"));
        }
        Kind::CodeBlock(fence) => {
            m.insert("t".into(), json!("fenced"));
            let (name, attrs) = fence
                .as_ref()
                .map(|f| f.name_and_attrs())
                .unwrap_or_default();
            m.insert("name".into(), json!(name));
            attrs.apply_to_node(&mut m, false);
            let raw = tree.content(src, id);
            m.insert("raw".into(), json!(raw.trim_end()));
        }
        Kind::Directive(d) => {
            m.insert("t".into(), json!("directive"));
            m.insert("name".into(), json!(d.name));
            let (_, attrs) = attrs::parse_directive_info(&d.info);
            attrs.apply_to_node(&mut m, false);
            kids(&mut m, "children");
        }
        Kind::Table(t) => {
            m.insert("t".into(), json!("table"));
            m.insert("align".into(), json!(t.align));
            let cells = |l: &block::Line| {
                let text = &src[l.start..l.end];
                let mut v: Vec<Value> = block::row_cells(text, t.align.len())
                    .into_iter()
                    .map(|(a, b)| json!({"t": "_cell", "range": [l.start + a, l.start + b]}))
                    .collect();
                // Missing cells are empty, placed after the row's line ending.
                let eol = match src.as_bytes().get(l.end) {
                    Some(b'\r') if src[l.end..].starts_with("\r\n") => 2,
                    Some(b'\n' | b'\r') => 1,
                    _ => 0,
                };
                let at = l.end + eol;
                while v.len() < t.align.len() {
                    v.push(json!({"t": "_cell", "range": [at, at]}));
                }
                Value::Array(v)
            };
            let mut lines = node.lines.iter();
            let headers = lines.next().map(cells).unwrap_or(json!([]));
            m.insert("headers".into(), headers);
            m.insert("rows".into(), Value::Array(lines.map(cells).collect()));
        }
        Kind::DefList { tight } => {
            m.insert("t".into(), json!("definition_list"));
            m.insert("tight".into(), json!(tight));
            kids(&mut m, "items");
        }
        Kind::DefTitle => {
            m.insert("t".into(), json!("_def_title"));
        }
        Kind::DefBody { .. } => {
            m.insert("t".into(), json!("_def_body"));
            kids(&mut m, "children");
        }
        Kind::FootnoteDef(label) => {
            m.insert("t".into(), json!("footnote_def"));
            m.insert("label".into(), json!(label));
            kids(&mut m, "children");
        }
        Kind::HtmlBlock(_) => {
            m.insert("t".into(), json!("html_block"));
            let mut html = tree.content(src, id);
            // Keep the final line ending only if the source has one.
            let ends_with_eol = node
                .lines
                .last()
                .is_some_and(|l| matches!(src.as_bytes().get(l.end), Some(b'\n' | b'\r')));
            if ends_with_eol {
                html.push('\n');
            }
            m.insert("html".into(), json!(html));
        }
    }
    m.insert("range".into(), range);
    Value::Object(m)
}

#[cfg(test)]
mod inline_tests;
#[cfg(test)]
mod tests;
