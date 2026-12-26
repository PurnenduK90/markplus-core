//! Pathological inputs: parse time must grow roughly linearly with input size.
//!
//! Patterns follow commonmark.js `test/pathological_tests.py`, plus MarkPlus
//! constructs (directives, widgets, attributes). For each pattern we time
//! `parse_body` at size `n` and `8n`; a linear parser scales ~8x, a quadratic
//! one ~64x. The check allows generous noise (ratio < 32) and is skipped for
//! sizes too fast to time reliably.
//!
//! `KNOWN_SUPERLINEAR` lists patterns that are quadratic today; they run at 1/8
//! size so the suite stays fast, and are reported rather than failed. Once one
//! scales linearly the test fails until it is removed from the list.
//!
//! Nesting patterns run at `DEPTH` levels; the parser caps the AST at
//! `markplus_core::depth::MAX_NESTING_DEPTH` (flattening deeper content), so
//! they must neither crash nor produce JSON that serde_json cannot read back.

use std::time::{Duration, Instant};

const DEPTH: usize = 20_000;

/// Patterns that are quadratic today. The list may only shrink; it is empty
/// since the native parser (TASK-CORE-04) replaced `pulldown-cmark`, whose
/// "mismatched openers/closers" (`*a_ ` x 64,000) took ~0.8 s.
const KNOWN_SUPERLINEAR: &[&str] = &[];

fn repeat(s: &str, n: usize) -> String {
    s.repeat(n)
}

struct Case {
    name: &'static str,
    build: fn(usize) -> String,
}

const CASES: &[Case] = &[
    Case {
        name: "nested strong emph",
        build: |n| format!("{}a{}", repeat("*a **a ", n), repeat(" a** a*", n)),
    },
    Case {
        name: "many emph closers",
        build: |n| format!("a{}", repeat("a*", n)),
    },
    Case {
        name: "many emph openers",
        build: |n| format!("{}a", repeat("*a", n)),
    },
    Case {
        name: "many link closers",
        build: |n| repeat("a]", n),
    },
    Case {
        name: "many link openers",
        build: |n| repeat("[a", n),
    },
    Case {
        name: "mismatched openers/closers",
        build: |n| repeat("*a_ ", n),
    },
    Case {
        name: "openers + link closers",
        build: |n| repeat("*a](", n),
    },
    Case {
        name: "unclosed links A",
        build: |n| repeat("[a](<b", n),
    },
    Case {
        name: "unclosed links B",
        build: |n| repeat("[a](b", n),
    },
    Case {
        name: "unclosed <",
        build: |n| repeat("<", n),
    },
    Case {
        name: "backticks",
        build: |n| (1..n).map(|i| format!("e{}", "`".repeat(i % 64))).collect(),
    },
    Case {
        name: "unclosed html comments",
        build: |n| repeat("</ <!-- ", n),
    },
    Case {
        name: "many references",
        build: |n| (0..n).map(|i| format!("[{i}]: u\n")).collect(),
    },
    Case {
        name: "table columns",
        build: |n| format!("{}\n{}\n", repeat("|a", n), repeat("|-", n)),
    },
    Case {
        name: "many tables rows",
        build: |n| format!("|a|b|\n|-|-|\n{}", repeat("|x|y|\n", n)),
    },
    Case {
        name: "footnote refs",
        build: |n| format!("{}\n\n[^1]: n\n", repeat("[^1]", n)),
    },
    Case {
        name: "deep blockquotes",
        build: |n| format!("{}a\n", repeat("> ", n)),
    },
    Case {
        name: "deep lists",
        build: |n| format!("{}a\n", repeat("- ", n)),
    },
    // MarkPlus constructs.
    Case {
        name: "unclosed widgets",
        build: |n| repeat(":[a", n),
    },
    Case {
        name: "widget closers",
        build: |n| repeat("]{k}", n),
    },
    Case {
        name: "many widgets",
        build: |n| repeat(":[a]{kbd} ", n),
    },
    Case {
        name: "unclosed widget attrs",
        build: |n| repeat(":[a]{k ", n),
    },
    Case {
        name: "unclosed widget attr quote",
        build: |n| repeat(":[a]{k=\"", n),
    },
    Case {
        name: "unclosed link attrs",
        build: |n| repeat("[a](u){k ", n),
    },
    Case {
        name: "unclosed attrs",
        build: |n| format!("# h {}", repeat("{#a ", n)),
    },
    Case {
        name: "long attr list",
        build: |n| format!("# h {{{}}}\n", repeat(".c k=\"v\" ", n)),
    },
    Case {
        name: "unclosed directives",
        build: |n| repeat(":::note\nx\n", n),
    },
    Case {
        name: "many directives",
        build: |n| repeat(":::note\nx\n:::\n", n),
    },
    Case {
        name: "stray closers",
        build: |n| repeat(":::\n", n),
    },
    Case {
        name: "dollar runs",
        build: |n| repeat("$a$$", n),
    },
    // Block patterns (TASK-CORE-04 Phase 1).
    Case {
        name: "unclosed nested directives",
        build: |n| repeat(":::a\n", n),
    },
    Case {
        name: "unclosed raw directives",
        build: |n| repeat(":::mermaid\nx\n:::/y\n", n),
    },
    Case {
        name: "directive open/close pairs",
        build: |n| repeat(":::a\nx\n:::\n", n),
    },
    Case {
        name: "unclosed directives in quotes",
        build: |n| repeat("> :::a\n\n", n),
    },
    Case {
        name: "directive closes in fences",
        build: |n| format!(":::a\n```\n{}```\n:::\n", repeat(":::\n", n)),
    },
    Case {
        name: "many footnote definitions",
        build: |n| repeat("[^a]: x\n    y\n", n),
    },
    Case {
        name: "footnotes on one line",
        build: |n| repeat("[^a]: ", n),
    },
    Case {
        name: "long table",
        build: |n| format!("a|b\n-|-\n{}", repeat("c|d\n", n)),
    },
    Case {
        name: "wide table, short rows",
        build: |n| {
            format!(
                "{}\n{}\n{}",
                repeat("|a", n),
                repeat("|-", n),
                repeat("x\n", n)
            )
        },
    },
    Case {
        name: "many definitions",
        build: |n| format!("Term\n{}", repeat(": d\n", n)),
    },
    Case {
        name: "many terms",
        build: |n| repeat("T\n: d\n\n", n),
    },
    Case {
        name: "alert tags",
        build: |n| repeat("> [!NOTE]\nx\n\n", n),
    },
    // Inline patterns (TASK-CORE-04 Phase 2).
    Case {
        name: "unclosed wikilinks",
        build: |n| repeat("[[a", n),
    },
    Case {
        name: "wikilink closers",
        build: |n| repeat("a]]", n),
    },
    Case {
        name: "many wikilinks",
        build: |n| repeat("[[a|b]] ", n),
    },
    Case {
        name: "www autolinks",
        build: |n| repeat("www.a.com ", n),
    },
    Case {
        name: "autolink trailing parens",
        build: |n| format!("www.a.com/{}", repeat(")", n)),
    },
    Case {
        name: "bare emails",
        build: |n| repeat("a@b.co ", n),
    },
    Case {
        name: "at signs",
        build: |n| format!("{}{}", repeat("a", n), repeat("@", n)),
    },
    Case {
        name: "long domain without period",
        build: |n| repeat(&format!("x@{} ", "b".repeat(64)), n / 8),
    },
    Case {
        name: "widgets in emphasis",
        build: |n| repeat("*a :[b*]{kbd} c* ", n),
    },
    Case {
        name: "link attributes",
        build: |n| repeat("[a](u){.c #i k=v} ", n),
    },
    Case {
        name: "heading attribute braces",
        build: |n| format!("# {}{{.c}}\n", repeat("{a ", n)),
    },
    Case {
        name: "inline math",
        build: |n| repeat("$a$ ", n),
    },
    Case {
        name: "display math",
        build: |n| repeat("$$a$$ ", n),
    },
    Case {
        name: "nested braces in math",
        build: |n| format!("${}a{}$", repeat("{", n), repeat("}", n)),
    },
    Case {
        name: "code spans over lines",
        build: |n| repeat("`a\n", n),
    },
    Case {
        name: "html over lines",
        build: |n| repeat("<a\nb='c'\n", n),
    },
    Case {
        name: "task items",
        build: |n| repeat("- [ ] a\n", n),
    },
    Case {
        name: "link title over lines",
        build: |n| format!("[a](b 'c\n{}')", repeat("d\n", n)),
    },
    Case {
        name: "unclosed link titles",
        build: |n| repeat("[a](b 'c ", n),
    },
];

/// Deep nesting: must not crash.
type Builder = fn(usize) -> String;

const NESTING: &[(&str, Builder)] = &[
    ("nested blockquotes", |d| format!("{}a\n", "> ".repeat(d))),
    ("nested lists", |d| format!("{}a\n", "- ".repeat(d))),
    ("nested indented lists", |d| {
        (0..d.min(1_000))
            .map(|i| format!("{}- a\n", "  ".repeat(i)))
            .collect()
    }),
    ("nested brackets", |d| {
        format!("{}a{}", "[".repeat(d), "](u)".repeat(d))
    }),
    ("nested emphasis", |d| {
        format!("{}a{}", "*a ".repeat(d), " a*".repeat(d))
    }),
    ("nested strong emph", |d| {
        format!("{}a{}", "*a **a ".repeat(d), " a** a*".repeat(d))
    }),
    ("nested widgets", |d| {
        format!("{}a{}", ":[".repeat(d), "]{k}".repeat(d))
    }),
    ("blockquoted directive", |d| {
        format!("{}:::a\nx\n:::\n", "> ".repeat(d))
    }),
    ("nested directives", |d| {
        let mut s = String::new();
        for i in 0..d.min(60) {
            s.push_str(&":".repeat(3 + 60 - i));
            s.push_str("n\n");
        }
        for i in (0..d.min(60)).rev() {
            s.push_str(&":".repeat(3 + 60 - i));
            s.push('\n');
        }
        s
    }),
];

fn time(md: &str) -> Duration {
    let start = Instant::now();
    let ast = markplus_core::parse_body(md);
    let elapsed = start.elapsed();
    std::hint::black_box(ast);
    elapsed
}

#[test]
fn pathological_inputs_scale_linearly() {
    let n: usize = std::env::var("MARKPLUS_PATHO_N")
        .ok()
        .and_then(|v| v.parse().ok())
        // Debug builds are ~20x slower; keep the default gate fast.
        .unwrap_or(if cfg!(debug_assertions) { 500 } else { 2_000 });
    let mut report = String::new();
    let mut failures = Vec::new();
    for case in CASES {
        if std::env::var_os("MARKPLUS_PATHO_TRACE").is_some() {
            eprintln!("running {}", case.name);
        }
        let known = KNOWN_SUPERLINEAR.contains(&case.name);
        let size = if known { n / 8 } else { n };
        let small = (case.build)(size);
        let large = (case.build)(size * 8);
        // Warm up, then take the best of 3 to reduce noise.
        let t1 = (0..3).map(|_| time(&small)).min().unwrap();
        let t8 = (0..3).map(|_| time(&large)).min().unwrap();
        let ratio = t8.as_secs_f64() / t1.as_secs_f64().max(1e-9);
        report.push_str(&format!(
            "  {:<30} {:>9.2?} -> {:>9.2?}  x{ratio:.1}\n",
            case.name, t1, t8
        ));
        let measurable = t8 > Duration::from_millis(20);
        let superlinear = (measurable && ratio > 32.0) || t8 > Duration::from_secs(10);
        if !known && superlinear {
            failures.push(format!("{} is super-linear", case.name));
        } else if known && measurable && !superlinear {
            failures.push(format!(
                "{} now scales linearly: remove it from KNOWN_SUPERLINEAR",
                case.name
            ));
        }
    }
    eprintln!("pathological scaling (n={n} -> {}):\n{report}", n * 8);
    assert!(
        failures.is_empty(),
        "pathological scaling: {failures:?}\n{report}"
    );
}

fn depth(v: &serde_json::Value) -> usize {
    // Recursion is fine here: the parser has already capped the tree.
    let Some(o) = v.as_object() else {
        return 0;
    };
    let mut best = 0;
    for key in ["children", "items", "headers"] {
        for c in o.get(key).and_then(|c| c.as_array()).into_iter().flatten() {
            best = best.max(depth(c));
        }
    }
    for row in o
        .get("rows")
        .and_then(|r| r.as_array())
        .into_iter()
        .flatten()
    {
        for c in row.as_array().into_iter().flatten() {
            best = best.max(depth(c));
        }
    }
    best + 1
}

/// `"*a **a " x 4000` (28 KB) used to build ~8,000 nested AST levels and abort
/// the process when the recursive `serde_json::Value` was dropped or serialized.
#[test]
fn deep_nesting_is_capped() {
    for (name, build) in NESTING {
        let md = build(DEPTH);
        let start = Instant::now();
        let out = markplus_core::parse_document_with_diagnostics(&md).expect("parses");
        let d = out.asset.ast.iter().map(depth).max().unwrap_or(0);
        assert!(
            d <= markplus_core::depth::MAX_NESTING_DEPTH + 3,
            "{name}: AST depth {d}"
        );
        let json = serde_json::to_string(&out.asset).expect("serializes");
        let back: serde_json::Value = serde_json::from_str(&json)
            .unwrap_or_else(|e| panic!("{name}: JSON does not read back: {e}"));
        assert!(back.get("ast").is_some(), "{name}");
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{name}: too slow ({:?})",
            start.elapsed()
        );
    }
}

#[test]
fn flattening_reports_a_diagnostic_and_keeps_text() {
    let md = format!("{}core\n", "> ".repeat(200));
    let out = markplus_core::parse_document_with_diagnostics(&md).expect("parses");
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == "nesting.max_depth"),
        "{:?}",
        out.diagnostics
    );
    assert!(
        serde_json::to_string(&out.asset.ast)
            .unwrap()
            .contains("core")
    );
    // Ordinary documents are untouched.
    let out = markplus_core::parse_document_with_diagnostics("> > > a\n").expect("parses");
    assert!(
        out.diagnostics
            .iter()
            .all(|d| d.code != "nesting.max_depth")
    );
}
