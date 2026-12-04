# `markplus_core` — Developer & Architecture Guide

This guide explains the internal architecture, safety invariants, plugin extension contract, and verification workflow of `markplus_core`.

---

## 1. End-to-End Compilation Pipeline

`markplus_core` is a two-stage, zero-renderer compiler designed to run identically on native platforms and `wasm32-unknown-unknown`:

```text
raw_md (&str)
  │
  ├─ 1. Frontmatter & BOM Prepass (src/parser/frontmatter.rs + src/yaml.rs)
  │     • Zero-copy split of optional UTF-8 BOM (`\u{FEFF}`) and `---` / `...` YAML block
  │     • Validates frontmatter YAML into `meta: Option<Value>` BEFORE parsing body
  │
  ├─ 2. Stage 1A — Native Block Parser (src/parser/block.rs + scan.rs + entities.rs)
  │     • CommonMark appendix line-by-line container/leaf strategy + 4-column tab stops
  │     • Native `:::name` / `::::` container directives, GFM tables, alerts, footnote defs, def lists
  │     • Produces flat `BlockTree` arena (`Vec<Block>`) with zero-copy `Line` byte spans + link `RefDef` map
  │
  ├─ 3. Stage 1B — Native Inline Parser (src/parser/inline.rs + attrs.rs + punct.rs)
  │     • 5-pass flat `Vec<Node>` sibling-linked arena per leaf block / table cell:
  │       Pass 1: Tokenize text, escapes, entities, code spans, math (`$`/`$$`), raw HTML, autolinks, brackets
  │       Pass 2: Resolve `[link]`, `![image]`, `[[wikilink]]`, `[^footnote]`, and `:[widget]{...}` brackets
  │       Pass 3: Modulo-3 CommonMark emphasis + `~~` del + `^` sup + `~` sub delimiter stack
  │       Pass 4: GFM extended autolinks (`www.`, `http(s)://`, `ftp://`, bare emails)
  │       Pass 5: Coalesce adjacent text nodes & materialize `Vec<Value>` iteratively (no call-stack recursion)
  │
  ├─ 4. Stage 1C — Iterative AST Builder & Depth Guard (src/parser/ast.rs + src/depth.rs)
  │     • Explicit `Vec<Frame>` stack lowers `BlockTree` → `Vec<Value>`, splits paragraphs around `$$` `math_block`
  │     • Emits `ParseMode::Canonical` warnings (`canonical.*`) when requested
  │     • `depth::enforce_max_depth` caps structural AST nesting at `MAX_NESTING_DEPTH = 48` iteratively
  │
  ├─ 5. Stage 2 — Post-Parse `CorePluginRegistry` (src/plugin.rs) [Optional]
  │     • Runs pure `CorePlugin::transform(&mut SiteAsset, &CorePluginContext)` hooks in registration order
  │     • Atomic snapshot/rollback + `validate_plugin_output` structural enforcement
  │
  └─ 6. Optional AST Normalization & Canonical Emitter (src/normalize.rs + src/canonical.rs)
        • `normalize_asset`: rewrites Compat nodes (alerts, wikilinks, safe HTML) → canonical MarkPlus AST
        • `to_canonical_markdown`: round-trip-safe formatter back to canonical MarkPlus text
```

---

## 2. Module Map (`src/`)

| Module | Responsibility |
|---|---|
| `src/lib.rs` | Public Rust entry points (`parse_document*`, `parse_body*`, `convert_document`), `CompileError`, and `#[wasm_bindgen]` exports |
| `src/parser/mod.rs` | Orchestrates `frontmatter` → `yaml` → `block` → `ast` → `depth` and defines `ParseMode` |
| `src/parser/frontmatter.rs` | Zero-copy BOM and `---` / `...` frontmatter slicer (`frontmatter_prepass`) |
| `src/parser/block.rs` | Linear-time block parser, `BlockTree` arena, bounded multi-pass unclosed-directive recovery, table & definition-list state machines |
| `src/parser/inline.rs` | 5-pass inline arena parser, widget/link `{...}` attribute attachment, wikilinks, math, extended autolinks |
| `src/parser/ast.rs` | Iterative `BlockTree` → `serde_json::Value` lowering, paragraph display-math splitting, `Canonical` mode diagnostics |
| `src/parser/attrs.rs` | Unified `{ #id .class k=v flag arr=[...] }` tokenizer and lossless typed-value parser |
| `src/parser/scan.rs` | Low-level byte scanners for link destinations/titles, reference definitions, HTML blocks (types 1–7), and entities |
| `src/parser/entities.rs` | Static sorted lookup table of all 2,125 HTML5 named character references (binary-searched) |
| `src/parser/punct.rs` | Compact bit-packed Unicode general-category punctuation table (~2.9 KB) for CommonMark flanking rules |
| `src/depth.rs` | Iterative `MAX_NESTING_DEPTH = 48` tree flattener + iterative drop guard preventing `serde_json::Value` stack overflow |
| `src/diagnostics.rs` | `Diagnostic`, `DiagnosticSeverity`, and `ParseOutput` types |
| `src/plugin.rs` | `CorePlugin`, `CorePluginRegistry`, `CompileOptions`, `DiagnosticSink`, and `validate_plugin_output` |
| `src/normalize.rs` | `normalize_asset` (`Compat` AST → canonical MarkPlus AST) and safe HTML tag/tree converters |
| `src/canonical.rs` | `to_canonical_markdown` deterministic MarkPlus printer with context-sensitive escaping |
| `src/yaml.rs` | Dependency-free, WASM-safe YAML frontmatter parser: block maps/lists, flow lists, block scalars (`MAX_YAML_DEPTH = 48`); subset in `docs/parsing-spec.md` §1 |
| `src/json.rs` | `SiteAsset`, `SchemaVersion`, structural v2.0 validator, and JSON → `table`/`definition_list` converter |
| `src/csv.rs` | Native CSV → `table` AST converter (`CsvReadOptions`) |
| `src/code.rs` | Native source-file extension mapper (46 extensions) → `fenced` AST helper |
| `src/mermaid.rs` | Native `.mmd` → `fenced` (`name: "mermaid"`) AST helper |

---

## 3. Core Engineering Invariants

Any change to `markplus_core` **must** preserve these four invariants:

### 3.1 WASM Stack-Overflow Immunity (No Structural Call-Stack Recursion)
WebAssembly linear memory typically provides a small call stack (~1 MB). Adversarially nested inputs (`> > > ...`, `*a **a ...`, `[[[[...`) must never recurse on the Rust call stack proportionally to input depth:
- `BlockTree` (`Vec<Block>`) and `Inline` (`Vec<Node>`) use flat index arenas.
- `parser::ast::build`, `parser::inline::build_values`, and `depth::enforce_max_depth` use explicit heap `Vec` work stacks.
- Note: Do **not** use `serde_json::json!({ "children": children_vec })` when constructing arbitrarily nested AST nodes — `json!` recursively invokes `to_value` on embedded `Vec<Value>`s. Insert `Value::Array(children_vec)` into a `serde_json::Map` directly so ownership moves in $O(1)$.
- Bounded recursive helpers (`yaml.rs`, `plugin.rs`, `normalize.rs`, `canonical.rs`) enforce explicit depth caps (`MAX_YAML_DEPTH = 48`, `MAX_PLUGIN_AST_DEPTH = 56`, `MAX_DEPTH`).

### 3.2 Linear $O(N)$ Time & Memory Bounds
Every scanner and pass is guarded against quadratic $O(N^2)$ blowups (verified continuously by `tests/pathological.rs` across 60 adversarial patterns from $n = 500$ to $n = 4000$):
- **Directives:** `MAX_DIRECTIVE_DEPTH = 64`; unclosed directive re-parses cap at `MAX_DIRECTIVE_PASSES = 8` followed by batch $O(N)$ `dissolve_directives`. Container continuation matches `&Kind` by reference without cloning heap `String`s per line.
- **Tables:** `MAX_AUTOCOMPLETED_CELLS = 1 << 18` caps synthetic empty `_cell` padding on wide tables with short rows.
- **Thematic breaks:** `no_break_from` memoizes failed break scans across nested list markers on the same line (`- - - ... a`).
- **Attributes:** `MAX_ATTR_BLOCK_LEN = 1024` bytes + forward-only failure memoization on unclosed `{` / quotes.
- **Widgets & Inlines:** `MAX_WIDGET_DEPTH = 32`, `HtmlGuard` memoization on unclosed `<`, binary-searched `skip_prefix` across multi-line spans, `CodeDelims` backtick-length queues, and CommonMark `(opener_bottom)[len % 3][flags]` delimiter bounds.

### 3.3 Exact Document-Relative UTF-8 Byte Ranges
- Every parser-emitted AST node and `Diagnostic.range` uses byte offsets into `strip_frontmatter(raw)`.
- `0 <= start <= end <= body.len()`, `body.is_char_boundary(start)`, `body.is_char_boundary(end)`.
- `parent.start <= child.start && child.end <= parent.end`, and non-pseudo siblings satisfy `prev.end <= next.start`.
- Partially consumed tabs (`4 - col % 4` spaces) track `Line::synthetic` separately so byte offsets into `src` stay exact even inside tab-indented blockquotes and lists.

### 3.4 Lightweight & WASM-First Dependency Policy
Runtime dependencies are intentionally restricted to `serde`, `serde_json`, `wasm-bindgen` (`wasm32` only), and `csv` (native only). Heavy crates (`pulldown-cmark`, `jsonschema`, regex engines) are forbidden in runtime dependencies.

---

## 4. Authoring a Stage 2 `CorePlugin`

Stage 2 plugins implement [`CorePlugin`](../src/plugin.rs):

```rust
use markplus_core::{
    CompileOptions, CorePlugin, CorePluginContext, CorePluginRegistry, PluginError,
    ensure_node_data, ensure_plugin_data, parse_document_with_plugins_and_diagnostics,
};
use markplus_core::json::SiteAsset;
use serde_json::{Value, json};

pub struct MermaidStubPlugin;

impl CorePlugin for MermaidStubPlugin {
    fn name(&self) -> &'static str {
        "mermaid"
    }

    fn transform(
        &self,
        asset: &mut SiteAsset,
        ctx: &CorePluginContext<'_>,
    ) -> Result<(), PluginError> {
        let mut count = 0usize;
        for block in &mut asset.ast {
            if block["t"] == "fenced" && block["name"] == "mermaid" {
                if block["raw"].as_str().unwrap_or("").trim().is_empty() {
                    // Automatically prefixed as `mermaid.empty_diagram`
                    ctx.warn("empty_diagram", "empty mermaid block skipped", None);
                    continue;
                }
                if let Some(data) = ensure_node_data(block) {
                    data.insert("svg".into(), Value::String("<svg/>".into()));
                    count += 1;
                }
            }
        }
        ensure_plugin_data(asset).insert("mermaid_diagrams".into(), json!(count));
        Ok(())
    }
}
```

### Plugin Contract Rules
1. **Allowed enrichment slots:** Only `asset.plugin_data` and `node["data"]` on `fenced`, `directive`, and `widget` nodes may hold custom plugin fields. Attaching `"data"` to any other node type (such as `heading` or `paragraph`), emitting an unknown `"t"`, placing an inline node at top-level `asset.ast`, or exceeding `MAX_PLUGIN_AST_DEPTH` (`56`) is rejected by `validate_plugin_output`.
2. **WASM compatibility:** On native targets `CorePlugin` requires `Send + Sync` so `CorePluginRegistry` can be shared across threads; on single-threaded `wasm32` targets the `Send + Sync` bound is automatically relaxed (`PluginSendSync`), allowing JS-closure-backed plugins.
3. **Recursive includes:** Plugins that compile nested files must call `ctx.options.nested()?` to increment `include_depth` and enforce `max_include_depth` (default `16`).

---

## 5. Test Suites, Conformance & Fuzzing

| Suite | Command / Location | What It Verifies |
|---|---|---|
| Unit & Inline Tests | `cargo test --lib` (`src/**`) | Block/inline edge cases, YAML/JSON/CSV/Code/Mermaid helpers, `KNOWN_NODE_TYPES` ↔ v2.0 JSON Schema parity |
| Spec Conformance & AST Contract | `cargo test --test spec_conformance` | Runs all **862** CommonMark + GFM + extension examples from `markplus-spec-tests`, verifies the shrinking `known_failures.txt` ledger (**837/862**), and checks shared AST fixtures (`fixtures/ast/*.jsonl`) |
| Canonical Round-Trip | `cargo test --test canonical` | Verifies `parse(to_canonical_markdown(normalize(parse(x)))) == normalize(parse(x))` across all 862 spec examples, sample docs, and random fuzz inputs |
| Pathological Scaling & Depth | `cargo test --test pathological` | Verifies linear $O(N)$ scaling across 60 adversarial patterns (`n=500 → 4000`) and stack-safe capping at 20,000 nested levels |
| Differential Fuzzing | `cargo test --test differential_fuzz` | Compares native parser output against `pulldown-cmark` 0.13.6 oracle on generated CommonMark/GFM inputs |
| Range & Schema Property Fuzz | `cargo test --test property_fuzz --test ranges --test schema_v2_validation` | Verifies UTF-8 boundary, parent-contains-child, monotonic sibling ranges, and full Draft 2020-12 JSON Schema validity on thousands of generated documents |

### Updating Shared AST Fixtures (`MARKPLUS_SPEC_BLESS`)
`markplus-spec-tests/fixtures/ast/*.jsonl` is the cross-crate contract consumed by `markplus-render`. If an intentional parser change alters AST output, regenerate and review the fixture diff carefully:

```powershell
$env:MARKPLUS_SPEC_BLESS = "1"
cargo test --test spec_conformance
Remove-Item Env:\MARKPLUS_SPEC_BLESS
git -C ..\markplus-spec-tests diff
```

---

## 6. Schema Versioning & Quality Gates

### Schema Versioning (`schema/markplus-ast.v2.0.schema.json`)
1. Update the JSON Schema **first**, then `src/plugin.rs::KNOWN_NODE_TYPES` (enforced by `known_node_types_match_v2_json_schema`), `src/json.rs`, and `docs/ast-reference.md`.
2. Adding an optional field or new node type bumps `SCHEMA_MINOR`; renaming a `"t"` discriminator, removing a field, or changing a field's type bumps `SCHEMA_MAJOR`.

### Mandatory Pre-Completion Quality Gates
Every PR or task touching `markplus-core` must pass all five checks with zero warnings:

```bash
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
cargo llvm-cov --summary-only   # Must maintain > 85% coverage (currently ~97%+)
```
