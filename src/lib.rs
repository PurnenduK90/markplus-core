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

//! # markplus_core
//!
//! Universal Markdown → AST (JSON) compiler for the MarkPlus ecosystem.
//!
//! ## What this crate does
//!
//! Parses a Markdown document (with optional YAML frontmatter) into a
//! structured, versioned JSON AST.  It does **not** render HTML or Typst —
//! that is the responsibility of a downstream renderer that consumes the AST.
//!
//! ## Output shape
//!
//! ```text
//! {
//!   "schema": { "major": 2, "minor": 0 },
//!   "meta": { "title": "...", "tags": ["..."] },
//!   "ast": [
//!     { "t": "heading", "level": 1, "children": [{ "t": "text", "text": "Hi" }] },
//!     { "t": "fenced", "name": "mermaid", "attrs": {}, "raw": "graph TD\nA-->B" }
//!   ]
//! }
//! ```

/// Canonical MarkPlus emitter ([`to_canonical_markdown`]).
pub mod canonical;
#[cfg(not(target_arch = "wasm32"))]
/// Source code parsing logic converting code strings into fenced AST nodes.
pub mod code;
#[cfg(not(target_arch = "wasm32"))]
/// CSV parsing logic converting flat csv lines into table AST nodes.
pub mod csv;
/// Global AST nesting cap ([`depth::MAX_NESTING_DEPTH`]).
pub mod depth;
/// Non-fatal parser diagnostics and combined [`ParseOutput`].
pub mod diagnostics;
mod html;
pub mod json;
#[cfg(not(target_arch = "wasm32"))]
/// Mermaid logic converting .mmd definitions to SVG renderable fenced nodes.
pub mod mermaid;
/// Compat → Canonical AST normalization ([`normalize_asset`]).
pub mod normalize;
pub(crate) mod parser;
/// Pure, WASM-safe post-parse [`CorePlugin`] interface and registry.
pub mod plugin;
pub(crate) mod yaml;

use json::SiteAsset;
use serde_json::Value;

pub use canonical::to_canonical_markdown;
pub use diagnostics::{Diagnostic, DiagnosticSeverity, ParseOutput};
pub use json::{parse_json_data_to_ast, validate_asset_json_str, validate_asset_json_value};
pub use normalize::{NormalizeOptions, NormalizeReport, normalize_asset, normalize_asset_with};
pub use parser::ParseMode;
pub use plugin::{
    CompileOptions, CorePlugin, CorePluginContext, CorePluginRegistry, DiagnosticSink, PluginError,
    ensure_node_data, ensure_plugin_data, validate_plugin_output,
};

#[cfg(not(target_arch = "wasm32"))]
pub use json::{read_and_validate_asset, read_asset_json, read_json_data_as_ast};

#[cfg(not(target_arch = "wasm32"))]
pub use csv::{CsvReadOptions, parse_csv_to_table_ast_str, read_csv_as_table_ast};

#[cfg(not(target_arch = "wasm32"))]
pub use code::{
    extension_to_language, is_known_code_extension, parse_code_to_fenced_ast,
    read_code_as_fenced_ast,
};
#[cfg(not(target_arch = "wasm32"))]
pub use mermaid::{
    parse_mermaid_to_fenced_ast, read_mermaid_as_fenced_ast, read_mermaid_as_fenced_ast_with_attrs,
};

#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

/// Errors that can occur while compiling Markdown into a [`SiteAsset`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileError {
    /// The document frontmatter could not be parsed as YAML.
    InvalidFrontmatter(String),
    /// A post-parse [`CorePlugin`] returned an error.
    Plugin(PluginError),
}

impl From<PluginError> for CompileError {
    fn from(err: PluginError) -> Self {
        Self::Plugin(err)
    }
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidFrontmatter(msg) => write!(f, "invalid frontmatter: {msg}"),
            Self::Plugin(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for CompileError {}

// ---------------------------------------------------------------------------
// Native API
// ---------------------------------------------------------------------------

/// Parse a raw `.md` source (may contain YAML frontmatter) into a [`ParseOutput`]
/// containing the [`SiteAsset`] and non-fatal [`Diagnostic`] items.
///
/// ```
/// use markplus_core::parse_document_with_diagnostics;
///
/// let out = parse_document_with_diagnostics("---\ntitle: Demo\n---\n# Hello\n")?;
/// assert_eq!(out.asset.meta.unwrap()["title"], "Demo");
/// assert!(out.diagnostics.is_empty());
/// # Ok::<(), markplus_core::CompileError>(())
/// ```
pub fn parse_document_with_diagnostics(raw_md: &str) -> Result<ParseOutput, CompileError> {
    parse_document_with_mode(raw_md, ParseMode::Compat)
}

/// Like [`parse_document_with_diagnostics`] in the given [`ParseMode`]:
/// [`ParseMode::Canonical`] returns the same AST plus a `canonical.*` warning
/// for each legacy construct (alerts, indented code, raw HTML, wikilinks).
///
/// The leading BOM and YAML frontmatter are split off first; every range
/// refers to the body after them.
pub fn parse_document_with_mode(
    raw_md: &str,
    mode: ParseMode,
) -> Result<ParseOutput, CompileError> {
    parser::parse_document(raw_md, mode)
}

/// Parse a raw `.md` source (may contain YAML frontmatter) into a
/// [`SiteAsset`] containing parsed metadata and the full MarkPlus AST.
///
/// Intended for:
/// - native deploy pass  → write `note.json`
/// - Tauri / web editor preview → render from AST
///
/// ```
/// use markplus_core::parse_document;
///
/// let asset = parse_document("# Hello\n\nParagraph.\n")?;
/// let json_str = asset.to_json().unwrap();
/// assert!(json_str.contains(r#""major":2"#));
/// # Ok::<(), markplus_core::CompileError>(())
/// ```
pub fn parse_document(raw_md: &str) -> Result<SiteAsset, CompileError> {
    parse_document_with_diagnostics(raw_md).map(|out| out.asset)
}

/// Apply all [`CorePlugin`] transforms in `registry` onto an existing [`SiteAsset`].
///
/// Atomic: on error `asset` is left exactly as it was. On success, returns the non-fatal
/// diagnostics the plugins reported (codes prefixed with the plugin name).
pub fn apply_core_plugins(
    asset: &mut SiteAsset,
    registry: &CorePluginRegistry,
    options: &CompileOptions,
) -> Result<Vec<Diagnostic>, CompileError> {
    let sink = DiagnosticSink::new();
    let ctx = CorePluginContext::new(options, &sink);
    registry.apply(asset, &ctx).map_err(CompileError::Plugin)?;
    Ok(sink.into_inner())
}

/// Parse a raw `.md` document in `options.parse_mode` and apply registered [`CorePlugin`] transforms,
/// returning the enriched [`SiteAsset`] plus non-fatal parser diagnostics followed by
/// plugin-reported diagnostics.
pub fn parse_document_with_plugins_and_diagnostics(
    raw_md: &str,
    registry: &CorePluginRegistry,
    options: &CompileOptions,
) -> Result<ParseOutput, CompileError> {
    let mut out = parse_document_with_mode(raw_md, options.parse_mode)?;
    let plugin_diagnostics = apply_core_plugins(&mut out.asset, registry, options)?;
    out.diagnostics.extend(plugin_diagnostics);
    Ok(out)
}

/// Parse a raw `.md` document deterministically in `options.parse_mode` and run registered
/// post-parse [`CorePlugin`] transforms with the supplied [`CompileOptions`].
pub fn parse_document_with(
    raw_md: &str,
    registry: &CorePluginRegistry,
    options: &CompileOptions,
) -> Result<SiteAsset, CompileError> {
    parse_document_with_plugins_and_diagnostics(raw_md, registry, options).map(|out| out.asset)
}

/// Parse a pre-stripped Markdown body (no frontmatter) into an AST array plus diagnostics.
pub fn parse_body_with_diagnostics(body: &str) -> (Vec<Value>, Vec<Diagnostic>) {
    parse_body_with_mode(body, ParseMode::Compat)
}

/// Like [`parse_body_with_diagnostics`] in the given [`ParseMode`].
pub fn parse_body_with_mode(body: &str, mode: ParseMode) -> (Vec<Value>, Vec<Diagnostic>) {
    parser::parse_body(body, mode)
}

/// Parse a pre-stripped Markdown body (no frontmatter) into an AST array.
///
/// Use this when the caller already has a body string without frontmatter
/// (for example after calling [`strip_frontmatter`]).
pub fn parse_body(body: &str) -> Vec<Value> {
    parse_body_with_diagnostics(body).0
}

/// Convert a (possibly legacy) Markdown document into canonical MarkPlus text:
/// parse in [`ParseMode::Compat`], [`normalize_asset`], then
/// [`to_canonical_markdown`]. Returns the text plus the parser's and the
/// normalizer's diagnostics (HTML with no canonical form is kept and reported
/// as `normalize.html_kept`).
pub fn convert_document(raw_md: &str) -> Result<(String, Vec<Diagnostic>), CompileError> {
    convert_document_with(raw_md, &NormalizeOptions::default())
}

/// [`convert_document`] with [`NormalizeOptions`] (e.g. the extension given
/// to wikilink pages).
///
/// ```
/// use markplus_core::{NormalizeOptions, convert_document_with};
///
/// let options = NormalizeOptions::default().with_wikilink_ext(".html");
/// let (md, _) = convert_document_with("See [[Design Notes#Mixer|Mixer]].\n", &options)?;
/// assert_eq!(md, "See [Mixer](design-notes.html#mixer).\n");
/// # Ok::<(), markplus_core::CompileError>(())
/// ```
pub fn convert_document_with(
    raw_md: &str,
    options: &NormalizeOptions,
) -> Result<(String, Vec<Diagnostic>), CompileError> {
    let ParseOutput {
        mut asset,
        mut diagnostics,
    } = parse_document_with_diagnostics(raw_md)?;
    diagnostics.extend(normalize_asset_with(&mut asset, options).diagnostics);
    Ok((to_canonical_markdown(&asset), diagnostics))
}

/// Return the Markdown body with an optional leading UTF-8 BOM and YAML frontmatter block removed.
pub fn strip_frontmatter(raw: &str) -> &str {
    parser::frontmatter::frontmatter_prepass(raw).0
}

// ---------------------------------------------------------------------------
// Wasm API
// ---------------------------------------------------------------------------

/// Returns the AST as a JSON string (body only, no frontmatter).
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
pub fn get_ast(body: String) -> String {
    let ast = parse_body(&body);
    serde_json::to_string(&ast).unwrap_or_else(|_| "[]".into())
}

/// Returns the raw frontmatter YAML string (or "" if none).
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
pub fn get_frontmatter(raw_md: String) -> String {
    parser::frontmatter::frontmatter_prepass(&raw_md)
        .1
        .unwrap_or_default()
        .to_owned()
}

/// Returns the document converted to canonical MarkPlus text ([`convert_document`]).
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
pub fn get_canonical_markdown(raw_md: String) -> Result<String, String> {
    convert_document(&raw_md)
        .map(|(text, _)| text)
        .map_err(|e| e.to_string())
}

/// Returns `{ "markdown": "...", "diagnostics": [...] }` JSON from [`convert_document`].
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
pub fn get_canonical_with_diagnostics_json(raw_md: String) -> Result<String, String> {
    let (markdown, diagnostics) = convert_document(&raw_md).map_err(|e| e.to_string())?;
    serde_json::to_string(&serde_json::json!({
        "markdown": markdown,
        "diagnostics": diagnostics,
    }))
    .map_err(|e| e.to_string())
}

/// Returns the full SiteAsset JSON: { schema, meta, ast }
/// meta is a parsed JSON object on both native and wasm.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
pub fn get_document_json(raw_md: String) -> Result<String, String> {
    let asset = parse_document(&raw_md).map_err(|e| e.to_string())?;
    asset.to_json().map_err(|e| e.to_string())
}

/// Returns the full [`ParseOutput`] JSON (`{ "asset": ..., "diagnostics": [...] }`).
/// When `canonical` is `true`, parses in [`ParseMode::Canonical`]; otherwise [`ParseMode::Compat`].
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
pub fn get_document_with_diagnostics_json(
    raw_md: String,
    canonical: bool,
) -> Result<String, String> {
    let mode = if canonical {
        ParseMode::Canonical
    } else {
        ParseMode::Compat
    };
    let out = parse_document_with_mode(&raw_md, mode).map_err(|e| e.to_string())?;
    serde_json::to_string(&out).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const FULL_DOC: &str = r#"---
title: note_101
category: hardware
tags:
  - mixer
  - optics
---
# High Frequency Core

```simby
[RFSoC Mixer] -> [Filter Block] -> [Optical Modulator]
```

Inline math: $E = mc^2$ and display math:

$$
\int_0^\infty e^{-x} dx = 1
$$

:[LO]{tooltip text="Local oscillator"}
"#;

    fn find_block<'a>(ast: &'a [Value], t: &str) -> &'a Value {
        ast.iter().find(|node| node["t"] == t).unwrap()
    }

    fn children(node: &Value) -> &[Value] {
        node.get("children")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn find_child<'a>(node: &'a Value, t: &str) -> &'a Value {
        children(node).iter().find(|child| child["t"] == t).unwrap()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn v2_validator() -> &'static jsonschema::Validator {
        static VALIDATOR: std::sync::OnceLock<jsonschema::Validator> = std::sync::OnceLock::new();
        VALIDATOR.get_or_init(|| {
            let schema_val: Value =
                serde_json::from_str(include_str!("../schema/markplus-ast.v2.0.schema.json"))
                    .expect("embedded v2.0 schema must be valid JSON");
            jsonschema::validator_for(&schema_val).expect("embedded v2.0 schema must compile")
        })
    }

    fn assert_ranges_in_bounds(body: &str, value: &Value) {
        match value {
            Value::Array(arr) => {
                for item in arr {
                    assert_ranges_in_bounds(body, item);
                }
            }
            Value::Object(obj) => {
                if let Some(range) = obj.get("range") {
                    let arr = range.as_array().expect("range must be array");
                    assert_eq!(arr.len(), 2, "range must have 2 elements");
                    let start = arr[0].as_u64().expect("range start u64") as usize;
                    let end = arr[1].as_u64().expect("range end u64") as usize;
                    assert!(
                        start <= end && end <= body.len(),
                        "range [{start}, {end}] out of bounds for len {} in node {value}",
                        body.len()
                    );
                    assert!(
                        body.is_char_boundary(start),
                        "range start {start} not a UTF-8 char boundary in node {value}"
                    );
                    assert!(
                        body.is_char_boundary(end),
                        "range end {end} not a UTF-8 char boundary in node {value}"
                    );
                }
                for val in obj.values() {
                    if val.is_array() || val.is_object() {
                        assert_ranges_in_bounds(body, val);
                    }
                }
            }
            _ => {}
        }
    }

    fn assert_diagnostics_in_bounds(body: &str, diags: &[Diagnostic]) {
        for d in diags {
            if let Some([start, end]) = d.range {
                assert!(
                    start <= end && end <= body.len(),
                    "diagnostic range [{start}, {end}] out of bounds for len {} ({d:?})",
                    body.len()
                );
                assert!(
                    body.is_char_boundary(start) && body.is_char_boundary(end),
                    "diagnostic range [{start}, {end}] not on UTF-8 char boundary ({d:?})"
                );
            }
        }
    }

    fn node_range(v: &Value) -> Option<(u64, u64)> {
        let r = v.get("range")?.as_array()?;
        Some((r.first()?.as_u64()?, r.get(1)?.as_u64()?))
    }

    /// Structural range invariants: every child range lies inside its parent's range, and
    /// sibling nodes appear in source order without overlapping (pseudo-nodes like `_cell`
    /// and `_def_body` are exempt from the sibling-order rule).
    fn assert_range_structure(val: &Value, parent: Option<(u64, u64)>, root: &Value) {
        match val {
            Value::Array(items) => {
                let mut prev_end = 0u64;
                for item in items {
                    if let Some((start, end)) = node_range(item) {
                        let pseudo = item["t"].as_str().is_some_and(|t| t.starts_with('_'));
                        assert!(
                            pseudo || start >= prev_end,
                            "sibling {} [{start},{end}] overlaps previous sibling ending at {prev_end}\nAST: {root}",
                            item["t"]
                        );
                        prev_end = prev_end.max(end);
                    }
                    assert_range_structure(item, parent, root);
                }
            }
            Value::Object(obj) => {
                let own = node_range(val);
                if let (Some((ps, pe)), Some((s, e))) = (parent, own) {
                    assert!(
                        s >= ps && e <= pe,
                        "{} [{s},{e}] lies outside parent [{ps},{pe}]\nAST: {root}",
                        val["t"]
                    );
                }
                for (key, child) in obj {
                    if key != "range" && (child.is_array() || child.is_object()) {
                        assert_range_structure(child, own.or(parent), root);
                    }
                }
            }
            _ => {}
        }
    }

    fn assert_valid_v2_and_ranges(body: &str, ast: &[Value], diags: &[Diagnostic]) {
        assert_ranges_in_bounds(body, &Value::Array(ast.to_vec()));
        let root = Value::Array(ast.to_vec());
        assert_range_structure(&root, None, &root);
        assert_diagnostics_in_bounds(body, diags);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let asset = SiteAsset::new(None, ast.to_vec());
            let json_val = serde_json::to_value(&asset).unwrap();
            let errors: Vec<String> = v2_validator()
                .iter_errors(&json_val)
                .map(|e| format!("{e} at {}", e.instance_path()))
                .collect();
            assert!(
                errors.is_empty(),
                "AST failed v2.0 schema validation:\n{}\nAST: {}",
                errors.join("\n"),
                serde_json::to_string_pretty(&json_val).unwrap()
            );
        }
    }

    fn parse_checked(body: &str) -> Vec<Value> {
        let (ast, diags) = parse_body_with_diagnostics(body);
        assert_valid_v2_and_ranges(body, &ast, &diags);
        ast
    }

    fn parse_checked_with_diags(body: &str) -> (Vec<Value>, Vec<Diagnostic>) {
        let (ast, diags) = parse_body_with_diagnostics(body);
        assert_valid_v2_and_ranges(body, &ast, &diags);
        (ast, diags)
    }

    #[test]
    fn parse_document_extracts_meta() {
        let asset = parse_document(FULL_DOC).unwrap();
        assert_eq!(asset.schema.major, SiteAsset::SCHEMA_MAJOR);
        assert_eq!(asset.schema.minor, SiteAsset::SCHEMA_MINOR);
        assert_eq!(
            asset.meta,
            Some(json!({
                "title": "note_101",
                "category": "hardware",
                "tags": ["mixer", "optics"]
            }))
        );
        assert!(!asset.ast.is_empty());
    }

    #[test]
    fn ast_contains_heading() {
        let asset = parse_document(FULL_DOC).unwrap();
        let heading = find_block(&asset.ast, "heading");
        assert_eq!(heading["level"], 1);
        assert_eq!(children(heading)[0]["text"], "High Frequency Core");
    }

    #[test]
    fn fenced_block_unified_shape() {
        let asset = parse_document(FULL_DOC).unwrap();
        let fenced = find_block(&asset.ast, "fenced");
        assert_eq!(fenced["name"], "simby");
        assert!(fenced["raw"].as_str().unwrap().contains("RFSoC Mixer"));
    }

    #[test]
    fn fenced_block_with_attrs() {
        let ast = parse_checked("```python execute=true linenos\nprint('hi')\n```\n");
        let node = &ast[0];
        assert_eq!(node["t"], "fenced");
        assert_eq!(node["name"], "python");
        assert_eq!(node["attrs"]["execute"], true);
        assert_eq!(node["attrs"]["linenos"], true);
        assert_eq!(node["raw"], "print('hi')");
    }

    #[test]
    fn inline_math_node() {
        let ast = parse_checked("Inline: $E = mc^2$\n");
        let para = find_block(&ast, "paragraph");
        let math = find_child(para, "math_inline");
        assert!(math["src"].as_str().unwrap().contains("mc^2"));
    }

    #[test]
    fn display_math_node() {
        let ast = parse_checked("$$\n\\pi\n$$\n");
        let node = find_block(&ast, "math_block");
        assert!(node["src"].as_str().unwrap().contains("pi"));
    }

    #[test]
    fn inline_widget_node() {
        let ast = parse_checked("Some :[LO]{tooltip text=\"Local oscillator\"} text\n");
        let para = find_block(&ast, "paragraph");
        let widget = find_child(para, "widget");
        assert_eq!(widget["name"], "tooltip");
        assert_eq!(widget["children"][0]["t"], "text");
        assert_eq!(widget["children"][0]["text"], "LO");
        assert_eq!(widget["attrs"]["text"], "Local oscillator");
    }

    #[test]
    fn list_nested_structure() {
        let ast = parse_checked("- alpha\n- beta\n- gamma\n");
        let list = find_block(&ast, "list");
        assert_eq!(list["ordered"], false);
        assert_eq!(list["items"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn ordered_list() {
        let ast = parse_checked("1. first\n2. second\n");
        let list = find_block(&ast, "list");
        assert_eq!(list["ordered"], true);
        assert_eq!(list["start"], 1);
    }

    #[test]
    fn no_frontmatter_gives_none_meta() {
        let asset = parse_document("# Plain\n\nA note.\n").unwrap();
        assert!(asset.meta.is_none());
    }

    #[test]
    fn invalid_frontmatter_returns_error() {
        let md = "---\n- list item\n---\n# Body\n";
        assert!(matches!(
            parse_document(md),
            Err(CompileError::InvalidFrontmatter(_))
        ));
    }

    #[test]
    fn site_asset_serializes_with_schema_version() {
        let asset = parse_document(FULL_DOC).unwrap();
        let json: Value = serde_json::from_str(&asset.to_json().unwrap()).unwrap();
        assert_eq!(json["schema"]["major"], SiteAsset::SCHEMA_MAJOR);
        assert_eq!(json["schema"]["minor"], SiteAsset::SCHEMA_MINOR);
        assert!(json["ast"].is_array());
    }

    #[test]
    fn strip_frontmatter_removes_yaml_block() {
        let body = strip_frontmatter(FULL_DOC);
        assert!(!body.contains("title: note_101"));
        assert!(body.contains("# High Frequency Core"));
    }

    #[test]
    fn link_with_attrs() {
        let ast = parse_checked("[datasheet](./rf.pdf){tooltip=docs download=true}\n");
        let para = find_block(&ast, "paragraph");
        let link = find_child(para, "link");
        assert_eq!(link["href"], "./rf.pdf");
        assert_eq!(link["attrs"]["tooltip"], "docs");
        assert_eq!(link["attrs"]["download"], true);
    }

    #[test]
    fn link_without_attrs_still_works() {
        let ast = parse_checked("[text](https://example.com)\n");
        let para = find_block(&ast, "paragraph");
        let link = find_child(para, "link");
        assert_eq!(link["href"], "https://example.com");
    }

    #[test]
    fn image_with_attrs() {
        let ast = parse_checked("![Mixer chain](./mixer.png){width=480 class=diagram}\n");
        let para = find_block(&ast, "paragraph");
        let img = find_child(para, "image");
        assert_eq!(img["src"], "./mixer.png");
        assert_eq!(img["attrs"]["width"], 480);
        assert_eq!(img["attrs"]["class"], "diagram");
    }

    #[test]
    fn blockquote_with_inline_paragraph_children() {
        let ast = parse_checked("> hello **world**\n");
        let blockquote = find_block(&ast, "blockquote");
        let para = find_child(blockquote, "paragraph");
        assert_eq!(children(para)[0]["text"], "hello ");
        assert_eq!(find_child(para, "strong")["t"], "strong");
    }

    #[test]
    fn list_item_with_nested_list() {
        let ast = parse_checked("- item\n  - nested\n");
        let list = find_block(&ast, "list");
        let item = &list["items"].as_array().unwrap()[0];
        let nested = item["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|child| child["t"] == "list")
            .unwrap();
        assert_eq!(nested["ordered"], false);
        assert_eq!(nested["items"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn blockquote_with_fenced_block() {
        let ast = parse_checked("> ```js\n> alert(1)\n> ```\n");
        let blockquote = find_block(&ast, "blockquote");
        let fenced = find_child(blockquote, "fenced");
        assert_eq!(fenced["name"], "js");
        assert_eq!(fenced["raw"], "alert(1)");
    }

    #[test]
    fn gfm_alert_note_blockquote_kind() {
        let ast = parse_checked("> [!NOTE]\n> body\n");
        let blockquote = find_block(&ast, "blockquote");
        assert_eq!(blockquote["kind"], "note");
    }

    #[test]
    fn gfm_alert_warning_blockquote_kind() {
        let ast = parse_checked("> [!WARNING]\n> body\n");
        let blockquote = find_block(&ast, "blockquote");
        assert_eq!(blockquote["kind"], "warning");
    }

    #[test]
    fn inline_math_in_heading_children() {
        let ast = parse_checked("# Sum $x$\n");
        let heading = find_block(&ast, "heading");
        assert_eq!(find_child(heading, "math_inline")["src"], "x");
    }

    #[test]
    fn display_math_between_paragraphs() {
        let ast = parse_checked("One\n\n$$\nA\n$$\n\nTwo\n");
        let first = ast
            .iter()
            .position(|node| {
                node["t"] == "paragraph"
                    && children(node).iter().any(|child| child["text"] == "One")
            })
            .unwrap();
        let math = ast
            .iter()
            .position(|node| node["t"] == "math_block")
            .unwrap();
        let second = ast
            .iter()
            .rposition(|node| {
                node["t"] == "paragraph"
                    && children(node).iter().any(|child| child["text"] == "Two")
            })
            .unwrap();
        assert!(first < math && math < second);
    }

    #[test]
    fn table_with_column_alignment() {
        let ast = parse_checked("| L | C | R |\n| :-- | :-: | --: |\n| a | b | c |\n");
        let table = find_block(&ast, "table");
        assert_eq!(table["align"], json!(["left", "center", "right"]));
    }

    #[test]
    fn table_cell_with_inline_markup() {
        let ast = parse_checked("| H |\n| - |\n| **x** |\n");
        let table = find_block(&ast, "table");
        let row = &table["rows"].as_array().unwrap()[0];
        let cell = &row.as_array().unwrap()[0];
        assert_eq!(find_child(cell, "strong")["t"], "strong");
    }

    #[test]
    fn strikethrough_node_in_paragraph() {
        let ast = parse_checked("~~gone~~\n");
        let para = find_block(&ast, "paragraph");
        assert_eq!(find_child(para, "del")["t"], "del");
    }

    #[test]
    fn superscript_node_in_paragraph() {
        let ast = parse_checked("^up^\n");
        let para = find_block(&ast, "paragraph");
        assert_eq!(find_child(para, "sup")["t"], "sup");
    }

    #[test]
    fn subscript_node_in_paragraph() {
        let ast = parse_checked("~down~\n");
        let para = find_block(&ast, "paragraph");
        assert_eq!(find_child(para, "sub")["t"], "sub");
    }

    #[test]
    fn link_with_title() {
        let ast = parse_checked("[text](url \"title\")\n");
        let para = find_block(&ast, "paragraph");
        let link = find_child(para, "link");
        assert_eq!(link["title"], "title");
    }

    #[test]
    fn image_without_attrs_omits_attrs_field() {
        let ast = parse_checked("![alt](img.png)\n");
        let para = find_block(&ast, "paragraph");
        let image = find_child(para, "image");
        assert_eq!(image["src"], "img.png");
        assert!(image.get("attrs").is_none());
    }

    #[test]
    fn footnote_reference_node() {
        let ast = parse_checked("ref[^1]\n\n[^1]: body\n");
        let para = find_block(&ast, "paragraph");
        assert_eq!(find_child(para, "footnote_ref")["label"], "1");
    }

    #[test]
    fn footnote_definition_block() {
        let ast = parse_checked("ref[^1]\n\n[^1]: body\n");
        let def = find_block(&ast, "footnote_def");
        assert_eq!(def["label"], "1");
        assert_eq!(find_child(def, "paragraph")["t"], "paragraph");
    }

    #[test]
    fn widget_at_start_of_paragraph() {
        let ast = parse_checked(":[LO]{tooltip text=hi} end\n");
        let para = find_block(&ast, "paragraph");
        assert_eq!(children(para)[0]["t"], "widget");
        assert_eq!(children(para)[1]["text"], " end");
    }

    #[test]
    fn widget_at_end_of_paragraph() {
        let ast = parse_checked("start :[LO]{tooltip text=hi}\n");
        let para = find_block(&ast, "paragraph");
        let last = children(para).last().unwrap();
        assert_eq!(last["t"], "widget");
        assert_eq!(last["name"], "tooltip");
    }

    #[test]
    fn multiple_widgets_in_same_paragraph() {
        let ast = parse_checked("A :[X]{w} B :[Y]{z}\n");
        let para = find_block(&ast, "paragraph");
        assert_eq!(
            children(para)
                .iter()
                .filter(|child| child["t"] == "widget")
                .count(),
            2
        );
    }

    #[test]
    fn indented_code_block_uses_empty_name() {
        let ast = parse_checked("    code\n");
        assert_eq!(ast[0]["name"], "");
    }

    #[test]
    fn fenced_block_without_info_has_empty_name() {
        let ast = parse_checked("```\nplain\n```\n");
        assert_eq!(ast[0]["name"], "");
    }

    #[test]
    fn fenced_block_flag_only_attr() {
        let ast = parse_checked("```python flag\nprint(1)\n```\n");
        assert_eq!(ast[0]["name"], "python");
        assert_eq!(ast[0]["attrs"], json!({ "flag": true }));
    }

    #[test]
    fn strip_frontmatter_supports_dots_closing_delimiter() {
        let raw = "---\ntitle: dotted\n...\n# Body\n";
        assert_eq!(strip_frontmatter(raw), "# Body\n");
    }

    #[test]
    fn strip_frontmatter_without_frontmatter_returns_input() {
        let raw = "# Plain\n\nBody\n";
        assert_eq!(strip_frontmatter(raw), raw);
    }

    #[test]
    fn hard_break_node_in_paragraph() {
        let ast = parse_checked("a  \nb\n");
        let para = find_block(&ast, "paragraph");
        assert_eq!(find_child(para, "hard_break")["t"], "hard_break");
    }

    #[test]
    fn site_asset_schema_version_is_2_0() {
        assert_eq!(SiteAsset::SCHEMA_MAJOR, 2);
        assert_eq!(SiteAsset::SCHEMA_MINOR, 0);
    }

    #[test]
    fn site_asset_json_round_trip() {
        let asset = parse_document(FULL_DOC).unwrap();
        let round_trip: SiteAsset = serde_json::from_str(&asset.to_json().unwrap()).unwrap();
        assert_eq!(round_trip, asset);
    }

    #[test]
    fn directive_basic() {
        let ast = parse_checked(":::note\nhello\n:::\n");
        let dir = &ast[0];
        assert_eq!(dir["t"], "directive");
        assert_eq!(dir["name"], "note");
        assert_eq!(dir["children"][0]["t"], "paragraph");
        assert_eq!(dir["children"][0]["children"][0]["text"], "hello");
    }

    #[test]
    fn directive_with_attrs() {
        let ast = parse_checked(":::callout type=warning\nbody\n:::\n");
        let dir = &ast[0];
        assert_eq!(dir["name"], "callout");
        assert_eq!(dir["attrs"]["type"], "warning");
    }

    #[test]
    fn directive_named_close() {
        let ast = parse_checked(":::tabs\nA\n:::/tabs\n");
        let dir = &ast[0];
        assert_eq!(dir["name"], "tabs");
        assert_eq!(dir["children"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn directive_bare_close() {
        let ast = parse_checked(":::tabs\nA\n:::\n");
        let dir = &ast[0];
        assert_eq!(dir["name"], "tabs");
        assert_eq!(dir["children"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn directive_nested() {
        let ast = parse_checked(":::columns\n:::col\nA\n:::\n:::\n");
        let outer = &ast[0];
        assert_eq!(outer["name"], "columns");
        let inner = &outer["children"][0];
        assert_eq!(inner["name"], "col");
    }

    #[test]
    fn directive_fenced_guard() {
        let ast = parse_checked("```\n:::fake\n```\n");
        let fenced = &ast[0];
        assert_eq!(fenced["t"], "fenced");
        assert!(fenced["raw"].as_str().unwrap().contains(":::fake"));
    }

    #[test]
    fn directive_ranges_correct() {
        let ast = parse_checked("A\n\n:::note\nB\n:::\n\nC\n");
        assert_eq!(ast.len(), 3);
        assert_eq!(ast[0]["t"], "paragraph");
        assert_eq!(ast[1]["t"], "directive");
        assert_eq!(ast[2]["t"], "paragraph");
    }

    #[test]
    fn directive_mixed_content() {
        let ast = parse_checked("# Head\n\n:::note\nA\n:::\n\nPara\n");
        assert_eq!(ast[0]["t"], "heading");
        assert_eq!(ast[1]["t"], "directive");
        assert_eq!(ast[2]["t"], "paragraph");
    }

    #[test]
    fn frontmatter_block_list() {
        let asset = parse_document("---\ntags:\n  - a\n  - b\n---\nhi").unwrap();
        assert_eq!(asset.meta.unwrap()["tags"], json!(["a", "b"]));
    }

    #[test]
    fn frontmatter_nested_object() {
        let asset = parse_document("---\nauthor:\n  name: x\n---\nhi").unwrap();
        assert_eq!(asset.meta.unwrap()["author"]["name"], "x");
    }

    #[test]
    fn frontmatter_flow_list() {
        let asset = parse_document("---\ntags: [a, b]\n---\nhi").unwrap();
        assert_eq!(asset.meta.unwrap()["tags"], json!(["a", "b"]));
    }

    #[test]
    fn frontmatter_bool() {
        let asset = parse_document("---\ndraft: true\n---\nhi").unwrap();
        assert_eq!(asset.meta.unwrap()["draft"], true);
    }

    #[test]
    fn frontmatter_int() {
        let asset = parse_document("---\nweight: 5\n---\nhi").unwrap();
        assert_eq!(asset.meta.unwrap()["weight"], 5);
    }

    #[test]
    fn frontmatter_quoted_string() {
        let asset = parse_document("---\ntitle: \"hello: world\"\n---\nhi").unwrap();
        assert_eq!(asset.meta.unwrap()["title"], "hello: world");
    }

    #[test]
    fn widget_across_softbreak() {
        let ast = parse_checked(":[LO]{tooltip\ntext=hi}\n");
        let para = &ast[0];
        let widget = &para["children"][0];
        assert_eq!(widget["t"], "widget");
        assert_eq!(widget["name"], "tooltip");
    }

    fn deep_text(v: &Value) -> String {
        let mut s = v["text"].as_str().unwrap_or("").to_string();
        for c in children(v) {
            s.push_str(&deep_text(c));
        }
        s
    }

    #[test]
    fn inputs_that_crashed_pulldown_cmark_0_13_4_parse() {
        // pulldown-cmark 0.13.4 panicked in `into_offset_iter` on these
        // (a list item holding a reference definition, then a tab-indented
        // blank line). Fixed upstream in 0.13.6, which Cargo.toml now requires.
        for md in ["+ [r]: /u\n\t   ", "- [r]: /u\n\t\t"] {
            let (ast, _) = parse_body_with_diagnostics(md);
            assert_eq!(ast[0]["t"], "list", "{md:?}");
        }
    }

    #[test]
    fn widget_nesting_is_capped_and_deeper_openers_are_literal() {
        let depth = 40;
        let md = format!(
            "{}x{}
",
            ":[".repeat(depth),
            "]{k}".repeat(depth)
        );
        let ast = parse_checked(&md);
        let mut levels = 0;
        let mut node = &ast[0]["children"][0];
        while node["t"] == "widget" {
            levels += 1;
            node = &node["children"][0];
        }
        assert_eq!(levels, 32, "widgets nest at most 32 deep");
        // The 8 extra openers survive as literal text in the innermost widget.
        assert!(
            deep_text(&ast[0]).contains(":[:[:[:[:[:[:[:[x"),
            "{}",
            deep_text(&ast[0])
        );
    }

    #[test]
    fn attribute_blocks_longer_than_the_cap_are_not_attributes() {
        let long = "a".repeat(crate::parser::attrs::MAX_ATTR_BLOCK_LEN);
        let ast = parse_checked(&format!(
            ":[x]{{k t=\"{long}\"}}
"
        ));
        assert_eq!(
            ast[0]["children"][0]["t"], "text",
            "over-long block is literal"
        );
        let ok = "a".repeat(100);
        let ast = parse_checked(&format!(
            ":[x]{{k t=\"{ok}\"}}
"
        ));
        assert_eq!(ast[0]["children"][0]["t"], "widget");
        assert_eq!(ast[0]["children"][0]["attrs"]["t"], ok);
    }

    #[test]
    fn many_directives_keep_document_order() {
        let md: String = (0..300)
            .map(|i| {
                format!(
                    ":::d
{i}
:::

p{i}

"
                )
            })
            .collect();
        let ast = parse_checked(&md);
        assert_eq!(ast.len(), 600);
        for (i, pair) in ast.chunks(2).enumerate() {
            assert_eq!(pair[0]["t"], "directive");
            assert_eq!(deep_text(&pair[0]), i.to_string());
            assert_eq!(deep_text(&pair[1]), format!("p{i}"));
        }
    }

    #[test]
    fn link_attrs_remainder() {
        let ast = parse_checked("[text](url){key=val} more\n");
        let para = &ast[0];
        let children = para["children"].as_array().unwrap();
        assert_eq!(children[0]["t"], "link");
        assert_eq!(children[0]["attrs"]["key"], "val");
        assert_eq!(children[1]["text"], " more");
    }

    // -----------------------------------------------------------------------
    // TASK-CORE-02 v2.0 hardening tests
    // -----------------------------------------------------------------------

    #[test]
    fn fenced_and_directive_no_whitespace_attrs_and_typed_values() {
        let md = "```rust{linenos #c1 .dark .mono highlight=[1, 3, \"a b\"] ratio=1.5 flag=\"true\"}\nlet x = 1;\n```\n\n:::tabs{#main .wide cols=2 open=true label='a \"b\"'}\ninner\n:::\n";
        let ast = parse_checked(md);
        let fenced = &ast[0];
        assert_eq!(fenced["t"], "fenced");
        assert_eq!(fenced["name"], "rust");
        assert_eq!(fenced["id"], "c1");
        assert_eq!(fenced["classes"], json!(["dark", "mono"]));
        assert_eq!(fenced["attrs"]["linenos"], true);
        assert_eq!(fenced["attrs"]["highlight"], json!(["1", "3", "a b"]));
        assert_eq!(fenced["attrs"]["ratio"], 1.5);
        assert_eq!(fenced["attrs"]["flag"], "true");

        let dir = &ast[1];
        assert_eq!(dir["t"], "directive");
        assert_eq!(dir["name"], "tabs");
        assert_eq!(dir["id"], "main");
        assert_eq!(dir["classes"], json!(["wide"]));
        assert_eq!(dir["attrs"]["cols"], 2);
        assert_eq!(dir["attrs"]["open"], true);
        assert_eq!(dir["attrs"]["label"], "a \"b\"");
    }

    #[test]
    fn heading_bare_flag_becomes_true_not_null() {
        let ast = parse_checked("# Title { #hid .hcls toc count=3 ratio=2.5 flag=\"false\" }\n");
        let h = find_block(&ast, "heading");
        assert_eq!(h["id"], "hid");
        assert_eq!(h["classes"], json!(["hcls"]));
        assert_eq!(h["attrs"]["toc"], true);
        assert_eq!(h["attrs"]["count"], 3);
        assert_eq!(h["attrs"]["ratio"], 2.5);
        assert_eq!(h["attrs"]["flag"], "false");
    }

    #[test]
    fn directive_mismatched_close_ignored_and_unclosed_unwinds() {
        let ast = parse_checked(":::note\n# H\n\n:::/other\n\nB\n:::\n");
        assert_eq!(ast.len(), 1);
        assert_eq!(ast[0]["t"], "directive");
        assert_eq!(ast[0]["name"], "note");
        assert_eq!(ast[0]["children"][0]["t"], "heading");
        assert_eq!(ast[0]["children"][1]["children"][0]["text"], ":::/other");
        assert_eq!(ast[0]["children"][2]["children"][0]["text"], "B");

        let unclosed = parse_checked(":::note\n> quoted\n\n:::unclosed\nstill plain\n");
        assert!(unclosed.iter().all(|b| b["t"] != "directive"));
    }

    #[test]
    fn directive_inside_blockquote_and_list_items() {
        let md = "> :::note\n> quoted body\n> :::\n>\n> after\n\n- :::tip\n  item directive\n  :::\n\n10. intro\n    :::warning\n    deep item\n    :::\n";
        let ast = parse_checked(md);
        let bq = &ast[0];
        assert_eq!(bq["t"], "blockquote");
        assert_eq!(bq["children"][0]["t"], "directive");
        assert_eq!(bq["children"][0]["name"], "note");
        assert_eq!(
            bq["children"][0]["children"][0]["children"][0]["text"],
            "quoted body"
        );
        assert_eq!(bq["children"][1]["t"], "paragraph");

        let ul = &ast[1];
        assert_eq!(ul["t"], "list");
        let li_dir = &ul["items"][0]["children"][0];
        assert_eq!(li_dir["t"], "directive");
        assert_eq!(li_dir["name"], "tip");

        let ol = &ast[2];
        assert_eq!(ol["t"], "list");
        assert_eq!(ol["start"], 10);
        assert_eq!(ol["items"][0]["children"][1]["t"], "directive");
        assert_eq!(ol["items"][0]["children"][1]["name"], "warning");
    }

    #[test]
    fn directive_nested_doc_relative_ranges_and_indented_fence_guard() {
        let body =
            "Lead\n\n:::outer\n:::inner\nhi :[w]{badge}\n:::\n:::\n\n    :::not_a_directive\n";
        let ast = parse_checked(body);
        let outer = &ast[1];
        assert_eq!(outer["t"], "directive");
        let orng = outer["range"].as_array().unwrap();
        let ostart = orng[0].as_u64().unwrap() as usize;
        let oend = orng[1].as_u64().unwrap() as usize;
        assert!(body[ostart..oend].starts_with(":::outer"));
        assert!(body[ostart..oend].trim_end().ends_with(":::"));

        let inner = &outer["children"][0];
        let irng = inner["range"].as_array().unwrap();
        let istart = irng[0].as_u64().unwrap() as usize;
        let iend = irng[1].as_u64().unwrap() as usize;
        assert!(body[istart..iend].starts_with(":::inner"));

        let widget = find_child(&inner["children"][0], "widget");
        let wrng = widget["range"].as_array().unwrap();
        let wstart = wrng[0].as_u64().unwrap() as usize;
        let wend = wrng[1].as_u64().unwrap() as usize;
        assert_eq!(&body[wstart..wend], ":[w]{badge}");

        assert_eq!(ast[2]["t"], "fenced");
        assert_eq!(ast[2]["name"], "");
    }

    #[test]
    fn widget_rich_inline_nested_brackets_and_nested_widget() {
        let md =
            "Click :[**bold** `code` and :[nested [x]]{badge}]{tooltip #t1 .pill text=\"a {b}\"}\n";
        let ast = parse_checked(md);
        let para = find_block(&ast, "paragraph");
        let w = find_child(para, "widget");
        assert_eq!(w["name"], "tooltip");
        assert_eq!(w["id"], "t1");
        assert_eq!(w["classes"], json!(["pill"]));
        assert_eq!(w["attrs"]["text"], "a {b}");
        assert_eq!(find_child(w, "strong")["t"], "strong");
        assert_eq!(find_child(w, "code_span")["text"], "code");
        let inner = find_child(w, "widget");
        assert_eq!(inner["name"], "badge");
        assert_eq!(inner["children"][0]["text"], "nested [x]");
    }

    #[test]
    fn widget_unclosed_or_empty_braces_unwind_safely() {
        let ast = parse_checked("A :[**unclosed**\n\nB :[empty]{}\n\nC :[missing_close\n");
        assert_eq!(ast.len(), 3);
        assert_eq!(children(&ast[0])[0]["text"], "A :[");
        assert_eq!(find_child(&ast[0], "strong")["t"], "strong");
        assert_eq!(children(&ast[1])[0]["text"], "B :[empty]{}");
        assert_eq!(children(&ast[2])[0]["text"], "C :[missing_close");
    }

    #[test]
    fn widget_crlf_softbreak_exact_ranges() {
        let body = "A :[hello\r\nworld]{tooltip} B\r\n";
        let ast = parse_checked(body);
        let para = find_block(&ast, "paragraph");
        let w = find_child(para, "widget");
        let wr = w["range"].as_array().unwrap();
        let slice = &body[wr[0].as_u64().unwrap() as usize..wr[1].as_u64().unwrap() as usize];
        assert_eq!(slice, ":[hello\r\nworld]{tooltip}");
        assert_eq!(w["children"][0]["text"], "hello\nworld");
    }

    #[test]
    fn link_and_image_balanced_attrs_and_spaced_braces() {
        let ast = parse_checked(
            "[go](https://x.test){#l1 .btn .primary tooltip=\"a } b\" n=42}\n\n![pic](a.png){#i1 .hero} and [Plain](./doc.pdf) {not attrs}\n",
        );
        let link = find_child(&ast[0], "link");
        assert_eq!(link["id"], "l1");
        assert_eq!(link["classes"], json!(["btn", "primary"]));
        assert_eq!(link["attrs"]["tooltip"], "a } b");
        assert_eq!(link["attrs"]["n"], 42);

        let img = find_child(&ast[1], "image");
        assert_eq!(img["id"], "i1");
        assert_eq!(img["classes"], json!(["hero"]));

        let plain_link = find_child(&ast[1], "link");
        assert!(plain_link.get("attrs").is_none());
        assert!(children(&ast[1]).iter().any(|c| {
            c.get("text")
                .and_then(Value::as_str)
                .is_some_and(|s| s.contains("{not attrs}"))
        }));
    }

    #[test]
    fn hr_math_block_in_blockquote_and_raw_html_preserved() {
        let ast = parse_checked(
            "> ---\n>\n> $$\n> x + 1\n> $$\n\n<div>block html</div>\n\ninline <span>hi</span> end\n",
        );
        let bq = &ast[0];
        assert_eq!(bq["t"], "blockquote");
        assert_eq!(find_child(bq, "hr")["t"], "hr");
        assert_eq!(find_child(bq, "math_block")["src"], "\nx + 1\n");

        let hb = find_block(&ast, "html_block");
        assert!(
            hb["html"]
                .as_str()
                .unwrap()
                .contains("<div>block html</div>")
        );

        let para = ast.last().unwrap();
        assert_eq!(find_child(para, "raw_html")["html"], "<span>");
    }

    #[test]
    fn attribute_helpers_parse_fence_info_and_tokens() {
        let (name, attrs) =
            crate::parser::attrs::parse_info_and_attrs("python{execute=true #c1 .hl}");
        assert_eq!(name, "python");
        assert_eq!(attrs.attrs.get("execute"), Some(&json!(true)));
        assert_eq!(attrs.id.as_deref(), Some("c1"));
        assert_eq!(
            crate::parser::attrs::tokenize_attrs("a='hello world' b=2"),
            vec!["a=hello world", "b=2"]
        );
    }

    #[test]
    #[cfg(target_arch = "wasm32")]
    fn get_ast_returns_json_array() {
        let json_str = crate::get_ast("hi".into());
        let val: Value = serde_json::from_str(&json_str).unwrap();
        assert!(val.is_array());
    }

    // -----------------------------------------------------------------------
    // Re-export tests for native validators at crate root
    // -----------------------------------------------------------------------

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn crate_root_and_module_validate_agree() {
        let asset = crate::json::SiteAsset::new(None, vec![]);
        let s = asset.to_json().unwrap();
        // crate root re-export
        assert!(crate::validate_asset_json_str(&s).is_ok());
        // module function
        assert!(crate::json::validate_asset_json_str(&s).is_ok());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn crate_root_read_and_validate_errs_on_bad_file() {
        let mut path = std::env::temp_dir();
        path.push("markplus_core_nonexistent_reexport_123.json");
        let res = crate::read_and_validate_asset(&path);
        assert!(res.is_err());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn crate_root_validate_rejects_invalid_json() {
        let bad = "{ not json }";
        let res = crate::validate_asset_json_str(bad);
        assert!(res.is_err());
    }

    // -----------------------------------------------------------------------
    // Review Findings #1 - #11 Regression Tests
    // -----------------------------------------------------------------------

    #[test]
    fn review_1_widget_syntax_inside_code_and_html_blocks_preserved() {
        let md = "```md\nPress :[Ctrl]{kbd} now\n```\n\n<div>\n:[Not]{widget}\n</div>\n\n~~~txt\n:[Also]{raw}\n~~~\n";
        let ast = parse_checked(md);
        assert_eq!(ast[0]["t"], "fenced");
        assert_eq!(ast[0]["raw"], "Press :[Ctrl]{kbd} now");
        assert_eq!(ast[1]["t"], "html_block");
        assert!(ast[1]["html"].as_str().unwrap().contains(":[Not]{widget}"));
        assert_eq!(ast[2]["t"], "fenced");
        assert_eq!(ast[2]["raw"], ":[Also]{raw}");
    }

    #[test]
    fn review_2_directive_in_list_with_blockquote_utf8_no_panic_no_truncation() {
        let md1 = "- :::note\n  > aé\n  :::\n";
        let ast1 = parse_checked(md1);
        let li1 = &ast1[0]["items"][0]["children"][0];
        assert_eq!(li1["t"], "directive");
        assert_eq!(li1["children"][0]["t"], "blockquote");
        assert_eq!(
            li1["children"][0]["children"][0]["children"][0]["text"],
            "aé"
        );

        let md2 = "- :::note\n  > hello\n  :::\n";
        let ast2 = parse_checked(md2);
        let bq2 = &ast2[0]["items"][0]["children"][0]["children"][0];
        assert_eq!(bq2["children"][0]["children"][0]["text"], "hello");

        let md3 = "1. :::note\n> $$日本{";
        let (ast3, diags3) = parse_checked_with_diags(md3);
        assert!(!ast3.is_empty());
        assert!(diags3.iter().any(|d| d.code == "directive.unclosed"));
    }

    #[test]
    fn review_3_html_comments_and_blocks_guard_directives() {
        let comment_md = "<!--\n:::note\nsecret\n:::\n-->\n";
        let ast1 = parse_checked(comment_md);
        assert_eq!(ast1.len(), 1);
        assert_eq!(ast1[0]["t"], "html_block");
        assert!(ast1[0]["html"].as_str().unwrap().contains(":::note"));

        let div_md = "<div>\n:::note\nx\n:::\n</div>\n";
        let ast2 = parse_checked(div_md);
        assert_eq!(ast2.len(), 1);
        assert_eq!(ast2[0]["t"], "html_block");
        assert!(ast2[0]["html"].as_str().unwrap().contains("<div>"));
        assert!(ast2[0]["html"].as_str().unwrap().contains(":::note"));
        assert!(!ast2[0]["html"].as_str().unwrap().contains("<!--"));
    }

    #[test]
    fn review_4_unclosed_directive_no_deflist_and_variable_colon_fence() {
        let (unclosed_ast, diags) = parse_checked_with_diags("A\n:::note\nbody\n");
        assert!(unclosed_ast.iter().all(|b| b["t"] != "definition_list"));
        assert!(diags.iter().any(|d| d.code == "directive.unclosed"));

        let colon4 = "::::outer\n:::inner\nhi\n:::\n::::\n";
        let ast4 = parse_checked(colon4);
        assert_eq!(ast4[0]["t"], "directive");
        assert_eq!(ast4[0]["name"], "outer");
        assert_eq!(ast4[0]["children"][0]["t"], "directive");
        assert_eq!(ast4[0]["children"][0]["name"], "inner");

        let bare4 = parse_checked("::::\n");
        assert_eq!(bare4[0]["t"], "paragraph");
        assert_eq!(bare4[0]["children"][0]["text"], "::::");

        let rescue_md = ":::outer\n:::inner\nsaved\n:::\ntail\n";
        let (rescued_ast, r_diags) = parse_checked_with_diags(rescue_md);
        assert!(r_diags.iter().any(|d| d.code == "directive.unclosed"));
        assert!(
            rescued_ast
                .iter()
                .any(|b| b["t"] == "directive" && b["name"] == "inner")
        );
        assert!(rescued_ast.iter().all(|b| b["t"] != "definition_list"));
    }

    #[test]
    fn review_5_display_math_in_inline_contexts_normalizes_to_math_inline() {
        let (h_ast, h_diags) = parse_checked_with_diags("# T $$x$$\n");
        let h = &h_ast[0];
        assert_eq!(h["t"], "heading");
        assert_eq!(find_child(h, "math_inline")["src"], "x");
        assert!(h_diags.iter().any(|d| d.code == "math.inline_fallback"));

        let (s_ast, s_diags) = parse_checked_with_diags("**$$x$$**\n");
        let strong = find_child(&s_ast[0], "strong");
        assert_eq!(find_child(strong, "math_inline")["src"], "x");
        assert!(s_diags.iter().any(|d| d.code == "math.inline_fallback"));

        let (t_ast, _) = parse_checked_with_diags("| H |\n| - |\n| $$y$$ |\n");
        let cell = &t_ast[0]["rows"][0][0];
        assert_eq!(find_child(cell, "math_inline")["src"], "y");
    }

    #[test]
    fn review_6_unified_attrs_headings_widgets_links_with_escapes_and_md_chars() {
        let h_ast = parse_checked("# Heading {title=\"a b\" #hid .hcls n=7}\n");
        assert_eq!(h_ast[0]["id"], "hid");
        assert_eq!(h_ast[0]["classes"], json!(["hcls"]));
        assert_eq!(h_ast[0]["attrs"]["title"], "a b");
        assert_eq!(h_ast[0]["attrs"]["n"], 7);

        let h_escaped = parse_checked("# Literal \\{#not-id\\}\n");
        assert!(h_escaped[0].get("id").is_none());

        let w_ast =
            parse_checked("Press :[x]{tip text=\"*bold*\" esc=\"say \\\"hi\\\"\"} and *later*\n");
        let p_children = children(&w_ast[0]);
        let w = &p_children[1];
        assert_eq!(w["t"], "widget");
        assert_eq!(w["attrs"]["text"], "*bold*");
        assert_eq!(w["attrs"]["esc"], "say \"hi\"");
        let star_ast = parse_checked(":[x]{tip text=\"*\"} and *later*\n");
        assert_eq!(find_child(&star_ast[0], "widget")["attrs"]["text"], "*");
        assert!(
            find_child(&star_ast[0], "em")["children"][0]["text"] == "later",
            "unexpected star_ast: {:?}",
            star_ast
        );
        let swallowed_star = parse_checked(":[x]{tip text=\" *b\"} and a* c\n");
        assert_eq!(
            find_child(&swallowed_star[0], "widget")["attrs"]["text"],
            " *b"
        );
        assert!(
            children(&swallowed_star[0]).iter().any(|c| {
                c.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.contains("a* c"))
            }),
            "unexpected swallowed_star: {:?}",
            swallowed_star
        );

        let l_ast = parse_checked("[go](u){msg=\"say \\\"hi\\\" *x*\"}\n");
        let link = find_child(&l_ast[0], "link");
        assert_eq!(link["attrs"]["msg"], "say \"hi\" *x*");
    }

    #[test]
    fn review_7_lossless_number_coercion() {
        let ast = parse_checked(
            "```rs zip=02134 version=1.10 big=12345678901234567890 num=42 neg=-7 flt=1.5\ncode\n```\n",
        );
        let attrs = &ast[0]["attrs"];
        assert_eq!(attrs["zip"], "02134");
        assert_eq!(attrs["version"], "1.10");
        assert_eq!(attrs["big"], "12345678901234567890");
        assert_eq!(attrs["num"], 42);
        assert_eq!(attrs["neg"], -7);
        assert_eq!(attrs["flt"], 1.5);
    }

    #[test]
    fn review_8_widget_name_validation_and_quoted_hash() {
        let (ast, diags) = parse_checked_with_diags(":[x]{#id kbd}\n");
        assert!(children(&ast[0]).iter().all(|c| c["t"] != "widget"));
        assert!(diags.iter().any(|d| d.code == "widget.invalid_attrs"));

        let q_ast = parse_checked(":[x]{w label=\"#notid\" \"#also_not\"}\n");
        let w = find_child(&q_ast[0], "widget");
        assert!(w.get("id").is_none());
        assert_eq!(w["attrs"]["label"], "#notid");
        assert_eq!(w["attrs"]["#also_not"], true);
    }

    #[test]
    fn review_9_deep_nesting_linear_and_max_depth_capped() {
        let mut s = String::new();
        for i in 0..80 {
            s.push_str(&format!(":::d{i}\n"));
        }
        s.push_str("core\n");
        for _ in 0..80 {
            s.push_str(":::\n");
        }
        let (ast, diags) = parse_checked_with_diags(&s);
        assert!(diags.iter().any(|d| d.code == "directive.max_depth"));
        assert!(!ast.is_empty());
    }

    #[test]
    fn review_10_tabs_and_bom_handling() {
        let tab_md = ">\t:::note\n>\thi\n>\t:::\n\n-\t:::tip\n\tbody\n\t:::\n";
        let ast = parse_checked(tab_md);
        assert_eq!(ast[0]["t"], "blockquote");
        assert_eq!(ast[0]["children"][0]["t"], "directive");
        assert_eq!(ast[0]["children"][0]["name"], "note");
        assert_eq!(ast[1]["t"], "list");
        assert_eq!(ast[1]["items"][0]["children"][0]["t"], "directive");
        assert_eq!(ast[1]["items"][0]["children"][0]["name"], "tip");

        let bom_doc = "\u{FEFF}---\ntitle: BomDoc\n---\n# Hi\n";
        let out = parse_document_with_diagnostics(bom_doc).unwrap();
        assert_eq!(out.asset.meta.unwrap()["title"], "BomDoc");
        assert_eq!(out.asset.ast[0]["t"], "heading");
        assert!(
            out.diagnostics
                .iter()
                .any(|d| d.code == "frontmatter.bom_stripped")
        );
    }

    #[test]
    fn review_11_diagnostics_emitted_on_fallbacks() {
        let (_, d1) = parse_body_with_diagnostics(":::open\nbody\n");
        assert!(d1.iter().any(|d| d.code == "directive.unclosed"));
        let (_, d2) = parse_body_with_diagnostics(":::open\n:::/wrong\n:::\n");
        assert!(d2.iter().any(|d| d.code == "directive.mismatched_close"));
        let (_, d3) = parse_body_with_diagnostics(":[broken");
        assert!(d3.iter().any(|d| d.code == "widget.unclosed"));
        // Clean parse produces zero diagnostics
        let (_, clean) = parse_body_with_diagnostics("# Clean\n\n:::note\nok\n:::\n");
        assert!(clean.is_empty());
        // Public parse_body wrapper parity
        assert_eq!(parse_body("# Clean\n").len(), 1);
    }

    // -----------------------------------------------------------------------
    // Review round 2 regression tests
    // -----------------------------------------------------------------------

    fn text_of(node: &Value) -> String {
        children(node)
            .iter()
            .filter_map(|c| c["text"].as_str())
            .collect()
    }

    #[test]
    fn review2_widget_at_line_start_continues_paragraph() {
        let ast = parse_checked("a\n:[x]{kbd}\n");
        assert_eq!(ast.len(), 1, "must stay one paragraph: {ast:?}");
        assert_eq!(ast[0]["t"], "paragraph");
        assert_eq!(ast[0]["range"], json!([0, 12]));
        let kids = children(&ast[0]);
        assert_eq!(kids[0]["text"], "a\n");
        assert_eq!(kids[1]["t"], "widget");
        assert_eq!(kids[1]["name"], "kbd");
        assert_eq!(kids[1]["range"], json!([2, 11]));

        // Same inside a blockquote and a list item
        let bq = parse_checked("> a\n> :[x]{kbd}\n");
        assert_eq!(children(&bq[0]).len(), 1);
        assert_eq!(children(&children(&bq[0])[0])[1]["t"], "widget");
        let li = parse_checked("- a\n  :[x]{kbd}\n");
        let item = &li[0]["items"][0];
        assert!(children(item).iter().any(|c| c["t"] == "widget"));
        assert!(children(item).iter().all(|c| c["t"] != "definition_list"));

        // Any other `:x` continuation line stays paragraph text
        let ast = parse_checked("Ratio\n:: odd\n");
        assert_eq!(ast.len(), 1);
        assert_eq!(text_of(&ast[0]), "Ratio\n:: odd");
    }

    #[test]
    fn review2_genuine_definition_list_survives_false_marker() {
        let md = "Apple\n: a fruit\n\nRatio\n:: odd\n";
        let ast = parse_checked(md);
        assert_eq!(ast.len(), 2, "{ast:?}");
        assert_eq!(ast[0]["t"], "definition_list");
        let items = ast[0]["items"].as_array().unwrap();
        assert_eq!(items[0]["t"], "_def_title");
        assert_eq!(text_of(&items[0]), "Apple");
        assert_eq!(items[1]["t"], "_def_body");
        assert_eq!(text_of(&items[1]), "a fruit");
        assert_eq!(ast[1]["t"], "paragraph");
        assert_eq!(text_of(&ast[1]), "Ratio\n:: odd");

        // The list ends at its last item, not over the paragraph pulldown-cmark looked ahead into
        let list_end = ast[0]["range"][1].as_u64().unwrap();
        let para_start = ast[1]["range"][0].as_u64().unwrap();
        assert!(list_end <= para_start, "{ast:?}");

        // Plain definition lists are unaffected
        let ast = parse_checked("A\n: one\n\nB\n: two\n");
        assert_eq!(ast.len(), 1);
        assert_eq!(ast[0]["items"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn review2_guarded_colon_restored_in_every_raw_context() {
        let ast = parse_checked("```\n:x\n```\n");
        assert_eq!(ast[0]["raw"], ":x");

        let ast = parse_checked("    code\n    :x\n");
        assert_eq!(ast[0]["raw"], "code\n:x");

        let ast = parse_checked("<div>\n:x\n</div>\n");
        assert_eq!(ast[0]["html"], "<div>\n:x\n</div>\n");

        let ast = parse_checked("`a\n:b`\n");
        assert!(
            children(&ast[0])[0]["text"]
                .as_str()
                .unwrap()
                .contains(":b")
        );

        let ast = parse_checked("[l](u \"t\n:x\")\n");
        assert_eq!(children(&ast[0])[0]["title"], "t\n:x");

        let ast = parse_checked("$a\n:b$\n");
        assert!(children(&ast[0])[0]["src"].as_str().unwrap().contains(":b"));

        // A control character already present in the source is preserved verbatim
        let ast = parse_checked("\u{1}a\n:x\n");
        assert_eq!(text_of(&ast[0]), "\u{1}a\n:x");
    }

    #[test]
    fn review2_table_alignment_rows_still_parse() {
        let ast = parse_checked("| a | b |\n|:--|--:|\n| 1 | 2 |\n");
        assert_eq!(ast[0]["t"], "table");
        assert_eq!(ast[0]["align"], json!(["left", "right"]));

        let ast = parse_checked("a | b\n:-- | :-:\n1 | 2\n");
        assert_eq!(ast[0]["t"], "table");
        assert_eq!(ast[0]["align"], json!(["left", "center"]));
    }

    #[test]
    fn review2_type7_html_blocks_guard_directives() {
        for md in [
            "<span>\n:::note\nx\n:::\n</span>\n",
            "<my-el a=\"1\" b='2' c=d e>\n:::note\nx\n:::\n</my-el>\n",
            "<x-card/>\n:::note\nx\n:::\n",
            "</span>\n:::note\nx\n:::\n",
        ] {
            let ast = parse_checked(md);
            assert_eq!(ast.len(), 1, "{md:?} -> {ast:?}");
            assert_eq!(ast[0]["t"], "html_block");
            let html = ast[0]["html"].as_str().unwrap();
            assert!(html.contains(":::note"), "{md:?} -> {html:?}");
            assert!(!html.contains("<!--"), "mask leaked: {html:?}");
        }
        // CommonMark: type 7 excludes `pre`/`script`/`style`/`textarea`, so a
        // lone `</pre>` line is paragraph text and the directive still opens.
        let ast = parse_checked("</pre>\n:::note\nx\n:::\n");
        assert_eq!(ast[0]["t"], "paragraph");
        assert_eq!(ast[1]["t"], "directive");
    }

    #[test]
    fn review2_type7_html_cannot_interrupt_paragraph_or_be_inline() {
        // `<span>` after paragraph text is inline HTML, so the directive is still recognised
        let ast = parse_checked("text\n<span>\n:::note\nx\n:::\n");
        assert_eq!(ast[0]["t"], "paragraph");
        assert_eq!(ast[1]["t"], "directive");

        // A tag followed by more content on the line is not a type-7 start
        let ast = parse_checked("<span>hi</span>\n:::note\nx\n:::\n");
        assert_eq!(ast[0]["t"], "paragraph");
        assert_eq!(ast[1]["t"], "directive");

        // After a heading or blank line, a type-7 tag line does start an HTML block
        let ast = parse_checked("# H\n<span>\n:::note\n:::\n");
        assert_eq!(ast[1]["t"], "html_block");
        assert!(ast.iter().all(|b| b["t"] != "directive"));
    }

    #[test]
    fn review2_leaving_a_container_ends_fence_and_html_guards() {
        // A fence inside a blockquote ends when a line leaves the blockquote, so the
        // following root-level directive must be recognised.
        let ast = parse_checked("> ```\n> :::note\nout\n\n:::note\nx\n:::\n");
        assert_eq!(ast[0]["t"], "blockquote");
        assert_eq!(children(&ast[0])[0]["t"], "fenced");
        assert_eq!(children(&ast[0])[0]["raw"], ":::note");
        assert_eq!(ast.last().unwrap()["t"], "directive");

        // An HTML block inside a list item ends when an unindented line leaves the item;
        // the later tab-indented `:::x` is then root-level indented code, not a directive.
        let ast = parse_checked("- <x>\n本\n\n\t:::x\n  :::\n");
        assert_eq!(ast[0]["t"], "list");
        assert_eq!(ast[1]["t"], "paragraph");
        assert_eq!(ast[2]["t"], "fenced");
        assert_eq!(ast[2]["raw"], ":::x");
        assert!(ast.iter().all(|b| b["t"] != "directive"), "{ast:?}");

        // Content that stays inside the list item keeps the HTML guard active
        let ast = parse_checked("- <x>\n  :::note\n  :::\n");
        let item = &ast[0]["items"][0];
        assert_eq!(children(item)[0]["t"], "html_block");
        assert!(
            children(item)[0]["html"]
                .as_str()
                .unwrap()
                .contains(":::note")
        );
    }

    #[test]
    fn review2_fence_info_attrs_read_from_raw_source() {
        let ast = parse_checked("```rust title=\"a\\\"b\"\nx\n```\n");
        assert_eq!(ast[0]["name"], "rust");
        assert_eq!(ast[0]["attrs"]["title"], "a\"b");

        let ast = parse_checked("~~~py {#s .c note=\"x\\\"y\"}\nx\n~~~\n");
        assert_eq!(ast[0]["id"], "s");
        assert_eq!(ast[0]["classes"], json!(["c"]));
        assert_eq!(ast[0]["attrs"]["note"], "x\"y");

        // Inside a blockquote
        let ast = parse_checked("> ```rust {#a title=\"p\\\"q\"}\n> x\n> ```\n");
        let fenced = &children(&ast[0])[0];
        assert_eq!(fenced["id"], "a");
        assert_eq!(fenced["attrs"]["title"], "p\"q");

        // The name keeps CommonMark escape resolution; a bare name is unchanged
        let ast = parse_checked("```c\\+\\+ {.x}\nx\n```\n");
        assert_eq!(ast[0]["name"], "c++");
        assert_eq!(ast[0]["classes"], json!(["x"]));
        let ast = parse_checked("```rust\nx\n```\n");
        assert_eq!(ast[0]["name"], "rust");
        assert!(ast[0].get("attrs").is_none());
    }

    #[test]
    fn review2_nested_directives_keep_following_ranges_exact() {
        for md in [
            ":::a\n:::b\nx\n:::\n:::\n\nafter\n",
            "::::a\n:::b\nx\n:::/b\n::::\n\nafter\n",
            "- :::a\n  :::b\n  x\n  :::\n  :::\n\nafter\n",
            "> :::a\n> :::b\n> x\n> :::\n> :::\n\nafter\n",
            ":::note\n> :::inner\n:::/note\n\nafter\n",
        ] {
            let ast = parse_checked(md);
            let last = ast.last().unwrap();
            let at = md.find("after").unwrap() as u64;
            assert_eq!(last["t"], "paragraph", "{md:?}");
            assert_eq!(last["range"][0].as_u64().unwrap(), at, "{md:?} -> {ast:?}");
            let text = &children(last)[0];
            assert_eq!(text["range"], json!([at, at + 5]), "{md:?}");
        }
    }

    // -----------------------------------------------------------------------
    // TASK-CORE-03: CorePlugin trait & CorePluginRegistry tests
    // -----------------------------------------------------------------------

    struct MockTocPlugin;

    impl CorePlugin for MockTocPlugin {
        fn name(&self) -> &'static str {
            "toc"
        }

        fn transform(
            &self,
            asset: &mut SiteAsset,
            ctx: &CorePluginContext<'_>,
        ) -> Result<(), PluginError> {
            let mut entries = Vec::new();
            for block in &asset.ast {
                if block["t"] == "heading" {
                    let level = block["level"].as_u64().unwrap_or(1);
                    let text: String = block["children"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|c| c.get("text").and_then(Value::as_str))
                                .collect::<String>()
                        })
                        .unwrap_or_default();
                    entries.push(json!({ "level": level, "text": text }));
                }
            }
            let pdata = crate::plugin::ensure_plugin_data(asset);
            pdata.insert("toc".into(), Value::Array(entries));
            if let Some(src) = ctx.source_path {
                pdata.insert(
                    "source".into(),
                    Value::String(src.to_string_lossy().into_owned()),
                );
            }
            if let Some(root) = ctx.root_dir {
                pdata.insert(
                    "root".into(),
                    Value::String(root.to_string_lossy().into_owned()),
                );
            }
            pdata.insert("max_depth".into(), json!(ctx.options.max_include_depth));
            Ok(())
        }
    }

    struct MockEnrichNodesPlugin {
        tag: &'static str,
    }

    impl CorePlugin for MockEnrichNodesPlugin {
        fn name(&self) -> &'static str {
            "enrich"
        }

        fn transform(
            &self,
            asset: &mut SiteAsset,
            _ctx: &CorePluginContext<'_>,
        ) -> Result<(), PluginError> {
            fn walk(val: &mut Value, tag: &str) {
                if let Some(obj) = val.as_object_mut()
                    && let Some(t) = obj.get("t").and_then(Value::as_str)
                    && matches!(t, "fenced" | "directive" | "widget")
                    && let Some(data) = crate::plugin::ensure_node_data(val)
                {
                    data.insert("tag".into(), json!(tag));
                }
                match val {
                    Value::Array(arr) => {
                        for item in arr {
                            walk(item, tag);
                        }
                    }
                    Value::Object(obj) => {
                        for (k, v) in obj {
                            if k != "data" && (v.is_array() || v.is_object()) {
                                walk(v, tag);
                            }
                        }
                    }
                    _ => {}
                }
            }

            let saw_toc = asset
                .plugin_data
                .as_ref()
                .and_then(|m| m.get("toc"))
                .is_some();
            crate::plugin::ensure_plugin_data(asset).insert("saw_toc".into(), json!(saw_toc));
            for block in &mut asset.ast {
                walk(block, self.tag);
            }
            Ok(())
        }
    }

    struct FailingPlugin(&'static str, bool);

    impl CorePlugin for FailingPlugin {
        fn name(&self) -> &'static str {
            self.0
        }

        fn transform(
            &self,
            _asset: &mut SiteAsset,
            _ctx: &CorePluginContext<'_>,
        ) -> Result<(), PluginError> {
            if self.1 {
                Err(PluginError::message("unnamed failure"))
            } else {
                Err(PluginError::new(self.0, "explicit failure"))
            }
        }
    }

    #[test]
    fn core_plugin_pipeline_enriches_asset_and_validates_v2_schema() {
        let md = "---\ntitle: Plugin Demo\n---\n# Overview\n\n:::callout kind=info\nInside :[Ctrl]{kbd}\n:::\n\n```mermaid\ngraph TD; A-->B\n```\n";
        let options = CompileOptions::new()
            .with_source_path("docs/guide.md")
            .with_root_dir("docs")
            .with_max_include_depth(8);

        let registry = CorePluginRegistry::new()
            .with(MockTocPlugin)
            .with(MockEnrichNodesPlugin { tag: "v2" });

        assert_eq!(registry.len(), 2);
        assert!(!registry.is_empty());
        assert!(registry.contains("toc"));
        assert_eq!(registry.names(), vec!["toc", "enrich"]);
        assert!(format!("{registry:?}").contains("toc"));

        // Stage 1 output stays identical regardless of registered plugins
        let stage1 = parse_document(md).unwrap();
        assert!(stage1.plugin_data.is_none());

        // Stage 1 parity with empty registry
        assert_eq!(
            parse_document_with(md, &CorePluginRegistry::new(), &options).unwrap(),
            stage1
        );

        // Stage 2 enriches plugin_data + node.data cleanly and validates against v2.0 schema
        let out = parse_document_with_plugins_and_diagnostics(md, &registry, &options).unwrap();
        assert!(out.diagnostics.is_empty());

        fn strip_data_slots(val: &mut Value) {
            match val {
                Value::Object(obj) => {
                    obj.remove("data");
                    for v in obj.values_mut() {
                        strip_data_slots(v);
                    }
                }
                Value::Array(arr) => {
                    for v in arr {
                        strip_data_slots(v);
                    }
                }
                _ => {}
            }
        }
        let mut stripped_ast = out.asset.ast.clone();
        for b in &mut stripped_ast {
            strip_data_slots(b);
        }
        assert_eq!(stripped_ast, stage1.ast);

        let pdata = out.asset.plugin_data.as_ref().unwrap();
        assert_eq!(pdata["toc"], json!([{ "level": 1, "text": "Overview" }]));
        assert_eq!(pdata["source"], "docs/guide.md");
        assert_eq!(pdata["root"], "docs");
        assert_eq!(pdata["max_depth"], 8);
        assert_eq!(pdata["saw_toc"], true);

        let dir = find_block(&out.asset.ast, "directive");
        assert_eq!(dir["data"]["tag"], "v2");
        let para = find_child(dir, "paragraph");
        let widget = find_child(para, "widget");
        assert_eq!(widget["data"]["tag"], "v2");
        let fenced = find_block(&out.asset.ast, "fenced");
        assert_eq!(fenced["data"]["tag"], "v2");

        #[cfg(not(target_arch = "wasm32"))]
        {
            let full_val = serde_json::to_value(&out.asset).unwrap();
            let errors: Vec<String> = v2_validator()
                .iter_errors(&full_val)
                .map(|e| format!("{e} at {}", e.instance_path()))
                .collect();
            assert!(errors.is_empty(), "v2.0 validation errors: {errors:?}");
        }

        // `parse_document_with` parity check
        let direct = parse_document_with(md, &registry, &options).unwrap();
        assert_eq!(direct, out.asset);
    }

    #[test]
    fn core_plugin_registry_replace_unregister_and_error_handling() {
        let mut reg = CorePluginRegistry::new();
        assert!(reg.is_empty());

        reg.register(MockTocPlugin);
        reg.register(MockEnrichNodesPlugin { tag: "first" });
        // Re-registering same plugin name replaces in place without changing order
        reg.register(MockEnrichNodesPlugin { tag: "second" });
        assert_eq!(reg.names(), vec!["toc", "enrich"]);
        assert_eq!(reg.len(), 2);

        let asset = parse_document("# H\n\n```rs\nx\n```\n").unwrap();
        let mut replaced_asset = asset.clone();
        apply_core_plugins(&mut replaced_asset, &reg, &CompileOptions::default()).unwrap();
        assert_eq!(
            find_block(&replaced_asset.ast, "fenced")["data"]["tag"],
            "second"
        );

        assert!(reg.unregister("toc"));
        assert!(!reg.unregister("missing"));
        assert!(!reg.contains("toc"));
        assert_eq!(reg.names(), vec!["enrich"]);

        // Error with empty plugin name is attributed automatically by registry
        reg.register(FailingPlugin("broken", true));
        let err = parse_document_with("# Hi\n", &reg, &CompileOptions::default()).unwrap_err();
        assert_eq!(
            err,
            CompileError::Plugin(PluginError::new("broken", "unnamed failure"))
        );
        assert!(
            err.to_string()
                .contains("plugin `broken` failed: unnamed failure")
        );

        // Error with explicit plugin name is preserved verbatim by registry
        reg.register(FailingPlugin("broken", false));
        let explicit_applied_err =
            parse_document_with("# Hi\n", &reg, &CompileOptions::default()).unwrap_err();
        assert_eq!(
            explicit_applied_err,
            CompileError::Plugin(PluginError::new("broken", "explicit failure"))
        );

        // Unnamed Display formatting & From<PluginError>
        let unnamed = PluginError::message("raw");
        assert_eq!(unnamed.to_string(), "plugin error: raw");
        let explicit_err: CompileError = PluginError::new("p", "boom").into();
        assert_eq!(explicit_err.to_string(), "plugin `p` failed: boom");

        // Ensure non-object node / non-object existing `data` slot behave safely
        let mut scalar = json!(123);
        assert!(crate::plugin::ensure_node_data(&mut scalar).is_none());
        let mut bad_data = json!({ "t": "fenced", "data": "corrupt" });
        assert!(crate::plugin::ensure_node_data(&mut bad_data).is_none());
        assert_eq!(
            bad_data["data"], "corrupt",
            "existing data must never be overwritten"
        );
    }

    // -----------------------------------------------------------------------
    // TASK-CORE-03 review fixes
    // -----------------------------------------------------------------------

    /// Plugin driven by a closure, for compact one-off behaviours in tests.
    struct FnPlugin<F>(&'static str, F);

    impl<F> CorePlugin for FnPlugin<F>
    where
        F: Fn(&mut SiteAsset, &CorePluginContext<'_>) -> Result<(), PluginError> + Send + Sync,
    {
        fn name(&self) -> &'static str {
            self.0
        }

        fn transform(
            &self,
            asset: &mut SiteAsset,
            ctx: &CorePluginContext<'_>,
        ) -> Result<(), PluginError> {
            (self.1)(asset, ctx)
        }
    }

    const PLUGIN_DOC: &str =
        "# Title\n\n:::note\nhi :[k]{kbd}\n:::\n\n```mermaid\nA-->B\n```\n\n| a |\n| - |\n| b |\n";

    #[test]
    fn ensure_node_data_only_touches_schema_data_slots() {
        let mut asset = parse_document(PLUGIN_DOC).unwrap();

        // Heading: refused and left unchanged
        let before = asset.ast[0].clone();
        assert!(crate::plugin::ensure_node_data(&mut asset.ast[0]).is_none());
        assert_eq!(asset.ast[0], before);

        // Node without `t`
        assert!(crate::plugin::ensure_node_data(&mut json!({ "x": 1 })).is_none());

        // fenced / directive / widget: created on demand
        for t in ["fenced", "directive", "widget"] {
            let mut node = json!({ "t": t });
            crate::plugin::ensure_node_data(&mut node)
                .unwrap()
                .insert("k".into(), json!(1));
            assert_eq!(node["data"], json!({ "k": 1 }), "{t}");
        }

        // Existing object data is extended, never replaced
        let mut node = json!({ "t": "fenced", "data": { "svg": "<svg/>" } });
        crate::plugin::ensure_node_data(&mut node)
            .unwrap()
            .insert("k".into(), json!(2));
        assert_eq!(node["data"], json!({ "svg": "<svg/>", "k": 2 }));
    }

    #[test]
    fn failing_plugin_leaves_asset_and_diagnostics_untouched() {
        let original = parse_document(PLUGIN_DOC).unwrap();
        let registry = CorePluginRegistry::new()
            .with(FnPlugin(
                "first",
                |a: &mut SiteAsset, ctx: &CorePluginContext<'_>| {
                    crate::plugin::ensure_plugin_data(a).insert("first".into(), json!(true));
                    ctx.warn("ran", "first ran", None);
                    Ok(())
                },
            ))
            .with(FnPlugin(
                "second",
                |a: &mut SiteAsset, ctx: &CorePluginContext<'_>| {
                    a.ast.clear();
                    ctx.warn("ran", "second ran", None);
                    Err(PluginError::message("boom"))
                },
            ));

        let mut asset = original.clone();
        let err = apply_core_plugins(&mut asset, &registry, &CompileOptions::new()).unwrap_err();
        assert_eq!(
            err,
            CompileError::Plugin(PluginError::new("second", "boom"))
        );
        assert_eq!(
            asset, original,
            "a failed run must not leak partial changes"
        );

        // Diagnostics reported during a failed registry run are discarded, earlier ones kept
        let sink = DiagnosticSink::new();
        sink.push(Diagnostic::warning("pre.existing", "kept", None));
        let options = CompileOptions::new();
        let ctx = CorePluginContext::new(&options, &sink);
        let mut asset = original.clone();
        assert!(registry.apply(&mut asset, &ctx).is_err());
        let codes: Vec<String> = sink.into_inner().into_iter().map(|d| d.code).collect();
        assert_eq!(codes, vec!["pre.existing"]);
        assert_eq!(asset, original);
    }

    #[test]
    fn invalid_plugin_output_is_rejected_and_attributed() {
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
            let registry = CorePluginRegistry::new().with(FnPlugin(
                "bad",
                move |a: &mut SiteAsset, _: &CorePluginContext<'_>| {
                    mutate(a);
                    Ok(())
                },
            ));
            let err = parse_document_with(PLUGIN_DOC, &registry, &CompileOptions::new())
                .expect_err(label);
            let CompileError::Plugin(err) = err else {
                panic!("{label}: expected plugin error, got {err:?}");
            };
            assert_eq!(err.plugin, "bad", "{label}");
            assert!(
                err.message.starts_with("produced an invalid AST: ")
                    && err.message.contains(expected),
                "{label}: {}",
                err.message
            );
        }

        // The structural check accepts genuine parser output and valid enrichment
        let mut asset = parse_document(PLUGIN_DOC).unwrap();
        assert_eq!(crate::validate_plugin_output(&asset), Ok(()));
        let dir = asset
            .ast
            .iter_mut()
            .find(|n| n["t"] == "directive")
            .unwrap();
        crate::plugin::ensure_node_data(dir)
            .unwrap()
            .insert("ok".into(), json!(true));
        assert_eq!(crate::validate_plugin_output(&asset), Ok(()));
    }

    #[test]
    fn plugin_diagnostics_are_prefixed_and_merged_after_parser_diagnostics() {
        let registry = CorePluginRegistry::new().with(FnPlugin(
            "include",
            |_: &mut SiteAsset, ctx: &CorePluginContext<'_>| {
                assert_eq!(ctx.plugin, "include");
                ctx.warn("missing_file", "could not read part.md", Some([0, 4]));
                let mut err = Diagnostic::warning("cycle", "a.md -> a.md", None);
                err.severity = DiagnosticSeverity::Error;
                ctx.report(err);
                Ok(())
            },
        ));

        // `:::open` is unclosed, so the parser reports `directive.unclosed` first
        let out = parse_document_with_plugins_and_diagnostics(
            ":::open\nbody\n",
            &registry,
            &CompileOptions::new(),
        )
        .unwrap();
        let codes: Vec<&str> = out.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert_eq!(
            codes,
            vec![
                "directive.unclosed",
                "include.missing_file",
                "include.cycle"
            ]
        );
        assert_eq!(out.diagnostics[1].range, Some([0, 4]));
        assert_eq!(out.diagnostics[2].severity, DiagnosticSeverity::Error);

        // apply_core_plugins returns only the plugin diagnostics
        let mut asset = parse_document("# x\n").unwrap();
        let diags = apply_core_plugins(&mut asset, &registry, &CompileOptions::new()).unwrap();
        assert_eq!(diags.len(), 2);

        // Outside a registry run the code is recorded verbatim
        let sink = DiagnosticSink::new();
        let options = CompileOptions::new();
        let ctx = CorePluginContext::new(&options, &sink);
        assert_eq!(ctx.plugin, "");
        ctx.warn("raw", "no prefix", None);
        assert!(!sink.is_empty());
        assert_eq!(sink.into_inner()[0].code, "raw");
    }

    #[test]
    fn compile_options_nested_tracks_include_depth() {
        let top = CompileOptions::new()
            .with_source_path("docs/a.md")
            .with_root_dir("docs")
            .with_max_include_depth(2);
        assert_eq!(top.include_depth, 0);

        let child = top.nested().unwrap();
        assert_eq!(child.include_depth, 1);
        assert_eq!(child.root_dir, top.root_dir);
        assert_eq!(child.max_include_depth, 2);
        assert_eq!(child.source_path, None);

        let grandchild = child.nested().unwrap();
        assert_eq!(grandchild.include_depth, 2);
        let err = grandchild.nested().unwrap_err();
        assert_eq!(err.plugin, "");
        assert_eq!(err.message, "maximum include depth (2) exceeded");

        // A self-including plugin recursing through `nested()` stops at the limit and the
        // registry attributes the failure to it.
        struct SelfInclude;
        impl CorePlugin for SelfInclude {
            fn name(&self) -> &'static str {
                "self-include"
            }
            fn transform(
                &self,
                _asset: &mut SiteAsset,
                ctx: &CorePluginContext<'_>,
            ) -> Result<(), PluginError> {
                let child = ctx.options.nested()?;
                let registry = CorePluginRegistry::new().with(SelfInclude);
                parse_document_with("x\n", &registry, &child)
                    .map(|_| ())
                    .map_err(|e| PluginError::message(e.to_string()))
            }
        }
        let registry = CorePluginRegistry::new().with(SelfInclude);
        let options = CompileOptions::new().with_max_include_depth(3);
        let err = parse_document_with("x\n", &registry, &options).unwrap_err();
        let CompileError::Plugin(err) = err else {
            panic!("expected plugin error");
        };
        assert_eq!(err.plugin, "self-include");
        assert!(
            err.message.contains("maximum include depth (3) exceeded"),
            "{err}"
        );
    }
}
