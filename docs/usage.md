# `markplus_core` — User Guide (`v2.0`)

`markplus_core` is the universal, zero-renderer Markdown → AST (`v2.0`) compiler for the MarkPlus ecosystem. It compiles Markdown (with optional YAML frontmatter) into a deterministic, versioned JSON AST (`SiteAsset`), supports `Compat` and `Canonical` parsing modes with non-fatal diagnostics, normalizes legacy Markdown constructs into canonical MarkPlus syntax, and exposes a pure post-parse `CorePlugin` pipeline across both native and WebAssembly targets.

- **AST Reference:** [`docs/ast-reference.md`](ast-reference.md)
- **Developer & Architecture Guide:** [`docs/developer-guide.md`](developer-guide.md)
- **Formal JSON Schema:** [`schema/markplus-ast.v2.0.schema.json`](../schema/markplus-ast.v2.0.schema.json)

---

## 1. Installation

### Rust (`Cargo.toml`)

```toml
[dependencies]
markplus_core = "2.0"
```

Minimum Supported Rust Version (MSRV): **Rust 1.88** (`edition = "2024"`).

### WebAssembly (`wasm-pack`)

```bash
wasm-pack build --target web --release
# Generates ES module + TypeScript declarations in ./pkg/
```

### CLI (`mpc`)

The command-line binary (`mpc`) lives in the top-level `markplus` facade crate rather than `markplus_core`:

```bash
mpc core note.md > note.json
mpc core --pretty note.md
```

---

## 2. Core Rust API

### 2.1 Full Document Compilation (`parse_document*`)

Use `parse_document` or `parse_document_with_diagnostics` when compiling raw `.md` files that may start with a UTF-8 BOM (`\u{FEFF}`) or a `---` YAML frontmatter block.

- Frontmatter is stripped and parsed into `asset.meta: Option<serde_json::Value>` on **both native and `wasm32`** targets.
- Every AST `"range": [start, end]` and `Diagnostic.range` is a 0-indexed UTF-8 byte span relative to the **stripped body** (`strip_frontmatter(raw)`).

```rust
use markplus_core::{
    CompileError, ParseOutput, parse_document, parse_document_with_diagnostics, strip_frontmatter,
};

fn compile_markdown(raw_md: &str) -> Result<String, CompileError> {
    // 1. Parse document + collect non-fatal warnings
    let ParseOutput { asset, diagnostics } = parse_document_with_diagnostics(raw_md)?;

    assert_eq!(asset.schema.major, 2);
    assert_eq!(asset.schema.minor, 0);

    for diag in &diagnostics {
        eprintln!("[{:?}] {}: {} ({:?})", diag.severity, diag.code, diag.message, diag.range);
    }

    // 2. Zero-copy slice of the Markdown body (BOM and frontmatter removed)
    let _body_slice: &str = strip_frontmatter(raw_md);

    // 3. Serialize SiteAsset { schema, meta, ast, plugin_data } to JSON
    let json = asset.to_json().expect("SiteAsset serialization is infallible");

    // Or if you do not need diagnostics:
    let _asset_only = parse_document(raw_md)?;
    Ok(json)
}
```

### 2.2 Body-Only Compilation (`parse_body*`)

Use `parse_body` or `parse_body_with_diagnostics` when frontmatter has already been stripped or is known to be absent (e.g., live editor buffers or fragments). Body parsing never fails: malformed extensions degrade deterministically to plain text and record warnings.

```rust
use markplus_core::{parse_body, parse_body_with_diagnostics};

let ast = parse_body("# Hello\n\nPress :[Ctrl]{kbd}.\n");
assert_eq!(ast[0]["t"], "heading");

let (ast, diagnostics) = parse_body_with_diagnostics(":::unclosed\nbody\n");
assert_eq!(diagnostics[0].code, "directive.unclosed");
assert_eq!(ast[0]["t"], "paragraph");
```

### 2.3 Error Handling (`CompileError`)

`CompileError` has two variants:
1. `CompileError::InvalidFrontmatter(String)` — malformed YAML frontmatter (checked before body parsing runs).
2. `CompileError::Plugin(PluginError)` — a registered `CorePlugin` returned an error or produced an invalid AST.

```rust
use markplus_core::{CompileError, parse_document};

match parse_document(raw_md) {
    Ok(asset) => println!("Parsed {} top-level blocks", asset.ast.len()),
    Err(CompileError::InvalidFrontmatter(msg)) => eprintln!("Frontmatter YAML error: {msg}"),
    Err(CompileError::Plugin(err)) => eprintln!("Plugin `{}` failed: {}", err.plugin, err.message),
}
```

---

## 3. Parse Modes & Diagnostics

### 3.1 `ParseMode::Compat` vs `ParseMode::Canonical`

Both modes produce the **exact same AST** for every input ("same source, same AST"). They differ only in diagnostics:

- **`ParseMode::Compat` (default):** Accepts legacy/ecosystem syntax (`> [!NOTE]` alerts, `[[wikilinks]]`, 4-space indented code blocks, and raw HTML) silently, emitting warnings only on syntax fallbacks or safety caps.
- **`ParseMode::Canonical`:** Additionally emits `canonical.*` warnings whenever a legacy construct is encountered so authors or CI linters can migrate to canonical MarkPlus syntax.

```rust
use markplus_core::{ParseMode, parse_document_with_mode};

let out = parse_document_with_mode("> [!NOTE]\n> Use [[Page]].\n", ParseMode::Canonical)?;
for d in &out.diagnostics {
    println!("{}: {}", d.code, d.message);
    // canonical.alert: ...
    // canonical.wikilink: ...
}
```

### 3.2 Diagnostic Codes Reference

| Code | Emitted When |
|---|---|
| `frontmatter.bom_stripped` | Leading UTF-8 BOM (`U+FEFF`) was stripped before parsing |
| `directive.unclosed` | `:::name` opener reached container end without matching closer; dissolved to paragraph text |
| `directive.mismatched_close` | `:::/other` did not match open `:::name`; kept as text |
| `directive.stray_close` | `:::` or `:::/name` appeared with no open directive at its container level |
| `directive.invalid_name` | `:::` opener had an invalid extension identifier |
| `directive.max_depth` | Directive nesting exceeded `64` levels; deeper openers kept as text |
| `widget.unclosed` | `:[label` had no matching `]{...}` before block end |
| `widget.invalid_attrs` | `:[label]{...}` had empty `{}` or first token was not a valid widget name |
| `attrs.invalid_key` | Attribute token inside `{...}` had an invalid key syntax |
| `math.inline_fallback` | Display math `$$...$$` inside an inline-only container (heading, emphasis, table cell) fell back to `math_inline` |
| `nesting.max_depth` | AST nesting exceeded `MAX_NESTING_DEPTH` (`48`); deeper children flattened safely |
| `canonical.alert` | (`Canonical` mode) GFM alert `> [!NOTE]` used instead of `:::callout` |
| `canonical.wikilink` | (`Canonical` mode) `[[target]]` / `![[embed]]` used instead of standard link/image |
| `canonical.indented_code` | (`Canonical` mode) 4-space indented code block used instead of fenced ```` ``` ```` block |
| `canonical.plugin_fence` | (`Canonical` mode) ```` ```mermaid ```` / ```` ```wavedrom ```` fence used instead of `:::mermaid` / `:::wavedrom` |
| `canonical.raw_html` | (`Canonical` mode) `html_block` or inline `raw_html` used |
| `normalize.html_kept` | (`normalize_asset`) Raw HTML had no lossless MarkPlus equivalent (e.g. `<script>`, complex attributes) and was preserved |
| `<plugin>.<code>` | Reported by a Stage 2 `CorePlugin` via `CorePluginContext::warn` / `report` |

---

## 4. Normalization & Canonical MarkPlus Emitter

`markplus_core` includes a round-trip-tested AST normalizer and canonical Markdown emitter:

- `normalize_asset(&mut SiteAsset) -> NormalizeReport`: Rewrites legacy constructs into canonical MarkPlus AST nodes:
  - GFM alerts (`blockquote` with `kind`) → `:::callout {kind="..."}` directives
  - Wikilinks (`attrs.wikilink`) → standard links/images
  - HTML with an equivalent (`<kbd>`, `<mark>`, `<u>`, `<em>`, `<strong>`, `<code>`, `<del>`, `<sup>`, `<sub>`, `<br>`, `<hr>`, `<a>`, `<img>`, `<h1>`–`<h6>`, `<p>`, `<div>`, `<center>`, `<details>`, `<video>`, YouTube and Vimeo `<iframe>`) → native nodes, widgets and directives; the full table is in [parsing-spec §6](parsing-spec.md)
- `to_canonical_markdown(&SiteAsset) -> String`: Formats a `SiteAsset` (frontmatter + AST) into deterministic canonical MarkPlus Markdown. Re-parsing the output reproduces the normalized AST (ranges aside).
- `convert_document(raw_md: &str) -> Result<(String, Vec<Diagnostic>), CompileError>`: Convenience pipeline running `parse_document_with_diagnostics` → `normalize_asset` → `to_canonical_markdown`.

```rust
use markplus_core::convert_document;

let (canonical_md, diagnostics) = convert_document("> [!TIP]\n> Press <kbd>Ctrl</kbd>\n")?;
// Emits:
// :::callout {kind=tip}
// Press :[Ctrl]{kbd}
// :::
```

---

## 5. Post-Parse Plugin Pipeline (`CorePlugin`)

Stage 1 parsing is strictly plugin-independent. Stage 2 enrichment runs deterministic, in-memory `CorePlugin` transforms over `SiteAsset`:

- Plugins can populate top-level `asset.plugin_data` (via `ensure_plugin_data`) and per-node `data` objects on `fenced`, `directive`, and `widget` nodes (via `ensure_node_data`).
- Execution is **atomic**: if any plugin errors or produces an AST that fails `validate_plugin_output`, `asset` and `DiagnosticSink` roll back untouched.

```rust
use markplus_core::{
    CompileOptions, CorePlugin, CorePluginContext, CorePluginRegistry, ParseMode, PluginError,
    ensure_plugin_data, parse_document_with_plugins_and_diagnostics,
};
use markplus_core::json::SiteAsset;
use serde_json::json;

struct WordCountPlugin;

impl CorePlugin for WordCountPlugin {
    fn name(&self) -> &'static str {
        "wordcount"
    }

    fn transform(&self, asset: &mut SiteAsset, _ctx: &CorePluginContext<'_>) -> Result<(), PluginError> {
        ensure_plugin_data(asset).insert("blocks".into(), json!(asset.ast.len()));
        Ok(())
    }
}

let registry = CorePluginRegistry::new().with(WordCountPlugin);
let options = CompileOptions::new()
    .with_parse_mode(ParseMode::Canonical)
    .with_source_path("docs/intro.md")
    .with_root_dir("docs");

let out = parse_document_with_plugins_and_diagnostics("# Title\n\nBody.\n", &registry, &options)?;
assert_eq!(out.asset.plugin_data.unwrap()["blocks"], 2);
```

---

## 6. Asset Validation & Data / Media Ingestion Helpers

### 6.1 Structural `SiteAsset` Validation (`json` module — Native & WASM)

- `validate_asset_json_str(s: &str) -> Result<(), String>`
- `validate_asset_json_value(v: &Value) -> Result<(), String>`
- `read_and_validate_asset(path: &Path) -> Result<SiteAsset, String>` *(native only)*

### 6.2 Structured Data & Media Helpers

| Function | Availability | Output AST Node |
|---|---|---|
| `parse_json_data_to_ast(json_str: &str) -> Result<Value, String>` | Native + WASM | Array of objects → `table`; single object → `definition_list` |
| `read_json_data_as_ast(path: &Path) -> Result<Value, String>` | Native | File wrapper around `parse_json_data_to_ast` |
| `parse_csv_to_table_ast_str(csv: &str, opts: &CsvReadOptions) -> Result<Value, String>` | Native | Rectangular `table` with optional header, delimiter, `row_range`, and `col_range` |
| `read_csv_as_table_ast(path: &Path, opts: &CsvReadOptions) -> Result<Value, String>` | Native | File wrapper around `parse_csv_to_table_ast_str` |
| `parse_code_to_fenced_ast(src: &str, lang: &str, attrs: Option<Map>) -> Value` | Native | `fenced` block node |
| `read_code_as_fenced_ast(path: &Path, attrs: Option<Map>) -> Result<Value, String>` | Native | Detects language across 46 extensions (`extension_to_language`, `is_known_code_extension`) |
| `parse_mermaid_to_fenced_ast(mmd: &str, attrs: Option<Map>) -> Result<Value, String>` | Native | `fenced` node with `name: "mermaid"` |
| `read_mermaid_as_fenced_ast(path: &Path) -> Result<Value, String>` | Native | File wrapper for `.mmd` files |

---

## 7. WebAssembly (JavaScript / TypeScript) API

```ts
import init, {
  get_ast,
  get_frontmatter,
  get_document_json,
  get_document_with_diagnostics_json,
  get_canonical_markdown,
  get_canonical_with_diagnostics_json,
} from './pkg/markplus_core.js';

await init();

// 1. Body-only Markdown → JSON array of BlockNode
const ast = JSON.parse(get_ast('# Heading\n\nBody text.\n'));

// 2. Raw Markdown → raw YAML frontmatter string (or "" if none)
const rawYaml = get_frontmatter(rawMd);

// 3. Raw Markdown → SiteAsset JSON ({ schema: { major: 2, minor: 0 }, meta, ast })
const asset = JSON.parse(get_document_json(rawMd));

// 4. Raw Markdown → ParseOutput JSON ({ asset, diagnostics }) in Compat (false) or Canonical (true) mode
const checked = JSON.parse(get_document_with_diagnostics_json(rawMd, true));

// 5. Legacy / mixed Markdown → canonical MarkPlus Markdown string
const canonicalMd = get_canonical_markdown(rawMd);

// 6. Legacy / mixed Markdown → { markdown, diagnostics } JSON
const converted = JSON.parse(get_canonical_with_diagnostics_json(rawMd));
```

---

## 8. MarkPlus Syntax Quick Reference

### Unified `{ #id .class key=val }` Attributes
Supported on **headings** (ATX & Setext), **fenced blocks**, **container directives**, **inline widgets**, **links**, and **images**:
- `#my-id` → `"id": "my-id"`
- `.cls1 .cls2` → `"classes": ["cls1", "cls2"]`
- Bare `flag` → `"attrs": { "flag": true }`
- Lossless numbers `n=42 ratio=1.5` → JSON numbers (`zip=02134` and `ver=1.10` stay strings so leading/trailing zeroes are never lost)
- Quoted strings `title="a \"b\""` → `"a \"b\""`
- String arrays `items=[1, "a b", c]` → `["1", "a b", "c"]`

### Container Directives
```markdown
:::columns {#grid .two-col cols=2}
:::col
Left column with **rich blocks**.
:::
:::col
Right column.
:::
:::/columns
```

### Inline Widgets
```markdown
Press :[**Ctrl** + `C`]{kbd .shortcut os="linux"} to copy.
```
- First token inside `{...}` must be a valid widget identifier (`[A-Za-z_][A-Za-z0-9_-]*`).
- Bracketed label is parsed recursively as inline Markdown into `children: InlineNode[]`.
