# markplus_core

[![Crates.io](https://img.shields.io/crates/v/markplus_core.svg)](https://crates.io/crates/markplus_core)
[![Docs.rs](https://docs.rs/markplus_core/badge.svg)](https://docs.rs/markplus_core)
[![License](https://img.shields.io/crates/l/markplus_core.svg)](https://crates.io/crates/markplus_core)
[![CI](https://github.com/PurnenduK90/markplus-core/actions/workflows/ci.yml/badge.svg)](https://github.com/PurnenduK90/markplus-core/actions/workflows/ci.yml)
[![codecov](https://codecov.io/gh/PurnenduK90/markplus-core/graph/badge.svg)](https://codecov.io/gh/PurnenduK90/markplus-core)

A universal, high-performance Markdown → AST (`v2.0`) compiler written in Rust by **[Cadiora](https://cadiora.com)**.

`markplus_core` parses Markdown (with optional YAML frontmatter) into a **structured, versioned JSON AST (`v2.0`)**. It does not render HTML, Typst, or PDF — rendering is the responsibility of downstream crates (`markplus_render`) or plugins that consume the AST. This keeps the core lean, deterministic, and independent of output targets.

---

## Key capabilities

| Feature | Detail |
|---|---|
| **Platform sovereign** | Compiles to native (Tauri, CLI, servers) and WebAssembly (`wasm32-unknown-unknown`) from one codebase |
| **Versioned AST (`v2.0`)** | JSON output carries `{ "major": 2, "minor": 0 }` backed by JSON Schema 2020-12 |
| **Frontmatter** | Dependency-free, WASM-safe YAML frontmatter parser (`meta` extracted identically on native and Wasm) |
| **Native $O(N)$ parser** | CommonMark 0.31.2 + GFM (tables, task lists, strikethrough, extended autolinks), footnotes, math, alerts, definition lists, superscript/subscript; exact UTF-8 byte ranges, explicit stack bounds, zero `pulldown-cmark` at runtime |
| **Compat & Canonical modes** | Legacy syntax (`[[wikilinks]]`, `> [!NOTE]`, indented code, raw HTML) always parses; `ParseMode::Canonical` reports `canonical.*` warnings and `convert_document` normalizes & emits canonical MarkPlus text |
| **Room for plugins, but none inside** | The AST has slots for data added after parsing (`plugin_data`, and `data` on `fenced`, `directive`, `widget`); `validate_ast` checks a changed AST. The plugins are in [`markplus`](https://crates.io/crates/markplus) |
| **Data & Media Helpers** | Parse `.json` and `.csv` into `table`/`definition_list` AST nodes; wrap source code (46 languages) and Mermaid (`.mmd`) into `fenced` AST nodes |
| **Unified attributes** | Consistent `{ #id .class key=val }` across headings, fenced blocks, directives, widgets, links, and images |
| **Container directives & widgets** | Recursive `:::name` … `:::/name` container blocks and `:[**rich**]{tooltip text="..."}` inline widgets |

---

## Project structure

```text
markplus-core/
├── Cargo.toml
├── docs/
│   ├── usage.md             ← User guide (Rust API, ParseMode, data helpers, WASM)
│   ├── ast-reference.md     ← Complete 31-node MarkPlus AST v2.0 reference
│   ├── developer-guide.md   ← Internal pipeline, invariants & test suites
│   └── parsing-spec.md      ← Normative parsing specification
├── schema/
│   └── markplus-ast.v2.0.schema.json ← Formal JSON Schema 2020-12 contract
├── src/
│   ├── lib.rs               ← Public API (native + Wasm exports)
│   ├── parser/              ← Native O(N) block & inline parser (see docs/parsing-spec.md)
│   │   ├── mod.rs           ← Pipeline orchestration & ParseMode
│   │   ├── frontmatter.rs   ← Zero-copy BOM / YAML frontmatter split
│   │   ├── block.rs         ← BlockTree arena, `:::` directives, tables, definition lists
│   │   ├── inline.rs        ← 5-pass inline arena, widgets, `{…}` attributes, wikilinks
│   │   ├── ast.rs           ← Iterative AST builder & Canonical-mode diagnostics
│   │   ├── attrs.rs         ← Unified `{ #id .class k=v }` & info-string parser
│   │   ├── scan.rs          ← Link destination/title, ref-def, HTML block & entity scanners
│   │   ├── entities.rs      ← Sorted HTML5 named entity table (2,125 entries)
│   │   └── punct.rs         ← Bit-packed Unicode punctuation table
│   ├── normalize.rs         ← Compat → canonical AST (`normalize_asset`)
│   ├── canonical.rs         ← AST → canonical MarkPlus text (`to_canonical_markdown`)
│   ├── depth.rs             ← Iterative AST nesting cap (`MAX_NESTING_DEPTH = 48`)
│   ├── diagnostics.rs       ← Non-fatal `Diagnostic` & `ParseOutput`
│   ├── structure.rs         ← AST structure rules (`validate_ast`)
│   ├── yaml.rs              ← Pure-Rust YAML frontmatter parser
│   ├── json.rs              ← `SiteAsset` wire format, validator & JSON data parser
│   ├── csv.rs               ← CSV → `table` AST parser (native)
│   ├── code.rs              ← Source code → `fenced` AST helper (native)
│   └── mermaid.rs           ← Mermaid `.mmd` → `fenced` AST helper (native)
└── tests/                   ← Conformance (862 spec tests), canonical round-trip, fuzz & scaling suites
```

---

## Quick start

### Build

```bash
cargo build --release                  # native library
wasm-pack build --target web --release # WebAssembly package → pkg/
```

### Rust library

```rust
use markplus_core::{
    ParseMode, convert_document, parse_body, parse_document,
    parse_document_with_diagnostics, parse_document_with_mode,
};

// Full document with YAML frontmatter
let asset = parse_document(raw_md)?;
let json = asset.to_json()?;

// With non-fatal parser diagnostics (e.g. unclosed directives/widgets)
let output = parse_document_with_diagnostics(raw_md)?;

// Pre-stripped body only
let ast = parse_body(body_str);

// Canonical mode: identical AST + `canonical.*` warnings on legacy constructs
let checked = parse_document_with_mode(raw_md, ParseMode::Canonical)?;

// Legacy / mixed Markdown → canonical MarkPlus text
let (canonical_md, warnings) = convert_document(raw_md)?;
```

### WebAssembly (JavaScript / TypeScript)

```js
import init, {
  get_ast,
  get_frontmatter,
  get_document_json,
  get_document_with_diagnostics_json,
  get_canonical_markdown,
  get_canonical_with_diagnostics_json,
} from './pkg/markplus_core.js';

await init();

const ast = JSON.parse(get_ast(markdownBody));
const yaml = get_frontmatter(rawMarkdown);
const site = JSON.parse(get_document_json(rawMarkdown));
const checked = JSON.parse(get_document_with_diagnostics_json(rawMarkdown, true));
const canonical = get_canonical_markdown(rawMarkdown);
```

---

## Wire format — `note.json` (`v2.0`)

```json
{
  "schema": { "major": 2, "minor": 0 },
  "meta": {
    "title": "RFSoC Mixer Design Notes",
    "tags": ["rfsoc", "dsp"],
    "date": "2026-05-30"
  },
  "ast": [
    { "t": "heading", "level": 1, "children": [{ "t": "text", "text": "High Frequency Core", "range": [2, 21] }], "range": [0, 22] },
    { "t": "fenced", "name": "simby", "raw": "[RFSoC] ──► [Filter]", "range": [23, 56] }
  ]
}
```

---

## Documentation

- [`docs/usage.md`](https://github.com/PurnenduK90/markplus-core/blob/main/docs/usage.md) — User guide (Rust API, `ParseMode`, diagnostics, data helpers, and WASM)
- [`docs/ast-reference.md`](https://github.com/PurnenduK90/markplus-core/blob/main/docs/ast-reference.md) — Complete 31-node MarkPlus AST `v2.0` reference
- [`docs/parsing-spec.md`](https://github.com/PurnenduK90/markplus-core/blob/main/docs/parsing-spec.md) — Normative syntax → AST mapping, limits, Compat → Canonical conversion, and every intentional difference from CommonMark
- [`docs/developer-guide.md`](https://github.com/PurnenduK90/markplus-core/blob/main/docs/developer-guide.md) — Internal compiler pipeline, invariants, and test suites
- [`schema/markplus-ast.v2.0.schema.json`](https://github.com/PurnenduK90/markplus-core/blob/main/schema/markplus-ast.v2.0.schema.json) — Formal JSON Schema 2020-12 contract
- [`schema/CHANGELOG.md`](https://github.com/PurnenduK90/markplus-core/blob/main/schema/CHANGELOG.md) — Schema versioning history and breaking-change policy
