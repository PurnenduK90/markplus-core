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

//! Pure, WASM-safe post-parse [`CorePlugin`] interface and [`CorePluginRegistry`].
//!
//! Stage 1 of compilation in `markplus-core` is strictly deterministic and plugin-free
//! (source → [`SiteAsset`]). Stage 2 runs registered [`CorePlugin`] implementations in
//! registration order to enrich node `data` maps, `asset.plugin_data`, or transform
//! AST blocks (e.g., heading TOC extraction, mermaid pre-rendering, file includes).
//!
//! Guarantees provided by [`CorePluginRegistry::apply`]:
//! - **Atomic:** plugins run on a working copy; the caller's asset (and diagnostics) are only
//!   updated when every plugin succeeds.
//! - **Structurally valid output:** after each plugin, [`validate_plugin_output`] checks that the
//!   AST still only contains known node types within bounded nesting depth, that top-level `/ast`
//!   entries are block nodes, and that `data` slots appear only where the `v2.0` schema allows them.
//!   A violation fails the run and names the offending plugin.
//! - **Attributed diagnostics:** plugins report non-fatal warnings through
//!   [`CorePluginContext::warn`]; codes are prefixed with the plugin name (`include.missing_file`).

use std::cell::RefCell;
use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::depth::MAX_NESTING_DEPTH;
use crate::diagnostics::Diagnostic;
use crate::json::SiteAsset;
use crate::parser::ParseMode;

/// Default maximum nesting depth for plugins that resolve transitive references (e.g., `:::include`).
pub const DEFAULT_MAX_INCLUDE_DEPTH: usize = 16;

/// Maximum AST nesting depth accepted from a plugin before rejecting output.
const MAX_PLUGIN_AST_DEPTH: usize = MAX_NESTING_DEPTH + 8;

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

/// Options controlling document compilation and post-parse [`CorePlugin`] execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileOptions {
    /// Logical path of the source document being compiled (`None` for in-memory/WASM inputs).
    pub source_path: Option<PathBuf>,
    /// Workspace or project root directory used by path-resolving plugins (`None` on `wasm32`).
    pub root_dir: Option<PathBuf>,
    /// Maximum recursion depth for plugins that expand nested documents (`default: 16`).
    pub max_include_depth: usize,
    /// Nesting depth of the current compilation: `0` for the top-level document, incremented by
    /// [`CompileOptions::nested`] each time a plugin compiles an included document.
    pub include_depth: usize,
    /// Which syntax the parser accepts ([`ParseMode::Compat`] by default).
    pub parse_mode: ParseMode,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            source_path: None,
            root_dir: None,
            max_include_depth: DEFAULT_MAX_INCLUDE_DEPTH,
            include_depth: 0,
            parse_mode: ParseMode::Compat,
        }
    }
}

impl CompileOptions {
    /// Construct default [`CompileOptions`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the logical source document path.
    pub fn with_source_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.source_path = Some(path.into());
        self
    }

    /// Set the project/workspace root directory.
    pub fn with_root_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.root_dir = Some(dir.into());
        self
    }

    /// Override the maximum include recursion depth.
    pub fn with_max_include_depth(mut self, depth: usize) -> Self {
        self.max_include_depth = depth;
        self
    }

    /// Set the parse mode ([`ParseMode::Canonical`] warns about legacy syntax).
    pub fn with_parse_mode(mut self, mode: ParseMode) -> Self {
        self.parse_mode = mode;
        self
    }

    /// Options for compiling a document nested inside this one (e.g. an `:::include` target):
    /// same root, limits and parse mode, `include_depth + 1`, and no source path (set it with
    /// [`Self::with_source_path`]).
    ///
    /// Returns an unnamed [`PluginError`] (attributed by the registry) once the nested depth
    /// would exceed [`Self::max_include_depth`].
    pub fn nested(&self) -> Result<Self, PluginError> {
        let depth = self.include_depth + 1;
        if depth > self.max_include_depth {
            return Err(PluginError::message(format!(
                "maximum include depth ({}) exceeded",
                self.max_include_depth
            )));
        }
        Ok(Self {
            source_path: None,
            root_dir: self.root_dir.clone(),
            max_include_depth: self.max_include_depth,
            include_depth: depth,
            parse_mode: self.parse_mode,
        })
    }
}

/// Error returned by a [`CorePlugin::transform`] execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginError {
    /// Registered name of the failing plugin.
    pub plugin: String,
    /// Human-readable description of the failure.
    pub message: String,
}

impl PluginError {
    /// Create a [`PluginError`] naming the failing plugin and failure reason.
    pub fn new(plugin: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            plugin: plugin.into(),
            message: message.into(),
        }
    }

    /// Create an unnamed [`PluginError`] whose `plugin` name is filled by [`CorePluginRegistry`].
    pub fn message(message: impl Into<String>) -> Self {
        Self {
            plugin: String::new(),
            message: message.into(),
        }
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.plugin.is_empty() {
            write!(f, "plugin error: {}", self.message)
        } else {
            write!(f, "plugin `{}` failed: {}", self.plugin, self.message)
        }
    }
}

impl std::error::Error for PluginError {}

/// Collector for non-fatal [`Diagnostic`]s reported by plugins during a registry run.
///
/// Uses interior mutability so [`CorePluginContext`] can stay a cheap `Copy` value; it is
/// single-threaded by design (plugins run sequentially).
#[derive(Debug, Default)]
pub struct DiagnosticSink {
    items: RefCell<Vec<Diagnostic>>,
}

impl DiagnosticSink {
    /// Create an empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a diagnostic verbatim.
    pub fn push(&self, diagnostic: Diagnostic) {
        self.items.borrow_mut().push(diagnostic);
    }

    /// Number of recorded diagnostics.
    pub fn len(&self) -> usize {
        self.items.borrow().len()
    }

    /// Return `true` when nothing has been recorded.
    pub fn is_empty(&self) -> bool {
        self.items.borrow().is_empty()
    }

    /// Drop diagnostics recorded after the first `len` entries.
    pub fn truncate(&self, len: usize) {
        self.items.borrow_mut().truncate(len);
    }

    /// Consume the sink and return its diagnostics in report order.
    pub fn into_inner(self) -> Vec<Diagnostic> {
        self.items.into_inner()
    }
}

/// Read-only execution context passed to every [`CorePlugin::transform`].
#[derive(Debug, Clone, Copy)]
pub struct CorePluginContext<'a> {
    /// Source file path when compiling from disk (`None` on `wasm32` / raw strings).
    pub source_path: Option<&'a Path>,
    /// Root directory scope when compiling inside a workspace (`None` on `wasm32`).
    pub root_dir: Option<&'a Path>,
    /// Compilation options supplied to [`crate::parse_document_with`].
    pub options: &'a CompileOptions,
    /// Name of the plugin currently executing (set by [`CorePluginRegistry::apply`]; empty
    /// outside a registry run).
    pub plugin: &'static str,
    diagnostics: &'a DiagnosticSink,
}

impl<'a> CorePluginContext<'a> {
    /// Build a context from [`CompileOptions`] that reports diagnostics into `diagnostics`.
    pub fn new(options: &'a CompileOptions, diagnostics: &'a DiagnosticSink) -> Self {
        Self {
            source_path: options.source_path.as_deref(),
            root_dir: options.root_dir.as_deref(),
            options,
            plugin: "",
            diagnostics,
        }
    }

    /// Copy of this context attributed to `plugin`.
    pub fn for_plugin(self, plugin: &'static str) -> Self {
        Self { plugin, ..self }
    }

    /// Report a non-fatal warning. `code` is prefixed with the current plugin name
    /// (`warn("missing_file", ..)` inside `include` records `include.missing_file`).
    pub fn warn(&self, code: &str, message: impl Into<String>, range: Option<[usize; 2]>) {
        self.report(Diagnostic::warning(code, message, range));
    }

    /// Report a diagnostic of any severity, prefixing its code with the current plugin name.
    pub fn report(&self, mut diagnostic: Diagnostic) {
        if !self.plugin.is_empty() {
            diagnostic.code = format!("{}.{}", self.plugin, diagnostic.code);
        }
        self.diagnostics.push(diagnostic);
    }
}

/// Platform thread-safety bound for [`CorePlugin`]: `Send + Sync` on native targets,
/// unconstrained on single-threaded `wasm32` so JavaScript-backed plugins can implement it.
#[cfg(not(target_arch = "wasm32"))]
pub trait PluginSendSync: Send + Sync {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Send + Sync> PluginSendSync for T {}

/// Platform thread-safety bound for [`CorePlugin`] (relaxed on `wasm32`).
#[cfg(target_arch = "wasm32")]
pub trait PluginSendSync {}
#[cfg(target_arch = "wasm32")]
impl<T> PluginSendSync for T {}

/// Post-parse AST enrichment/transform contract implemented by core plugins.
///
/// Plugins execute sequentially after Stage 1 parsing completes, mutating
/// `asset.ast` or populating `node["data"]` / `asset.plugin_data` without
/// modifying MarkPlus lexical/syntax rules.
pub trait CorePlugin: PluginSendSync {
    /// Unique identifier for this plugin (e.g. `"toc"`, `"mermaid"`, `"include"`).
    fn name(&self) -> &'static str;

    /// Inspect and/or transform the parsed [`SiteAsset`] in place.
    fn transform(
        &self,
        asset: &mut SiteAsset,
        ctx: &CorePluginContext<'_>,
    ) -> Result<(), PluginError>;
}

/// Ordered registry of [`CorePlugin`] instances applied after core parsing.
#[derive(Default)]
pub struct CorePluginRegistry {
    plugins: Vec<Box<dyn CorePlugin>>,
}

impl fmt::Debug for CorePluginRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&'static str> = self.names();
        f.debug_struct("CorePluginRegistry")
            .field("plugins", &names)
            .finish()
    }
}

impl CorePluginRegistry {
    /// Create an empty plugin registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a plugin, replacing any existing entry with the same [`CorePlugin::name`].
    pub fn register<P: CorePlugin + 'static>(&mut self, plugin: P) -> &mut Self {
        self.register_boxed(Box::new(plugin))
    }

    /// Register a boxed plugin, replacing any existing entry with the same [`CorePlugin::name`].
    pub fn register_boxed(&mut self, plugin: Box<dyn CorePlugin>) -> &mut Self {
        let name = plugin.name();
        if let Some(slot) = self.plugins.iter_mut().find(|p| p.name() == name) {
            *slot = plugin;
        } else {
            self.plugins.push(plugin);
        }
        self
    }

    /// Fluent builder variant of [`Self::register`].
    pub fn with<P: CorePlugin + 'static>(mut self, plugin: P) -> Self {
        self.register(plugin);
        self
    }

    /// Remove a registered plugin by name. Returns `true` if one was removed.
    pub fn unregister(&mut self, name: &str) -> bool {
        let before = self.plugins.len();
        self.plugins.retain(|p| p.name() != name);
        self.plugins.len() != before
    }

    /// Return `true` if a plugin with the given name is registered.
    pub fn contains(&self, name: &str) -> bool {
        self.plugins.iter().any(|p| p.name() == name)
    }

    /// Number of registered plugins.
    pub fn len(&self) -> usize {
        self.plugins.len()
    }

    /// Return `true` when no plugins are registered.
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }

    /// Return registered plugin names in execution order.
    pub fn names(&self) -> Vec<&'static str> {
        self.plugins.iter().map(|p| p.name()).collect()
    }

    /// Apply every registered [`CorePlugin`] in registration order, atomically.
    ///
    /// Plugins run on a working copy of `asset`. After each plugin the copy is checked with
    /// [`validate_plugin_output`]. On the first [`PluginError`] or invalid output, `asset` is left
    /// untouched, diagnostics reported during this run are discarded, and the error (named after
    /// the failing plugin) is returned.
    pub fn apply(
        &self,
        asset: &mut SiteAsset,
        ctx: &CorePluginContext<'_>,
    ) -> Result<(), PluginError> {
        if self.plugins.is_empty() {
            return Ok(());
        }
        let diag_mark = ctx.diagnostics.len();
        let mut work = asset.clone();
        for plugin in &self.plugins {
            let name = plugin.name();
            let result = plugin
                .transform(&mut work, &ctx.for_plugin(name))
                .map_err(|mut err| {
                    if err.plugin.is_empty() {
                        err.plugin = name.to_owned();
                    }
                    err
                })
                .and_then(|()| {
                    validate_plugin_output(&work).map_err(|reason| {
                        PluginError::new(name, format!("produced an invalid AST: {reason}"))
                    })
                });
            if let Err(err) = result {
                ctx.diagnostics.truncate(diag_mark);
                return Err(err);
            }
        }
        *asset = work;
        Ok(())
    }
}

/// Structural check of a [`SiteAsset`] after plugin execution (WASM-safe, dependency-free).
///
/// Verifies that top-level `asset.ast` nodes are block nodes, that every node reachable through
/// `children`, `items`, `headers`, and `rows` within bounded depth is an object with a known
/// `v2.0` node type, and that `"data"` appears only on [`DATA_NODE_TYPES`] and is always an object.
/// This catches common plugin mistakes; it is not a full JSON Schema validation (use
/// `schema/markplus-ast.v2.0.schema.json` in tests for full schema validation).
pub fn validate_plugin_output(asset: &SiteAsset) -> Result<(), String> {
    for (idx, node) in asset.ast.iter().enumerate() {
        let path = format!("/ast/{idx}");
        check_node(node, &path, 1, true)?;
    }
    Ok(())
}

fn check_node(node: &Value, path: &str, depth: usize, root_block: bool) -> Result<(), String> {
    if depth > MAX_PLUGIN_AST_DEPTH {
        return Err(format!(
            "{path}: AST nesting exceeds maximum plugin depth ({MAX_PLUGIN_AST_DEPTH})"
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
    if depth > MAX_PLUGIN_AST_DEPTH + 1 {
        return Err(format!(
            "{path}: AST nesting exceeds maximum plugin depth ({MAX_PLUGIN_AST_DEPTH})"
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

/// Ensure `asset.plugin_data` is initialized as an object map and return a mutable reference to it.
pub fn ensure_plugin_data(asset: &mut SiteAsset) -> &mut Map<String, Value> {
    asset.plugin_data.get_or_insert_with(Map::new)
}

/// Return the node's `"data"` object map, creating it if absent.
///
/// Returns `None` (and leaves the node unchanged) when `node` is not an object, its `t` is not
/// one of [`DATA_NODE_TYPES`] (the `v2.0` schema forbids `data` elsewhere), or an existing
/// `data` value is not an object (it is never overwritten).
pub fn ensure_node_data(node: &mut Value) -> Option<&mut Map<String, Value>> {
    let obj = node.as_object_mut()?;
    let t = obj.get("t").and_then(Value::as_str)?;
    if !DATA_NODE_TYPES.contains(&t) {
        return None;
    }
    obj.entry("data")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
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
    fn validate_plugin_output_rejects_inline_at_root_and_excess_depth() {
        let bad_root = SiteAsset::new(None, vec![json!({"t": "text", "text": "inline"})]);
        assert!(validate_plugin_output(&bad_root).is_err());

        let bad_pseudo = SiteAsset::new(None, vec![json!({"t": "_cell", "children": []})]);
        assert!(validate_plugin_output(&bad_pseudo).is_err());

        // Build a nested blockquote deeper than MAX_PLUGIN_AST_DEPTH iteratively
        let mut node = json!({"t": "paragraph", "children": []});
        for _ in 0..(MAX_PLUGIN_AST_DEPTH + 4) {
            let prev = std::mem::replace(&mut node, Value::Null);
            let mut m = Map::new();
            m.insert("t".into(), json!("blockquote"));
            m.insert("children".into(), Value::Array(vec![prev]));
            node = Value::Object(m);
        }
        let deep_asset = SiteAsset::new(None, vec![node]);
        assert!(validate_plugin_output(&deep_asset).is_err());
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
}
