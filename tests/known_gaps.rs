//! Former architectural gaps (ARCHITECTURE_REVIEW.md, groups A2 and A6).
//!
//! The `pulldown-cmark`-based layer could not provide these behaviours, so
//! the tests were `#[ignore]`d until the native parser (TASK-CORE-04) closed
//! them. They now guard against regressions.

use markplus_core::parse_document_with_diagnostics;
use serde_json::Value;

fn ast(md: &str) -> Vec<Value> {
    markplus_core::parse_body(md)
}

fn find<'a>(nodes: &'a [Value], t: &str) -> Option<&'a Value> {
    for n in nodes {
        if n["t"] == t {
            return Some(n);
        }
        for key in ["children", "items", "headers"] {
            if let Some(c) = n.get(key).and_then(Value::as_array)
                && let Some(hit) = find(c, t)
            {
                return Some(hit);
            }
        }
    }
    None
}

/// A2: a reference definition `[k]: url` must not turn the widget
/// `:[k]{kbd}` into a link.
#[test]
fn widget_wins_over_reference_link() {
    let nodes = ast(":[k]{kbd}\n\n[k]: http://x\n");
    let w = find(&nodes, "widget").expect("widget node");
    assert_eq!(w["name"], "kbd");
    assert!(find(&nodes, "link").is_none(), "{nodes:?}");
}

/// A2: widget brackets bind tighter than emphasis, like link brackets.
#[test]
fn widget_brackets_take_precedence_over_emphasis() {
    let nodes = ast("*a :[b*]{kbd} c*\n");
    let em = find(&nodes, "em").expect("em node");
    let w = find(std::slice::from_ref(em), "widget").expect("widget inside em");
    assert_eq!(w["name"], "kbd");
    assert_eq!(w["children"][0]["text"], "b*");
}

/// A6: a `:::` closer with no open directive should be reported.
#[test]
fn stray_directive_closer_is_diagnosed() {
    let out = parse_document_with_diagnostics("text\n\n:::\n").expect("parses");
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == "directive.stray_close"),
        "{:?}",
        out.diagnostics
    );
}

/// A6: a directive inside a definition body is a real directive.
#[test]
fn directive_inside_definition_body() {
    let nodes = ast("term\n: :::note\n  x\n  :::\n");
    let body = find(&nodes, "_def_body").expect("definition body");
    let d = find(std::slice::from_ref(body), "directive").expect("directive in body");
    assert_eq!(d["name"], "note");
}
