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
//
//    See the License for the specific language governing permissions and
//    limitations under the License.

//! Contract tests for `schema/markplus-ast.v2.0.schema.json` and [`SiteAsset`] v2.0.

use std::fs;
use std::path::Path;

use markplus_core::json::{SiteAsset, validate_asset_v2_json_str};
use serde_json::{Map, Value, json};

fn load_v2_schema() -> Value {
    let schema_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("schema")
        .join("markplus-ast.v2.0.schema.json");
    let raw = fs::read_to_string(&schema_path)
        .unwrap_or_else(|e| panic!("Cannot read schema at {:?}: {}", schema_path, e));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("Schema is not valid JSON: {}", e))
}

fn assert_v2_valid(schema: &Value, asset_json: &Value, label: &str) {
    let validator = jsonschema::validator_for(schema)
        .unwrap_or_else(|e| panic!("v2.0 schema failed to compile: {}", e));

    let mut errors = validator.iter_errors(asset_json).peekable();
    if errors.peek().is_some() {
        let messages: Vec<String> = errors
            .map(|e| format!("  • {} (at {})", e, e.instance_path()))
            .collect();
        panic!(
            "v2.0 schema validation failed for {}:\n{}",
            label,
            messages.join("\n")
        );
    }
}

#[test]
fn v2_full_feature_fixture_validates() {
    let schema = load_v2_schema();

    let mut plugin_data = Map::new();
    plugin_data.insert(
        "toc".into(),
        json!([
            { "level": 1, "text": "Title", "id": "title" },
            { "level": 2, "text": "Diagram", "id": "diagram" }
        ]),
    );
    plugin_data.insert("assets".into(), json!({ "css": [".callout{}"] }));

    let ast = vec![
        json!({
            "t": "heading",
            "range": [0, 22],
            "level": 1,
            "id": "title",
            "classes": ["hero"],
            "attrs": { "toc": true, "order": 1 },
            "children": [{ "t": "text", "range": [2, 7], "text": "Title" }]
        }),
        json!({
            "t": "paragraph",
            "range": [24, 95],
            "children": [
                { "t": "text", "text": "See " },
                {
                    "t": "widget",
                    "name": "tooltip",
                    "id": "lo-tip",
                    "classes": ["term"],
                    "attrs": { "text": "Local oscillator", "delay": 150, "pinned": false },
                    "children": [
                        { "t": "strong", "children": [{ "t": "text", "text": "LO" }] },
                        { "t": "code_span", "text": "clk" }
                    ],
                    "data": { "resolved": true }
                },
                { "t": "text", "text": " and " },
                {
                    "t": "link",
                    "href": "./rf.pdf",
                    "title": "RF Spec",
                    "id": "spec-link",
                    "classes": ["doc"],
                    "attrs": { "download": true },
                    "children": [{ "t": "text", "text": "spec" }]
                },
                {
                    "t": "image",
                    "src": "./mixer.png",
                    "title": "Mixer",
                    "id": "fig-1",
                    "classes": ["diagram"],
                    "attrs": { "width": 480 },
                    "children": [{ "t": "text", "text": "Mixer chain" }]
                },
                { "t": "footnote_ref", "label": "1" },
                { "t": "hard_break" },
                { "t": "math_inline", "src": "E = mc^2" },
                { "t": "del", "children": [{ "t": "text", "text": "old" }] },
                { "t": "sup", "children": [{ "t": "text", "text": "2" }] },
                { "t": "sub", "children": [{ "t": "text", "text": "i" }] },
                { "t": "em", "children": [{ "t": "text", "text": "note" }] }
            ]
        }),
        json!({
            "t": "fenced",
            "name": "rust",
            "id": "main-code",
            "classes": ["linenos"],
            "attrs": { "highlight": ["1", "3"], "linenos": true, "start": 10 },
            "raw": "fn main() {}",
            "data": { "highlighted": true }
        }),
        json!({
            "t": "fenced",
            "name": "mermaid",
            "attrs": { "theme": "dark" },
            "raw": "graph TD\nA --> B",
            "data": { "svg": "<svg/>" }
        }),
        json!({
            "t": "directive",
            "name": "callout",
            "id": "warn-1",
            "classes": ["compact"],
            "attrs": { "kind": "warning", "open": true },
            "children": [
                {
                    "t": "paragraph",
                    "children": [{ "t": "text", "text": "Watch voltage limits." }]
                }
            ],
            "data": { "normalized": true }
        }),
        json!({
            "t": "blockquote",
            "children": [
                { "t": "paragraph", "children": [{ "t": "text", "text": "Quoted text." }] }
            ]
        }),
        json!({
            "t": "list",
            "ordered": false,
            "items": [
                {
                    "t": "list_item",
                    "children": [
                        { "t": "task_marker", "checked": true },
                        { "t": "text", "text": "Done" }
                    ]
                }
            ]
        }),
        json!({
            "t": "table",
            "align": ["left", "right"],
            "headers": [
                { "t": "_cell", "children": [{ "t": "text", "text": "Pin" }] },
                { "t": "_cell", "children": [{ "t": "text", "text": "V" }] }
            ],
            "rows": [[
                { "t": "_cell", "children": [{ "t": "text", "text": "VCC" }] },
                { "t": "_cell", "children": [{ "t": "text", "text": "3.3" }] }
            ]]
        }),
        json!({
            "t": "definition_list",
            "items": [
                { "t": "_def_title", "children": [{ "t": "text", "text": "LO" }] },
                { "t": "_def_body", "children": [{ "t": "text", "text": "Local Oscillator" }] }
            ]
        }),
        json!({ "t": "math_block", "src": "\\int_0^1 x dx" }),
        json!({ "t": "hr" }),
        json!({
            "t": "footnote_def",
            "label": "1",
            "children": [
                { "t": "paragraph", "children": [{ "t": "text", "text": "Footnote body." }] }
            ]
        }),
    ];

    let asset = SiteAsset::new_v2(
        Some(json!({ "title": "v2 Fixture", "tags": ["a", "b"] })),
        ast,
        Some(plugin_data),
    );
    let json_str = asset.to_json().expect("v2 serialization failed");
    assert!(validate_asset_v2_json_str(&json_str).is_ok());

    let value: Value = serde_json::from_str(&json_str).unwrap();
    assert_v2_valid(&schema, &value, "v2_full_feature_fixture");
}

#[test]
fn v2_directive_requires_children() {
    let schema = load_v2_schema();
    let validator = jsonschema::validator_for(&schema).unwrap();

    let invalid = json!({
        "schema": { "major": 2, "minor": 0 },
        "ast": [
            { "t": "directive", "name": "mermaid", "raw": "graph TD; A-->B" }
        ]
    });
    assert!(
        validator.validate(&invalid).is_err(),
        "directive without children must fail v2.0 schema validation"
    );
}

#[test]
fn v2_widget_requires_children_not_legacy_text() {
    let schema = load_v2_schema();
    let validator = jsonschema::validator_for(&schema).unwrap();

    let invalid = json!({
        "schema": { "major": 2, "minor": 0 },
        "ast": [
            {
                "t": "paragraph",
                "children": [
                    { "t": "widget", "name": "tooltip", "text": "LO", "attrs": {} }
                ]
            }
        ]
    });
    assert!(
        validator.validate(&invalid).is_err(),
        "legacy widget with 'text' instead of 'children' must fail v2.0 schema validation"
    );
}

#[test]
fn v2_rejects_arbitrary_undeclared_node_fields_outside_data() {
    let schema = load_v2_schema();
    let validator = jsonschema::validator_for(&schema).unwrap();

    let invalid = json!({
        "schema": { "major": 2, "minor": 0 },
        "ast": [
            {
                "t": "fenced",
                "name": "mermaid",
                "raw": "graph TD",
                "svg_html": "<svg/>"
            }
        ]
    });
    assert!(
        validator.validate(&invalid).is_err(),
        "undeclared top-level fields on nodes must go inside 'data', not root"
    );
}

#[test]
fn v2_attrs_rejects_null_and_nested_objects() {
    let schema = load_v2_schema();
    let validator = jsonschema::validator_for(&schema).unwrap();

    let invalid = json!({
        "schema": { "major": 2, "minor": 0 },
        "ast": [
            {
                "t": "heading",
                "level": 1,
                "attrs": { "flag": null },
                "children": [{ "t": "text", "text": "Title" }]
            }
        ]
    });
    assert!(
        validator.validate(&invalid).is_err(),
        "null attribute values must fail AttrsMap validation"
    );
}
