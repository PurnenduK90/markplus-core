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

//! Wire format for the compiled site asset (`note_XXX.json`).
//!
//! [`SiteAsset`] is the top-level output of [`crate::parse_document`].
//! It contains:
//! - `schema` — major/minor version (`{ "major": 2, "minor": 0 }`) so renderers can detect breaking changes.
//! - `meta` — parsed YAML frontmatter as a JSON value tree (works on both native and WASM).
//! - `ast` — array of MarkPlus `v2.0` block nodes (see `docs/ast-reference.md`).
//! - `plugin_data` — optional document-level data added after parsing.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

// ---------------------------------------------------------------------------
// Wire format: note_XXXX.json
//
//  { "schema": { "major": 2, "minor": 0 }, "meta": {...}, "ast": [...], "plugin_data": {...} }
//
//  Web client fetches this once per page.
//  - "meta" is displayed immediately (title, date, tags).
//  - "ast"  is passed to a renderer (wasm or external) to produce HTML/Typst.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SchemaVersion {
    pub major: u32,
    pub minor: u32,
}

/// The JSON asset written to `dist/static_api/note_XXX.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SiteAsset {
    /// Schema version — allows renderers to detect incompatible AST shapes.
    pub schema: SchemaVersion,
    /// Frontmatter metadata deserialized from YAML into a JSON value tree.
    /// Omitted when the document has no frontmatter block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
    /// MarkPlus AST — array of block nodes.
    pub ast: Vec<Value>,
    /// Optional document-level data added after parsing (v2.0+), such as a table of contents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_data: Option<Map<String, Value>>,
}

impl SiteAsset {
    /// Current parser wire-format schema version for serialized site assets (`AST v2.0`).
    pub const SCHEMA_MAJOR: u32 = 2;
    pub const SCHEMA_MINOR: u32 = 0;

    /// Alias for [`Self::SCHEMA_MAJOR`] kept for `v2.0` transition compatibility.
    pub const SCHEMA_V2_MAJOR: u32 = Self::SCHEMA_MAJOR;
    /// Alias for [`Self::SCHEMA_MINOR`] kept for `v2.0` transition compatibility.
    pub const SCHEMA_V2_MINOR: u32 = Self::SCHEMA_MINOR;

    /// Build a site asset from optional frontmatter metadata and AST blocks.
    pub fn new(meta: Option<Value>, ast: Vec<Value>) -> Self {
        Self {
            schema: SchemaVersion {
                major: Self::SCHEMA_MAJOR,
                minor: Self::SCHEMA_MINOR,
            },
            meta,
            ast,
            plugin_data: None,
        }
    }

    /// Build a `v2.0` site asset with optional frontmatter metadata, AST blocks, and plugin data.
    ///
    /// Prefer [`SiteAsset::new`] chained with [`SiteAsset::with_plugin_data`] in new code.
    pub fn new_v2(
        meta: Option<Value>,
        ast: Vec<Value>,
        plugin_data: Option<Map<String, Value>>,
    ) -> Self {
        Self {
            schema: SchemaVersion {
                major: Self::SCHEMA_MAJOR,
                minor: Self::SCHEMA_MINOR,
            },
            meta,
            ast,
            plugin_data,
        }
    }

    /// Attach or replace document-level data added after parsing.
    pub fn with_plugin_data(mut self, plugin_data: Map<String, Value>) -> Self {
        self.plugin_data = Some(plugin_data);
        self
    }

    /// Serialize to compact JSON (wire format).
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Serialize to pretty-printed JSON (debug / human-readable).
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

// ---------------------------------------------------------------------------
// JSON validation helpers (lightweight, pure serde_json)
// ---------------------------------------------------------------------------

fn validate_asset_with_expected_major(
    v: &serde_json::Value,
    expected_major: u32,
) -> Result<(), Vec<String>> {
    let mut errs: Vec<String> = Vec::new();

    let Some(obj) = v.as_object() else {
        return Err(vec!["top-level JSON is not an object".into()]);
    };

    // schema
    match obj.get("schema") {
        Some(Value::Object(sv)) => {
            let major = sv
                .get("major")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok());
            let minor = sv
                .get("minor")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok());
            match (major, minor) {
                (Some(maj), Some(_min)) => {
                    if maj != expected_major {
                        errs.push(format!(
                            "unexpected schema major version: {} (expected {})",
                            maj, expected_major
                        ));
                    }
                }
                _ => errs.push(
                    "missing or invalid 'schema' field (must be an object with u32 major/minor)"
                        .into(),
                ),
            }
        }
        _ => errs
            .push("missing or invalid 'schema' field (must be an object with major/minor)".into()),
    }

    // meta
    if let Some(meta) = obj.get("meta")
        && !(meta.is_object() || meta.is_null())
    {
        errs.push("'meta' must be an object or null".into());
    }

    // ast
    match obj.get("ast") {
        Some(astv) if astv.is_array() => {}
        _ => errs.push("missing or invalid 'ast' field (array)".into()),
    }

    // plugin_data
    if let Some(plugin_data) = obj.get("plugin_data")
        && !(plugin_data.is_object() || plugin_data.is_null())
    {
        errs.push("'plugin_data' must be an object or null".into());
    }

    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

/// Validate a parsed JSON `Value` representing a [`SiteAsset`] wire format (`v2.0`).
pub fn validate_asset_json_value(v: &serde_json::Value) -> Result<(), Vec<String>> {
    validate_asset_with_expected_major(v, SiteAsset::SCHEMA_MAJOR)
}

/// Alias for [`validate_asset_json_value`] kept for `v2.0` transition compatibility.
pub fn validate_asset_v2_json_value(v: &serde_json::Value) -> Result<(), Vec<String>> {
    validate_asset_json_value(v)
}

/// Lightweight validation of the [`SiteAsset`] JSON string (`v2.0`).
///
/// This validates the top-level wire format expected by `markplus_core`:
/// - top-level object
/// - `schema` field with `u32` `major` equal to [`SiteAsset::SCHEMA_MAJOR`] and `u32` `minor`
/// - optional `meta` (object or null)
/// - required `ast` array
/// - optional `plugin_data` (object or null)
pub fn validate_asset_json_str(s: &str) -> Result<(), Vec<String>> {
    let v: serde_json::Value = match serde_json::from_str(s) {
        Ok(v) => v,
        Err(e) => return Err(vec![format!("invalid JSON: {}", e)]),
    };
    validate_asset_json_value(&v)
}

/// Alias for [`validate_asset_json_str`] kept for `v2.0` transition compatibility.
pub fn validate_asset_v2_json_str(s: &str) -> Result<(), Vec<String>> {
    validate_asset_json_str(s)
}

/// Read a JSON file from `path`, validate it with the lightweight checker,
/// and deserialize into a [`SiteAsset`]. Returns `Err(String)` on any failure.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_and_validate_asset(path: &std::path::Path) -> Result<SiteAsset, String> {
    let v = read_asset_json(path)?;
    validate_asset_json_value(&v).map_err(|errs| errs.join("; "))?;
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// Alias for [`read_and_validate_asset`] kept for `v2.0` transition compatibility.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_and_validate_asset_v2(path: &std::path::Path) -> Result<SiteAsset, String> {
    read_and_validate_asset(path)
}

/// Read a JSON file and return the parsed JSON `Value` without validation.
/// Convenience wrapper for callers that only need the raw JSON tree.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_asset_json(path: &std::path::Path) -> Result<Value, String> {
    let s = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str(&s).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// JSON data → AST helpers
//
// Convert arbitrary JSON data files into displayable AST nodes.
// Distinct from the SiteAsset wire format above.
// ---------------------------------------------------------------------------

/// Parse a JSON data string and return AST block nodes.
///
/// Behavior:
/// - Non-empty array where every element is an object → `table` node (union of object keys as headers)
/// - Single object                                    → `definition_list` node (key-value pairs)
/// - Anything else                                    → `fenced` node with `name="json"` (pretty-printed)
pub fn parse_json_data_to_ast(content: &str) -> Result<Vec<Value>, String> {
    use serde_json::json;

    let parsed: Value = serde_json::from_str(content).map_err(|e| e.to_string())?;

    match &parsed {
        Value::Array(arr) if !arr.is_empty() && arr.iter().all(Value::is_object) => {
            json_array_of_objects_to_table(arr)
        }
        Value::Object(obj) => json_object_to_definition_list(obj),
        _ => {
            let pretty = serde_json::to_string_pretty(&parsed).unwrap_or_default();
            Ok(vec![json!({
                "t": "fenced",
                "name": "json",
                "attrs": {},
                "raw": pretty
            })])
        }
    }
}

/// Read a JSON data file and return AST block nodes.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_json_data_as_ast(path: &std::path::Path) -> Result<Vec<Value>, String> {
    let content = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    parse_json_data_to_ast(&content)
}

fn json_array_of_objects_to_table(arr: &[Value]) -> Result<Vec<Value>, String> {
    use serde_json::json;
    use std::collections::BTreeSet;

    let mut seen = BTreeSet::new();
    let mut keys: Vec<String> = Vec::new();
    for item in arr {
        if let Some(obj) = item.as_object() {
            for k in obj.keys() {
                if seen.insert(k.clone()) {
                    keys.push(k.clone());
                }
            }
        }
    }

    let header_cells: Vec<Value> = keys
        .iter()
        .map(|k| json!({ "t": "_cell", "children": [{ "t": "text", "text": k }] }))
        .collect();

    let align: Vec<Value> = keys.iter().map(|_| json!("none")).collect();

    let rows: Vec<Value> = arr
        .iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let cells: Vec<Value> = keys
                .iter()
                .map(|k| {
                    let text = match obj.get(k) {
                        Some(Value::String(s)) => s.clone(),
                        Some(v) => v.to_string(),
                        None => String::new(),
                    };
                    json!({ "t": "_cell", "children": [{ "t": "text", "text": text }] })
                })
                .collect();
            Some(Value::Array(cells))
        })
        .collect();

    Ok(vec![json!({
        "t": "table",
        "align": align,
        "headers": header_cells,
        "rows": rows,
    })])
}

fn json_object_to_definition_list(
    obj: &serde_json::Map<String, Value>,
) -> Result<Vec<Value>, String> {
    use serde_json::json;

    let mut items: Vec<Value> = Vec::new();
    for (key, value) in obj {
        items.push(json!({ "t": "_def_title", "children": [{ "t": "text", "text": key }] }));
        let text = match value {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        };
        items.push(json!({ "t": "_def_body", "children": [{ "t": "text", "text": text }] }));
    }

    Ok(vec![json!({ "t": "definition_list", "items": items })])
}

// ---------------------------------------------------------------------------
// Unit tests for json.rs
// ---------------------------------------------------------------------------

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::*;
    use crate::CompileError;
    use serde_json::json;
    use std::fs;

    #[test]
    fn parse_frontmatter_some() {
        let raw = "title: hello\ndate: 2026-06-07\n";
        let meta = crate::yaml::parse_yaml_frontmatter(Some(raw)).expect("parse failed");
        assert!(meta.is_some());
        let m = meta.unwrap();
        assert_eq!(m["title"], "hello");
    }

    #[test]
    fn parse_frontmatter_none() {
        let meta = crate::yaml::parse_yaml_frontmatter(None).expect("parse failed");
        assert!(meta.is_none());
    }

    #[test]
    fn parse_frontmatter_invalid_yaml_errors() {
        let bad = "- item\n";
        let err = crate::yaml::parse_yaml_frontmatter(Some(bad));
        assert!(matches!(err, Err(CompileError::InvalidFrontmatter(_))));
    }

    #[test]
    fn validate_asset_json_str_valid_and_invalid() {
        let asset = SiteAsset::new(None, vec![]);
        let s = asset.to_json().unwrap();
        assert!(validate_asset_json_str(&s).is_ok());

        let bad = r#"{"schema":{"major":99,"minor":0},"ast":[]}"#;
        let err = validate_asset_json_str(bad).unwrap_err();
        assert!(
            err.iter()
                .any(|e| e.contains("unexpected schema major version"))
        );

        let missing_minor = r#"{"schema":{"major":2},"ast":[]}"#;
        assert!(validate_asset_json_str(missing_minor).is_err());

        let overflow_major = r#"{"schema":{"major":4294967298,"minor":0},"ast":[]}"#;
        assert!(validate_asset_json_str(overflow_major).is_err());

        let syntactically_bad = "{ not json ";
        let err2 = validate_asset_json_str(syntactically_bad).unwrap_err();
        assert!(err2.iter().any(|e| e.contains("invalid JSON")));
    }

    #[test]
    fn site_asset_v2_roundtrip_with_plugin_data() {
        let mut pdata = Map::new();
        pdata.insert(
            "toc".into(),
            json!([{ "level": 1, "text": "Intro", "id": "intro" }]),
        );
        let asset =
            SiteAsset::new_v2(Some(json!({ "title": "v2" })), vec![], None).with_plugin_data(pdata);
        assert_eq!(asset.schema.major, 2);
        assert_eq!(asset.schema.minor, 0);

        let s = asset.to_json().unwrap();
        assert!(validate_asset_v2_json_str(&s).is_ok());
        assert!(validate_asset_v2_json_value(&serde_json::from_str(&s).unwrap()).is_ok());

        let parsed: SiteAsset = serde_json::from_str(&s).unwrap();
        assert_eq!(parsed, asset);
        assert_eq!(parsed.plugin_data.unwrap()["toc"][0]["id"], "intro");
    }

    #[test]
    fn validate_v2_rejects_invalid_inputs() {
        let bad_plugin = r#"{"schema":{"major":2,"minor":0},"ast":[],"plugin_data":123}"#;
        let err = validate_asset_v2_json_str(bad_plugin).unwrap_err();
        assert!(
            err.iter()
                .any(|e| e.contains("'plugin_data' must be an object or null"))
        );

        let bad_syntax = "{ bad json";
        let err_syntax = validate_asset_v2_json_str(bad_syntax).unwrap_err();
        assert!(err_syntax.iter().any(|e| e.contains("invalid JSON")));

        let wrong_major = r#"{"schema":{"major":1,"minor":2},"ast":[]}"#;
        let err_major = validate_asset_v2_json_str(wrong_major).unwrap_err();
        assert!(
            err_major
                .iter()
                .any(|e| e.contains("unexpected schema major version: 1 (expected 2)"))
        );
    }

    #[test]
    fn read_and_validate_asset_v2_roundtrip_and_errors() {
        let mut pdata = Map::new();
        pdata.insert("word_count".into(), json!(42));
        let asset = SiteAsset::new_v2(Some(json!({ "title": "v2 file" })), vec![], Some(pdata));
        let s = asset.to_json_pretty().unwrap();

        let mut path = std::env::temp_dir();
        path.push("markplus_core_test_asset_v2.json");
        fs::write(&path, &s).expect("write failed");

        let got = read_and_validate_asset_v2(&path).expect("v2 read/validate failed");
        assert_eq!(got, asset);
        let _ = fs::remove_file(&path);

        let mut missing = std::env::temp_dir();
        missing.push("markplus_core_nonexistent_v2_999.json");
        assert!(read_and_validate_asset_v2(&missing).is_err());
    }

    #[test]
    fn parse_and_read_json_data_to_ast_all_shapes() {
        let arr_json = r#"[{"name":"gain","val":12},{"name":"loss","extra":99}]"#;
        let tbl = parse_json_data_to_ast(arr_json).unwrap();
        assert_eq!(tbl[0]["t"], "table");
        assert_eq!(tbl[0]["headers"].as_array().unwrap().len(), 3);
        assert_eq!(tbl[0]["rows"][1][1]["children"][0]["text"], "");
        assert_eq!(tbl[0]["rows"][1][2]["children"][0]["text"], "99");

        let mixed_arr = r#"[{"a":1}, 42]"#;
        let mixed_out = parse_json_data_to_ast(mixed_arr).unwrap();
        assert_eq!(mixed_out[0]["t"], "fenced");

        let obj_json = r#"{"host":"localhost","port":8080}"#;
        let dl = parse_json_data_to_ast(obj_json).unwrap();
        assert_eq!(dl[0]["t"], "definition_list");
        assert_eq!(dl[0]["items"].as_array().unwrap().len(), 4);

        let prim_json = r#"[1, 2, 3]"#;
        let fenced = parse_json_data_to_ast(prim_json).unwrap();
        assert_eq!(fenced[0]["t"], "fenced");
        assert_eq!(fenced[0]["name"], "json");

        let mut path = std::env::temp_dir();
        path.push("markplus_core_test_data_json.json");
        fs::write(&path, obj_json).expect("write failed");
        let from_file = read_json_data_as_ast(&path).unwrap();
        assert_eq!(from_file[0]["t"], "definition_list");
        let _ = fs::remove_file(&path);

        assert!(parse_json_data_to_ast("{ bad").is_err());
    }

    #[test]
    fn read_and_validate_asset_file_roundtrip() {
        let asset = SiteAsset::new(Some(json!({"title":"x"})), vec![]);
        let s = asset.to_json_pretty().unwrap();

        let mut path = std::env::temp_dir();
        path.push("markplus_core_test_asset.json");
        fs::write(&path, &s).expect("write failed");

        let got = read_and_validate_asset(&path).expect("read/validate failed");
        assert_eq!(got.schema, asset.schema);
        assert_eq!(got.ast.len(), asset.ast.len());
        assert_eq!(got.meta.unwrap()["title"], "x");

        // Cleanup
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_and_validate_asset_invalid_json_file_returns_err() {
        let mut path = std::env::temp_dir();
        path.push("markplus_core_invalid_json.json");
        fs::write(&path, "{ not json }").expect("write failed");
        let res = read_and_validate_asset(&path);
        assert!(res.is_err());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn site_asset_json_roundtrip_and_pretty() {
        let asset = SiteAsset::new(
            Some(json!({"k":"v"})),
            vec![json!({"t":"heading","level":1})],
        );
        let compact = asset.to_json().unwrap();
        let pretty = asset.to_json_pretty().unwrap();
        // round-trip
        let parsed: SiteAsset = serde_json::from_str(&compact).unwrap();
        assert_eq!(parsed, asset);
        // pretty should contain newlines
        assert!(pretty.contains('\n'));
    }

    #[test]
    fn validate_top_level_not_object() {
        let err = validate_asset_json_str("[]").unwrap_err();
        assert!(
            err.iter()
                .any(|e| e.contains("top-level JSON is not an object"))
        );
    }

    #[test]
    fn read_asset_json_success_reads_tree() {
        let asset = SiteAsset::new(Some(json!({"title":"t"})), vec![]);
        let s = asset.to_json_pretty().unwrap();
        let mut path = std::env::temp_dir();
        path.push("markplus_core_test_read_tree.json");
        fs::write(&path, &s).expect("write failed");

        let v = read_asset_json(&path).expect("read json failed");
        assert_eq!(v["schema"]["major"], SiteAsset::SCHEMA_MAJOR);
        assert_eq!(v["schema"]["minor"], SiteAsset::SCHEMA_MINOR);
        assert_eq!(v["meta"]["title"], "t");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_asset_json_invalid_json_errs() {
        let mut path = std::env::temp_dir();
        path.push("markplus_core_test_read_tree_invalid.json");
        fs::write(&path, "{ not json }").expect("write failed");
        let res = read_asset_json(&path);
        assert!(res.is_err());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_asset_json_missing_file_errs() {
        let mut path = std::env::temp_dir();
        path.push("markplus_core_nonexistent_read_tree_999.json");
        let res = read_asset_json(&path);
        assert!(res.is_err());
    }

    #[test]
    fn validate_missing_schema() {
        let bad = r#"{"ast":[]}"#;
        let err = validate_asset_json_str(bad).unwrap_err();
        assert!(
            err.iter()
                .any(|e| e.contains("missing or invalid 'schema'"))
        );
    }

    #[test]
    fn validate_schema_wrong_type() {
        let bad = r#"{"schema":"one","ast":[]}"#;
        let err = validate_asset_json_str(bad).unwrap_err();
        assert!(
            err.iter()
                .any(|e| e.contains("missing or invalid 'schema'"))
        );
    }

    #[test]
    fn validate_meta_wrong_type() {
        let bad = r#"{"schema":{"major":2,"minor":0},"meta":123,"ast":[]}"#;
        let err = validate_asset_json_str(bad).unwrap_err();
        assert!(
            err.iter()
                .any(|e| e.contains("'meta' must be an object or null"))
        );
    }

    #[test]
    fn validate_ast_wrong_type_or_missing() {
        let bad1 = r#"{"schema":{"major":2,"minor":0}}"#;
        let err1 = validate_asset_json_str(bad1).unwrap_err();
        assert!(err1.iter().any(|e| e.contains("missing or invalid 'ast'")));

        let bad2 = r#"{"schema":{"major":2,"minor":0},"ast":{}}"#;
        let err2 = validate_asset_json_str(bad2).unwrap_err();
        assert!(err2.iter().any(|e| e.contains("missing or invalid 'ast'")));
    }

    #[test]
    fn read_and_validate_asset_missing_file_returns_err() {
        let mut path = std::env::temp_dir();
        path.push("markplus_core_nonexistent_12345.json");
        let res = read_and_validate_asset(&path);
        assert!(res.is_err());
    }
}
