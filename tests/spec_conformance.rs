//! CommonMark / GFM / extension conformance for the MarkPlus parser.
//!
//! Every example from the shared `markplus-spec-tests` suites is parsed with
//! `parse_body`, rendered with the test-only reference renderer, and compared as
//! normalized HTML. Allowed failures live in `tests/spec/known_failures.txt`;
//! the ledger may only shrink. Regenerate it after a deliberate change with:
//!
//! ```text
//! MARKPLUS_SPEC_BLESS=1 cargo test --test spec_conformance
//! ```

mod support {
    pub mod reference_html;
}

use markplus_spec_tests::{Suite, check_suites};
use std::path::Path;

fn render(md: &str) -> String {
    support::reference_html::render(&markplus_core::parse_body(md))
}

/// The AST of every spec example is the contract with `markplus-render`, which
/// renders these fixtures without depending on the parser. A deliberate AST
/// change is blessed with `MARKPLUS_SPEC_BLESS=1` and reviewed as a fixture diff.
#[test]
fn parser_output_matches_shared_ast_fixtures() {
    markplus_spec_tests::check_ast_fixtures(&Suite::ALL, &|md| {
        serde_json::Value::Array(markplus_core::parse_body(md))
    });
}

#[test]
fn spec_conformance_matches_known_failures_ledger() {
    let ledger = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/spec/known_failures.txt");
    check_suites(&Suite::ALL, &ledger, &render);
}
