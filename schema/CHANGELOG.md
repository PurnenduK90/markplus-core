# MarkPlus AST Schema Changelog

This file tracks breaking and additive changes to the AST schema.

The `schema` field in every `SiteAsset` JSON output tells renderers and
validators which version of this schema to use.

---

## v2.0 — 2026-11-28

- **Fixed, plugin-independent schema:** Kept `fenced` for raw-payload blocks and kept `children` required on every `directive`, ensuring identical parsing across all machines regardless of installed plugins.
- **Added plugin enrichment slots:** Added optional generic `data` (`object`) on `fenced`, `directive`, and `widget` nodes, plus optional top-level `plugin_data` (`object`) on `SiteAsset`.
- **Upgraded `widget` node:** Replaced plain `text: string` with `children: InlineNode[]` so inline widgets (`:[...]{...}`) support nested inline formatting.
- **Expanded `AttrsMap`:** Attribute values now allow `string | number | boolean | string[]`.
- **Unified extensible attributes:** Added optional `id` (`string`) and `classes` (`string[]`) to `fenced`, `directive`, `widget`, `link`, and `image` (matching `heading`).

---

## v1.2 — 2026-07-16

- Added `directive` block node for custom block extensions (`:::name {key=val}` syntax).
- Removed `soft_break` inline node (soft breaks are now safely coalesced into `text` nodes).

---

## v1.1 — 2026-07-04

- Added `"range"` array `[start, end]` to all nodes to represent byte offsets in the source text.
- Changed `schema` in wire format from an integer `1` to an object `{"major": 1, "minor": 1}`.

---

## v1 — 2026-06-06

First published schema, released alongside `markplus_core 0.2`.

Includes:

- All standard CommonMark block nodes: `heading`, `paragraph`, `fenced`,
  `blockquote`, `list`, `list_item`, `table`, `definition_list`, `hr`,
  `html_block`, `footnote_def`
- All standard inline nodes: `text`, `em`, `strong`, `del`, `sup`, `sub`,
  `code_span`, `link`, `image`, `footnote_ref`, `task_marker`,
  `soft_break`, `hard_break`, `raw_html`
- Extension nodes: `math_block`, `math_inline` (pulldown-cmark ENABLE_MATH)
- MarkPlus-specific nodes: `widget` (`:[text]{name attrs}` syntax)
- Fenced block attr parsing: `name` + `attrs` object on all `fenced` nodes
- Extended link/image attrs: optional `attrs` on `link` and `image` nodes
- GFM alert blockquotes: optional `kind` on `blockquote` nodes
- Tight list support: `list_item.children` allows both block and inline nodes

---

## What counts as a breaking change (bumps `schema` version)

- Renaming a `t` field value
- Removing or renaming a required field from an existing node type
- Changing the type of an existing field
- Removing a node type entirely

## What does NOT bump the version

- Adding a new optional field to an existing node type
- Adding a new node type to `BlockNode` or `InlineNode`
- Adding new enum values to `blockquote.kind`
- Changes to `meta` (frontmatter is unstructured by design)
- Contents inside generic `data` / `plugin_data` objects
