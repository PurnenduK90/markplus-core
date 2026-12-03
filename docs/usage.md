# markplus_core — Usage Guide

This document covers how to use `markplus_core` in all three modes:
- **CLI** (`mpc`) — emit AST JSON from a Markdown file
- **Rust library** — native integration for Tauri / deploy pipelines
- **WebAssembly** — browser / PWA client-side parsing

---

## 1. CLI (`mpc`)

`mpc` (provided by the `markplus` crate) is the main command-line interface. 
It provides a `core` subcommand that reads a Markdown file and writes the MarkPlus AST JSON to stdout.

### Examples

```bash
# Emit compact JSON
mpc core note.md > note.json

# Emit pretty JSON for inspection
mpc core --pretty note.md | head -40

# Pipe into a renderer
mpc core note.md | my-html-renderer > note.html

# Use in a deploy script
for f in docs/*.md; do
  stem="${f%.md}"
  mpc core "$f" > "${stem}.json"
done
```

---

## 2. Rust library (native)

Add to `Cargo.toml`:

```toml
[dependencies]
markplus_core = { path = "../markplus-core" }
# or from registry once published:
# markplus_core = "0.2"
```

### `parse_document` — full document with frontmatter

Use this for the **deploy pass** — when reading raw `.md` files that may
contain a YAML frontmatter block.

```rust
use markplus_core::{parse_document, CompileError};
use std::fs;

fn deploy(path: &str) -> Result<(), CompileError> {
    let raw = fs::read_to_string(path).unwrap();
    let asset = parse_document(&raw)?;

    // asset.schema  — schema version (currently 1)
    // asset.meta    — Option<serde_json::Value> from YAML frontmatter
    // asset.ast     — Vec<serde_json::Value> block nodes

    let json = asset.to_json().unwrap();
    fs::write("dist/note.json", &json).unwrap();

    // Also write the bare body for AI/LLM consumption
    let body = markplus_core::strip_frontmatter(&raw);
    fs::write("dist/note.md", body).unwrap();

    Ok(())
}
```

### Native: JSON validation helpers

Native-only helpers exist under the `markplus_core::json` module to perform
lightweight validation of `note.json` assets and to read-and-validate a JSON
asset file.

```rust
// Native-only example (not compiled in doctests)
use std::path::Path;
use markplus_core::json;

let path = Path::new("dist/note.json");
let s = std::fs::read_to_string(path).expect("read failed");
json::validate_asset_json_str(&s).expect("schema validation failed");
let asset = json::read_and_validate_asset(path).expect("read+validate failed");
println!("schema = {}", asset.schema);
```

### Native: CSV → table AST helper

A convenience native-only helper parses CSV files into a `table` AST node
compatible with the MarkPlus AST (useful for ingesting spreadsheets).

API (native-only):

- markplus_core::csv::CsvReadOptions — configure start-line, header, row/col ranges
- markplus_core::csv::read_csv_as_table_ast(path, &opts) -> serde_json::Value
- markplus_core::csv::parse_csv_to_table_ast_str(csv_text, &opts) -> serde_json::Value

Example:

```rust
use std::path::Path;
use markplus_core::csv::{CsvReadOptions, read_csv_as_table_ast};

let path = Path::new("data/table.csv");
let opts = CsvReadOptions { header: true, ..Default::default() };
let table = read_csv_as_table_ast(path, &opts).expect("csv->table failed");
// `table` is a serde_json::Value representing a node like:
// { "t":"table", "align": [..], "headers": [...], "rows": [[...]] }
println!("columns = {}", table["headers"].as_array().map(|a| a.len()).unwrap_or(0));
```

### `parse_body` — pre-stripped body only

Use this for **live editor preview** when the caller already holds the raw
Markdown in memory (no frontmatter, or frontmatter already stripped).

```rust
use markplus_core::parse_body;

fn preview(body: &str) -> Vec<serde_json::Value> {
    parse_body(body)  // returns Vec<serde_json::Value>
}
```

### `strip_frontmatter` — extract body slice

Returns the body substring after the closing `---` delimiter, without
allocating a new String. Useful for writing the AI-facing `.md` file.

```rust
let body: &str = markplus_core::strip_frontmatter(&raw);
```

### Parse modes

Every `parse_*` function parses in `ParseMode::Compat`. `ParseMode::Canonical`
returns the same AST plus a `canonical.*` warning for each legacy construct
(alerts, indented code, raw HTML, wikilinks):

```rust
use markplus_core::{ParseMode, parse_document_with_mode};

let out = parse_document_with_mode(&raw, ParseMode::Canonical)?;
for d in &out.diagnostics {
    eprintln!("{}: {}", d.code, d.message);
}
```

`CompileOptions::with_parse_mode` selects the mode for `parse_document_with*`.

### Converting to canonical MarkPlus

```rust
use markplus_core::{convert_document, normalize_asset, parse_document, to_canonical_markdown};

// In one step: parse (Compat) → normalize → emit
let (text, warnings) = convert_document(&raw)?;

// Or step by step
let mut asset = parse_document(&raw)?;
let report = normalize_asset(&mut asset); // `normalize.html_kept` for HTML with no canonical form
let text = to_canonical_markdown(&asset);
```

See `PARSING_SPEC.md` §6 for what is converted and the round-trip guarantee.

### Error handling

```rust
use markplus_core::CompileError;

match parse_document(&raw) {
    Ok(asset)                            => { /* use asset */ }
    Err(CompileError::InvalidFrontmatter(msg)) => eprintln!("bad YAML: {msg}"),
}
```

### Data pipeline — Tauri deploy pass

```text
Raw .md file
    │
    ├─ parse_document()
    │       │
    │       ├── asset.meta     → note.json { "schema": 1, "meta": {...}, "ast": [...] }
    │       └── asset.ast      ┘
    │
    └─ strip_frontmatter()     → note.body.md  (bare markdown for AI tools)
```

---

## 3. WebAssembly API

Build the wasm package:

```bash
wasm-pack build --target web --release
# Output: pkg/
```

Import in JavaScript / TypeScript:

```js
import init, {
  get_ast,
  get_frontmatter,
  get_document_json,
  get_canonical_markdown
} from './pkg/markplus_core.js';

await init();
```

### `get_ast(body: string) → string`

Parse a plain Markdown body (no frontmatter) and return the AST array as
compact JSON.

```js
// Web client data lifecycle:
// 1. Fetch the pre-built site asset once
const site = await fetch('/static_api/note.json').then(r => r.json());

// 2. Display meta immediately (title, tags, date)
document.title = site.meta.title;

// 3. Parse body → AST and render
const ast = JSON.parse(get_ast(site.body));
renderHtml(ast);
```

> **Note:** `site.body` would be a `body` field you store alongside the AST,
> or you can re-parse from the `ast` directly in a renderer that accepts AST.

### `get_frontmatter(rawMd: string) → string`

Extracts and returns the raw YAML frontmatter string (or empty string if none).

### `get_document_json(rawMd: string) → string`

Parse a raw Markdown string (may include frontmatter) and return the full
`SiteAsset` JSON. The frontmatter is now correctly parsed and extracted in Wasm.

```js
// Useful for in-browser live preview of raw markdown
const site = JSON.parse(get_document_json(rawMarkdownText));
// site.ast is ready to pass to a renderer
// site.meta contains the parsed frontmatter JSON
```

### `get_canonical_markdown(rawMd: string) → string`

Convert legacy or mixed Markdown (wikilinks, alerts, indented code, `<kbd>`,
`<mark>`, …) into canonical MarkPlus text (`convert_document`).

---

## 4. Architecture overview

```text
markplus_core  (this crate)
│
├── Parses Markdown → AST JSON
├── Extracts YAML frontmatter → meta JSON (native only)
└── Exports:
    ├── parse_document()          → SiteAsset { schema, meta, ast }
    ├── parse_body()              → Vec<Value>
    ├── parse_*_with_mode()       → Compat / Canonical diagnostics
    ├── convert_document()        → canonical MarkPlus text
    ├── strip_frontmatter()       → &str
    └── [wasm] get_ast()
        [wasm] get_document_json()
        [wasm] get_frontmatter()

markplus_render  (separate crate — see markplus-render/docs/usage.md)
│
└── Consumes AST JSON → HTML string, Typst source, or PDF bytes
    ├── render_html(asset, template)         → HTML string
    ├── render_typst_string(asset, template) → .typ source string
    ├── compile_pdf(typst_src)               → PDF bytes (native + wasm)
    └── render_to_file(asset, template, path) → writes .html / .typ / .pdf
```

The design rule: **`markplus_core` never knows about renderers or plugins**.
The renderer decides what `name: "mermaid"` means. Unknown extension nodes
degrade gracefully to plain code blocks in any well-written renderer.

---

## 5. Extension syntax reference

### Fenced block with attributes

````markdown
```python execute=true linenos timeout=30
print("hello")
```
````

→ AST: `{ "t": "fenced", "name": "python", "attrs": { "execute": "true", "linenos": true, "timeout": "30" }, "raw": "print(\"hello\")" }`

All fenced blocks — whether a programming language, a diagram plugin, or
anything else — produce the same `fenced` node shape. The renderer decides
what to do with it.

### Extended links

```markdown
[datasheet](./rf.pdf){download=true class=doc-link}
```

→ AST: `{ "t": "link", "href": "./rf.pdf", "title": "", "attrs": { "download": "true", "class": "doc-link" }, "children": [...] }`

Without `{...}`: works exactly as standard Markdown, no `attrs` field emitted.

### Extended images

```markdown
![Mixer chain](./mixer.png){width=480 class=diagram}
```

→ AST: `{ "t": "image", "src": "./mixer.png", "title": "", "attrs": { "width": "480", "class": "diagram" }, "children": [...] }`

### Inline widgets

```markdown
:[LO]{tooltip text="Local oscillator"}
:[beta]{badge tone=amber}
:[gain stage]{glossary id=gain-stage}
```

→ AST: `{ "t": "widget", "name": "tooltip", "text": "LO", "attrs": { "text": "Local oscillator" } }`

Widget syntax: `:[visible text]{name key=value key2="quoted value" flag}`

- First token in `{...}` = widget name
- Remaining `key=value` pairs = attrs
- Bare tokens = boolean flags (`{ "flag": true }`)
- Widget appears as an inline node inside `paragraph` / `heading` children

---

## 6. Schema versioning

Every `SiteAsset` carries a `schema` field:

```json
{ "schema": 1, "meta": { ... }, "ast": [ ... ] }
```

Renderers should reject or degrade gracefully when `schema` does not match
the version they were built against. Current version: **1**.

Breaking changes that bump the schema version:
- Renaming any node's `t` field value
- Removing a field from an existing node
- Changing the type of an existing field
