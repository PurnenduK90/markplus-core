# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Raw directives: `:::mermaid`, `:::wavedrom` and any `:::name {raw}` keep their body as written, in a `fenced` node. `convert_document` writes ```` ```mermaid ```` and ```` ```wavedrom ```` fences this way, and `ParseMode::Canonical` reports them as `canonical.plugin_fence`.
- `normalize_asset` / `convert_document` translate more HTML: `<u>`, `<code>`, `<a href>`, `<img>`, `<h1>`–`<h6>`, plain `<p>` and `<div>`, aligned blocks and `<center>` (`:::align`), `<details>` (`:::callout`), and `<video>` and YouTube or Vimeo `<iframe>` (`:::video`), also around Markdown.

### Changed
- `convert_document` closes a directive that contains another one by name (`:::/tabs`) instead of adding colons (`::::tabs` … `::::`). Both forms parse as before.

### Fixed
- `convert_document` no longer loses a `<br>` in a table cell or heading: it becomes `:[]{br}`.
- `<br>` at the end of a line or block, and `<b> x </b>` with inner spaces, convert to working Markdown.
- `convert_document` no longer overflows the stack on thousands of nested HTML tags, and pairs tags in linear time.
- `^sup^` and `~sub~` now work inside a word (`H~2~O`, `2^10^`, `x^2^`); they followed the `_` rule and stayed text.

## [2.0.0] - 2026-12-04

### Added
- **AST Schema `v2.0` (`schema/markplus-ast.v2.0.schema.json`)**:
  - Unified typed attributes (`id`, `classes`, `attrs` with lossless numbers, booleans, strings, and string arrays) across `heading`, `fenced`, `directive`, `widget`, `link`, and `image`.
  - Rich inline `children` on `widget` nodes (`:[**rich**]{tooltip ...}`).
  - Recursive `children: BlockNode[]` on container `directive`s (`:::name` / `::::name`) and optional `"kind"` on GFM alert `blockquote`s.
  - Exact 0-indexed UTF-8 `"range": [start, end]` spans across block and inline nodes.
  - Optional `"plugin_data"` on `SiteAsset` and `"data"` enrichment slots on `fenced`, `directive`, and `widget` nodes.
- **Native $O(N)$ MarkPlus Parser (`src/parser/`)**:
  - Replaced `pulldown-cmark` at runtime with a dedicated linear-time block (`BlockTree` arena) and 5-pass inline arena parser with explicit heap stacks (WASM stack-overflow safe) and `MAX_NESTING_DEPTH = 48` capping (`src/depth.rs`).
  - Added `ParseMode::{Compat, Canonical}`, `parse_document_with_diagnostics`, `parse_document_with_mode`, `parse_body_with_diagnostics`, and `parse_body_with_mode` with structured `Diagnostic` reporting.
- **AST Normalization & Canonical Emitter (`normalize.rs`, `canonical.rs`)**:
  - Added `normalize_asset`, `to_canonical_markdown`, and `convert_document` to convert legacy constructs (GFM alerts, wikilinks, indented code, safe HTML) into round-trip-verified canonical MarkPlus Markdown.
- **Stage 2 `CorePlugin` Pipeline (`plugin.rs`)**:
  - Added `CorePlugin`, `CorePluginRegistry`, `CompileOptions`, `DiagnosticSink`, `ensure_plugin_data`, `ensure_node_data`, and `validate_plugin_output` with atomic rollback on error and single-threaded WASM compatibility.
- **Expanded WebAssembly API**:
  - Added `get_canonical_markdown`, `get_canonical_with_diagnostics_json`, and `get_document_with_diagnostics_json`, and enabled `validate_asset_json_str`, `validate_asset_json_value`, and `parse_json_data_to_ast` on `wasm32`.
- **Documentation & Conformance Suites**:
  - Added `docs/developer-guide.md`, rewrote `docs/usage.md` and `docs/ast-reference.md` for `v2.0`, and added 862-example spec conformance, canonical round-trip, differential fuzz, property range, and 60-pattern pathological scaling suites.

### Changed
- `CompileError` now includes `CompileError::Plugin(PluginError)` alongside `CompileError::InvalidFrontmatter(String)`.
- Hardened `yaml.rs` frontmatter parser against single-character quote panics, deep nesting (`MAX_YAML_DEPTH = 48`), silent nested-block drops, escape sequences, and `null` scalars; frontmatter is validated before body parsing.
- `NormalizeOptions { wikilink_ext }` with `normalize_asset_with` and `convert_document_with`: choose the extension given to `[[wikilink]]` pages (default `.md`; `""` for none). `normalize_asset` / `convert_document` are unchanged.
- `yaml.rs` also reads a block list written at its key's own indent (`tags:` then `- a`), the empty flow map `{}`, and block scalars: `|` literal and `>` folded, with `-`/`+` chomping and an optional indentation digit.
- Canonical frontmatter writing (`to_canonical_markdown`) now quotes keys that start with a YAML indicator character (e.g. `- a`, `[k]`) and writes empty maps as `{}` and maps or lists inside lists as nested blocks, so every frontmatter value the parser reads round-trips unchanged.
- Deduplicated source-language extension tables in `code.rs` and clamped `csv.rs` `col_range` bounds.
- Declared MSRV `rust-version = "1.88"` (`edition = "2024"`).

### Removed
- Removed runtime `pulldown-cmark` dependency (kept solely in `[dev-dependencies]` as a differential-fuzz oracle) and deleted legacy prepass/event-filter modules (`event_filter.rs`, `ast.rs`, `config.rs`).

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
