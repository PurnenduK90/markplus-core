# `markplus-core` Roadmap (`v2.0+`)

This document reflects the state of `markplus-core` as of **`v2.0.0`** (native $O(N)$ parser, AST Schema `v2.0`, `CorePlugin` pipeline, and `Compat` → `Canonical` normalization) and outlines planned architectural optimizations and ecosystem milestones.

---

## 1. High-ROI Performance & Memory Optimizations

### 1.1 Typed Rust AST (`AstNode<'src>` / `AstNodeOwned`)
- **Current State (`v2.0.0`):** `BlockTree` and `Inline` parse in linear time using compact flat `Vec` arenas, then lower into `Vec<serde_json::Value>`. Each `Value::Object` allocates a `BTreeMap<String, Value>` (~640B leaf node) plus heap-allocated `String` keys (`"t"`, `"text"`, `"range"`), accounting for ~75% of total allocations during compilation.
- **Goal:** Emit a typed `BlockNode` / `InlineNode` enum with custom `serde::Serialize` matching `schema/markplus-ast.v2.0.schema.json` byte-for-byte, keeping `to_value()` as an opt-in bridge. Expected ~10–15× reduction in peak heap allocations and faster serialization.

### 1.2 Fused AST Depth Cap & Reusable Inline Scratch Buffers
- **Current State:** `parser::inline::Inline` allocates fresh `Vec`/`HashMap` arenas per leaf block and table cell, and `depth::enforce_max_depth` + `canonical_inline_diagnostics` perform post-build walks over `Vec<Value>`.
- **Goal:** Reuse a single `Inline` scratch struct inside `ast::Ctx` across all leaves in a document, gate Pass 4 (`extended_autolinks`) behind a 1-bit `saw_autolink_trigger` flag set during Pass 1 tokenization, and fold `MAX_NESTING_DEPTH` enforcement directly into `ast::build` / `inline::build_values`.

### 1.3 Incremental Block Reparsing for Live Editors
- **Current State:** `markplus-editor` re-parses the full document buffer on edits.
- **Goal:** Leverage `BlockTree`'s exact `start_line` / `end_line` and byte `range` boundaries (plus document-wide `refs` invalidation detection) to re-parse only dirty top-level blocks during keystroke edits.

---

## 2. WebAssembly (WASM) Footprint & Interop

### 2.1 Compact HTML5 Entity Table Packing
- **Current State:** `src/parser/entities.rs` stores `[(&str, &str); 2125]` fat-pointer tuples (~90 KB on 64-bit native, ~56 KB in `.wasm` — ~11% of the 498 KB WASM binary).
- **Goal:** Pack entity names and UTF-8 expansions into a single contiguous static `u8` blob indexed by `[(u16, u8, u8); 2125]` (`8 B` per entry, zero pointer relocations), saving ~25–30 KB of `.wasm` binary size.

### 2.2 Direct JS Value Transfer (`serde-wasm-bindgen`)
- **Current State:** WASM exports (`get_document_json`, `get_ast`, `get_document_with_diagnostics_json`) return serialized JSON strings parsed via `JSON.parse()` in JS.
- **Goal:** Evaluate optional `JsValue` exports via `serde-wasm-bindgen` alongside JSON-string exports, and tune release WASM profiles (`lto = true`, `codegen-units = 1`, `panic = "abort"`, `wasm-opt -Oz`).

---

## 3. Language, Frontmatter & Data Ingestion

### 3.1 Open Specification Refinements (`docs/parsing-spec.md`)
- Finalize the nested colon-count closer rule (`::::outer` enclosing unclosed `:::inner` closed by `::::`).
- Decide whether GFM extended autolinks (`www.`, bare emails) remain unconditionally active or configurable while preserving deterministic defaults.

### 3.2 YAML Frontmatter & Structured Data Expansion
- **Current State:** `src/yaml.rs` is a lightweight, WASM-safe frontmatter parser supporting nested block mappings, block/flow lists (including lists at their key's indent), block scalars (`|`, `>` with chomping), comments, escaped strings, booleans, numbers, and `null` (`MAX_YAML_DEPTH = 48`).
- **Goal:** Expose `parse_yaml_data_to_ast` / `read_yaml_data_as_ast` mirroring `parse_json_data_to_ast`; consider non-empty flow maps (`{a: 1}`).
- **Diagnostics:** Include 1-indexed `line` and `column` positions on `CompileError::InvalidFrontmatter` and `Diagnostic`.

### 3.3 Modular Data Ingestion Sub-Crates & Feature Flags
- Introduce granular Cargo features (`csv`, `code`, `mermaid`, `json-data`) so downstream WASM consumers can build an ultra-minimal Markdown-only compiler with `--no-default-features`, and evaluate extracting standalone data/diagram adapters (`TOML`, `BibTeX`, `Typst`/`LaTeX` snippets) into workspace companion crates.
- Remove deprecated `v1`→`v2` transitional aliases (`SiteAsset::new_v2`, `validate_asset_v2_*`, `SCHEMA_V2_*`) in `v3.0`.
