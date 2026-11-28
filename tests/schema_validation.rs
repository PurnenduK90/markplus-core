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

//! Integration tests: parse every `.md` file in `tests/samples/` and validate
//! the resulting [`SiteAsset`] JSON against `schema/markplus-ast.v2.0.schema.json`.
//!
//! These tests act as a contract check — if any sample produces an AST node
//! that does not conform to the published schema, this test fails, ensuring
//! `markplus_core` and its schema stay in sync.

use std::fs;
use std::path::Path;

use markplus_core::parse_document;
use serde_json::Value;

/// Load and compile the v2.0 schema once for all tests in this file.
fn load_schema() -> Value {
    let schema_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("schema")
        .join("markplus-ast.v2.0.schema.json");
    let raw = fs::read_to_string(&schema_path)
        .unwrap_or_else(|e| panic!("Cannot read schema at {:?}: {}", schema_path, e));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("Schema is not valid JSON: {}", e))
}

/// Validate a parsed `SiteAsset` JSON value against the compiled schema,
/// panicking with a descriptive message on failure.
fn assert_valid(schema: &Value, asset_json: &Value, label: &str) {
    let validator = jsonschema::validator_for(schema)
        .unwrap_or_else(|e| panic!("Schema failed to compile: {}", e));

    let mut errors = validator.iter_errors(asset_json).peekable();
    if errors.peek().is_some() {
        println!(
            "FAILING AST: {}",
            serde_json::to_string_pretty(asset_json).unwrap()
        );
        let messages: Vec<String> = errors
            .map(|e| format!("  • {} (at {})", e, e.instance_path()))
            .collect();
        panic!(
            "Schema validation failed for {}:\n{}",
            label,
            messages.join("\n")
        );
    }
}

/// Parse one Markdown file and return its `SiteAsset` as a `serde_json::Value`.
fn parse_to_value(path: &Path) -> Value {
    let raw = fs::read_to_string(path).unwrap_or_else(|e| panic!("Cannot read {:?}: {}", path, e));
    let asset =
        parse_document(&raw).unwrap_or_else(|e| panic!("Parse failed for {:?}: {}", path, e));
    let json_str = asset.to_json().expect("serialisation failed");
    serde_json::from_str(&json_str).expect("round-trip JSON parse failed")
}

// ---------------------------------------------------------------------------
// Per-sample tests
// ---------------------------------------------------------------------------

/// `md_api_reference_sample.md` — API-style markdown with headings, code
/// blocks, tables, and inline markup.
#[test]
fn sample_api_reference_validates() {
    let schema = load_schema();
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples/md_api_reference_sample.md");
    let value = parse_to_value(&path);
    assert_valid(&schema, &value, "md_api_reference_sample.md");
}

/// `md_release_notes_sample.md` — changelog-style markdown with lists,
/// headings, inline code, and links.
#[test]
fn sample_release_notes_validates() {
    let schema = load_schema();
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples/md_release_notes_sample.md");
    let value = parse_to_value(&path);
    assert_valid(&schema, &value, "md_release_notes_sample.md");
}

/// `md_edge_cases_sample.md` — tests horizontal rules, HTML blocks, task lists, and definition lists.
#[test]
fn sample_edge_cases_validates() {
    let schema = load_schema();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples/md_edge_cases_sample.md");
    let value = parse_to_value(&path);
    assert_valid(&schema, &value, "md_edge_cases_sample.md");
}

/// `md_sample_file_200KB.md` — large file stress test.
#[test]
fn sample_200kb_validates() {
    let schema = load_schema();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples/md_sample_file_200KB.md");
    let value = parse_to_value(&path);
    assert_valid(&schema, &value, "md_sample_file_200KB.md");
}

/// `md_directives_sample.md` — exercises all `:::name` / `:::/name` block directive
/// patterns: bare close, named close, attrs, nesting, mixed content, fenced-guard.
#[test]
fn sample_directives_validates() {
    let schema = load_schema();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples/md_directives_sample.md");
    let value = parse_to_value(&path);
    assert_valid(&schema, &value, "md_directives_sample.md");
}

/// `md_inline_extensions_sample.md` — exercises inline widgets `:[text]{name k=v}`,
/// optional link attributes `[text](url){k=v}`, optional image attributes
/// `![alt](src){k=v}`, invalid widget forms, and soft-break-spanning widgets.
#[test]
fn sample_inline_extensions_validates() {
    let schema = load_schema();
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples/md_inline_extensions_sample.md");
    let value = parse_to_value(&path);
    assert_valid(&schema, &value, "md_inline_extensions_sample.md");
}

/// `md_frontmatter_types_sample.md` — exercises all YAML scalar and collection
/// types in frontmatter: strings, quoted strings, booleans, integers, floats,
/// date strings, block lists, flow lists, and nested objects.
#[test]
fn sample_frontmatter_types_validates() {
    let schema = load_schema();
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples/md_frontmatter_types_sample.md");
    let value = parse_to_value(&path);
    assert_valid(&schema, &value, "md_frontmatter_types_sample.md");
}

// ---------------------------------------------------------------------------
// Full-feature synthetic document
// ---------------------------------------------------------------------------

/// Validate a single document that exercises every supported AST v2.0 node type
/// and attribute syntax, ensuring complete contract coverage in one test.
#[test]
fn full_feature_document_validates() {
    let schema = load_schema();

    let md = r#"---
title: Schema Coverage
tags: [test]
---
# Heading 1 { #h1 .class flag }

## Heading 2

Plain paragraph with **strong**, *em*, ~~del~~, ^sup^, ~sub~, `code`, $math$.

> [!NOTE]
> GFM alert with a [link](url){#lnk .doc tooltip="a } b"}.
>
> :::callout kind="note"
> Directive inside blockquote.
> :::

> Regular blockquote.

- Tight list item one
- :::note
  Directive inside list item.
  :::
- Tight item two
  - Nested item

1. Ordered item one
2. Ordered item two

| Left | Center | Right |
| :--- | :----: | ----: |
| a    |   b    |     c |
| **x** | y | z |

```rust{linenos #c1 highlight=[1, 3]}
fn main() { println!("hello"); }
```

```mermaid theme=dark
graph TD; A --> B
```

:::note
Directive body with a paragraph.
:::

:::tabs{#main .wide}
:::tab title="One"
First tab.
:::
:::tab title="Two"
Second tab.
:::
:::/tabs

![img](src.png){width=100 .responsive}

Some :[**bold** widget]{badge #b1 .pill text="hi"} inline.

[^1]: Footnote definition body.

Ref[^1].

- [ ] Task unchecked
- [x] Task checked

$$
\int_0^\infty e^{-x} dx
$$

<em>raw html</em>
"#;

    let asset = parse_document(md).expect("parse failed");
    let json_str = asset.to_json().expect("serialisation failed");
    let value: Value = serde_json::from_str(&json_str).expect("json parse failed");
    assert_valid(&schema, &value, "full_feature_document");
}

// ---------------------------------------------------------------------------
// Schema-level invariant tests
// ---------------------------------------------------------------------------

/// Schema version in `SiteAsset` must be { major: 2, minor: 0 }.
#[test]
fn site_asset_schema_field_is_2_0() {
    let asset = parse_document("# Hi").unwrap();
    let value: Value = serde_json::from_str(&asset.to_json().unwrap()).unwrap();
    assert_eq!(
        value["schema"]["major"], 2,
        "schema major field must equal 2"
    );
    assert_eq!(
        value["schema"]["minor"], 0,
        "schema minor field must equal 0"
    );
}

/// A document with unknown schema version must fail schema validation.
#[test]
fn wrong_schema_version_fails_validation() {
    let schema = load_schema();
    let invalid = serde_json::json!({ "schema": { "major": 99, "minor": 0 }, "ast": [] });
    let validator = jsonschema::validator_for(&schema).unwrap();
    assert!(
        validator.validate(&invalid).is_err(),
        "schema major version 99 should fail validation"
    );
}

/// An empty document (no blocks) must produce a valid empty AST.
#[test]
fn empty_document_validates() {
    let schema = load_schema();
    let asset = parse_document("").unwrap();
    let value: Value = serde_json::from_str(&asset.to_json().unwrap()).unwrap();
    assert_valid(&schema, &value, "empty document");
    assert_eq!(value["ast"].as_array().unwrap().len(), 0);
}
