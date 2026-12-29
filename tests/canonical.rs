//! TASK-CORE-05: Compat ingest → `normalize_asset` → `to_canonical_markdown`.
//!
//! The emitter's contract: parsing its output gives back the normalized AST
//! (ranges aside), and emitting that again gives the same text. This is
//! checked on every spec example, the samples, and random inputs.
//! `MARKPLUS_DIFF_CASES` overrides the number of random inputs per set.

mod support {
    pub mod fragments;
}

use markplus_core::json::SiteAsset;
use markplus_core::{
    ParseMode, convert_document, normalize_asset, parse_document_with_diagnostics,
    parse_document_with_mode, to_canonical_markdown,
};
use markplus_spec_tests::{Suite, examples};
use serde_json::{Value, json};
use support::fragments::{
    BLOCK_FRAGMENTS, DIRECTIVE_FRAGMENTS, INLINE_FRAGMENTS, MARKPLUS_FRAGMENTS, Rng,
};

fn strip_ranges(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| k.as_str() != "range")
                .map(|(k, x)| (k.clone(), strip_ranges(x)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(strip_ranges).collect()),
        other => other.clone(),
    }
}

/// Normalized AST (no ranges), its canonical text, and whether normalization
/// kept any HTML. A source that is not a valid document (spec examples
/// starting with `---`) is parsed as a body.
fn normalized(md: &str) -> (Value, String, bool) {
    let mut asset = match parse_document_with_diagnostics(md) {
        Ok(out) => out.asset,
        Err(_) => SiteAsset::new(None, markplus_core::parse_body(md)),
    };
    let report = normalize_asset(&mut asset);
    let kept_html = report
        .diagnostics
        .iter()
        .any(|d| d.code == "normalize.html_kept");
    let text = to_canonical_markdown(&asset);
    let ast = strip_ranges(&json!({"meta": asset.meta, "ast": asset.ast}));
    (ast, text, kept_html)
}

fn canonical(md: &str) -> (Value, String) {
    let (ast, text, _) = normalized(md);
    (ast, text)
}

/// `None` if `md` round-trips; otherwise a report. Without kept HTML, the
/// canonical text must also parse in `Canonical` mode with no `canonical.*`
/// warning.
fn round_trip_failure(md: &str) -> Option<String> {
    let (ast, text, kept_html) = normalized(md);
    let (again, text2) = canonical(&text);
    if ast != again {
        return Some(format!(
            "AST changed\n  input:     {md:?}\n  canonical: {text:?}\n  before: {ast}\n  after:  {again}"
        ));
    }
    if text != text2 {
        return Some(format!(
            "text not stable\n  input: {md:?}\n  first:  {text:?}\n  second: {text2:?}"
        ));
    }
    if !kept_html {
        let diagnostics = match parse_document_with_mode(&text, ParseMode::Canonical) {
            Ok(out) => out.diagnostics,
            Err(_) => markplus_core::parse_body_with_mode(&text, ParseMode::Canonical).1,
        };
        if let Some(d) = diagnostics
            .iter()
            .find(|d| d.code.starts_with("canonical."))
        {
            return Some(format!(
                "canonical text has a legacy construct\n  input: {md:?}\n  canonical: {text:?}\n  {d:?}"
            ));
        }
    }
    None
}

#[test]
fn core05_mixed_document_converts_to_canonical_with_no_warnings() {
    let md = "---\ntitle: Mixed\ntags:\n  - a\n  - b\n---\n\
              > [!NOTE]\n> Read *this*.\n\n\
              See [[Design Notes#Mixer|Mixer]] and ![[diagram.png]].\n\n\
              \x20   indented code\n\n\
              Press <kbd>Ctrl+C</kbd>, <mark>important</mark>, <span style=\"color:red\">err</span>.\n\
              line1<br>line2\n\n\
              <hr>\n\n\
              :[x]{tooltip text=\"y\"}\n";
    let (text, diagnostics) = convert_document(md).expect("converts");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    // Frontmatter keys come out sorted.
    let expected = "---\ntags:\n  - a\n  - b\ntitle: Mixed\n---\n\n\
                    :::callout {kind=note}\n\
                    Read *this*.\n\
                    :::\n\n\
                    See [Mixer](design-notes.md#mixer) and ![diagram.png](diagram.png).\n\n\
                    ```text\nindented code\n```\n\n\
                    Press :[Ctrl+C]{kbd}, :[important]{mark}, :[err]{color value=red}.\n\
                    line1\\\nline2\n\n\
                    ---\n\n\
                    :[x]{tooltip text=y}\n";
    assert_eq!(text, expected);

    // The canonical text parses in Canonical mode with zero warnings.
    let out = parse_document_with_mode(&text, ParseMode::Canonical).expect("parses");
    assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);

    // The Compat source itself is flagged in Canonical mode.
    let compat = parse_document_with_mode(md, ParseMode::Canonical).expect("parses");
    let codes: Vec<&str> = compat.diagnostics.iter().map(|d| d.code.as_str()).collect();
    for code in [
        "canonical.alert",
        "canonical.wikilink",
        "canonical.indented_code",
        "canonical.raw_html",
    ] {
        assert!(codes.contains(&code), "{code} missing from {codes:?}");
    }
    assert!(round_trip_failure(md).is_none());
}

#[test]
fn html_without_a_canonical_form_is_kept_and_reported() {
    let md = "<div class=\"x\">\nblock\n</div>\n\na <abbr title=\"x\">y</abbr> <kbd class=\"k\">K</kbd>\n";
    let (text, diagnostics) = convert_document(md).expect("converts");
    assert_eq!(
        text,
        "<div class=\"x\">\nblock\n</div>\n\na <abbr title=\"x\">y</abbr> <kbd class=\"k\">K</kbd>\n"
    );
    let codes: Vec<&str> = diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, vec!["normalize.html_kept"; 5], "{diagnostics:?}");
    assert!(diagnostics.iter().all(|d| d.range.is_some()));
}

#[test]
fn inline_html_pairs_become_markplus_nodes() {
    let (text, _) = convert_document(
        "<b>B</b> <i>I</i> <s>S</s> <sub>2</sub> <sup>3</sup> <em><b>x</b></em>\n",
    )
    .expect("converts");
    assert_eq!(text, "**B** *I* ~~S~~ ~2~ ^3^ *__x__*\n");
    // Unpaired or mismatched tags stay HTML.
    let (text, d) = convert_document("<kbd>open and <mark>x</kbd></mark>\n").expect("converts");
    assert_eq!(text, ":[open and <mark>x]{kbd}</mark>\n");
    assert_eq!(d.len(), 2);
}

#[test]
fn nested_directives_close_by_name() {
    let want = ":::tabs\n:::tab {title=A}\na\n:::\n\n:::tab {title=B}\n:::mermaid\nx\n:::\n:::/tab\n:::/tabs\n\nafter\n";
    for md in [
        want,
        "::::::tabs\n:::tab {title=A}\na\n:::\n::::tab {title=B}\n:::mermaid\nx\n:::\n::::\n::::::\nafter\n",
        ":::tabs\n:::tab {title=A}\na\n:::/tab\n:::tab {title=B}\n:::mermaid\nx\n:::/mermaid\n:::\n:::\nafter\n",
    ] {
        assert_eq!(convert_document(md).unwrap().0, want, "{md:?}");
    }
    // Directives inside a list item count; closing lines in text are escaped.
    let md = ":::note\n- a\n\n  :::tip\n  \\:::/note\n  :::\n:::/note\n";
    assert_eq!(convert_document(md).unwrap().0, md);
}

#[test]
fn html_elements_become_markplus() {
    for (html, want) in [
        // Collapsible sections, on one line or around Markdown.
        (
            "<details><summary>More <b>info</b></summary>Text &amp; more</details>\n",
            ":::callout {kind=note open=false title=\"More info\"}\nText & more\n:::\n",
        ),
        (
            "<details open>\n<summary>More</summary>\n\n- *a*\n- b\n\n</details>\n\nafter\n",
            ":::callout {kind=note open title=More}\n- *a*\n- b\n:::\n\nafter\n",
        ),
        (
            "<details><summary>A</summary>\n\n<details><summary>B</summary>\n\nx\n\n</details>\n\n</details>\n",
            ":::callout {kind=note open=false title=A}\n:::callout {kind=note open=false title=B}\nx\n:::\n:::/callout\n",
        ),
        // Inline elements.
        ("a <u>b *c*</u>\n", "a :[b *c*]{u}\n"),
        ("a<br>\nb<br/> c<br>\n", "a\\\nb\\\nc\n"),
        ("*a<br>* b\n", "*a*\\\nb\n"),
        ("### a<br>b\n", "### a:[]{br}b\n"),
        (
            "| a<br>b |\n|-|\n| <u>c</u><br>d |\n",
            "| a:[]{br}b |\n| --- |\n| :[c]{u}:[]{br}d |\n",
        ),
        ("a<b> b </b>c <i></i>d\n", "a **b** c d\n"),
        ("<p>a<br/>\n<b>b</b></p>\n", "a\\\n**b**\n"),
        ("run <code>a &lt; b</code>\n", "run `a < b`\n"),
        (
            "see <a href=\"/x?a=1&amp;b=2\" title=\"T\">the <b>docs</b></a>\n",
            "see [the **docs**](/x?a=1\\&b=2 \"T\")\n",
        ),
        (
            "an <img src=\"a.png\" alt=\"Alt\" width=\"200\"> image\n",
            "an ![Alt](a.png){width=200} image\n",
        ),
        (
            "<img src=\"a.png\" alt=\"Alt\" width=\"50%\" />\n",
            "![Alt](a.png){width=50%}\n",
        ),
        // Alignment.
        (
            "<p align=\"center\">\n  <img src=\"logo.png\" width=\"200\">\n</p>\n",
            ":::align {to=center}\n![](logo.png){width=200}\n:::\n",
        ),
        (
            "<div style=\"text-align: right;\">\n\n**Bold**\n\n</div>\n",
            ":::align {to=right}\n**Bold**\n:::\n",
        ),
        (
            "<h1 align=\"center\">Title</h1>\n",
            ":::align {to=center}\n# Title\n:::\n",
        ),
        ("<center>x</center>\n", ":::align {to=center}\nx\n:::\n"),
        ("<h2>Title</h2>\n", "## Title\n"),
        ("<div>\n\ntext\n\n</div>\n", "text\n"),
        // Video.
        (
            "<video src=\"a.mp4\" controls width=\"400\"></video>\n",
            ":::video {src=a.mp4 width=400}\n:::\n",
        ),
        (
            "<video controls>\n  <source src=\"a.mp4\" type=\"video/mp4\">\n</video>\n",
            ":::video {src=a.mp4}\n:::\n",
        ),
        (
            "<iframe width=\"560\" src=\"//www.youtube.com/embed/abcdefghijk\" allowfullscreen></iframe>\n",
            ":::video {src=https://www.youtube.com/embed/abcdefghijk}\n:::\n",
        ),
    ] {
        let (text, d) = convert_document(html).expect("converts");
        assert_eq!(text, want, "{html:?}");
        assert!(d.is_empty(), "{html:?}: {d:?}");
        if let Some(f) = round_trip_failure(html) {
            panic!("{f}");
        }
    }
}

/// Deep nesting must not overflow the stack, and unclosed tags must not make
/// conversion quadratic.
#[test]
fn hostile_html_converts_quickly() {
    const N: usize = 5_000;
    let start = std::time::Instant::now();
    for md in [
        format!("x {}y{}\n", "<b>".repeat(N), "</b>".repeat(N)),
        format!("x {}{}\n", "a<b>(".repeat(N), ")</b>a".repeat(N)),
        format!("x {}\n", "<u>a ".repeat(N)),
        format!("x {}</u>\n", "<u>a ".repeat(N)),
        "<div>\n\nx\n\n".repeat(N),
        format!("{}{}", "<div>\n\n".repeat(7), "para\n\n".repeat(N)),
        "<details><summary>s</summary>\n\nx\n\n".repeat(N),
    ] {
        convert_document(&md).expect("converts");
    }
    // Well under a second when linear, also unoptimized; minutes otherwise.
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

#[test]
fn html_that_would_lose_something_is_kept() {
    for html in [
        "<div class=\"x\">\n\ntext\n\n</div>\n",
        "<details>\n<summary>Never closed</summary>\n\ntext\n",
        "<details>no summary</details>\n",
        "<p align=\"center\"><img src=\"a.png\" onerror=\"x()\"></p>\n",
        "<p align=\"justify\">x</p>\n",
        "<iframe src=\"https://example.com/\"></iframe>\n",
        "<iframe src=\"https://youtube.com.example.com/embed/a\"></iframe>\n",
        "<div>\n<script>x()</script>\n</div>\n",
        "<div>\n<!-- note -->\ntext\n</div>\n",
        "<table><tr><td>x</td></tr></table>\n",
        "a <a name=\"x\">b</a>\n",
        "a<b>(b)</b>c\n",
        "a <a href=\"/x\">b [c](/d)</a>\n",
        "a <img src=\"a.png\" align=\"right\">\n",
    ] {
        let (text, d) = convert_document(html).expect("converts");
        assert_eq!(text, html);
        assert!(
            d.iter().any(|d| d.code == "normalize.html_kept"),
            "{html:?}"
        );
    }
}

#[test]
fn normalization_is_idempotent_and_keeps_ranges() {
    let md = "> [!TIP]\n> x <kbd>K</kbd>\n";
    let mut asset = parse_document_with_diagnostics(md).expect("parses").asset;
    normalize_asset(&mut asset);
    let once = asset.ast.clone();
    let report = normalize_asset(&mut asset);
    assert!(report.diagnostics.is_empty());
    assert_eq!(asset.ast, once);
    let d = &once[0];
    assert_eq!(d["t"], "directive");
    assert_eq!(d["range"], json!([0, md.len()]));
    let widget = &d["children"][0]["children"][1];
    assert_eq!(widget["t"], "widget");
    assert_eq!(widget["range"], json!([13, 25]));
    // The normalized asset is still a valid AST v2.0.
    let v = serde_json::to_value(&asset).expect("serializes");
    markplus_core::json::validate_asset_v2_json_value(&v).expect("valid v2.0 asset");
}

#[test]
fn canonical_text_escapes_syntax_in_text() {
    for md in [
        "\\# not a heading\n",
        "a\n\\- not a list\n",
        "1\\. not a list\n",
        "\\:::note\n",
        "x \\*y\\* \\[z\\] \\`c\\` \\<b> \\$m\\$ \\~s\\~ \\^p\\^ \\{a\\} \\| \\\\\n",
        "snake_case and \\_x\\_\n",
        "&amp;copy; \\&copy;\n",
        "Hi\\![x](y) and a\\:[w](u)\n",
        "[^n]\\: x\n\n[^n]: n\n",
        "&#32; lead and trail&#32;\n",
        "# Title \\#\n",
        "a\\\nb\n",
        "***\n",
        "+ + -\n",
        "- ***\n",
        "a\n\n$$x$$\n\nb\n",
        "a $$\nx\n$$ b\n",
        "*foo**bar***\n",
        "foo***bar***baz\n",
        "*a*_b_\n",
        "[<http://a.b>a](<a b>)\n",
        "www\\.example.com a\\@b.co http\\://x\n",
        "- <div>\n\n  <div>\n",
        ":::a\n<div>\n\n:::\n",
        "> [!NOTE]\n> <!-- open\n",
    ] {
        if let Some(f) = round_trip_failure(md) {
            panic!("{f}");
        }
    }
}

#[test]
fn atx_heading_text_keeps_block_markers_unescaped() {
    for (md, want) in [
        (
            "## 1. The One-Line Integration\n",
            "## 1. The One-Line Integration\n",
        ),
        (
            "# - dash > quote + plus = eq : colon\n",
            "# - dash > quote + plus = eq : colon\n",
        ),
        ("### #tag\n", "### #tag\n"),
        ("## 2) Two\n", "## 2) Two\n"),
        // Setext headings start their own line: markers still escaped.
        ("1\\. a\nb\n===\n", "1\\. a\nb\n===\n"),
    ] {
        assert_eq!(canonical(md).1, want, "{md:?}");
        if let Some(f) = round_trip_failure(md) {
            panic!("{f}");
        }
    }
}

/// Spec examples that do not round-trip, with the reason (may only shrink).
const SPEC_EXCEPTIONS: &[(&str, &str)] = &[(
    "math:44",
    "`$` math pairing depends on brace depth counted over the paragraph, \
     including braces inside failed `$` candidates (pulldown-cmark); escaping \
     a `$` changes which candidates exist",
)];

#[test]
fn every_spec_example_round_trips() {
    let mut failures = Vec::new();
    let mut count = 0;
    for suite in Suite::ALL {
        for ex in examples(suite) {
            count += 1;
            let key = ex.key();
            let excepted = SPEC_EXCEPTIONS.iter().any(|(k, _)| *k == key);
            match round_trip_failure(&ex.markdown) {
                Some(f) if !excepted => failures.push(format!("{key}: {f}")),
                None if excepted => failures.push(format!(
                    "{key} now round-trips: remove it from SPEC_EXCEPTIONS"
                )),
                _ => {}
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{}/{count} spec examples do not round-trip:\n{}",
        failures.len(),
        failures
            .iter()
            .take(15)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn every_sample_round_trips() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples");
    let mut n = 0;
    for entry in std::fs::read_dir(dir).expect("samples") {
        let path = entry.expect("entry").path();
        if path.extension().is_some_and(|e| e == "md") {
            let md = std::fs::read_to_string(&path).expect("read");
            if let Some(f) = round_trip_failure(&md) {
                panic!("{}: {}", path.display(), &f[..f.len().min(3000)]);
            }
            n += 1;
        }
    }
    assert!(n >= 7, "{n} samples");
}

#[test]
fn random_inputs_round_trip() {
    let cases: usize = std::env::var("MARKPLUS_DIFF_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5_000);
    let mut failures = std::collections::BTreeMap::new();
    let mut skipped = std::collections::BTreeMap::<&str, usize>::new();
    for (fragments, seed) in [
        (BLOCK_FRAGMENTS, 0xca40_0000_0000_0001u64),
        (DIRECTIVE_FRAGMENTS, 0xca40_0000_0000_0002),
        (INLINE_FRAGMENTS, 0xca40_0000_0000_0003),
        (MARKPLUS_FRAGMENTS, 0xca40_0000_0000_0004),
    ] {
        let mut rng = Rng(seed);
        for _ in 0..cases {
            let n = 1 + rng.below(12);
            let md: String = (0..n)
                .map(|_| fragments[rng.below(fragments.len())])
                .collect();
            let Some(f) = round_trip_failure(&md) else {
                continue;
            };
            match known_limitation(&canonical(&md).0["ast"]) {
                Some(reason) => *skipped.entry(reason).or_default() += 1,
                None if failures.len() < 12 => {
                    failures.entry(md.len()).or_insert(f);
                }
                None => {}
            }
        }
    }
    let report: Vec<String> = failures.into_values().collect();
    assert!(
        report.is_empty(),
        "{}\nskipped: {skipped:?}",
        report.join("\n")
    );
}

/// ASTs that cannot be written back unchanged (parsing-spec §6):
/// - raw HTML kept by normalization (`normalize.html_kept`): inline HTML at
///   the start of a paragraph line opens an HTML block when written at a
///   block start;
/// - HTML, math or an attribute spanning lines inside a container: the source line may
///   have been a lazy continuation (no container prefix), which the
///   canonical text, writing every prefix, cannot express;
/// - emphasis runs that cannot be kept apart: emphasis nested three levels
///   deep (`***a*b**c*`), or emphasis at the edge of emphasis where a letter,
///   digit or `_` touches the runs. Which runs pair is decided by
///   CommonMark's rule of 3 over the whole run, which the emitter's per-node
///   `*`/`_` choice does not model;
/// - an empty list item right after paragraph text in a tight item (its
///   content was a reference definition): an empty item cannot interrupt a
///   paragraph.
fn known_limitation(ast: &Value) -> Option<&'static str> {
    /// Levels of `em` / `strong` directly nested in one another from `n`.
    fn emphasis_depth(n: &Value) -> usize {
        if !matches!(n["t"].as_str(), Some("em" | "strong")) {
            return 0;
        }
        1 + n["children"]
            .as_array()
            .into_iter()
            .flatten()
            .map(emphasis_depth)
            .max()
            .unwrap_or(0)
    }
    /// Emphasis `n` (one of `siblings`) with emphasis as its first or last
    /// child, where a letter, digit or `_` touches either delimiter run: `_`
    /// cannot separate the runs there, and `*` runs merge (`**a*b*`).
    fn edge_emphasis_touching(n: &Value, siblings: &[Value]) -> bool {
        let emphasis = |v: &Value| matches!(v["t"].as_str(), Some("em" | "strong"));
        let touches = |v: Option<&Value>, end: bool| {
            v.filter(|v| v["t"] == "text")
                .and_then(|v| v["text"].as_str())
                .and_then(|s| {
                    if end {
                        s.chars().last()
                    } else {
                        s.chars().next()
                    }
                })
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        };
        if !emphasis(n) {
            return false;
        }
        let kids = n["children"].as_array().map_or(&[][..], Vec::as_slice);
        let edge = kids.first().is_some_and(emphasis) || kids.last().is_some_and(emphasis);
        let i = siblings.iter().position(|s| std::ptr::eq(s, n));
        let outside = i.is_some_and(|i| {
            touches(i.checked_sub(1).and_then(|p| siblings.get(p)), true)
                || touches(siblings.get(i + 1), false)
        });
        let inside = kids.len() > 1
            && ((kids.first().is_some_and(emphasis) && touches(kids.get(1), false))
                || (kids.last().is_some_and(emphasis) && touches(kids.get(kids.len() - 2), true)));
        edge && (outside || inside)
    }
    fn walk(nodes: &[Value], in_container: bool, found: &mut Option<&'static str>) {
        let mut line_start = true;
        for n in nodes {
            let t = n["t"].as_str().unwrap_or("");
            if t == "raw_html" && line_start {
                *found = Some("inline HTML starting a paragraph line");
            }
            let multi_line = match t {
                "raw_html" => n["html"].as_str(),
                "math_inline" | "math_block" => n["src"].as_str(),
                _ => None,
            }
            .is_some_and(|s| s.contains('\n'));
            if found.is_none() && in_container && multi_line {
                *found = Some("multi-line HTML or math in a container");
            }
            let attr_lines = ["attrs", "id", "classes"]
                .iter()
                .any(|k| n[*k].to_string().contains("\\n"));
            if found.is_none() && in_container && attr_lines {
                *found = Some("multi-line HTML or math in a container");
            }
            if found.is_none() && (emphasis_depth(n) >= 3 || edge_emphasis_touching(n, nodes)) {
                *found = Some("emphasis runs that cannot be kept apart");
            }
            line_start = match t {
                "text" => n["text"].as_str().is_some_and(|s| s.ends_with('\n')),
                "hard_break" => true,
                _ => false,
            };
            let container = in_container
                || matches!(
                    t,
                    "blockquote" | "list_item" | "footnote_def" | "_def_body" | "directive"
                );
            for key in ["children", "items"] {
                if let Some(kids) = n[key].as_array() {
                    walk(kids, container, found);
                }
            }
        }
    }
    fn empty_item_after_text(nodes: &[Value]) -> bool {
        let inline = |n: &Value| {
            matches!(
                n["t"].as_str().unwrap_or(""),
                "text"
                    | "em"
                    | "strong"
                    | "del"
                    | "sup"
                    | "sub"
                    | "code_span"
                    | "math_inline"
                    | "link"
                    | "image"
                    | "widget"
                    | "footnote_ref"
                    | "task_marker"
                    | "hard_break"
                    | "raw_html"
            )
        };
        nodes.windows(2).any(|w| {
            inline(&w[0])
                && w[1]["t"] == "list"
                && w[1]["items"][0]["children"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
        }) || nodes.iter().any(|n| {
            ["children", "items"].iter().any(|k| {
                n[*k]
                    .as_array()
                    .is_some_and(|kids| empty_item_after_text(kids))
            })
        })
    }
    let nodes = ast.as_array().map_or(&[][..], Vec::as_slice);
    let mut found = None;
    walk(nodes, false, &mut found);
    if found.is_none() && empty_item_after_text(nodes) {
        found = Some("empty list item after paragraph text");
    }
    found
}

#[test]
fn frontmatter_round_trips() {
    let md = "---\ntitle: \"42\"\ncount: 3\nratio: 1.5\ndraft: false\nempty:\nnested:\n  a: x\n  list:\n    - 1\n    - two\n---\nbody\n";
    let (ast, text) = canonical(md);
    assert_eq!(
        ast["meta"],
        json!({"title": "42", "count": 3, "ratio": 1.5, "draft": false, "empty": null,
               "nested": {"a": "x", "list": [1, "two"]}})
    );
    assert!(text.starts_with("---\n"), "{text}");
    assert!(round_trip_failure(md).is_none());
}

// ── Raw directives (parsing-spec 4.4) ────────────────────────────────────

/// `body` parses to a single raw block with this name and text.
fn raw_block(md: &str) -> (String, String) {
    let out = parse_document_with_mode(md, ParseMode::Canonical).expect("parses");
    assert!(out.diagnostics.is_empty(), "{md}: {:?}", out.diagnostics);
    assert_eq!(out.asset.ast.len(), 1, "{md}: {:?}", out.asset.ast);
    let n = &out.asset.ast[0];
    assert_eq!(n["t"], "fenced", "{md}");
    (
        n["name"].as_str().unwrap().to_string(),
        n["raw"].as_str().unwrap().to_string(),
    )
}

#[test]
fn raw_directive_bodies_are_verbatim() {
    let body =
        "{ a: \"*x* [[y]] <b>\" }\n\n    indented\n```\n# not a heading\n- - -\nA:::cls --> B";
    for (open, close) in [
        (":::wavedrom", ":::"),
        (":::wavedrom {#id .c k=v}", ":::/wavedrom"),
        (":::mermaid", ":::/mermaid"),
        ("::::mermaid", "::::"),
        (":::plantuml {raw}", ":::/plantuml"),
    ] {
        let (_, raw) = raw_block(&format!("{open}\n{body}\n{close}\n"));
        assert_eq!(raw, body, "{open}");
    }
    // Shorter or differently named closers are content.
    let (_, raw) = raw_block("::::mermaid\n:::\n::::/other\nx\n::::\n");
    assert_eq!(raw, ":::\n::::/other\nx");
    assert_eq!(
        raw_block(":::mermaid\n:::\n"),
        ("mermaid".into(), "".into())
    );
}

#[test]
fn raw_directives_nest_in_other_blocks() {
    let md = ":::note\n:::mermaid\nA --> *B*\n:::\nafter\n:::\n\n> :::mermaid\n> C\n> :::\n\n- :::mermaid\n  D\n  :::\n";
    let out = parse_document_with_mode(md, ParseMode::Canonical).expect("parses");
    assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
    let ast = &out.asset.ast;
    assert_eq!(ast[0]["children"][0]["raw"], "A --> *B*");
    assert_eq!(ast[0]["children"][1]["t"], "paragraph");
    assert_eq!(ast[1]["children"][0]["raw"], "C");
    assert_eq!(ast[2]["items"][0]["children"][0]["raw"], "D");
    assert_eq!(round_trip_failure(md), None);
}

#[test]
fn unclosed_raw_directive_is_text() {
    let out = parse_document_with_mode(":::mermaid\n*a*\n", ParseMode::Compat).expect("parses");
    let codes: Vec<&str> = out.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(codes, ["directive.unclosed"]);
    assert_eq!(out.diagnostics[0].range, Some([0, 10]));
    assert_eq!(out.asset.ast[0]["t"], "paragraph");
    // Many of them (more than the parser re-reads for) lose no text.
    let md = ":::mermaid\nbody\n".repeat(30);
    let out = parse_document_with_mode(&md, ParseMode::Compat).expect("parses");
    let json = serde_json::to_string(&out.asset.ast).unwrap();
    assert_eq!(json.matches("body").count(), 30);
}

#[test]
fn convert_writes_plugin_fences_as_directives() {
    let md = "```mermaid {theme=dark}\nA:::x --> B\n:::\n```\n\n~~~wavedrom\n{}\n~~~\n\n```plantuml {raw}\n@x\n```\n\n```rust\nfn f() {}\n```\n";
    let (text, diagnostics) = convert_document(md).expect("converts");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(
        text,
        "::::mermaid {theme=dark}\nA:::x --> B\n:::\n::::\n\n:::wavedrom\n{}\n:::\n\n:::plantuml {raw}\n@x\n:::\n\n```rust\nfn f() {}\n```\n"
    );
    assert_eq!(round_trip_failure(md), None);
    let codes = |md: &str| -> Vec<String> {
        let out = parse_document_with_mode(md, ParseMode::Canonical).expect("parses");
        out.diagnostics.into_iter().map(|d| d.code).collect()
    };
    assert_eq!(codes(md), ["canonical.plugin_fence"; 3]);
    assert!(codes(&text).is_empty());
}

/// Convert rewrites one text and reads no other file, so an include stays an
/// include (whether or not its file exists).
#[test]
fn convert_leaves_includes_as_they_are() {
    let md = "# Book\n\n:::include {src=\"chapters/one.md\" shift=1}\n:::\n\n\
              :::include {src=\"data/gain.csv\" rows=\"1-20\"}\n:::\n";
    let (text, diags) = convert_document(md).expect("converts");
    assert!(diags.is_empty(), "{diags:?}");
    let before = markplus_core::parse_document(md).expect("parses").ast;
    let after = markplus_core::parse_document(&text).expect("parses").ast;
    let includes = |ast: &[serde_json::Value]| -> Vec<serde_json::Value> {
        ast.iter()
            .filter(|n| n["name"] == "include")
            .map(|n| n["attrs"].clone())
            .collect()
    };
    assert_eq!(includes(&after).len(), 2, "{text}");
    assert_eq!(includes(&after), includes(&before), "{text}");
}
