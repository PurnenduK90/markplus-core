//! Range invariants of the AST (inline nodes included) over random inputs:
//! every range lies on character boundaries inside its parent's range, and
//! siblings are ordered and do not overlap (`_cell`s may share an empty span
//! after a short row). Diagnostic ranges lie on character boundaries.
//!
//! `MARKPLUS_DIFF_CASES` overrides the number of inputs per fragment set.

mod support {
    pub mod fragments;
}

use serde_json::{Value, json};
use support::fragments::{
    BLOCK_FRAGMENTS, DIRECTIVE_FRAGMENTS, INLINE_FRAGMENTS, MARKPLUS_FRAGMENTS, Rng,
};

fn range_violations(src: &str, nodes: &[Value], parent: (usize, usize), out: &mut Vec<String>) {
    let mut prev_end = parent.0;
    for n in nodes {
        let t = n["t"].as_str().unwrap_or("?");
        let Some((a, b)) = n["range"]
            .as_array()
            .and_then(|r| Some((r.first()?.as_u64()? as usize, r.get(1)?.as_u64()? as usize)))
        else {
            out.push(format!("{t} without range"));
            continue;
        };
        if a > b || b > src.len() || !src.is_char_boundary(a) || !src.is_char_boundary(b) {
            out.push(format!("{t} [{a},{b}] invalid"));
            continue;
        }
        if a < parent.0 || b > parent.1 {
            out.push(format!(
                "{t} [{a},{b}] outside parent [{},{}]",
                parent.0, parent.1
            ));
        }
        if a < prev_end && t != "_cell" {
            out.push(format!(
                "{t} [{a},{b}] overlaps previous sibling ending at {prev_end}"
            ));
        }
        prev_end = prev_end.max(b);
        for key in ["children", "items", "headers"] {
            if let Some(kids) = n.get(key).and_then(Value::as_array) {
                range_violations(src, kids, (a, b), out);
            }
        }
        for row in n
            .get("rows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            range_violations(src, row.as_array().map_or(&[][..], |v| v), (a, b), out);
        }
    }
}

#[test]
fn ast_ranges_nest_and_do_not_overlap() {
    let cases: usize = std::env::var("MARKPLUS_DIFF_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20_000);
    let mut failures = std::collections::BTreeMap::new();
    for (fragments, seed) in [
        (BLOCK_FRAGMENTS, 0x7a46_e5ee_0000_0003u64),
        (DIRECTIVE_FRAGMENTS, 0x7a46_e5ee_0000_0004),
        (INLINE_FRAGMENTS, 0x7a46_e5ee_0000_0005),
        (MARKPLUS_FRAGMENTS, 0x7a46_e5ee_0000_0006),
    ] {
        let mut rng = Rng(seed);
        for _ in 0..cases {
            let n = 1 + rng.below(16);
            let md: String = (0..n)
                .map(|_| fragments[rng.below(fragments.len())])
                .collect();
            let (ast, diagnostics) = markplus_core::parse_body_with_diagnostics(&md);
            let mut out = Vec::new();
            range_violations(&md, &ast, (0, md.len()), &mut out);
            for d in &diagnostics {
                if let Some([a, b]) = d.range
                    && (a > b || b > md.len() || !md.is_char_boundary(a) || !md.is_char_boundary(b))
                {
                    out.push(format!("diagnostic {} [{a},{b}] invalid", d.code));
                }
            }
            if !out.is_empty() && failures.len() < 20 {
                failures.entry(md).or_insert(out);
            }
        }
    }
    let report: String = failures
        .iter()
        .map(|(md, v)| format!("\n  input: {md:?}\n    {}", v.join("\n    ")))
        .collect();
    assert!(failures.is_empty(), "range violations:{report}");
}

#[test]
fn range_check_reports_violations() {
    let src = "abcdef";
    let bad = json!([
        {"t": "paragraph", "range": [0, 5]},
        {"t": "blockquote", "range": [3, 6], "children": [{"t": "paragraph", "range": [2, 7]}]},
    ]);
    let mut out = Vec::new();
    range_violations(src, bad.as_array().unwrap(), (0, src.len()), &mut out);
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(out[0].contains("overlaps"), "{out:?}");
    assert!(
        out[1].contains("invalid") || out[1].contains("outside"),
        "{out:?}"
    );
}
