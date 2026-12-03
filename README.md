# markplus_core

[![Crates.io](https://img.shields.io/crates/v/markplus_core.svg)](https://crates.io/crates/markplus_core)
[![Docs.rs](https://docs.rs/markplus_core/badge.svg)](https://docs.rs/markplus_core)
[![License](https://img.shields.io/crates/l/markplus_core.svg)](https://crates.io/crates/markplus_core)
[![CI](https://github.com/PurnenduK90/markplus-core/actions/workflows/ci.yml/badge.svg)](https://github.com/PurnenduK90/markplus-core/actions/workflows/ci.yml)
[![codecov](https://codecov.io/gh/PurnenduK90/markplus-core/graph/badge.svg)](https://codecov.io/gh/PurnenduK90/markplus-core)

A universal, high-performance Markdown → AST compiler written in Rust by **[Cadiora](https://cadiora.com)**.

`markplus_core` parses Markdown (with optional YAML frontmatter) into a
**structured, versioned JSON AST (`v2.0`)**. It does not render HTML or Typst —
rendering is the responsibility of a downstream crate or plugin that consumes
the AST. This keeps the parser lean and completely independent of any output
target.

---

## Key capabilities

| Feature | Detail |
|---|---|
| **Platform sovereign** | Compiles to native (Tauri, CLI) and WebAssembly (browser/PWA) from one codebase |
| **Versioned AST** | JSON output carries `{ "major": 2, "minor": 0 }` so renderers can detect incompatible shapes |
| **Frontmatter** | YAML frontmatter extracted and serialised to JSON (works natively and on Wasm) |
| **Native parser** | CommonMark 0.31.2 + GFM (tables, task lists, strikethrough, extended autolinks), footnotes, math, alerts, definition lists, superscript/subscript; exact byte ranges, linear time, no `pulldown-cmark` at runtime |
| **Compat & Canonical modes** | Legacy syntax (`[[wikilinks]]`, `> [!NOTE]`, indented code, raw HTML) always parses; `ParseMode::Canonical` adds a warning for each |
| **Data File Parsers** | Parse `.csv`, `.json`, and `.yaml` directly into Markdown Table/Definition List AST nodes |
| **Media File Parsers** | Parse Source Code and Mermaid (`.mmd`) files into Fenced Code Block AST nodes |
| **Unified attributes** | Consistent `{ #id .class key=val }` across headings, fenced blocks, directives, widgets, links, and images |
| **Container directives** | `:::name` / `::::name` blocks always parsed recursively into `children` |
| **Inline widgets** | `:[**text**]{tooltip text="Local oscillator"}` with rich inline `children` |
| **Formal JSON Validation** | Built-in strict JSON validation for `SiteAsset` structure |

---

## Project structure

```text
markplus_core/
├── Cargo.toml
├── docs/
│   ├── usage.md          ← API / CLI usage guide
│   └── ast-reference.md  ← Markdown → AST node reference
└── src/
    ├── lib.rs            ← Public API (native + Wasm exports)
    ├── parser/           ← Native parser (see PARSING_SPEC.md)
    │   ├── block.rs      ← Containers, leaf blocks, `:::` directives, tables, definition lists
    │   ├── inline.rs     ← Inlines, widgets, `{…}` attributes, wikilinks, autolinks
    │   ├── ast.rs        ← AST builder (no recursion) and Canonical-mode warnings
    │   ├── attrs.rs      ← `{ #id .class k=v }` and info-string parsing
    │   └── frontmatter.rs← BOM / YAML frontmatter split
    ├── normalize.rs      ← Compat → canonical AST (`normalize_asset`)
    ├── canonical.rs      ← AST → canonical MarkPlus text (`to_canonical_markdown`)
    ├── depth.rs          ← AST nesting cap (48 levels)
    ├── diagnostics.rs    ← Non-fatal warnings
    ├── plugin.rs         ← CorePlugin trait and registry
    ├── yaml.rs           ← YAML file parser (and frontmatter engine)
    ├── json.rs           ← SiteAsset wire format & validation / JSON parser
    ├── csv.rs            ← CSV file parser
    ├── code.rs           ← Source code file parser
    └── mermaid.rs        ← Mermaid file parser
```

---

## Quick start

### Build

```bash
cargo build --release        # native lib
wasm-pack build --target web # WebAssembly package → pkg/
```

### CLI

The command-line interface for `markplus_core` is provided by the `markplus` crate (the `mpc` command). See the [MarkPlus OSS repository](https://github.com/PurnenduK90/markplus) for CLI usage.

### Rust library

```rust
use markplus_core::{parse_document, parse_document_with_diagnostics, parse_body};

// Full document with frontmatter
let asset = parse_document(raw_md)?;
let json  = asset.to_json()?;      // write to note.json

// With non-fatal parser diagnostics (e.g. unclosed directives/widgets)
let output = parse_document_with_diagnostics(raw_md)?;

// Pre-stripped body only
let ast = parse_body(body_str);

// Canonical mode: the same AST, plus a `canonical.*` warning per legacy construct
let checked = markplus_core::parse_document_with_mode(raw_md, markplus_core::ParseMode::Canonical)?;

// Legacy / mixed Markdown → canonical MarkPlus text (PARSING_SPEC.md §6)
let (canonical, warnings) = markplus_core::convert_document(raw_md)?;
```

### WebAssembly (JavaScript)

```js
import init, { get_ast, get_frontmatter, get_document_json, get_canonical_markdown } from './pkg/markplus_core.js';
await init();

// Plain markdown body → AST array JSON string
const ast = JSON.parse(get_ast(markdownBody));

// Extract raw YAML frontmatter string
const yaml = get_frontmatter(rawMarkdown);

// Raw markdown (with frontmatter) → full SiteAsset JSON string (including parsed meta!)
const site = JSON.parse(get_document_json(rawMarkdown));

// Legacy / mixed Markdown → canonical MarkPlus text
const canonical = get_canonical_markdown(rawMarkdown);
```

---

## Wire format — `note.json`

```json
{
  "schema": { "major": 2, "minor": 0 },
  "meta": {
    "title": "RFSoC Mixer Design Notes",
    "tags": ["rfsoc", "dsp"],
    "date": "2026-05-30"
  },
  "ast": [
    { "t": "heading", "level": 1, "children": [{ "t": "text", "text": "High Frequency Core" }] },
    { "t": "fenced",  "name": "simby", "raw": "[RFSoC] ──► [Filter]" }
  ]
}
```

See [`docs/ast-reference.md`](docs/ast-reference.md) for the full AST node schema.

---

## Schema

The file [`schema/markplus-ast.v2.0.schema.json`](schema/markplus-ast.v2.0.schema.json)
is a **JSON Schema 2020-12** document that formally defines every node type in the AST.

It is the **source of truth** for both `markplus_core` (producer) and all downstream
renderers and plugins (consumers). When a new node type is added, the schema is updated
first — then the core, then the renderers.

### Validate your AST

```bash
# Python (jsonschema)
pip install jsonschema
mpc core note.md | python -c "
import sys, json
from jsonschema import validate
ast = json.loads(sys.stdin.read())
schema = json.load(open('schema/markplus-ast.v2.0.schema.json'))
validate(instance=ast, schema=schema)
print('valid')
"
```

See [`schema/CHANGELOG.md`](schema/CHANGELOG.md) for the schema versioning policy.

---

## Further reading

- [`docs/usage.md`](docs/usage.md) — detailed API and CLI usage
- [`docs/ast-reference.md`](docs/ast-reference.md) — every Markdown construct mapped to its AST node
- [`schema/markplus-ast.v2.0.schema.json`](schema/markplus-ast.v2.0.schema.json) — formal JSON Schema (machine-readable)
- [`schema/CHANGELOG.md`](schema/CHANGELOG.md) — schema versioning history and breaking-change policy
