# MarkPlus AST Reference (`v2.0`)

Every Markdown construct maps to a JSON node with a `"t"` (type) field.
Block nodes appear at the top level of the `ast` array. Inline nodes appear
inside a parent node's `"children"` array.

The AST schema is **fixed and plugin-independent**: parsing produces identical
node shapes on every machine regardless of installed plugins. Post-parse plugins
may enrich extensible nodes (`fenced`, `directive`, `widget`) via their optional
`"data"` object and the top-level `"plugin_data"` object.

---

## Quick index

| Node `t` | Kind | Source syntax |
|---|---|---|
| `heading` | block | `# … ######` |
| `paragraph` | block | plain text block |
| `fenced` | block | ```` ``` … ``` ```` / `~~~` / indented |
| `blockquote` | block | `> …` |
| `list` | block | `- …` / `1. …` |
| `list_item` | block (child of list) | each item |
| `table` | block | GFM table |
| `definition_list` | block | GFM definition list |
| `directive` | block | `:::name {attrs}` (always parses `children`) |
| `hr` | block | `---` / `***` |
| `html_block` | block | raw HTML block |
| `footnote_def` | block | `[^label]: …` |
| `math_block` | block | `$$ … $$` |
| `raw_html` | inline | inline HTML tag |
| `text` | inline | plain text |
| `em` | inline | `*…*` / `_…_` |
| `strong` | inline | `**…**` / `__…__` |
| `del` | inline | `~~…~~` |
| `sup` | inline | `^…^` |
| `sub` | inline | `~…~` |
| `code_span` | inline | `` `…` `` |
| `math_inline` | inline | `$…$` |
| `link` | inline | `[text](url){attrs}` |
| `image` | inline | `![alt](src){attrs}` |
| `widget` | inline | `:[inline]{name …}` |
| `footnote_ref` | inline | `[^label]` |
| `task_marker` | inline | `[ ]` / `[x]` |
| `hard_break` | inline | `  \n` or `\` + newline |

---

## Shared Attribute Fields (`heading`, `fenced`, `directive`, `widget`, `link`, `image`)

Attribute blocks `{ #my-id .class1 .class2 key=val flag }` map into:
- optional `id` (`string`)
- optional `classes` (`string[]`)
- optional `attrs` (`AttrsMap`: `string | number | boolean | string[]`, required on `widget`)

---

## Key v2.0 Node Shapes

### `fenced`

````markdown
```python{#py-1 .linenos highlight=[1,3] linenos}
print("hi")
```
````

```json
{
  "t": "fenced",
  "name": "python",
  "id": "py-1",
  "classes": ["linenos"],
  "attrs": { "highlight": ["1", "3"], "linenos": true },
  "raw": "print(\"hi\")",
  "data": {}
}
```

Fields: `name` (string), optional `id`, `classes`, `attrs`, `raw` (string), optional `data` (`object`).

### `directive`

Always parses body blocks deterministically into `children: BlockNode[]`.

```markdown
:::callout {kind="warning"}
This is a warning block.
:::
```

```json
{
  "t": "directive",
  "name": "callout",
  "attrs": { "kind": "warning" },
  "children": [
    { "t": "paragraph", "children": [{ "t": "text", "text": "This is a warning block." }] }
  ],
  "data": {}
}
```

Fields: `name` (string), optional `id`, `classes`, `attrs`, required `children` (block array), optional `data` (`object`).

### `widget`

MarkPlus inline extension/styling syntax (`:[inline content]{name ...}`).

```markdown
:[**LO**]{tooltip .term text="Local oscillator"}
```

```json
{
  "t": "widget",
  "name": "tooltip",
  "classes": ["term"],
  "attrs": { "text": "Local oscillator" },
  "children": [
    { "t": "strong", "children": [{ "t": "text", "text": "LO" }] }
  ],
  "data": {}
}
```

Fields: `name`, optional `id`, `classes`, required `children` (inline array), required `attrs`, optional `data` (`object`).

---

## SiteAsset wire format (`v2.0`)

```json
{
  "schema": { "major": 2, "minor": 0 },
  "meta": {
    "title": "RFSoC Mixer Design Notes",
    "tags": ["rfsoc", "dsp"]
  },
  "ast": [ /* block nodes */ ],
  "plugin_data": {
    "toc": [{ "level": 1, "text": "Intro", "id": "intro" }]
  }
}
```

- `schema` — `{ "major": 2, "minor": 0 }`.
- `meta` — YAML frontmatter object (absent when none).
- `ast` — array of top-level `BlockNode`s.
- `plugin_data` — optional post-parse plugin enrichment map.
