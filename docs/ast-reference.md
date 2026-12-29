# MarkPlus AST Reference (`v2.0`)

Every MarkPlus document compiles to a `SiteAsset` JSON payload conforming to [`schema/markplus-ast.v2.0.schema.json`](../schema/markplus-ast.v2.0.schema.json).

- **Deterministic & plugin-independent:** parsing produces identical AST node shapes on every machine and target (`native` and `wasm32`) regardless of installed plugins.
- **Slots for later data:** programs that change the AST after parsing, such as the expand plugins of the `markplus` crate, may attach structured metadata only to top-level `plugin_data` and to optional `"data"` objects on the three extensible node types: `fenced`, `directive`, and `widget`.

---

## 1. Top-Level `SiteAsset` Wire Format

```json
{
  "schema": { "major": 2, "minor": 0 },
  "meta": {
    "title": "RFSoC Mixer Design Notes",
    "tags": ["rfsoc", "dsp"]
  },
  "ast": [ /* BlockNode[] */ ],
  "plugin_data": {
    "toc": [{ "level": 1, "text": "Intro", "slug": "intro" }]
  }
}
```

| Field | Type | Required | Description |
|---|---|---|---|
| `schema` | `{ "major": 2, "minor": 0 }` | Yes | Semantic AST contract version |
| `meta` | `object` | No | Parsed YAML frontmatter mapping (omitted when no frontmatter is present) |
| `ast` | `BlockNode[]` | Yes | Ordered array of top-level block nodes |
| `plugin_data` | `object` | No | Document-level data added after parsing |

---

## 2. Universal Node Conventions

### 2.1 `"t"` Discriminator
Every AST node and structural pseudo-node is a JSON object with a string `"t"` field naming one of the **31** known node types.

### 2.2 `"range": [start_byte, end_byte]`
Parser-emitted nodes carry `"range": [start, end]`, a 2-element array of 0-indexed UTF-8 byte offsets into the **frontmatter-stripped body** (`strip_frontmatter(raw)`):
- `0 <= start <= end <= body.len()`, always on valid UTF-8 character boundaries.
- Every child node's range lies within its parent's range (`parent.start <= child.start && child.end <= parent.end`).
- Sibling nodes appear in non-overlapping source order (table `_cell` and definition-list pseudo-nodes are structural wrappers).
- Nodes synthesized by data ingestion helpers (`csv`, `json`, `code`, `mermaid`) or `normalize_asset` omit `"range"`.

### 2.3 Shared Attribute Fields
Supported on `heading`, `fenced`, `directive`, `widget`, `link`, and `image` from `{ #my-id .cls1 .cls2 key=val flag }`:
- `"id"`: `string` *(omitted if unset)*
- `"classes"`: `string[]` *(omitted if empty)*
- `"attrs"`: `Record<string, string | number | boolean | string[]>` *(omitted if empty, except on `widget` where `"attrs"` is always present)*

---

## 3. Block Nodes (`13` Top-Level + `4` Structural Pseudo-Nodes)

| `t` | Category | Required Fields | Optional Fields |
|---|---|---|---|
| `heading` | Top-level block | `level` (`1..=6`), `children` (`InlineNode[]`) | `id`, `classes`, `attrs`, `range` |
| `paragraph` | Top-level block | `children` (`InlineNode[]`) | `range` |
| `fenced` | Top-level block | `name` (`string`), `raw` (`string`) | `id`, `classes`, `attrs`, `data`, `range` |
| `directive` | Top-level block | `name` (`string`), `children` (`BlockNode[]`) | `id`, `classes`, `attrs`, `data`, `range` |
| `blockquote` | Top-level block | `children` (`BlockNode[]`) | `kind` (`"note" \| "tip" \| "important" \| "warning" \| "caution"`), `range` |
| `list` | Top-level block | `ordered` (`bool`), `items` (`list_item[]`) | `start` (`u64`, when `ordered` is `true`), `range` |
| `list_item` | Structural child of `list.items` | `children` (`(BlockNode \| InlineNode)[]`) | `range` |
| `table` | Top-level block | `align` (`("none" \| "left" \| "center" \| "right")[]`), `headers` (`_cell[]`), `rows` (`_cell[][]`) | `range` |
| `_cell` | Structural child of `table` | `children` (`InlineNode[]`) | `range` |
| `definition_list` | Top-level block | `items` (`(_def_title \| _def_body)[]`) | `range` |
| `_def_title` | Structural child of `definition_list.items` | `children` (`InlineNode[]`) | `range` |
| `_def_body` | Structural child of `definition_list.items` | `children` (`(BlockNode \| InlineNode)[]`) | `range` |
| `hr` | Top-level block | — | `range` |
| `html_block` | Top-level block | `html` (`string`) | `range` |
| `footnote_def` | Top-level block | `label` (`string`), `children` (`BlockNode[]`) | `range` |
| `math_block` | Top-level block | `src` (`string`) | `range` |

### Key Block Details

- **`fenced`:** Covers raw directives (`:::mermaid`, `:::wavedrom`, `:::name {raw}`), backtick fences (```` ``` ````), tilde fences (`~~~`), and 4-space indented code blocks (which emit `"name": ""` and no attributes). `raw` excludes the opening/closing fence lines and strips the opening fence's indentation.
- **`directive`:** Opened by `:::name {attrs}` (3 or more colons) and closed by `:::` (at least as many colons) or `:::/name` at the same container depth. Always parses inner content recursively into `children: BlockNode[]`.
- **`blockquote`:** Standard `> ...` quotes omit `kind`. GFM alerts (`> [!NOTE]`, `[!TIP]`, `[!IMPORTANT]`, `[!WARNING]`, `[!CAUTION]`) set lowercase `"kind"` and parse remaining lines into `children`.
- **Tight vs. Loose `list_item` and `_def_body`:**
  - **Tight list / tight definition list:** Direct inline runs appear directly in `children` (and `task_marker` is the first child of `list_item.children` when `- [x]` is used).
  - **Loose list / loose definition list:** Text runs are wrapped in `paragraph` block nodes inside `children` (and `task_marker` is prepended as the first child of the first `paragraph` when present).
- **`math_block`:** Standalone or paragraph-splitting `$$ ... $$` display math. If `$$ ... $$` is written inside a `heading`, emphasis span, or table `_cell` where block nodes are invalid, the parser emits `math_inline` instead and records diagnostic `math.inline_fallback`.

### Block Examples

#### `directive` & `fenced`
```json
{
  "t": "directive",
  "name": "callout",
  "attrs": { "kind": "warning" },
  "children": [
    {
      "t": "fenced",
      "name": "python",
      "id": "py-1",
      "classes": ["linenos"],
      "attrs": { "highlight": ["1", "3"], "linenos": true },
      "raw": "print(\"hi\")",
      "range": [29, 89]
    }
  ],
  "range": [0, 93]
}
```

#### `table` & `_cell`
```json
{
  "t": "table",
  "align": ["left", "right"],
  "headers": [
    { "t": "_cell", "children": [{ "t": "text", "text": "Name", "range": [2, 6] }], "range": [1, 7] },
    { "t": "_cell", "children": [{ "t": "text", "text": "Gain", "range": [9, 13] }], "range": [8, 14] }
  ],
  "rows": [
    [
      { "t": "_cell", "children": [{ "t": "text", "text": "LNA", "range": [31, 34] }], "range": [30, 35] },
      { "t": "_cell", "children": [{ "t": "text", "text": "18 dB", "range": [37, 42] }], "range": [36, 43] }
    ]
  ],
  "range": [0, 45]
}
```

#### `definition_list`, `_def_title`, & `_def_body`
```json
{
  "t": "definition_list",
  "items": [
    { "t": "_def_title", "children": [{ "t": "text", "text": "LO", "range": [0, 2] }], "range": [0, 3] },
    { "t": "_def_body", "children": [{ "t": "text", "text": "Local oscillator", "range": [5, 21] }], "range": [3, 22] }
  ],
  "range": [0, 22]
}
```

---

## 4. Inline Nodes (`15` Types)

| `t` | Syntax | Required Fields | Optional Fields |
|---|---|---|---|
| `text` | Plain text & resolved escapes/entities | `text` (`string`) | `range` |
| `em` | `*em*` / `_em_` | `children` (`InlineNode[]`) | `range` |
| `strong` | `**strong**` / `__strong__` | `children` (`InlineNode[]`) | `range` |
| `del` | `~~strikethrough~~` | `children` (`InlineNode[]`) | `range` |
| `sup` | `^superscript^` | `children` (`InlineNode[]`) | `range` |
| `sub` | `~subscript~` | `children` (`InlineNode[]`) | `range` |
| `code_span` | `` `code` `` | `text` (`string`) | `range` |
| `math_inline` | `$E = mc^2$` | `src` (`string`) | `range` |
| `link` | `[label](href "title"){attrs}`, `<autolink>`, `[[wikilink]]` | `href` (`string`), `title` (`string`), `children` (`InlineNode[]`) | `id`, `classes`, `attrs`, `range` |
| `image` | `![alt](src "title"){attrs}`, `![[embed.png]]` | `src` (`string`), `title` (`string`), `children` (`InlineNode[]`) | `id`, `classes`, `attrs`, `range` |
| `widget` | `:[inline]{name #id .cls k=v}` | `name` (`string`), `attrs` (`object`), `children` (`InlineNode[]`) | `id`, `classes`, `data`, `range` |
| `footnote_ref` | `[^label]` | `label` (`string`) | `range` |
| `task_marker` | `- [ ] ` / `- [x] ` | `checked` (`bool`) | `range` |
| `hard_break` | Two trailing spaces + `\n` or `\` + `\n` | — | `range` |
| `raw_html` | Inline `<tag>`, `</tag>`, `<!-- ... -->` | `html` (`string`) | `range` |

### Key Inline Details

- **Soft line breaks:** Represented as `\n` inside `text` nodes rather than a separate `soft_break` node.
- **Wikilinks (`Compat`):**
  - `[[Target Page|Custom Label]]` emits a `link` node with `"href": "Target Page"`, `"title": ""`, `"attrs": { "wikilink": true }`, and `"children": [{ "t": "text", "text": "Custom Label" }]`.
  - `![[diagram.png]]` emits an `image` node with `"src": "diagram.png"` and `"attrs": { "wikilink": true }`.
  - Running `normalize_asset` strips `"wikilink": true` (and removes `"attrs"` if empty), turning them into canonical links/images.
- **Autolinks:** `<https://example.com>` and GFM extended autolinks (`www.example.com`, `https://...`, `user@example.com`) emit standard `link` nodes (`mailto:` prefixed for email addresses).
- **`widget`:** Resolves during bracket matching alongside links/images (before emphasis), so `:[a *b*]{badge}` parses `*b*` inside `widget.children` and `*outer :[inner*]{kbd} end*` keeps `inner*` inside the widget without breaking outer emphasis.
