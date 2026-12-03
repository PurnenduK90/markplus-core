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

//! Unit tests for the native block parser's MarkPlus/GFM extensions.
//! CommonMark behaviour is covered by `tests/native_blocks.rs`.

use super::block::{self, BlockTree, Kind};
use super::block_skeleton;
use serde_json::Value;

/// Compact block shape, e.g. `blockquote[directive:note[paragraph]]`.
fn shape(src: &str) -> String {
    fn one(v: &Value) -> String {
        let t = v["t"].as_str().unwrap_or("?");
        let mut s = t.to_string();
        if let Some(n) = v.get("name").and_then(Value::as_str)
            && t == "directive"
        {
            s = format!("{t}:{n}");
        }
        let kids = v
            .get("children")
            .or_else(|| v.get("items"))
            .and_then(Value::as_array);
        if let Some(k) = kids {
            let inner: Vec<String> = k.iter().map(one).collect();
            s = format!("{s}[{}]", inner.join(","));
        }
        s
    }
    block_skeleton(src)
        .iter()
        .map(one)
        .collect::<Vec<_>>()
        .join(",")
}

fn diag_codes(src: &str) -> Vec<String> {
    block::parse_blocks(src)
        .diagnostics
        .into_iter()
        .map(|d| d.code)
        .collect()
}

#[test]
fn directive_with_attributes_and_children() {
    let v = block_skeleton(":::callout {#c .warn kind=tip}\nStay *safe*.\n\n- a\n:::\n");
    assert_eq!(v[0]["t"], "directive");
    assert_eq!(v[0]["name"], "callout");
    assert_eq!(v[0]["id"], "c");
    assert_eq!(v[0]["classes"][0], "warn");
    assert_eq!(v[0]["attrs"]["kind"], "tip");
    assert_eq!(v[0]["range"], serde_json::json!([0, 53]));
    assert_eq!(
        shape(":::callout {#c .warn kind=tip}\nStay *safe*.\n\n- a\n:::\n"),
        "directive:callout[paragraph,list[list_item[paragraph]]]"
    );
}

#[test]
fn directive_closes_by_name_and_by_colon_count() {
    assert_eq!(shape(":::note\nx\n:::/note\n"), "directive:note[paragraph]");
    // A longer opener needs a close at least as long; inner ones nest.
    assert_eq!(
        shape("::::tabs\n:::tab\na\n:::\n::::\n"),
        "directive:tabs[directive:tab[paragraph]]"
    );
    assert_eq!(shape("::::tabs\nx\n:::\n"), "paragraph");
    // `:::/name` must name the innermost directive.
    assert_eq!(
        shape(":::a\n:::b\n:::/a\n:::\n"),
        "paragraph,directive:b[paragraph]"
    );
    assert_eq!(
        diag_codes(":::a\n:::b\n:::/a\n:::\n"),
        ["directive.unclosed", "directive.mismatched_close"]
    );
}

#[test]
fn directive_interrupts_a_paragraph_and_ends_it() {
    assert_eq!(
        shape("para\n:::note\nin\n:::\nafter\n"),
        "paragraph,directive:note[paragraph],paragraph"
    );
}

#[test]
fn unclosed_directives_are_text() {
    assert_eq!(shape(":::note\nbody\n"), "paragraph");
    assert_eq!(diag_codes(":::note\nbody\n"), ["directive.unclosed"]);
    // The closed inner directive survives its unclosed parent.
    assert_eq!(
        shape(":::a\n:::b\nx\n:::\n"),
        "paragraph,directive:b[paragraph]"
    );
    // The opener line joins the paragraph after it, as plain text would.
    let tree = block::parse_blocks(":::a\nnext\n");
    let p = tree.children(BlockTree::ROOT).next().unwrap();
    assert_eq!(tree.content(":::a\nnext\n", p), ":::a\nnext");
}

#[test]
fn directives_nest_in_block_quotes_and_list_items() {
    assert_eq!(
        shape("> :::note\n> body\n> :::\n"),
        "blockquote[directive:note[paragraph]]"
    );
    assert_eq!(
        shape("- :::note\n  body\n  :::\n- b\n"),
        "list[list_item[directive:note[paragraph]],list_item[paragraph]]"
    );
    // A lazy continuation line stays in the paragraph inside the directive.
    assert_eq!(
        shape("> :::a\n> x\ny\n> :::\n"),
        "blockquote[directive:a[paragraph]]"
    );
}

#[test]
fn directive_closes_only_at_its_own_level() {
    // Closing at column 0 ends the list inside the directive.
    assert_eq!(
        shape(":::note\n- item\n:::\n"),
        "directive:note[list[list_item[paragraph]]]"
    );
    assert_eq!(
        shape(":::note\n- item\n  :::\n"),
        "directive:note[list[list_item[paragraph]]]"
    );
    // `> :::` inside the directive is text in the block quote, and 4+
    // columns are not a close (like a closing code fence).
    assert_eq!(
        shape(":::note\n> quote\n> :::\n"),
        "paragraph,blockquote[paragraph]"
    );
    assert_eq!(
        shape(":::note\n- a\n  - b\n    :::\n"),
        "paragraph,list[list_item[paragraph,list[list_item[paragraph]]]]"
    );
    // A directive opened in a block quote is not closed from outside it;
    // as text, `:::` is then a lazy continuation of the opener line.
    assert_eq!(shape("> :::a\n:::\n"), "blockquote[paragraph]");
}

#[test]
fn code_and_html_inside_a_directive_keep_close_lines() {
    assert_eq!(
        shape(":::note\n```\n:::\n```\n:::\n"),
        "directive:note[fenced]"
    );
    assert_eq!(
        shape(":::note\n<div>\n:::\n\n:::\n"),
        "directive:note[html_block]"
    );
    assert_eq!(shape(":::note\n    :::\n:::\n"), "directive:note[fenced]");
    // A fence left open inside a block quote ends with the quote.
    assert_eq!(
        shape(":::note\n> ```\n:::\n"),
        "directive:note[blockquote[fenced]]"
    );
}

#[test]
fn directive_openers_need_a_valid_name() {
    assert_eq!(shape(":::\n"), "paragraph");
    assert_eq!(shape("::: 9x\n:::\n"), "paragraph");
    assert_eq!(shape("::note\n::\n"), "paragraph");
    assert_eq!(shape("    :::note\n:::\n"), "fenced,paragraph");
}

#[test]
fn directive_depth_is_capped() {
    let depth = super::block::MAX_DIRECTIVE_DEPTH;
    let mut src = String::new();
    for i in 0..=depth {
        src.push_str(&format!(":::d{i}\n"));
    }
    for _ in 0..depth {
        src.push_str(":::\n");
    }
    let tree = block::parse_blocks(&src);
    let deepest = tree
        .nodes
        .iter()
        .filter(|n| matches!(n.kind, Kind::Directive(_)))
        .count();
    assert_eq!(deepest, depth);
    assert!(
        tree.diagnostics
            .iter()
            .any(|d| d.code == "directive.max_depth")
    );
}

#[test]
fn many_unclosed_directives_are_parsed_in_few_passes() {
    // Every opener is unclosed (64 nest, the rest exceed the depth limit):
    // one re-parse turns them all into text.
    let src = ":::a\n".repeat(5000);
    assert_eq!(shape(&src), "paragraph");
    let codes = diag_codes(&src);
    assert_eq!(codes.len(), 5000);
    let unclosed = codes.iter().filter(|c| *c == "directive.unclosed").count();
    assert_eq!(unclosed, 64);
}

#[test]
fn dissolving_keeps_the_opener_line_and_children() {
    let src = ":::a\n# h\n";
    let mut tree = block::parse_blocks_once_for_tests(src);
    let d = tree.children(BlockTree::ROOT).next().unwrap();
    tree.dissolve_directive_for_tests(d);
    let kinds: Vec<&Kind> = tree
        .children(BlockTree::ROOT)
        .map(|c| &tree.nodes[c].kind)
        .collect();
    assert!(matches!(
        kinds[..],
        [
            Kind::Paragraph,
            Kind::Heading {
                level: 1,
                setext: false
            }
        ]
    ));
    let p = tree.children(BlockTree::ROOT).next().unwrap();
    assert_eq!(tree.content(src, p), ":::a");
}

fn first_kind(src: &str) -> Value {
    block_skeleton(src)[0]
        .get("kind")
        .cloned()
        .unwrap_or(Value::Null)
}

#[test]
fn alert_tags_set_the_block_quote_kind() {
    assert_eq!(first_kind("> [!NOTE]\n> text\n"), "note");
    assert_eq!(first_kind("> [!caution]  \n> text\n"), "caution");
    assert_eq!(first_kind(">\t[!TIP]\n"), "tip");
    assert_eq!(shape("> [!NOTE]\n> text\n"), "blockquote[paragraph]");
    assert_eq!(shape("> [!IMPORTANT]\n"), "blockquote[]");
    // Not tags: trailing text, unknown kinds, not on the first line.
    assert_eq!(first_kind("> [!NOTE] x\n"), Value::Null);
    assert_eq!(first_kind("> [!INFO]\n"), Value::Null);
    assert_eq!(first_kind("> a\n> [!NOTE]\n"), Value::Null);
}

#[test]
fn the_line_after_an_alert_tag_continues_like_a_paragraph() {
    assert_eq!(shape("> [!NOTE]\nlazy\n"), "blockquote[paragraph]");
    // As on GitHub: type 7 HTML and indented lines cannot interrupt the tag
    // line, so they are paragraph text.
    assert_eq!(
        shape("> [!NOTE]\n<my-el a=\"1\">\n"),
        "blockquote[paragraph]"
    );
    assert_eq!(shape("> [!NOTE]\n>     code\n"), "blockquote[paragraph]");
    // Block starts that interrupt a paragraph still end it.
    assert_eq!(shape("> [!NOTE]\n# h\n"), "blockquote[],heading");
    assert_eq!(shape("> [!NOTE]\n>\n> x\n"), "blockquote[paragraph]");
}

fn labels(src: &str) -> Vec<String> {
    block_skeleton(src)
        .iter()
        .filter_map(|v| v.get("label").and_then(Value::as_str).map(String::from))
        .collect()
}

#[test]
fn footnote_definitions_hold_indented_blocks() {
    assert_eq!(shape("[^1]: Note\n    more\n"), "footnote_def[paragraph]");
    assert_eq!(
        shape("[^1]: a\n\n    b\n"),
        "footnote_def[paragraph,paragraph]"
    );
    assert_eq!(shape("[^1]: a\n\nb\n"), "footnote_def[paragraph],paragraph");
    // A lazy line continues the paragraph.
    assert_eq!(shape("[^1]: a\nb\n"), "footnote_def[paragraph]");
    assert_eq!(
        shape("text\n[^a]: x\n"),
        "paragraph,footnote_def[paragraph]"
    );
}

#[test]
fn footnote_definitions_do_not_nest() {
    assert_eq!(
        shape("[^a]: x\n[^b]: y\n"),
        "footnote_def[paragraph],footnote_def[paragraph]"
    );
    assert_eq!(
        shape("[^a]: x\n    [^b]: y\n"),
        "footnote_def[paragraph],footnote_def[paragraph]"
    );
    assert_eq!(
        shape("[^a]: [^b]: y\n"),
        "footnote_def[],footnote_def[paragraph]"
    );
}

#[test]
fn footnote_labels() {
    assert_eq!(labels("[^ big \t label ]: x\n"), ["big label"]);
    assert_eq!(labels("[^a\\]b]: x\n"), ["a\\]b"]);
    // Not footnote definitions.
    assert!(labels("[^]: x\n").is_empty());
    assert!(labels("[^ ]: x\n").is_empty());
    assert!(labels("[^a] x\n").is_empty());
    assert!(labels("[^a[b]: x\n").is_empty());
    assert!(labels("[^a\nb]: x\n").is_empty());
    assert!(labels("    [^a]: x\n").is_empty());
}

fn table(src: &str) -> Value {
    block_skeleton(src)
        .into_iter()
        .find(|v| v["t"] == "table")
        .unwrap_or(Value::Null)
}

fn cell_texts(src: &str, row: &Value) -> Vec<String> {
    row.as_array()
        .unwrap()
        .iter()
        .map(|c| {
            let r = c["range"].as_array().unwrap();
            let (a, b) = (
                r[0].as_u64().unwrap() as usize,
                r[1].as_u64().unwrap() as usize,
            );
            src[a..b].trim().to_string()
        })
        .collect()
}

#[test]
fn tables_have_alignment_headers_and_rows() {
    let src = "| a | b | c |\n|:-|:-:|-:|\n| 1 | 2 | 3 |\n4 | 5\n";
    let t = table(src);
    assert_eq!(t["align"], serde_json::json!(["left", "center", "right"]));
    assert_eq!(cell_texts(src, &t["headers"]), ["a", "b", "c"]);
    assert_eq!(cell_texts(src, &t["rows"][0]), ["1", "2", "3"]);
    // A short row gets empty cells, a long one is cut.
    assert_eq!(cell_texts(src, &t["rows"][1]), ["4", "5", ""]);
    let t = table("a|b\n-|-\n1|2|3\n");
    assert_eq!(t["rows"][0].as_array().unwrap().len(), 2);
}

#[test]
fn table_cells_split_at_unescaped_pipes() {
    let src = "a | b\n-|-\nx \\| y | `c|d`\n";
    assert_eq!(cell_texts(src, &table(src)["rows"][0]), ["x \\| y", "`c"]);
}

#[test]
fn table_header_must_match_the_delimiter_row() {
    assert_eq!(shape("a | b\n-|-|-\n"), "paragraph");
    assert_eq!(shape("a | b\n- | -\n"), "table");
    assert_eq!(shape("a\n---\n"), "heading");
    // A trailing backslash is a hard break, not a header end.
    assert_eq!(shape("a | b\\\n-|-\n"), "paragraph");
}

#[test]
fn tables_start_a_paragraph_or_interrupt_it_with_a_leading_pipe() {
    assert_eq!(shape("para\n| a | b |\n|-|-|\n"), "paragraph,table");
    assert_eq!(shape("para\na | b\n-|-\n"), "paragraph");
    // Definitions before the header are not part of it.
    assert_eq!(shape("[r]: /u\na | b\n-|-\n"), "table");
    assert_eq!(shape("> a | b\n> -|-\n> c | d\n"), "blockquote[table]");
}

#[test]
fn tables_end_at_blank_lines_and_block_starts() {
    assert_eq!(shape("a|b\n-|-\nc|d\n\ntext\n"), "table,paragraph");
    assert_eq!(shape("a|b\n-|-\n# h\n"), "table,heading");
    // Any list item ends a table, even indented, empty or not starting at 1.
    assert_eq!(shape("a|b\n-|-\n     - x\n"), "table,fenced");
    assert_eq!(
        shape("a|b\n-|-\n2. x\n"),
        "table,list[list_item[paragraph]]"
    );
    // An indented line without a block start is a row.
    assert_eq!(
        table("a|b\n-|-\n    c|d\n")["rows"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // A row without cells ends the table.
    assert_eq!(shape("a|b\n-|-\n|\n"), "table,paragraph");
    assert_eq!(
        shape("a|b\n-|-\n:::note\nx\n:::\n"),
        "table,directive:note[paragraph]"
    );
}

#[test]
fn empty_cells_added_to_one_table_are_limited() {
    let cols = 2000;
    let mut src = format!("{}\n{}\n", "|a".repeat(cols), "|-".repeat(cols));
    src.push_str(&"x\n".repeat(200));
    let rows = table(&src)["rows"].as_array().unwrap().len();
    // Each row needs 1999 empty cells; the limit of 2^18 allows 131 rows.
    assert_eq!(rows, (1 << 18) / (cols - 1));
}

fn def_list_tight(src: &str) -> Value {
    block_skeleton(src)
        .into_iter()
        .find(|v| v["t"] == "definition_list")
        .map_or(Value::Null, |v| v["tight"].clone())
}

#[test]
fn definition_lists_pair_terms_and_definitions() {
    assert_eq!(
        shape("Term\n: one\n: two\n"),
        "definition_list[_def_title,_def_body[paragraph],_def_body[paragraph]]"
    );
    // Several terms, and a multi-line term.
    assert_eq!(
        shape("T1\nT2\n: d\n\nT3\n: d3\n"),
        "definition_list[_def_title,_def_body[paragraph],_def_title,_def_body[paragraph]]"
    );
    assert_eq!(def_list_tight("T1\n: d\n\nT3\n: d3\n"), true);
    // Content is indented to the column after `: `.
    assert_eq!(
        shape("Term\n: def\n\n  more\n\n  - list\n"),
        "definition_list[_def_title,_def_body[paragraph,paragraph,list[list_item[paragraph]]]]"
    );
    assert_eq!(def_list_tight("Term\n: def\n\n  more\n"), false);
    assert_eq!(def_list_tight("Term\n\n: def\n"), false);
    assert_eq!(
        shape("- Term\n  : d\n"),
        "list[list_item[definition_list[_def_title,_def_body[paragraph]]]]"
    );
}

#[test]
fn definition_markers_need_whitespace_and_a_term() {
    assert_eq!(shape("Term\n:x\n"), "paragraph");
    assert_eq!(shape(": d\n"), "paragraph");
    assert_eq!(shape("# h\n: d\n"), "heading,paragraph");
    assert_eq!(shape("> Term\n: d\n"), "blockquote[paragraph]");
    // Link reference definitions are not a term.
    assert_eq!(shape("[r]: /u\n: d\n"), "paragraph");
}

#[test]
fn paragraphs_after_a_definition_that_get_no_definition_move_out() {
    assert_eq!(
        shape("Term\n: d\n\npara\n"),
        "definition_list[_def_title,_def_body[paragraph]],paragraph"
    );
    assert_eq!(
        shape("Term\n: d\n\np1\n\np2\n: d2\n"),
        "definition_list[_def_title,_def_body[paragraph]],paragraph,definition_list[_def_title,_def_body[paragraph]]"
    );
    assert_eq!(
        shape("Term\n: d\n\nMy section\n===\n: x\n"),
        "definition_list[_def_title,_def_body[paragraph]],heading,paragraph"
    );
    // A link reference definition ends the list (and is not in its range).
    let src = "Term\n: d\n\n[r]: /u\n\n: e\n";
    assert_eq!(
        shape(src),
        "definition_list[_def_title,_def_body[paragraph]],paragraph"
    );
    assert_eq!(block_skeleton(src)[0]["range"], serde_json::json!([0, 9]));
    // ... and the blank lines before a possible term keep an outer list tight.
    let v = block_skeleton("- T\n  : d\n\n  para\n- next\n");
    assert_eq!(v[0]["tight"], true);
}

#[test]
fn fence_attributes_come_from_the_raw_info_string() {
    let v = block_skeleton("```rust {#main .wide k=\"a b\" n=3}\nfn x() {}\n```\n");
    assert_eq!(v[0]["name"], "rust");
    assert_eq!(v[0]["id"], "main");
    assert_eq!(v[0]["classes"], serde_json::json!(["wide"]));
    assert_eq!(v[0]["attrs"]["k"], "a b");
    assert_eq!(v[0]["attrs"]["n"], 3);
    let v = block_skeleton("~~~py hl=1 flag\nx\n~~~\n");
    assert_eq!(v[0]["attrs"]["flag"], true);
    // The name is unescaped; attribute values keep their backslashes.
    let v = block_skeleton("``` a\\_b {k=\"x\\\\y\"}\n```\n");
    assert_eq!(v[0]["name"], "a_b");
    assert_eq!(v[0]["attrs"]["k"], "x\\y");
}
