//    Copyright [2026] [Purnendu Kumar]

//    Licensed under the Apache License, Version 2.0 (the "License");
//    you may not use this file except in compliance with the License.
//    You may obtain a copy of the License at

//        http://www.apache.org/licenses/LICENSE-2.0

//    Unless required by applicable law or agreed to in writing, software
//    distributed under the License is distributed on an "AS IS" BASIS,
//    WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
//    See the License for the specific language governing permissions and
//    limitations under the License.

//! Unit tests for the inline parser and AST builder: MarkPlus syntax, the
//! intentional differences from `pulldown-cmark`, and diagnostics.
//! CommonMark/GFM behaviour is covered by the spec ledger and
//! `tests/differential_fuzz.rs`.

use super::attrs::{info_attr_part, invalid_attr_keys};
use super::{ParseMode, parse_body, parse_body_plain, parse_document};
use crate::Diagnostic;
use serde_json::{Value, json};

fn compat_body(src: &str) -> (Vec<Value>, Vec<Diagnostic>) {
    parse_body(src, ParseMode::Compat)
}

fn ast(src: &str) -> Vec<Value> {
    compat_body(src).0
}

fn codes(d: &[Diagnostic]) -> Vec<&str> {
    d.iter().map(|d| d.code.as_str()).collect()
}

fn diags(src: &str) -> Vec<String> {
    compat_body(src).1.into_iter().map(|d| d.code).collect()
}

/// Inline nodes of the first block.
fn inl(src: &str) -> Vec<Value> {
    ast(src)[0]["children"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// Compact inline shape, e.g. `text(a),em[text(b)]`.
fn shape(nodes: &[Value]) -> String {
    nodes
        .iter()
        .map(|n| {
            let t = n["t"].as_str().unwrap_or("?");
            match t {
                "text" => format!("text({})", n["text"].as_str().unwrap_or("")),
                "code_span" => format!("code({})", n["text"].as_str().unwrap_or("")),
                "math_inline" | "math_block" => format!("{t}({})", n["src"].as_str().unwrap_or("")),
                _ => match n["children"].as_array() {
                    Some(c) => format!("{t}[{}]", shape(c)),
                    None => t.to_string(),
                },
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

// ── Widgets ─────────────────────────────────────────────────────────────

#[test]
fn widget_with_attributes_and_range() {
    let n = inl("Press :[Ctrl+C]{kbd #k .key size=2} now\n");
    let w = &n[1];
    assert_eq!(w["t"], "widget");
    assert_eq!(w["name"], "kbd");
    assert_eq!(w["id"], "k");
    assert_eq!(w["classes"], json!(["key"]));
    assert_eq!(w["attrs"], json!({"size": 2}));
    assert_eq!(w["range"], json!([6, 35]));
    assert_eq!(shape(&n), "text(Press ),widget[text(Ctrl+C)],text( now)");
    // `attrs` is always present on widgets.
    assert_eq!(inl(":[x]{mark}\n")[0]["attrs"], json!({}));
}

#[test]
fn widget_content_is_inline_and_nests() {
    assert_eq!(
        shape(&inl(":[a *b* :[c]{kbd}]{mark}\n")),
        "widget[text(a ),em[text(b)],text( ),widget[text(c)]]"
    );
    // A link inside a widget, a widget inside link text.
    assert_eq!(
        shape(&inl(":[[l](u)]{mark} [:[w]{kbd}](u)\n")),
        "widget[link[text(l)]],text( ),link[widget[text(w)]]"
    );
    // Balanced brackets stay in the content.
    assert_eq!(shape(&inl(":[a [b] c]{mark}\n")), "widget[text(a [b] c)]");
    // An empty widget.
    assert_eq!(inl(":[]{br}\n")[0]["children"], json!([]));
}

#[test]
fn widget_brackets_bind_tighter_than_emphasis_and_references() {
    assert_eq!(
        shape(&inl("*a :[b*]{kbd} c*\n")),
        "em[text(a ),widget[text(b*)],text( c)]"
    );
    let v = ast(":[k]{kbd}\n\n[k]: http://x\n");
    assert_eq!(
        shape(v[0]["children"].as_array().unwrap()),
        "widget[text(k)]"
    );
    // `:[[x]]{kbd}` is a widget, not a wikilink.
    assert_eq!(shape(&inl(":[[x]]{kbd}\n")), "widget[text([x])]");
    // A footnote reference can sit inside a widget.
    let n = ast(":[a [^1] b]{mark}\n\n[^1]: n\n");
    assert_eq!(
        shape(n[0]["children"].as_array().unwrap()),
        "widget[text(a ),footnote_ref,text( b)]"
    );
}

#[test]
fn widget_fallbacks_are_text_with_diagnostics() {
    // No `{…}`: just brackets.
    let (n, d) = compat_body(":[a] b\n");
    assert_eq!(shape(n[0]["children"].as_array().unwrap()), "text(:[a] b)");
    assert!(d.is_empty());
    // Invalid or unclosed attribute block.
    for src in [":[a]{1bad}\n", ":[a]{}\n", ":[a]{kbd\n"] {
        let (n, d) = compat_body(src);
        assert_eq!(n[0]["children"][0]["t"], "text", "{src}");
        assert_eq!(codes(&d), ["widget.invalid_attrs"], "{src}");
        assert_eq!(d[0].range, Some([4, 5]), "{src}");
    }
    // Never closed.
    let (_, d) = compat_body("x :[a\n");
    assert_eq!(codes(&d), ["widget.unclosed"]);
    assert_eq!(d[0].range, Some([2, 4]));
    // An escaped colon is no widget opener.
    assert_eq!(shape(&inl("\\:[a]{kbd}\n")), "text(:[a]{kbd})");
    // An attribute block cannot run past its paragraph.
    let (n, d) = compat_body(":[a]{kbd\n\n}\n");
    assert_eq!(n.len(), 2);
    assert_eq!(codes(&d), ["widget.invalid_attrs"]);
}

#[test]
fn widget_nesting_is_capped() {
    let src = format!("{}x{}\n", ":[".repeat(40), "]{k}".repeat(40));
    let n = ast(&src);
    let mut depth = 0;
    let mut cur = &n[0]["children"][0];
    while cur["t"] == "widget" {
        depth += 1;
        cur = &cur["children"][cur["children"].as_array().unwrap().len() - 1];
    }
    // The depth cap (`nesting.max_depth`, 48) is not reached: 32 widgets.
    assert_eq!(depth, 32);
}

// ── Link, image and heading attributes ──────────────────────────────────

#[test]
fn link_and_image_attributes() {
    let n = inl("[a](u){.c #i k=v} ![b](s \"t\"){width=10} <http://x.y>{.auto}\n");
    assert_eq!(n[0]["classes"], json!(["c"]));
    assert_eq!(n[0]["id"], "i");
    assert_eq!(n[0]["attrs"], json!({"k": "v"}));
    // The range ends before the attribute block.
    assert_eq!(n[0]["range"], json!([0, 6]));
    assert_eq!(n[2]["t"], "image");
    assert_eq!(n[2]["title"], "t");
    assert_eq!(n[2]["attrs"], json!({"width": 10}));
    assert_eq!(n[4]["classes"], json!(["auto"]));
    // Reference links take attributes too; an empty block is consumed.
    let v = ast("[r]{.x} [s]{}\n\n[r]: /u\n[s]: /v\n");
    let n = v[0]["children"].as_array().unwrap();
    assert_eq!(n[0]["classes"], json!(["x"]));
    assert_eq!(shape(n), "link[text(r)],text( ),link[text(s)]");
    assert!(n[2].get("attrs").is_none());
}

#[test]
fn heading_attributes_atx_and_setext() {
    let v = ast("# Title *x* {#t .c toc}\n\nSub &amp; more {#s}\n---\n");
    assert_eq!(v[0]["id"], "t");
    assert_eq!(v[0]["classes"], json!(["c"]));
    assert_eq!(v[0]["attrs"], json!({"toc": true}));
    assert_eq!(
        shape(v[0]["children"].as_array().unwrap()),
        "text(Title ),em[text(x)]"
    );
    // Setext headings take attributes (A6); entities before them are decoded.
    assert_eq!(v[1]["id"], "s");
    assert_eq!(
        shape(v[1]["children"].as_array().unwrap()),
        "text(Sub & more)"
    );
    // Not attributes: escaped, inside code, empty, or not at the end.
    for src in ["# a \\{#x}\n", "# a `{#x}`\n", "# a {}\n", "# a {#x} b\n"] {
        let v = ast(src);
        assert!(v[0].get("id").is_none(), "{src}");
    }
    // A closing sequence after the block is fine.
    assert_eq!(ast("## a {#x} ##\n")[0]["id"], "x");
}

// ── Compat syntax ───────────────────────────────────────────────────────

#[test]
fn wikilinks_are_links_with_a_marker() {
    let n = inl("See [[Page#Sec|the **page**]] and ![[img.png]].\n");
    assert_eq!(n[1]["t"], "link");
    assert_eq!(n[1]["href"], "Page#Sec");
    assert_eq!(n[1]["attrs"], json!({"wikilink": true}));
    assert_eq!(
        shape(&[n[1].clone()]),
        "link[text(the ),strong[text(page)]]"
    );
    assert_eq!(n[3]["t"], "image");
    assert_eq!(n[3]["src"], "img.png");
    // Empty wikilinks are text; without Compat extensions there are none.
    assert_eq!(shape(&inl("[[]] [[|x]]\n")), "text([[]] [[|x]])");
    let (n, _) = parse_body_plain("[[Page]]\n");
    assert_eq!(
        shape(n[0]["children"].as_array().unwrap()),
        "text([[Page]])"
    );
}

#[test]
fn email_autolinks_get_mailto() {
    let n = inl("<a@b.c> <https://x.y>\n");
    assert_eq!(n[0]["href"], "mailto:a@b.c");
    assert_eq!(n[2]["href"], "https://x.y");
}

#[test]
fn gfm_extended_autolinks() {
    let n = inl("Visit www.a.org/x, (https://b.io/q(1)) or c.d@e.fg.\n");
    let links: Vec<&Value> = n.iter().filter(|v| v["t"] == "link").collect();
    let hrefs: Vec<&str> = links.iter().map(|v| v["href"].as_str().unwrap()).collect();
    assert_eq!(
        hrefs,
        ["http://www.a.org/x", "https://b.io/q(1)", "mailto:c.d@e.fg"]
    );
    assert_eq!(links[0]["range"], json!([6, 17]));
    // Trailing entity-like text, unmatched parentheses and `<` end a link.
    let n = inl("www.a.com/s?q=1&hl; www.a.com/b)) www.a.com/c<d\n");
    let hrefs: Vec<&str> = n
        .iter()
        .filter(|v| v["t"] == "link")
        .map(|v| v["href"].as_str().unwrap())
        .collect();
    assert_eq!(
        hrefs,
        [
            "http://www.a.com/s?q=1",
            "http://www.a.com/b",
            "http://www.a.com/c"
        ]
    );
    // Not links: no period, underscores in the last segments, inside links
    // or code, after a letter, an address ending in `-` or `_`.
    for src in [
        "www.\n",
        "www.a_b.c_d\n",
        "[www.a.com](u)\n",
        "`www.a.com`\n",
        "xwww.a.com\n",
        "a@b.c_\n",
        "a@b.c-\n",
        "a@bc\n",
    ] {
        let n = inl(src);
        let top_links = n.iter().filter(|v| v["t"] == "link").count();
        let nested = n
            .iter()
            .filter_map(|v| v["children"].as_array())
            .flatten()
            .filter(|v| v["t"] == "link")
            .count();
        assert!(top_links <= 1 && nested == 0, "{src}");
        if src.starts_with('[') {
            assert_eq!(n[0]["href"], "u", "{src}");
        } else {
            assert_eq!(top_links, 0, "{src}");
        }
    }
}

#[test]
fn canonical_mode_reports_legacy_syntax() {
    let src = "> [!NOTE]\n> x\n\n    code\n\n<div>\n</div>\n\n[[w]] <b>x</b>\n";
    let (_, compat) = parse_body(src, ParseMode::Compat);
    assert!(compat.is_empty(), "{compat:?}");
    let (a, canonical) = parse_body(src, ParseMode::Canonical);
    assert_eq!(a, parse_body(src, ParseMode::Compat).0);
    let mut c = codes(&canonical);
    c.sort();
    assert_eq!(
        c,
        [
            "canonical.alert",
            "canonical.indented_code",
            "canonical.raw_html",
            "canonical.raw_html",
            "canonical.raw_html",
            "canonical.wikilink"
        ]
    );
}

// ── Other inline nodes ──────────────────────────────────────────────────

#[test]
fn footnote_references_need_a_definition() {
    let v = ast("a[^n] b[^x] ![^n]\n\n[^N]: note\n");
    assert_eq!(
        shape(v[0]["children"].as_array().unwrap()),
        "text(a),footnote_ref,text( b[^x] !),footnote_ref"
    );
    assert_eq!(v[0]["children"][1]["label"], "n");
    // Definitions anywhere in the document count, also inside directives.
    let v = ast(":::note\n[^d]\n:::\n\n[^d]: x\n");
    assert_eq!(v[0]["children"][0]["children"][0]["t"], "footnote_ref");
}

#[test]
fn references_are_document_wide() {
    // The current parser parses directive bodies separately, so a reference
    // defined outside a directive did not resolve inside it.
    let v = ast(":::note\n[r]\n:::\n\n[r]: /u\n");
    assert_eq!(v[0]["children"][0]["children"][0]["href"], "/u");
}

#[test]
fn math_inline_and_display() {
    assert_eq!(
        shape(&inl("a $x^2$ b\n")),
        "text(a ),math_inline(x^2),text( b)"
    );
    // Display math splits a paragraph around a math block.
    let v = ast("a $$x$$ b\n");
    assert_eq!(
        v.iter()
            .map(|b| b["t"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["paragraph", "math_block", "paragraph"]
    );
    assert_eq!(v[0]["range"], json!([0, 2]));
    // In a tight list item it is one of the item's children.
    let v = ast("- $$x$$\n");
    assert_eq!(v[0]["items"][0]["children"][0]["t"], "math_block");
    // In inline-only places it stays inline, with a warning.
    for src in [
        "# $$x$$\n",
        "*$$x$$*\n",
        "| $$x$$ |\n|-|\n",
        "T $$x$$\n: d\n",
    ] {
        let (_, d) = compat_body(src);
        assert_eq!(codes(&d), ["math.inline_fallback"], "{src}");
    }
    // `$` needs a non-space after the opener and before the closer.
    assert_eq!(shape(&inl("$ a$ $a $\n")), "text($ a$ $a $)");
}

#[test]
fn task_markers() {
    let v = ast("- [ ] a\n- [x]\n  b\n- [X] [r]: /u\n");
    let items = v[0]["items"].as_array().unwrap();
    assert_eq!(
        items[0]["children"][0],
        json!({"t": "task_marker", "checked": false, "range": [2, 5]})
    );
    assert_eq!(
        shape(items[1]["children"].as_array().unwrap()),
        "task_marker,text(b)"
    );
    // The rest of a task line is plain paragraph text (no definitions).
    assert_eq!(
        shape(items[2]["children"].as_array().unwrap()),
        "task_marker,text([r]: /u)"
    );
    // Loose lists keep the marker inside the paragraph.
    let v = ast("- [ ] a\n\n- b\n");
    assert_eq!(
        shape(v[0]["items"][0]["children"].as_array().unwrap()),
        "paragraph[task_marker,text(a)]"
    );
    // A marker needs whitespace after it (a line ending counts, input end not).
    assert_eq!(
        shape(ast("- [ ]")[0]["items"][0]["children"].as_array().unwrap()),
        "text([ ])"
    );
}

#[test]
fn table_cells_parse_inlines_with_escaped_pipes() {
    let v = ast("| a | b |\n|---|:-:|\n| *x* \\| y | `c\\|d` |\n");
    let row = &v[0]["rows"][0];
    assert_eq!(
        shape(row[0]["children"].as_array().unwrap()),
        "em[text(x)],text( | y)"
    );
    assert_eq!(shape(row[1]["children"].as_array().unwrap()), "code(c|d)");
    assert_eq!(v[0]["align"], json!(["none", "center"]));
}

#[test]
fn breaks_and_trailing_whitespace() {
    assert_eq!(
        shape(&inl("a  \nb\\\nc \nd\n")),
        "text(a),hard_break,text(b),hard_break,text(c\nd)"
    );
    // A backslash break ending link text stays a break...
    assert_eq!(shape(&inl("[a\\\n](u)\n")), "link[text(a),hard_break]");
    // ...unless an emphasis delimiter comes first (as in pulldown-cmark).
    assert_eq!(shape(&inl("[*a\\\n](u)\n")), "link[text(*a\\)]");
    // ATX headings keep a trailing tab (pulldown-cmark trims spaces only).
    assert_eq!(shape(&inl("# a\t\n")), "text(a\t)");
}

#[test]
fn code_spans_keep_continuation_indentation() {
    // Container prefixes are removed after a line break, the paragraph's own
    // indentation is not (as in pulldown-cmark).
    assert_eq!(shape(&inl("`a\n  b`\n")), "code(a   b)");
    let v = ast("> `a\n> b`\n");
    assert_eq!(
        shape(v[0]["children"][0]["children"].as_array().unwrap()),
        "code(a b)"
    );
    let v = ast("- `a\n  b`\n");
    assert_eq!(
        shape(v[0]["items"][0]["children"].as_array().unwrap()),
        "code(a b)"
    );
    // Inline HTML across lines drops the container prefix too.
    let v = ast("> <a\n> href=\"x\">\n");
    assert_eq!(
        v[0]["children"][0]["children"][0]["html"],
        "<a\nhref=\"x\">"
    );
}

// ── Diagnostics (A6) ────────────────────────────────────────────────────

#[test]
fn stray_and_invalid_directive_lines_are_diagnosed() {
    assert_eq!(diags("text\n\n:::\n"), ["directive.stray_close"]);
    assert_eq!(diags(":::/note\n"), ["directive.stray_close"]);
    // At the wrong level inside a directive (like a closing code fence).
    assert_eq!(diags(":::note\n> :::\n:::\n"), ["directive.stray_close"]);
    // Fewer colons than the opener.
    assert_eq!(diags("::::tabs\n:::\n::::\n"), ["directive.stray_close"]);
    // A mismatched name is reported once.
    assert_eq!(diags(":::a\n:::/b\n:::\n"), ["directive.mismatched_close"]);
    assert_eq!(diags(":::1bad\n"), ["directive.invalid_name"]);
    // Inside code nothing is reported.
    assert!(diags("```\n:::\n:::1x\n```\n").is_empty());
}

#[test]
fn invalid_attribute_keys_are_diagnosed() {
    let src = ":::note {1x=2}\n# H {9z}\n\n:[a]{kbd 2y=1} [l](u){=3}\n:::\n\n```js {7q}\n```\n";
    let (v, d) = compat_body(src);
    assert_eq!(codes(&d), ["attrs.invalid_key"; 5]);
    // Keys stay in the AST.
    assert_eq!(v[0]["attrs"], json!({"1x": 2}));
    assert!(d[4].message.contains("`7q`"));
    assert!(d[3].message.contains("empty"));
    assert_eq!(
        invalid_attr_keys("#id .c ok a.b:c-d _x 'q' 1 x*=1"),
        ["1", "x*"]
    );
    assert_eq!(info_attr_part("rust {.c}"), "{.c}");
    assert_eq!(info_attr_part("rust"), "");
}

// ── Document entry point ────────────────────────────────────────────────

#[test]
fn document_ranges_refer_to_the_body_after_frontmatter() {
    let raw = "\u{feff}---\ntitle: T\n---\n# H\n";
    let out = parse_document(raw, ParseMode::Compat).expect("parses");
    assert_eq!(out.asset.ast[0]["range"], json!([0, 4]));
    assert_eq!(
        out.asset.meta.as_ref().map(|m| m["title"].clone()),
        Some(json!("T"))
    );
    assert_eq!(codes(&out.diagnostics), ["frontmatter.bom_stripped"]);
    assert!(parse_document("---\n- a\n---\n", ParseMode::Compat).is_err());
}
