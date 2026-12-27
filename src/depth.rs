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

//! Global AST nesting cap.
//!
//! The AST is a recursive `serde_json::Value`, and dropping, serializing or
//! walking it recurses once per level. Unbounded nesting (`> > > …`,
//! `*a **a *a …`, nested lists or widgets) would therefore overflow the stack
//! on small inputs, and `serde_json::from_str` refuses JSON nested deeper than
//! 128 levels. `enforce_max_depth` keeps every node at most
//! [`MAX_NESTING_DEPTH`](crate::depth::MAX_NESTING_DEPTH) + 3 levels deep: the
//! children of a node at the limit are
//! replaced by their plain text (wrapped in a paragraph where the schema needs
//! a block), and a `nesting.max_depth` warning is reported.
//!
//! The pass recurses only down to the limit; flattening and freeing the cut-off
//! subtrees use an explicit stack, so arbitrarily deep input is safe.

use serde_json::{Value, json};

use crate::diagnostics::Diagnostic;

/// Maximum node depth (top-level blocks are depth 1). Serialized as a
/// `SiteAsset`, this keeps JSON nesting near 100, below serde_json's 128 limit.
pub const MAX_NESTING_DEPTH: usize = 48;

const CHILD_ARRAYS: [&str; 3] = ["children", "items", "headers"];

/// Node types whose `children` are inline nodes.
const INLINE_PARENTS: &[&str] = &[
    "paragraph",
    "heading",
    "em",
    "strong",
    "del",
    "sup",
    "sub",
    "link",
    "image",
    "widget",
    "_cell",
    "_def_title",
];

/// Leaf blocks after which a line break is inserted when collecting text.
const BLOCK_LEAVES: &[&str] = &[
    "paragraph",
    "heading",
    "fenced",
    "html_block",
    "math_block",
    "hr",
];

/// Caps the nesting depth of `ast` in place.
pub(crate) fn enforce_max_depth(ast: &mut [Value], diagnostics: &mut Vec<Diagnostic>) {
    for node in ast {
        visit(node, 1, diagnostics);
    }
}

fn visit(node: &mut Value, depth: usize, diagnostics: &mut Vec<Diagnostic>) {
    if depth >= MAX_NESTING_DEPTH {
        flatten_below(node, diagnostics);
        return;
    }
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    for key in CHILD_ARRAYS {
        if let Some(Value::Array(children)) = obj.get_mut(key) {
            for child in children {
                visit(child, depth + 1, diagnostics);
            }
        }
    }
    if let Some(Value::Array(rows)) = obj.get_mut("rows") {
        for row in rows {
            if let Value::Array(cells) = row {
                for cell in cells {
                    visit(cell, depth + 1, diagnostics);
                }
            }
        }
    }
}

fn has_structure(v: &Value) -> bool {
    v.as_object().is_some_and(|o| {
        CHILD_ARRAYS
            .iter()
            .chain(std::iter::once(&"rows"))
            .any(|k| {
                o.get(*k)
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
            })
    })
}

fn t_of(v: &Value) -> &str {
    v.get("t").and_then(Value::as_str).unwrap_or("")
}

fn range_of(v: &Value) -> Option<[u64; 2]> {
    let r = v.get("range")?.as_array()?;
    Some([r.first()?.as_u64()?, r.get(1)?.as_u64()?])
}

/// Replaces everything below `node` with plain text, if anything below its
/// direct children has further structure.
fn flatten_below(node: &mut Value, diagnostics: &mut Vec<Diagnostic>) {
    let t = t_of(node).to_string();
    let node_range = range_of(node);
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    let mut changed = false;

    if let Some(Value::Array(children)) = obj.get_mut("children")
        && children.iter().any(has_structure)
    {
        let old = std::mem::take(children);
        *children = flattened(old, INLINE_PARENTS.contains(&t.as_str()));
        changed = true;
    }

    // Lists / definition lists: keep the items, flatten what is inside them.
    if let Some(Value::Array(items)) = obj.get_mut("items") {
        for item in items {
            let inline = t_of(item) == "_def_title";
            if let Some(Value::Array(children)) = item.get_mut("children")
                && children.iter().any(has_structure)
            {
                let old = std::mem::take(children);
                *children = flattened(old, inline);
                changed = true;
            }
        }
    }

    // Tables: flatten each cell's inline content.
    let mut cells: Vec<&mut Value> = Vec::new();
    for (key, val) in obj.iter_mut() {
        match (key.as_str(), val) {
            ("headers", Value::Array(headers)) => cells.extend(headers.iter_mut()),
            ("rows", Value::Array(rows)) => {
                for row in rows.iter_mut() {
                    if let Value::Array(r) = row {
                        cells.extend(r.iter_mut());
                    }
                }
            }
            _ => {}
        }
    }
    for cell in cells {
        if let Some(Value::Array(children)) = cell.get_mut("children")
            && children.iter().any(has_structure)
        {
            let old = std::mem::take(children);
            *children = flattened(old, true);
            changed = true;
        }
    }

    if changed {
        diagnostics.push(Diagnostic::warning(
            "nesting.max_depth",
            format!(
                "content nested deeper than {MAX_NESTING_DEPTH} levels was flattened to plain text"
            ),
            node_range.map(|[a, b]| [a as usize, b as usize]),
        ));
    }
}

/// Converts `nodes` into a single text node (`inline`) or a paragraph holding
/// one text node (block context). Consumes and frees `nodes` without recursion.
fn flattened(nodes: Vec<Value>, inline: bool) -> Vec<Value> {
    let start = nodes.iter().filter_map(range_of).map(|r| r[0]).min();
    let end = nodes.iter().filter_map(range_of).map(|r| r[1]).max();
    let text = take_plain_text(nodes);
    if text.is_empty() {
        return Vec::new();
    }
    let range = match (start, end) {
        (Some(a), Some(b)) => json!([a, b]),
        _ => json!([0, 0]),
    };
    let text_node = json!({"t": "text", "text": text, "range": range.clone()});
    if inline {
        vec![text_node]
    } else {
        vec![json!({"t": "paragraph", "range": range, "children": [text_node]})]
    }
}

enum Step {
    Node(Value),
    BlockEnd,
}

/// Collects the plain text of `nodes` in document order and frees them
/// iteratively (children are detached before their parent is dropped).
fn take_plain_text(nodes: Vec<Value>) -> String {
    let mut out = String::new();
    let mut stack: Vec<Step> = nodes.into_iter().rev().map(Step::Node).collect();
    while let Some(step) = stack.pop() {
        let node = match step {
            Step::BlockEnd => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                continue;
            }
            Step::Node(n) => n,
        };
        match node {
            Value::Array(items) => {
                stack.extend(items.into_iter().rev().map(Step::Node));
            }
            Value::Object(mut obj) => {
                let t = obj
                    .get("t")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                match t.as_str() {
                    "text" | "code_span" => push_field(&mut out, &obj, "text"),
                    "math_inline" | "math_block" => push_field(&mut out, &obj, "src"),
                    "raw_html" | "html_block" => push_field(&mut out, &obj, "html"),
                    "fenced" => push_field(&mut out, &obj, "raw"),
                    "hard_break" => out.push('\n'),
                    _ => {}
                }
                if BLOCK_LEAVES.contains(&t.as_str()) {
                    stack.push(Step::BlockEnd);
                }
                let mut detached: Vec<Value> = Vec::new();
                for key in CHILD_ARRAYS.iter().chain(std::iter::once(&"rows")) {
                    if let Some(Value::Array(children)) = obj.remove(*key) {
                        detached.extend(children);
                    }
                }
                stack.extend(detached.into_iter().rev().map(Step::Node));
                // `obj` is now shallow and drops without deep recursion.
            }
            _ => {}
        }
    }
    let trimmed = out.trim_end_matches('\n').len();
    out.truncate(trimmed);
    out
}

fn push_field(out: &mut String, obj: &serde_json::Map<String, Value>, key: &str) {
    if let Some(s) = obj.get(key).and_then(Value::as_str) {
        out.push_str(s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn depth(v: &Value) -> usize {
        // Test-only; inputs here are already capped.
        let mut best = 0;
        if let Some(o) = v.as_object() {
            for k in CHILD_ARRAYS {
                if let Some(a) = o.get(k).and_then(Value::as_array) {
                    for c in a {
                        best = best.max(depth(c));
                    }
                }
            }
            if let Some(rows) = o.get("rows").and_then(Value::as_array) {
                for r in rows.iter().filter_map(Value::as_array) {
                    for c in r {
                        best = best.max(depth(c));
                    }
                }
            }
            return best + 1;
        }
        0
    }

    /// Wraps `leaf` in `levels` nodes of type `t`. Built by hand: `json!` would
    /// copy the embedded value by recursive serialization and overflow.
    fn nest(t: &str, levels: usize, leaf: Value) -> Value {
        let mut v = leaf;
        for i in 0..levels {
            let mut m = serde_json::Map::new();
            m.insert("t".into(), Value::String(t.into()));
            // Outer nodes get wider ranges than the ones they wrap.
            m.insert("range".into(), json!([levels - 1 - i, levels + 1 + i]));
            m.insert("children".into(), Value::Array(vec![v]));
            v = Value::Object(m);
        }
        v
    }

    #[test]
    fn shallow_trees_are_untouched() {
        let mut ast = vec![nest(
            "blockquote",
            5,
            json!({"t":"paragraph","range":[10,11],"children":[{"t":"text","text":"x","range":[10,11]}]}),
        )];
        let before = ast.clone();
        let mut diags = Vec::new();
        enforce_max_depth(&mut ast, &mut diags);
        assert_eq!(ast, before);
        assert!(diags.is_empty());
    }

    #[test]
    fn deep_inline_nesting_becomes_text_and_keeps_content() {
        let leaf = json!({"t":"text","text":"core","range":[500,504]});
        let em = nest("em", 10_000, leaf);
        let mut ast = vec![nest("paragraph", 1, em)];
        let mut diags = Vec::new();
        enforce_max_depth(&mut ast, &mut diags);
        assert!(depth(&ast[0]) <= MAX_NESTING_DEPTH + 1);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].code, "nesting.max_depth");
        assert!(serde_json::to_string(&ast).unwrap().contains("core"));
    }

    #[test]
    fn deep_block_nesting_becomes_paragraph() {
        let leaf = json!({"t":"paragraph","range":[500,504],"children":[{"t":"text","text":"deep","range":[500,504]}]});
        let mut ast = vec![nest("blockquote", 10_000, leaf)];
        let mut diags = Vec::new();
        enforce_max_depth(&mut ast, &mut diags);
        assert!(depth(&ast[0]) <= MAX_NESTING_DEPTH + 2);
        // The node at the limit is a blockquote, so its new child is a paragraph.
        let mut cur = &ast[0];
        for _ in 1..MAX_NESTING_DEPTH {
            cur = &cur["children"][0];
        }
        assert_eq!(cur["t"], "blockquote");
        assert_eq!(cur["children"][0]["t"], "paragraph");
        assert_eq!(cur["children"][0]["children"][0]["text"], "deep");
    }

    #[test]
    fn plain_text_separates_blocks_and_skips_empty() {
        let nodes = vec![
            json!({"t":"paragraph","children":[{"t":"text","text":"a"},{"t":"hard_break"},{"t":"code_span","text":"b"}]}),
            json!({"t":"fenced","raw":"c"}),
            json!({"t":"hr"}),
            json!({"t":"list","items":[{"t":"list_item","children":[{"t":"math_inline","src":"d"}]}]}),
            json!({"t":"table","headers":[{"t":"_cell","children":[{"t":"raw_html","html":"<e>"}]}],"rows":[[{"t":"_cell","children":[{"t":"text","text":"f"}]}]]}),
        ];
        assert_eq!(take_plain_text(nodes), "a\nb\nc\nd<e>f");
        assert!(flattened(vec![json!({"t":"hr"})], true).is_empty());
    }

    #[test]
    fn lists_tables_and_def_lists_at_the_limit_keep_their_shape() {
        let deep = nest("em", 100, json!({"t":"text","text":"z","range":[1,2]}));
        let list = json!({"t":"list","ordered":false,"range":[0,9],"items":[
            {"t":"list_item","range":[0,9],"children":[{"t":"paragraph","range":[0,9],"children":[deep.clone()]}]}
        ]});
        let table = json!({"t":"table","align":["none"],"range":[0,9],
            "headers":[{"t":"_cell","range":[0,9],"children":[deep.clone()]}],
            "rows":[[{"t":"_cell","range":[0,9],"children":[deep.clone()]}]]});
        let dl = json!({"t":"definition_list","range":[0,9],"items":[
            {"t":"_def_title","range":[0,9],"children":[deep.clone()]},
            {"t":"_def_body","range":[0,9],"children":[{"t":"paragraph","range":[0,9],"children":[deep]}]}
        ]});
        for node in [list, table, dl] {
            let mut ast = vec![nest("blockquote", MAX_NESTING_DEPTH - 1, node)];
            let mut diags = Vec::new();
            enforce_max_depth(&mut ast, &mut diags);
            // list -> item -> paragraph -> text below the limit node.
            assert!(
                depth(&ast[0]) <= MAX_NESTING_DEPTH + 3,
                "{}",
                depth(&ast[0])
            );
            assert!(!diags.is_empty());
            let json = serde_json::to_string(&ast).unwrap();
            assert!(json.contains("\"z\""), "{json}");
            let back: Vec<Value> =
                serde_json::from_str(&json).expect("round-trips under serde limit");
            assert_eq!(back, ast);
        }
    }
}
