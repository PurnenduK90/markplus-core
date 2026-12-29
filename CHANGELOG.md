# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [2.1.0] - 2026-12-29

Core only parses and converts now. The plugin interface moved to the [`markplus`](https://crates.io/crates/markplus) crate, which is where the plugins are. This breaks Rust code that used the interface from here. The AST and the output of every parse function are unchanged.

### Added
- `validate_ast` checks an AST that was changed after parsing: only known node types, and `data` only where the schema allows it. `structure::DATA_NODE_TYPES` lists the nodes that may have `data`.
- `LineIndex` turns a `range` into a `Position`, the line and column in the file, with the frontmatter counted.

### Changed
- Frontmatter errors name the line and the reason, such as `line 3: unexpected indentation`, instead of `invalid block`.

### Removed
- `CorePlugin`, `CorePluginContext`, `CorePluginRegistry`, `CompileOptions`, `PluginError`, `ensure_node_data` and `ensure_plugin_data`. Use `ExpandPlugin`, `ExpandContext`, `ExpandRegistry`, `ExpandOptions`, `ExpandError` and the same two functions from `markplus::expand`.
- `apply_core_plugins`, `parse_document_with` and `parse_document_with_plugins_and_diagnostics`. Use `markplus::Pipeline`, or `parse_document_with_mode` and then `ExpandRegistry::expand`.
- `DiagnosticSink`: `ExpandRegistry::expand` returns the warnings.
- `validate_plugin_output`, now called `validate_ast`.
- `CompileError::Plugin`: `InvalidFrontmatter` is the only error left.
- The WebAssembly download on GitHub releases. Build it with `wasm-pack build --target web --release`; the one of 2.0.0 stays.

## [2.0.0] - 2026-12-27

Parsing, the AST and part of the Rust API changed. If you read the AST, start with `schema/CHANGELOG.md`.

### Added
- **AST schema v2.0** (`schema/markplus-ast.v2.0.schema.json`):
  - The same typed attributes (`id`, `classes`, `attrs` with numbers, booleans, strings and lists of strings) on `heading`, `fenced`, `directive`, `widget`, `link` and `image`.
  - `widget` nodes have inline `children`, so `:[**rich**]{tooltip ...}` works.
  - `range` is the exact UTF-8 byte span `[start, end]` in the source, on block and inline nodes.
  - Slots for plugin results: `plugin_data` on `SiteAsset`, and `data` on `fenced`, `directive` and `widget`.
- **Raw directives**: `:::mermaid`, `:::wavedrom` and any `:::name {raw}` keep their body as written, in a `fenced` node.
- **Wikilinks**: `[[Page]]` is a link.
- **Diagnostics and strict mode**: `parse_document_with_diagnostics`, `parse_document_with_mode` and the same for `parse_body` report problems as `Diagnostic` values. `ParseMode::Canonical` reports legacy syntax; `ParseMode::Compat` is the default.
- **Conversion to MarkPlus syntax**: `convert_document` and `normalize_asset` rewrite existing Markdown, and `to_canonical_markdown` writes an AST back as Markdown.
  - Rewritten: GFM alerts, wikilinks, indented code, and ```` ```mermaid ```` and ```` ```wavedrom ```` fences.
  - Rewritten HTML: `<b>`, `<u>`, `<code>`, `<a href>`, `<img>`, `<br>`, `<h1>`–`<h6>`, plain `<p>` and `<div>`, aligned blocks and `<center>`, `<details>`, `<video>`, and YouTube or Vimeo `<iframe>`, also around Markdown.
  - `NormalizeOptions { wikilink_ext }` with `normalize_asset_with` and `convert_document_with` sets the extension given to wikilink pages (default `.md`; `""` for none).
- **Core plugins**: `CorePlugin`, `CorePluginRegistry` and `parse_document_with` change the AST after parsing. A plugin that fails leaves the document as it was.
- **WebAssembly**: `get_canonical_markdown`, `get_canonical_with_diagnostics_json` and `get_document_with_diagnostics_json`. `validate_asset_json_str`, `validate_asset_json_value` and `parse_json_data_to_ast` can be used on `wasm32`.
- `parse_csv_to_table_ast_str` and `validate_asset_json_value`.
- `docs/developer-guide.md`, and new versions of `docs/usage.md` and `docs/ast-reference.md`.

### Changed
- The parser is our own and takes linear time. It replaces `pulldown-cmark`, and limits nesting to 48 levels, so a hostile document cannot overflow the stack.
- `CompileError` has a new variant, `Plugin(PluginError)`. A `match` on it needs another arm.
- Frontmatter:
  - Also read: a block list at its key's own indent (`tags:` then `- a`), the empty map `{}`, and block scalars (`|` and `>`).
  - Nesting is limited to 48 levels, and errors in nested blocks are reported instead of dropping the block.
- Minimum supported Rust version declared: 1.88.

### Fixed
- `^sup^` and `~sub~` work inside a word: `H~2~O`, `2^10^`, `x^2^`.
- A lone quote character in frontmatter no longer panics.

### Removed
- The public modules `ast`, `config`, `event_filter` and `yaml`. To parse a document, use the functions at the crate root; `yaml::parse_yaml_str` and `yaml::read_yaml_file` have no replacement.
- The `pulldown-cmark` dependency; only the tests still use it, for comparison.

## [1.2.0] - 2026-07-16

### Added
- **AST Schema v1.2 Support**: Full support for the new v1.2 AST JSON schema.
- **Pure-Rust YAML Parser (`yaml.rs`)**: Replaced `serde_yml` with a custom, high-performance, Wasm-compatible YAML parser.
- **Wasm Frontmatter Support**: Frontmatter is no longer ignored in WebAssembly! The new YAML parser allows full metadata extraction on Wasm targets.
- **Directives Syntax**: Added support for generic fenced directives (`:::name` and `:::/name`) that compile natively into AST components.
- **New Wasm API**: Introduced `get_ast`, `get_frontmatter`, and `get_document_json` for streamlined Wasm usage.

### Changed
- Generalized frontmatter parsing logic into a generic `.yaml` data file parser.

### Removed
- **Standalone `mpc` CLI**: The internal `mpc` binary was removed from `markplus-core`. The CLI is now officially provided and maintained by the `markplus` facade crate.
- Removed deprecated Wasm aliases `parse_to_ast` and `parse_document_to_json`.
- Removed `serde_yml` dependency.

## [1.1.0]

This major update transforms markplus_core from a strict Markdown compiler into a multi-format data ingestion engine. You can now seamlessly inject external data structures and media directly into your Markdown AST for downstream rendering!

### New Features & Parsers
- **Data File Parsers**: Added native support for parsing flat `.csv` files into fully structured Markdown Table nodes, and parsing `.json` data files into Table/Definition List nodes.
- **Media File Parsers**: Added native support for parsing `.mmd` (Mermaid) diagram definitions and Source Code (`.py`, `.rs`, `.js`, etc.) into cleanly formed Fenced Code Block AST nodes.
- **Format-Agnostic Processing**: The compiler now intelligently detects extensions and routes files to their respective custom parsing engines (`csv.rs`, `json_data.rs`, `code.rs`, `mermaid.rs`), completely bypassing the standard markdown tokenizer for non-markdown inputs.

### Validation & Stability
- **Strict JSON Validation**: The `SiteAsset` structure now undergoes rigorous, built-in structural validation via `validate_asset_json_value()` to guarantee that produced `.json` bundles strictly adhere to the `markplus-ast.schema.json` specification.
- **Schema Upgrade**: Lifted internal validation logic to target the `v1.1` JSON Schema syntax, splitting the monolithic schema ID into independent major and minor fields for better downstream API contract guarantees.

### Maintenance & DX
- Resolved deep structural nested-if complexities flagged by `cargo clippy`.
- Refactored unused variable assignments in the JSON parsing engines.
- Restructured GitHub Actions CI to properly route `v*-stable` tags to the secure OIDC crates.io publishing pipeline while simultaneously attaching compiled binaries as release drafts.

## [1.0.0]

**markplus-core v1.0.0 (Stable Release)**
We are incredibly proud to announce the 1.0.0 Stable Release of `markplus-core`!

This release marks the transition of the project into a production-ready, highly-tested, and fully cross-compiled Universal Markdown → AST compiler for the MarkPlus ecosystem.

### Key Capabilities
- **Universal Architecture**: Compiles effortlessly to Native binaries (CLI/TUI/Tauri) and WebAssembly (Browser/PWA) from a single Rust codebase.
- **Formal JSON Schema**: Emits strict, versioned JSON AST outputs. We have achieved ~90% test coverage validating complex edge cases (HTML Blocks, Task Lists, Definition Lists, and Horizontal Rules) directly against our formal `markplus-ast.v1.schema.json` contract.
- **Rich Markdown Support**: Full support for YAML frontmatter parsing, GFM extensions, display/inline math, deeply nested lists, fenced code blocks with custom attributes, and inline widgets.

### What's New in v1.0.0?
- **Full ARM64 Cross-Compilation**: `markplus-core` now officially provides highly-optimized, native binaries for Apple Silicon (M1/M2/M3), Windows on ARM (Snapdragon), and Linux ARM (AWS Graviton)!
- **Automated CI/CD**: Fully automated release pipeline via GitHub Actions. OIDC-secured automated publishing straight to Crates.io on tag pushes.
- **Codecov Integration**: Integrated Codecov coverage reporting into the CI pipeline to maintain rigorous validation standards moving forward.
