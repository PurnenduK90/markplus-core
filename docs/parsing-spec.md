# MarkPlus Parsing Specification (`AST v2.0`)

> **Guiding Path:** This document defines **exactly** what syntax `markplus-core` parses and **exactly** what AST node each construct produces. Every downstream crate (`markplus-render`, plugins, `markplus` CLI, `markplus-editor`, `markplus-notebook`) relies on this contract.

---

## 1. Core Parsing Invariants

1. **Deterministic & Plugin-Independent:** Given the same source text and `ParseMode`, `markplus-core` produces the **exact same AST** on every machine, regardless of which plugins or themes are installed.
2. **Two-Stage Execution:**
   - **Stage 1 — Core Parse (Pure):** Source text → `SiteAsset` (`schema`, `meta`, `ast`). Never loads external files or runs plugin logic.
   - **Stage 2 — Core Plugin Transform (Optional Post-Parse):** Registered `CorePlugin`s inspect/enrich `SiteAsset` (e.g., `:::include` splicing, `mermaid` SVG generation into `node.data.svg`, `toc` into `asset.plugin_data.toc`).
3. **Document-Relative Byte Ranges:** Every parsed AST node carries `range: [start_byte, end_byte]` as UTF-8 byte offsets into the frontmatter-stripped document body—including nodes nested inside directives, blockquotes, and lists.
4. **Canonical vs Compat Parsing (`ParseMode`):** both modes parse the same syntax and return the **same AST**; they differ only in diagnostics. Select the mode with `parse_document_with_mode`, `parse_body_with_mode`, or `CompileOptions::with_parse_mode` (used by `parse_document_with*`); every other entry point uses `Compat`.
   - `ParseMode::Compat` (default): full CommonMark/GFM plus MarkPlus, including the legacy forms `[[wikilink]]`, GFM alerts (`> [!NOTE]`), indented code, and raw HTML.
   - `ParseMode::Canonical`: additionally emits one warning per legacy construct — `canonical.wikilink`, `canonical.alert`, `canonical.indented_code`, `canonical.raw_html` (HTML blocks and inline HTML) — so a document can be checked before or after `mpc convert` (§6).
5. **Resource Limits (linear time, bounded depth):** Parsing is linear in input size (`tests/pathological.rs` times 60 commonmark.js-style and MarkPlus patterns), the parser never recurses on input structure, and the AST stays shallow enough to drop, serialize, and read back with `serde_json` (whose reader stops at 128 levels):
   - **Nesting depth — 48 levels** (`markplus_core::depth::MAX_NESTING_DEPTH`, top-level blocks are level 1). The children of a node at level 48 are replaced by their plain text (an inline `text` node, or a `paragraph` holding one where a block is required); lists, tables, and definition lists keep their item/cell shape. Warning: `nesting.max_depth`.
   - **Directive nesting — 64 levels.** A deeper `:::name` opener is literal text. Warning: `directive.max_depth`.
   - **Inline widget nesting — 32 levels.** A deeper `:[` is literal text.
   - **Attribute block — 1024 bytes.** A `{ … }` block must close within 1024 bytes of its `{` (it may span soft line breaks, but not leave its paragraph, heading or cell); otherwise it is not an attribute block.
   - **Table cells — 2^18 empty cells** per table (padding short rows); a row that would exceed it ends the table.
6. **Range Conventions:** ranges are half-open byte offsets on UTF-8 character boundaries; a child's range lies inside its parent's, and siblings are ordered and do not overlap (except `_cell`s padding a short row, which share an empty span).
   - Blocks start at their first non-space character; lists, list items and definitions start at their container's content offset; indented code starts after its 4-column indent.
   - Blocks end after the line ending of their last non-blank line (trailing blank lines belong to no block); fenced code ends at its closing fence, without its line ending.
   - A loose list item's paragraph (or setext heading) that holds the `task_marker` starts at the marker.
   - A footnote definition ended by another one on the same line ends where that one starts.
   - Missing table cells are empty spans placed after the row's line ending.

---

## 2. Top-Level Wire Format (`SiteAsset`)

```json
{
  "schema": { "major": 2, "minor": 0 },
  "meta": { "title": "Spec", "tags": ["docs"] },
  "ast": [ /* BlockNode[] */ ],
  "plugin_data": { /* optional, populated post-parse by CorePlugins */ }
}
```

### Frontmatter (`meta`)

| Input | Parsed Result |
|---|---|
| Leading `---\n...\n---` or `---\n...\n...` valid YAML mapping | `"meta": { ... }` |
| No frontmatter | `"meta"` omitted (absent in JSON) |
| Non-mapping YAML (e.g., top-level list `- a`) or invalid YAML | `CompileError::InvalidFrontmatter` |

The frontmatter parser reads a YAML subset:
- **Values:** scalars, quoted strings with escapes, `null`/`~`, flow lists, and the empty flow map `{}`.
- **Block scalars:** `|` (literal: line breaks kept) and `>` (folded: a line break between two ordinary lines becomes a space; empty and more-indented lines keep theirs).
  - Chomping: default (one final line break), `-` (none), `+` (the final break and every trailing empty line).
  - An optional indentation digit `1`–`9`, relative to the key's indent; otherwise the first non-empty content line sets the indent.
  - Content lines may be blank or start with `#`. A line made only of spaces counts as empty.
- **Blocks:** nested block maps and lists.
- **Lists:** a list item holding a nested block (a bare `-` followed by indented lines), and a block list written at its key's own indent (`tags:` followed by `- a`).
- **Comments:** whole-line `#` comments.

Other flow maps (`{a: 1}` stays a string), tab indentation, unterminated quotes and lines left over after a nested block are `InvalidFrontmatter`. The canonical emitter (§6) writes frontmatter in this subset, so `meta` round-trips unchanged.

---

## 3. Unified Attribute Syntax (`{ ... }`)

Used consistently across **`heading`**, **`fenced`**, **`directive`**, **`widget`**, **`link`**, and **`image`**. Whitespace before `{` is **optional** (`:::tabs{id=main}` and `:::tabs {id=main}` parse identically).

### Grammar & Extraction

Inside `{ ... }`, tokens are separated by whitespace or commas (respecting `'...'`, `"..."`, and backslash escapes `\"`, `\'`, `\}`):

| Token Pattern | Parsed Field | JSON Example |
|---|---|---|
| `#my-id` | `id` (string) | `"id": "my-id"` |
| `.my-class` | appended to `classes` (string[]) | `"classes": ["my-class"]` |
| `flag` (bare identifier) | `attrs["flag"] = true` | `"attrs": { "flag": true }` |
| `key=true` / `key=false` | `attrs["key"]` (boolean) | `"attrs": { "key": true }` |
| `key=42` / `key=1.5` | `attrs["key"]` (number) | `"attrs": { "key": 42 }` |
| `key=[a,b]` | `attrs["key"]` (string[]) | `"attrs": { "key": ["a", "b"] }` |
| `key=val` / `key="a b"` / `key='a } b'` | `attrs["key"]` (string, quotes stripped) | `"attrs": { "key": "a b" }` |

*Note:* Empty `id`, empty `classes`, and empty `attrs` are omitted on `heading`, `fenced`, `directive`, `link`, and `image` (on `widget`, `attrs` is always present as `{}` when empty). Quoted `"true"` or `"42"` remains a **string**.

---

## 4. Block Syntax → Exact AST Nodes

### 4.1 `heading`
- **Syntax:** ATX `# Title` .. `###### Title` (optional closing `#` sequence) or setext (`Title` underlined with `===` / `---`), optionally ending with `{ #id .cls key=val }`.
- **Rule:** the attribute block is the last thing in the heading text, at top level (not inside a code span, link or widget). An invalid block stays text.
- **AST:**
  ```json
  {
    "t": "heading",
    "range": [0, 28],
    "level": 2,
    "id": "my-id",
    "classes": ["highlight"],
    "attrs": { "toc": true },
    "children": [ /* InlineNode[] */ ]
  }
  ```

### 4.2 `paragraph`
- **Syntax:** Contiguous text lines separated by blank lines.
- **AST:** `{ "t": "paragraph", "range": [start, end], "children": [ /* InlineNode[] */ ] }`

### 4.3 `fenced` (Code & Raw-Payload Blocks)
- **Syntax:**
  - ```` ```name { #id .cls k=v } ```` ... ```` ``` ````
  - ```` ```name k=v ```` ... ```` ``` ```` (bare space-separated attrs without braces also supported)
  - `~~~name ... ~~~`
  - `:::mermaid`, `:::wavedrom`, `:::name {raw}` … `:::` (raw directives, §4.4)
  - 4-space indented code block (`Compat` mode; `name` is `""`)
- **Rule:** First token of the info string (up to whitespace or `{`) is `name`. Body lines are captured **verbatim** as `raw` (trailing newlines/whitespace trimmed).
- **AST:**
  ```json
  {
    "t": "fenced",
    "range": [0, 45],
    "name": "rust",
    "id": "snippet-1",
    "classes": ["linenos"],
    "attrs": { "highlight": ["1", "3"] },
    "raw": "fn main() {}",
    "data": { /* optional CorePlugin enrichment */ }
  }
  ```

### 4.4 `directive` (Container Block Extensions)
- **Syntax:**
  - Opening: three or more colons then a name — `:::name`, `:::name { #id .cls k=v }` or `:::name k=v` (indent `< 4`, not inside a `fenced` or HTML block). The name starts with a letter or `_` and uses letters, digits, `-`, `_`; otherwise the line is text (`directive.invalid_name`).
  - Closing: `:::` or `:::/name`, with **at least as many colons as the opener** (like a closing code fence). A closer only closes the innermost open directive, and only at that directive's own level: after the same container prefixes, indented `< 4`. `> :::`, `- :::` or `    :::` inside the directive is text. `:::/other` does not close `name` (`directive.mismatched_close`); a closer that closes nothing is text (`directive.stray_close`).
  - So `:::outer` / `:::inner` / `:::/inner` / `:::/outer` closes `inner`, then `outer`, and so does `:::outer` / `:::inner` / `:::` / `:::`. More colons are allowed but never needed for nesting. One closer never closes two directives: a `::::` line while `:::inner` is innermost closes only `inner`.
  - May appear at root, nested inside other directives (64 levels), or inside blockquotes, list items, definition bodies and footnote definitions.
- **Raw directives:** `:::mermaid`, `:::wavedrom` and any `:::name {raw}` hold another language. Their body is not parsed: it is kept verbatim in a `fenced` node (§4.3), with the same `name`, attributes and `raw` as a code fence of that name. The names are fixed here, so parsing does not depend on installed plugins. The closer must have at least as many colons as the opener, so a body line of only `:::` needs a `::::` opener.
- **Rule:** Any other directive body is **always** parsed as MarkPlus blocks into `children: BlockNode[]` (empty `[]` if blank). An unclosed directive is not a directive: its opener line becomes text and the document is parsed again without it (`directive.unclosed`). Code and HTML blocks inside a directive keep `:::` lines verbatim.
- **AST:**
  ```json
  {
    "t": "directive",
    "range": [0, 52],
    "name": "callout",
    "attrs": { "kind": "warning", "title": "Limits" },
    "children": [
      { "t": "paragraph", "children": [{ "t": "text", "text": "Stay below 5V." }] }
    ],
    "data": { /* optional CorePlugin enrichment */ }
  }
  ```

### 4.5 `blockquote`
- **Syntax:** `> quoted text` (or in `Compat` mode: `> [!NOTE]`, `> [!TIP]`, `> [!IMPORTANT]`, `> [!WARNING]`, `> [!CAUTION]`)
- **AST:** `{ "t": "blockquote", "range": [...], "kind"?: "note", "children": [ /* BlockNode[] */ ] }`

### 4.6 `list` & `list_item`
- **Syntax:** `- item` / `* item` (unordered), `1. item` / `5. item` (ordered), `- [ ] todo` / `- [x] done` (task items).
- **AST:**
  - `list`: `{ "t": "list", "ordered": true|false, "start"?: 5, "items": [ /* ListItemNode[] */ ] }`
  - `list_item`: `{ "t": "list_item", "children": [ /* BlockNode[] (loose) or InlineNode[] (tight) */ ] }`
  - Task checkboxes emit `{ "t": "task_marker", "checked": true|false }` as the first inline of the item's first paragraph (tight items: first in `children`). The rest of the marker line is plain paragraph text: it cannot start another block or a reference definition.

### 4.7 `table`
- **Syntax:** GFM pipe table with alignment row (`:---`, `:---:`, `---:`, `---`).
- **AST:**
  ```json
  {
    "t": "table",
    "align": ["left", "center", "right", "none"],
    "headers": [{ "t": "_cell", "children": [ /* InlineNode[] */ ] }],
    "rows": [[{ "t": "_cell", "children": [ /* InlineNode[] */ ] }]]
  }
  ```

### 4.8 `definition_list`
- **Syntax:** `Term` followed by `: Definition`
- **AST:** `{ "t": "definition_list", "items": [{ "t": "_def_title", "children": [...] }, { "t": "_def_body", "children": [...] }] }`

### 4.9 `math_block`
- **Syntax:** `$$…$$` display math (it may span lines), inside a paragraph.
- **Rule:** display math is block-level: it splits its paragraph, and the parts before and after it become separate paragraphs. Where only inlines are allowed (headings, table cells, definition titles, emphasis, links, widgets) it is a `math_inline` instead, with warning `math.inline_fallback`.
- **AST:** `{ "t": "math_block", "range": [...], "src": "..." }`

### 4.10 `footnote_def`
- **Syntax:** `[^label]: paragraph or blocks`
- **AST:** `{ "t": "footnote_def", "range": [...], "label": "label", "children": [ /* BlockNode[] */ ] }`

### 4.11 `hr`
- **Syntax:** `---`, `***`, `___` (outside frontmatter)
- **AST:** `{ "t": "hr", "range": [...] }` (always pushed to enclosing container via `flush_block`).

### 4.12 `html_block`
- **Syntax:** Raw HTML block element (`Compat` mode pass-through; flagged by `Canonical` validator).
- **AST:** `{ "t": "html_block", "range": [...], "html": "..." }`

---

## 5. Inline Syntax → Exact AST Nodes

| Syntax | AST Node `t` | Fields | Notes |
|---|---|---|---|
| Plain text (incl. soft line wraps) | `text` | `text` | Adjacent `Text` + `SoftBreak` coalesce with `\n`; `soft_break` is never emitted |
| `*em*` or `_em_` | `em` | `children` | Nested `InlineNode[]` |
| `**strong**` or `__strong__` | `strong` | `children` | Nested `InlineNode[]` |
| `~~del~~` | `del` | `children` | Nested `InlineNode[]` |
| `^sup^` | `sup` | `children` | Nested `InlineNode[]`. Opens and closes inside a word like `*` (`2^10^`), but not next to whitespace |
| `~sub~` | `sub` | `children` | Nested `InlineNode[]`. A single `~` opens and closes inside a word like `*` (`H~2~O`); `~~` is strikethrough |
| `` `code` `` | `code_span` | `text` | Backticks stripped |
| `$formula$` | `math_inline` | `src` | Raw LaTeX source |
| `[label](url "title"){attrs}` | `link` | `href`, `title`, `id?`, `classes?`, `attrs?`, `children` | `title` is `""` when omitted |
| `![alt](src "title"){attrs}` | `image` | `src`, `title`, `id?`, `classes?`, `attrs?`, `children` | `children` holds parsed alt inline nodes |
| `:[content]{name #id .cls k=v}` | `widget` | `name`, `id?`, `classes?`, `attrs`, `children`, `data?` | `content` parsed into `children: InlineNode[]`. Widget brackets pair like link brackets, so they bind tighter than emphasis (`*a :[b*]{kbd} c*` is `em[a, widget(b*), c]`) and win over reference links and wikilinks. `\:[` is literal |
| `<https://x.y>` / `<a@b.c>` | `link` | `href`, `title`, `children` | An email autolink's `href` gets `mailto:` |
| `www.x.y`, `https://x.y`, `a@b.c` in text | `link` | `href`, `title`, `children` | GFM extended autolinks (trailing punctuation and unbalanced `)` excluded); `www.` gets `http://`, emails `mailto:` |
| `[^label]` | `footnote_ref` | `label` | Only when a `[^label]:` definition exists anywhere in the document; otherwise text |
| `[ ]` / `[x]` (in list item) | `task_marker` | `checked` | Boolean |
| `  \n` or `\\\n` | `hard_break` | *(range only)* | Explicit line break |
| `<tag>...</tag>` (`Compat`) | `raw_html` | `html` | Emits warning in `Canonical` mode / `normalize` |
| `[[Page]]` / `[[Page#Sec\|Alias]]` / `![[img.png]]` | `link` / `image` | `href`/`src`, `title: ""`, `attrs: {"wikilink": true}`, `children` | Legacy syntax: parsed in both modes, warned about in `Canonical` (`canonical.wikilink`); normalized to a standard `link` by `mpc convert` |

---

## 6. Compat → Canonical Normalization (`mpc convert`)

Conversion runs in three steps, all pure Rust and WASM-safe:

1. Parse in `ParseMode::Compat`.
2. `normalize_asset(&mut SiteAsset) -> NormalizeReport` rewrites the Compat nodes into canonical ones, in place.
3. `to_canonical_markdown(&SiteAsset) -> String` writes the asset back as MarkPlus text.

`convert_document(raw) -> Result<(String, Vec<Diagnostic>), CompileError>` runs all three; the WASM export is `get_canonical_markdown(raw)`. `convert_document_with(raw, &NormalizeOptions)` (and `normalize_asset_with`) take the extension for wikilink pages without one: `.md` by default, e.g. `.html` gives `[[My Page]]` → `my-page.html` (`mpc convert --wikilink-ext`).

| Legacy Input | Canonical Output |
|---|---|
| `    indented code` | ```` ```text\nindented code\n``` ```` |
| ```` ```mermaid ````, ```` ```wavedrom ````, ```` ```name {raw} ```` | `:::mermaid`, `:::wavedrom`, `:::name {raw}` |
| `> [!NOTE]\n> body` | `:::callout {kind=note}\nbody\n:::` |
| `[[Design Notes#Mixer\|Mixer]]` | `[Mixer](design-notes.md#mixer)` (page and section slugged; a page with a file extension keeps its name) |
| `![[diagram.png]]` | `![diagram.png](diagram.png)` |
| `<kbd>Ctrl+C</kbd>` | `:[Ctrl+C]{kbd}` |
| `<mark>important</mark>` | `:[important]{mark}` |
| `<span style="color:red">err</span>` | `:[err]{color value=red}` |
| `<b>`/`<strong>`, `<i>`/`<em>`, `<s>`/`<del>`/`<strike>`, `<sub>`, `<sup>` (no attributes) | `**…**`, `*…*`, `~~…~~`, `~…~`, `^…^`; whitespace at the edges moves outside |
| `<u>text</u>` | `:[text]{u}` |
| `<code>x</code>` holding only text | `` `x` `` |
| `<a href="u" title="t">text</a>` (also `target`, `rel`) | `[text](u "t")` |
| `<img src="a.png" alt="A" width="200">` (also `title`, `height`, `loading`) | `![A](a.png){width=200}` |
| `line1<br>line2` | `line1\` + newline + `line2`; in a heading or table cell `line1:[]{br}line2`; dropped at the end of a block |
| `<p align="center">`, `<div align="right">`, `style="text-align: …"`, `<center>` | `:::align {to=center}\n…\n:::` |
| `<p>`, `<div>` (no attributes) | Their content |
| `<h1>` … `<h6>`, also with `align` | `#` … `######`, inside `:::align` |
| `<details><summary>More</summary>…</details>` | `:::callout {kind=note open=false title=More}\n…\n:::` (`open` for `<details open>`) |
| `<video src="a.mp4" width="400">`, or with `<source>` | `:::video {src=a.mp4 width=400}\n:::`; playback options (`autoplay`, `loop`, `poster`, …) are dropped |
| `<iframe>` of YouTube or Vimeo | `:::video {src=…}\n:::`; size and player options are dropped |
| `<hr>` | `---` |
| `**bold**` / `*italic*` / `` `code` `` / ```` ```lang ```` | Preserved as standard MarkPlus primitives |
| Arbitrary HTML (`<script>`, `<table>...`, a tag with other attributes, an unpaired tag) | Preserved, with a `normalize.html_kept` warning in `NormalizeReport` |

**Block HTML.** An element may open in one HTML block and close in a later one, with Markdown between them. It is converted only if every tag and attribute from its opening to its closing tag is in the table; otherwise all of it is kept. HTML directly inside a list item is converted only when it is inline, since a new paragraph could change whether the list is tight.

Normalization also puts four AST shapes that Markdown cannot write into their canonical form:
- An HTML block ends with a line break.
- An HTML block of CommonMark types 1–5 that never meets its end condition (`<!-- …` without `-->`) gets its end marker on a line of its own. The warning says so.
- Leading whitespace on an HTML block's first line is dropped.
- A loose list of one item holding one paragraph becomes tight, and adjacent definition lists that are both tight or both loose become one.

The pass first applies the §1.5 depth cap, and it is idempotent. New nodes take the range of the source they replace.

**Canonical text style.** The emitter writes one fixed style:
- frontmatter keys sorted;
- ATX headings (setext only for a heading that spans lines), `-` bullets and `1.` numbering (`*` / `)` for a list right after another);
- backtick fences long enough for their content, `*` emphasis (`_` where nesting or adjacency needs it), `---` breaks;
- `{…}` attributes, quoted only when needed;
- directives with three colons, closed by `:::/name` when another directive is inside them and by `:::` otherwise (raw directives use more colons when their body has a line starting with `:::`);
- `<…>` for links that are autolinks.

Text is backslash-escaped wherever a character could start syntax, and whitespace or line breaks the parser would trim are written as entities (`&#32;`, `&#10;`). An escape also splits a would-be GFM extended autolink (`www\.`, `http\://`, `\@`).

**Round-trip guarantee.** For a normalized asset, parsing the canonical text in either mode gives the same AST, ranges aside, and emitting it again gives the same text. `tests/canonical.rs` checks this on all 862 spec examples, the samples and 4 × 1,000,000 random inputs. A document with no kept HTML parses in `Canonical` mode with no `canonical.*` warnings. Known exceptions:
- Inline HTML at the start of a paragraph line opens an HTML block when written at a block start.
- HTML or math (inline or display) spanning lines inside a container may come from a lazy continuation line, which the canonical text (writing every container prefix) cannot express.
- Emphasis runs that cannot be kept apart: emphasis nested three levels deep (`***a*b**c*`), or emphasis at the edge of emphasis where a letter, digit or `_` touches the runs. Which runs pair is decided by CommonMark's rule of 3 over the whole run, which the emitter's per-node `*`/`_` choice does not model.
- An attribute key or value spanning lines inside a container (same cause as lazy lines).
- An empty list item right after paragraph text: its content was a reference definition, and an empty item cannot interrupt a paragraph.
- `$` math pairing that depends on `pulldown-cmark`'s brace counting (math example 44).

---

## 7. Differences from CommonMark, GFM and `pulldown-cmark`

The parser follows the CommonMark 0.31.2 reference algorithm and GFM 0.29 extensions. Its inline algorithm is ported from `pulldown-cmark` 0.13 (MIT) so that ranges match ASTs produced before the native parser. `tests/spec_conformance.rs` runs every spec example; `tests/spec/known_failures.txt` lists each example that differs, with its reason. `tests/differential_fuzz.rs` compares random plain Markdown with `pulldown-cmark` and skips each difference below by a named rule.

### 7.1 MarkPlus deviations from the spec examples

| Behaviour | Spec examples affected |
|---|---|
| Fenced and indented code `raw` trims trailing whitespace and blank lines (§4.3) | commonmark 118, 129, 318 |
| `$$…$$` display math is block-level (§4.9) | math 4, 16, 17, 21, 23, 24, 34, 37 |
| Single `~x~` is subscript, `~~x~~` strikethrough (§5) | strikethrough 6, 7, 9, 15, 16 |
| `[[…]]` is a wikilink before reference links (§5) | commonmark 548, 559, 590 |
| GFM extended autolinks are on in all modes (§5) | commonmark 608, 611, 612; footnotes 16; wikilinks 5 |

The only other ledger entry, gfm 652 (the GFM tagfilter), is an HTML-output rule for renderers.

### 7.2 Where the parser follows CommonMark / cmark-gfm rather than `pulldown-cmark`

- A line holding only `</pre>`, `</script>`, `</style>` or `</textarea>` is not an HTML block (type 7 excludes them).
- A tab before `>` is 4 columns of indentation: indented code, not a block quote marker.
- An ATX closing `#` sequence next to a tab is stripped (`# a #\t` is `a`).
- Reference definitions: the destination may be on the next (lazy) line; a repeated definition is still a definition (the first wins); a definition followed by a whitespace-only line is still a definition.
- Blank lines inside HTML blocks 1–5 make an enclosing list loose; HTML block lines keep their tabs.
- List ranges do not run over following reference definitions or the next line's `>`; tab-indented nested items start after the tab.
- A table header on a lazy continuation line: the paragraph's last line is the header, in the delimiter row's container (cmark-gfm).
- The line after an alert tag (`> [!NOTE]`) is paragraph text unless it could interrupt a paragraph (GitHub).
- An empty footnote definition line (`[^a]:`) is not a blank line for list looseness.
- A header-row candidate ending in `\` is not a table row, and the paragraph continues through it (`pulldown-cmark` ends the paragraph without building a table).

### 7.3 MarkPlus rules

- A definition marker `:` needs whitespace after it, also for delimiter-like lines (`:-:|--:`) that are not under a table header.
- An empty definition (`:`) ends at a following blank line, like an empty list item, so a later `: d` is a new definition.
- Directives close only at their own level (§4.4); unclosed directives are text.
- Attribute blocks (`{…}`) are read inside their own leaf: they are not Markdown (no code spans, HTML or emphasis inside them) and cannot cross a blank line.
- Footnote references and reference definitions are document-wide, including inside directives.

### 7.4 `pulldown-cmark` behaviour kept on purpose (ranges and text unchanged)

- Code spans and inline HTML keep a continuation line's own indentation.
- ATX headings keep a trailing tab (only spaces are trimmed).
- The rest of a task-marker line is plain paragraph text.
- A backslash line break that ends link text stays a break unless a delimiter precedes it.
- An empty list item that ends at a blank `> ` line extends over it, like its list.

---

## 8. Diagnostics

Diagnostics are non-fatal warnings (`ParseOutput.diagnostics`), each with a `code`, a message, and the source `range` where one applies. The parser always produces an AST.

| Code | When |
|---|---|
| `frontmatter.bom_stripped` | A leading UTF-8 BOM was removed |
| `directive.unclosed` | A `:::name` opener has no closer; the opener is text |
| `directive.mismatched_close` | `:::/other` while `:::name` is the innermost open directive |
| `directive.stray_close` | A `:::` / `:::/name` line closes nothing at its level |
| `directive.invalid_name` | A `:::` opener whose name is not valid |
| `directive.max_depth` | A directive opener beyond 64 levels; it is text |
| `widget.unclosed` | A `:[` opener that no `]` closes |
| `widget.invalid_attrs` | `:[…]{` whose block never closes or has no valid widget name; the text stays literal |
| `attrs.invalid_key` | An attribute key that is empty or not `[A-Za-z_:][A-Za-z0-9_.:-]*` (directives, fences, widgets, links, images, headings); the key is kept |
| `math.inline_fallback` | Display math where only inlines are allowed (§4.9) |
| `nesting.max_depth` | Content below 48 levels was flattened to text (§1.5) |
| `canonical.alert`, `canonical.indented_code`, `canonical.plugin_fence`, `canonical.raw_html`, `canonical.wikilink` | `ParseMode::Canonical` only: a legacy construct (§1.4) |
| `normalize.html_kept` | From `normalize_asset` / `convert_document`, not the parser: HTML with no canonical form is kept (§6) |
