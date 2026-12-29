//    Copyright [2026] [Purnendu Kumar]
//
//    Licensed under the Apache License, Version 2.0 (the "License");
//    you may not use this file except in compliance with the License.
//    You may obtain a copy of the License at
//
//        http://www.apache.org/licenses/LICENSE-2.0
//
//    Unless required by applicable law or agreed to in writing, software
//    distributed under the License is distributed on an "AS IS" BASIS,
//    WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
//    See the License for the specific language governing permissions and
//    limitations under the License.

//! Structure rules of the `v2.0` AST, checked by [`validate_ast`].
//!
//! Core's own output always follows them. The check is for programs that
//! change an AST between parsing and rendering, such as the expand plugins of
//! the `markplus` crate. WASM-safe.

use serde_json::Value;

use crate::depth::MAX_NESTING_DEPTH;
use crate::json::SiteAsset;

/// Maximum AST nesting depth accepted by [`validate_ast`]. A little over the parser's own limit,
/// so that a wrapper can be added around a document that is already at that limit.
const MAX_AST_DEPTH: usize = MAX_NESTING_DEPTH + 8;

/// Node types whose `v2.0` schema allows a generic `"data"` enrichment slot.
pub const DATA_NODE_TYPES: &[&str] = &["fenced", "directive", "widget"];

/// Node types permitted as top-level elements of `SiteAsset.ast` (`BlockNode` in `v2.0` schema).
const TOP_LEVEL_BLOCK_TYPES: &[&str] = &[
    "heading",
    "paragraph",
    "fenced",
    "directive",
    "blockquote",
    "list",
    "table",
    "definition_list",
    "hr",
    "html_block",
    "footnote_def",
    "math_block",
    "raw_html",
];

/// Every node `t` discriminant defined by `schema/markplus-ast.v2.0.schema.json`.
const KNOWN_NODE_TYPES: &[&str] = &[
    "_cell",
    "_def_title",
    "_def_body",
    "heading",
    "paragraph",
    "fenced",
    "blockquote",
    "list_item",
    "list",
    "table",
    "definition_list",
    "hr",
    "html_block",
    "footnote_def",
    "math_block",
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
    "directive",
];

/// Node fields that hold child nodes (`rows` is an array of arrays of `_cell` nodes).
const CHILD_FIELDS: &[&str] = &["children", "items", "headers", "rows"];

/// Check the structure of a [`SiteAsset`] that was changed after parsing.
///
/// Verifies that top-level `asset.ast` nodes are block nodes, that every node reachable through
/// `children`, `items`, `headers`, and `rows` within bounded depth is an object with a known
/// `v2.0` node type, and that `"data"` appears only on [`DATA_NODE_TYPES`] and is always an object.
/// This catches common mistakes; it is not a full JSON Schema validation (use
/// `schema/markplus-ast.v2.0.schema.json` in tests for full schema validation).
pub fn validate_ast(asset: &SiteAsset) -> Result<(), String> {
    for (idx, node) in asset.ast.iter().enumerate() {
        let path = format!("/ast/{idx}");
        check_node(node, &path, 1, true)?;
    }
    Ok(())
}

fn check_node(node: &Value, path: &str, depth: usize, root_block: bool) -> Result<(), String> {
    if depth > MAX_AST_DEPTH {
        return Err(format!(
            "{path}: AST nesting exceeds maximum depth ({MAX_AST_DEPTH})"
        ));
    }
    let obj = node
        .as_object()
        .ok_or_else(|| format!("{path}: node must be an object, found {node}"))?;
    let t = obj
        .get("t")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{path}: node is missing a string `t` field"))?;
    if !KNOWN_NODE_TYPES.contains(&t) {
        return Err(format!("{path}: unknown node type `{t}`"));
    }
    if root_block && !TOP_LEVEL_BLOCK_TYPES.contains(&t) {
        return Err(format!(
            "{path}: `{t}` is not a valid top-level block node in `ast`"
        ));
    }
    if let Some(data) = obj.get("data") {
        if !DATA_NODE_TYPES.contains(&t) {
            return Err(format!(
                "{path}: `data` is only allowed on fenced, directive, and widget nodes, not `{t}`"
            ));
        }
        if !data.is_object() {
            return Err(format!("{path}: `data` must be an object"));
        }
    }
    for field in CHILD_FIELDS {
        if let Some(child) = obj.get(*field) {
            check_children(child, &format!("{path}/{field}"), depth + 1)?;
        }
    }
    Ok(())
}

fn check_children(val: &Value, path: &str, depth: usize) -> Result<(), String> {
    if depth > MAX_AST_DEPTH + 1 {
        return Err(format!(
            "{path}: AST nesting exceeds maximum depth ({MAX_AST_DEPTH})"
        ));
    }
    let items = val
        .as_array()
        .ok_or_else(|| format!("{path}: must be an array"))?;
    for (idx, item) in items.iter().enumerate() {
        let item_path = format!("{path}/{idx}");
        if item.is_array() {
            // `table.rows` is an array of rows, each an array of `_cell` nodes
            check_children(item, &item_path, depth + 1)?;
        } else {
            check_node(item, &item_path, depth, false)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Map, json};
    use std::collections::BTreeSet;

    #[test]
    fn known_node_types_match_v2_json_schema() {
        let schema: Value =
            serde_json::from_str(include_str!("../schema/markplus-ast.v2.0.schema.json"))
                .expect("valid v2.0 JSON schema");
        let defs = schema["$defs"].as_object().expect("$defs object");

        let mut schema_types = BTreeSet::new();
        let mut schema_block_types = BTreeSet::new();

        for (_name, def) in defs {
            if let Some(t_const) = def
                .get("properties")
                .and_then(|p| p.get("t"))
                .and_then(|t| t.get("const"))
                .and_then(Value::as_str)
            {
                schema_types.insert(t_const.to_string());
            }
        }

        for entry in defs["BlockNode"]["oneOf"]
            .as_array()
            .expect("BlockNode oneOf")
        {
            let r = entry["$ref"].as_str().expect("$ref");
            let def_name = r.strip_prefix("#/$defs/").expect("local $ref");
            let t_const = defs[def_name]["properties"]["t"]["const"]
                .as_str()
                .expect("block t const");
            schema_block_types.insert(t_const.to_string());
        }

        let code_types: BTreeSet<String> =
            KNOWN_NODE_TYPES.iter().map(|s| (*s).to_string()).collect();
        assert_eq!(
            code_types, schema_types,
            "KNOWN_NODE_TYPES drifted from schema/markplus-ast.v2.0.schema.json"
        );

        let code_block_types: BTreeSet<String> = TOP_LEVEL_BLOCK_TYPES
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(
            code_block_types, schema_block_types,
            "TOP_LEVEL_BLOCK_TYPES drifted from BlockNode in schema/markplus-ast.v2.0.schema.json"
        );
    }

    #[test]
    fn validate_ast_rejects_inline_at_root_and_excess_depth() {
        let bad_root = SiteAsset::new(None, vec![json!({"t": "text", "text": "inline"})]);
        assert!(validate_ast(&bad_root).is_err());

        let bad_pseudo = SiteAsset::new(None, vec![json!({"t": "_cell", "children": []})]);
        assert!(validate_ast(&bad_pseudo).is_err());

        // Build a nested blockquote deeper than MAX_AST_DEPTH iteratively
        let mut node = json!({"t": "paragraph", "children": []});
        for _ in 0..(MAX_AST_DEPTH + 4) {
            let prev = std::mem::replace(&mut node, Value::Null);
            let mut m = Map::new();
            m.insert("t".into(), json!("blockquote"));
            m.insert("children".into(), Value::Array(vec![prev]));
            node = Value::Object(m);
        }
        let deep_asset = SiteAsset::new(None, vec![node]);
        assert!(validate_ast(&deep_asset).is_err());
        // Drop deep_asset iteratively to avoid Value drop recursion in test
        let mut stack = deep_asset.ast;
        while let Some(mut v) = stack.pop() {
            if let Some(obj) = v.as_object_mut()
                && let Some(Value::Array(kids)) = obj.remove("children")
            {
                stack.extend(kids);
            }
        }
    }

    const DOC: &str =
        "# Title\n\n:::note\nhi :[k]{kbd}\n:::\n\n```mermaid\nA-->B\n```\n\n| a |\n| - |\n| b |\n";

    #[test]
    fn validate_ast_accepts_parser_output_and_data_on_the_allowed_nodes() {
        let mut asset = crate::parse_document(DOC).unwrap();
        assert_eq!(validate_ast(&asset), Ok(()));
        for node in &mut asset.ast {
            if DATA_NODE_TYPES.contains(&node["t"].as_str().unwrap()) {
                node["data"] = json!({ "ok": true });
            }
        }
        assert_eq!(validate_ast(&asset), Ok(()));
    }

    #[test]
    fn validate_ast_names_the_place_and_the_problem() {
        type Mutation = fn(&mut SiteAsset);
        let cases: [(&str, Mutation, &str); 6] = [
            (
                "unknown block type",
                |a| a.ast.push(json!({ "t": "not_a_node" })),
                "unknown node type `not_a_node`",
            ),
            (
                "data on heading",
                |a| a.ast[0]["data"] = json!({ "x": 1 }),
                "/ast/0: `data` is only allowed on fenced, directive, and widget nodes, not `heading`",
            ),
            (
                "non-object data",
                |a| {
                    let fenced = a.ast.iter_mut().find(|n| n["t"] == "fenced").unwrap();
                    fenced["data"] = json!("svg");
                },
                "`data` must be an object",
            ),
            (
                "nested unknown inline",
                |a| a.ast[0]["children"] = json!([{ "t": "bogus" }]),
                "/ast/0/children/0: unknown node type `bogus`",
            ),
            (
                "table cell",
                |a| {
                    let table = a.ast.iter_mut().find(|n| n["t"] == "table").unwrap();
                    table["rows"][0][0]["data"] = json!({});
                },
                "/rows/0/0: `data` is only allowed",
            ),
            (
                "missing t",
                |a| a.ast.push(json!({ "text": "x" })),
                "missing a string `t` field",
            ),
        ];

        for (label, mutate, expected) in cases {
            let mut asset = crate::parse_document(DOC).unwrap();
            mutate(&mut asset);
            let err = validate_ast(&asset).expect_err(label);
            assert!(err.contains(expected), "{label}: {err}");
        }
    }
}
