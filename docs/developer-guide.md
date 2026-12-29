# `markplus_core` — Developer & Architecture Guide

This guide explains the internal architecture, safety invariants, and verification workflow of `markplus_core`.

---

## 1. End-to-End Compilation Pipeline

`markplus_core` is a zero-renderer compiler designed to run identically on native platforms and `wasm32-unknown-unknown`:

```mermaid
flowchart TD
  raw["raw_md (&str)"] --> fm
  fm["1. Frontmatter and BOM prepass<br/>frontmatter.rs, yaml.rs<br/>zero-copy BOM and --- split, YAML → meta"]
  fm --> block["2. Block parser<br/>block.rs, scan.rs, entities.rs<br/>CommonMark containers, ::: directives, tables,<br/>alerts, footnotes, definition lists → flat BlockTree arena"]
  block --> inline["3. Inline parser<br/>inline.rs, attrs.rs, punct.rs<br/>5 passes: tokenize, brackets, emphasis,<br/>extended autolinks, coalesce"]
  inline --> builder["4. AST builder and depth guard<br/>ast.rs, depth.rs<br/>iterative lowering, math_block split,<br/>canonical.* warnings, MAX_NESTING_DEPTH = 48"]
  builder --> asset["SiteAsset"]
  asset -.-> norm["5. normalize_asset (optional)<br/>normalize.rs<br/>Compat nodes → canonical nodes"]
  norm -.-> canon["to_canonical_markdown<br/>canonical.rs<br/>round-trip-safe MarkPlus text"]
```

Stage details:

- The **block parser** works line by line with 4-column tab stops, and records
  zero-copy `Line` byte spans plus the link reference-definition map.
- The **inline parser** runs per leaf block or table cell on a flat, sibling-linked
  `Vec<Node>` arena:
  1. tokenize text, escapes, entities, code spans, math (`$`/`$$`), raw HTML,
     autolinks, brackets;
  2. resolve `[link]`, `![image]`, `[[wikilink]]`, `[^footnote]` and
     `:[widget]{...}` brackets;
  3. modulo-3 CommonMark emphasis plus the `~~` del, `^` sup and `~` sub
     delimiter stack;
  4. GFM extended autolinks (`www.`, `http(s)://`, `ftp://`, bare emails);
  5. coalesce adjacent text and materialise `Vec<Value>` iteratively (no
     call-stack recursion).
- The **AST builder** lowers `BlockTree` → `Vec<Value>` with an explicit
  `Vec<Frame>` stack; `depth::enforce_max_depth` caps nesting iteratively.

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
| `src/diagnostics.rs` | `Diagnostic`, `DiagnosticSeverity` and `ParseOutput` types; `LineIndex`, which finds the line and column of a range |
| `src/structure.rs` | `validate_ast`: the structure rules of the AST, for programs that change it after parsing |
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
- Bounded recursive helpers (`yaml.rs`, `structure.rs`, `normalize.rs`, `canonical.rs`) enforce explicit depth caps (`MAX_YAML_DEPTH = 48`, `MAX_AST_DEPTH = 56`, `MAX_DEPTH`).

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

## 4. What Core Leaves to Others

Core reads **one** document or file and knows nothing about projects or plugins. The crates split the work like this:

1. **Parse** (`markplus_core`): text → AST.
2. **Expand** (`markplus`): `ExpandPlugin`s change the AST. `:::include` inserts other files, `:::mermaid` gets its SVG, `:::toc` its headings. Guide: [creating a plugin](https://github.com/PurnenduK90/markplus-oss/blob/main/docs/creating-a-plugin.md).
3. **Render** (`markplus_render`): AST → HTML or Typst.

So `:::include` is an ordinary directive here, and `convert_document` leaves it as written. A feature that needs a second file, a tool or the whole project does not belong in core.

Rules for a program that changes the AST, all checked by `validate_ast`:

- Its own data goes only in `asset.plugin_data`, and in `node["data"]` (an object) on `fenced`, `directive` and `widget` nodes.
- Every `"t"` is a known node type, and only block nodes are at the top level of `asset.ast`.
- Nesting is at most `MAX_AST_DEPTH` (`56`) levels.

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
1. Update the JSON Schema **first**, then `src/structure.rs::KNOWN_NODE_TYPES` (enforced by `known_node_types_match_v2_json_schema`), `src/json.rs`, and `docs/ast-reference.md`.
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
