//! Differential fuzz: MarkPlus parser vs `pulldown-cmark` on plain Markdown.
//!
//! Inputs are random concatenations of Markdown-only fragments (no `:`, `{`,
//! `$`, `~`, so no MarkPlus syntax and none of the documented deviations).
//! For each input, `reference_html(parse_body(md))` must equal
//! `pulldown_cmark::html::push_html` with the same options, after HTML
//! normalization.
//!
//! `pulldown-cmark` is a dev-dependency used only as this oracle. Every
//! intentional divergence is listed in `docs/parsing-spec.md` §7 and skipped here by
//! a named rule (`deviation_reason`); at most a quarter of inputs may be skipped.

mod support {
    pub mod divergence;
    pub mod reference_html;
}

use markplus_spec_tests::normalize_html;
use pulldown_cmark::{Options, Parser, html};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }
}

/// Plain Markdown fragments. Keep MarkPlus trigger characters out.
const FRAGMENTS: &[&str] = &[
    "# ",
    "## ",
    "###### ",
    "> ",
    ">",
    "- ",
    "* ",
    "+ ",
    "1. ",
    "2) ",
    "10. ",
    "  ",
    "   ",
    "    ",
    "\t",
    "\n",
    "\n\n",
    "text",
    "word ",
    "é日本",
    "*",
    "**",
    "_",
    "__",
    "`",
    "``",
    "```\n",
    "```rust\n",
    "~~~\n",
    "[",
    "]",
    "(",
    ")",
    "[a]",
    "(/u)",
    "[a](/u \"t\")",
    "![i](/p.png)",
    "[r]\n\n[r]: /ref\n",
    "<",
    ">",
    "<http://x.test>",
    "<b>",
    "</b>",
    "<div>\n",
    "</div>\n",
    "<!-- c -->",
    "&amp;",
    "&copy;",
    "&#35;",
    "\\",
    "\\*",
    "---\n",
    "***\n",
    "___\n",
    "===\n",
    "| a | b |\n",
    "| - | - |\n",
    "|---|\n",
    "|",
    "- [ ] ",
    "- [x] ",
    "[^n]",
    "[^n]: note\n",
    "  \n",
    "\\\n",
    "\"",
    "'",
    "#",
    "=",
    "-",
];

fn options() -> Options {
    // Must mirror `markplus-core/src/config.rs::parser_options`.
    let mut o = Options::empty();
    o.insert(Options::ENABLE_TABLES);
    o.insert(Options::ENABLE_FOOTNOTES);
    o.insert(Options::ENABLE_STRIKETHROUGH);
    o.insert(Options::ENABLE_TASKLISTS);
    o.insert(Options::ENABLE_MATH);
    o.insert(Options::ENABLE_GFM);
    o.insert(Options::ENABLE_DEFINITION_LIST);
    o.insert(Options::ENABLE_SUPERSCRIPT);
    o.insert(Options::ENABLE_SUBSCRIPT);
    o
}

fn oracle(md: &str) -> String {
    let mut out = String::new();
    html::push_html(&mut out, Parser::new_ext(md, options()));
    canon(&normalize_html(&out))
}

fn ours(md: &str) -> String {
    let ast = markplus_core::parse_body(md);
    canon(&normalize_html(&support::reference_html::render(&ast)))
}

/// Applies documented deviations to both sides before comparing:
/// - parsing-spec 4.3: code-block `raw` trims trailing whitespace.
/// - Oracle renderer quirk: `pulldown_cmark::html` cuts the language class at
///   the first space only, so a tab stays in `language-…`; MarkPlus `name` ends
///   at any whitespace (the CommonMark "first word" of the info string).
fn canon(html: &str) -> String {
    let mut fixed = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(p) = rest.find("class=\"language-") {
        let start = p + "class=\"language-".len();
        fixed.push_str(&rest[..start]);
        let end = rest[start..].find('"').map_or(rest.len(), |e| start + e);
        let lang = &rest[start..end];
        fixed.push_str(lang.split(char::is_whitespace).next().unwrap_or(""));
        rest = &rest[end..];
    }
    fixed.push_str(rest);

    let mut out = String::with_capacity(fixed.len());
    let mut rest = fixed.as_str();
    while let Some(p) = rest.find("</code></pre>") {
        out.push_str(rest[..p].trim_end());
        out.push_str("</code></pre>");
        rest = &rest[p + "</code></pre>".len()..];
    }
    out.push_str(rest);
    out
}

fn generate(rng: &mut Rng) -> Vec<&'static str> {
    let n = 1 + rng.below(12);
    (0..n)
        .map(|_| FRAGMENTS[rng.below(FRAGMENTS.len())])
        .collect()
}

fn differs(parts: &[&str]) -> bool {
    let md: String = parts.concat();
    ours(&md) != oracle(&md)
}

/// Greedy fragment-removal minimizer.
fn minimize(mut parts: Vec<&'static str>) -> Vec<&'static str> {
    let mut i = 0;
    while i < parts.len() {
        let mut cand = parts.clone();
        cand.remove(i);
        if !cand.is_empty() && differs(&cand) {
            parts = cand;
        } else {
            i += 1;
        }
    }
    parts
}

#[test]
fn harness_detects_a_known_deviation() {
    // Inline `$$` display math is hoisted to a block (parsing-spec 4.9), so the
    // harness must report a difference here; otherwise it is comparing nothing.
    assert!(differs(&["a $$x$$ b\n"]));
    assert!(!differs(&["# t\n\n- a\n- *b*\n"]));
    assert!(ours("# t\n").contains("<h1>t</h1>"));
}

#[test]
fn differential_fuzz_plain_markdown_matches_pulldown_cmark() {
    let cases: usize = std::env::var("MARKPLUS_DIFF_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20_000);
    let mut rng = Rng(0x5eed_cafe_f00d_d00d);
    let mut seen = std::collections::BTreeSet::new();
    let mut skipped = std::collections::BTreeMap::<&str, usize>::new();
    let mut total = 0usize;
    for _ in 0..cases {
        let parts = generate(&mut rng);
        if let Some(reason) = deviation_reason(&parts.concat()) {
            *skipped.entry(reason).or_default() += 1;
            continue;
        }
        if !differs(&parts) {
            continue;
        }
        total += 1;
        let min: String = minimize(parts).concat();
        seen.insert(min);
    }
    let mut report = String::new();
    for md in seen.iter().take(40) {
        report.push_str(&format!(
            "\n  input:  {md:?}\n  ours:   {}\n  oracle: {}\n",
            ours(md),
            oracle(md)
        ));
    }
    assert!(
        seen.is_empty(),
        "{total}/{cases} inputs diverge from pulldown-cmark ({} distinct minimized):{report}",
        seen.len()
    );
    let skipped_total: usize = skipped.values().sum();
    assert!(
        skipped_total * 4 <= cases,
        "only {} of {cases} inputs compared: {skipped:?}",
        cases - skipped_total
    );
}

/// Inputs that hit an intentional difference from `pulldown-cmark`
/// (docs/parsing-spec.md §7), named by the rule that explains them.
fn deviation_reason(md: &str) -> Option<&'static str> {
    if md.contains("[[") {
        // Compat syntax: `[[target]]` is a wikilink (parsing-spec §5).
        return Some("wikilink");
    }
    if support::divergence::spec_over_pulldown(md) {
        return Some("lone closing pre/script/style/textarea tag");
    }
    let lines: Vec<&str> = md.split('\n').collect();
    if lines.iter().any(|l| {
        let l = l.trim_start_matches(|c: char| " \t>-*+[]x.)".contains(c) || c.is_ascii_digit());
        l.starts_with('#') && l.contains('\t') && l.trim_end_matches([' ', '\t']).ends_with('#')
    }) {
        // CommonMark: an ATX closing sequence may be preceded or followed by
        // tabs; pulldown-cmark only strips it next to spaces.
        return Some("ATX closing sequence next to a tab");
    }
    if lines.windows(2).any(|w| {
        w[0].contains('|')
            && w[0].trim_end_matches([' ', '\t']).ends_with('\\')
            && w[1].contains('-')
            && w[1].bytes().all(|b| b"|:- \t".contains(&b))
    }) {
        // A header row ending in `\` is not a table row; pulldown-cmark still
        // ends the paragraph before it, as if a table started.
        return Some("table header candidate ending in a backslash");
    }
    support::divergence::random_divergence_reason(md)
}
