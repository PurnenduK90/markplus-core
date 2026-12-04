//! Inputs where the MarkPlus parser intentionally differs from
//! `pulldown-cmark` in block structure (docs/parsing-spec.md §7), used by
//! `differential_fuzz.rs`. The rules were found by comparing the native
//! parser with the former `pulldown-cmark`-based layer (TASK-CORE-04).

#![allow(dead_code)]

/// Inputs where the native parser follows the CommonMark spec and
/// `pulldown-cmark` does not: a line holding only `</pre>`, `</script>`,
/// `</style>` or `</textarea>` is not an HTML block (type 7 excludes them).
///
/// Also skipped (random inputs only, see `random_divergence_reason`):
/// constructs where `pulldown-cmark` departs from the reference algorithm.
pub fn spec_over_pulldown(md: &str) -> bool {
    let lower = md.to_ascii_lowercase();
    ["</pre>", "</script>", "</style>", "</textarea>"]
        .iter()
        .any(|t| lower.contains(t))
}

/// Why a random input is allowed to diverge, if it is. Each case follows the
/// CommonMark reference implementation (commonmark.js / cmark):
pub fn random_divergence_reason(md: &str) -> Option<&'static str> {
    if md.contains("\t>") {
        // A tab before `>` is 4 columns of indentation: indented code, not a
        // block quote marker (pulldown-cmark continues the block quote).
        return Some("tab-indented `>`");
    }
    let ends_after_colon = |l: &str| l.trim_end_matches([' ', '\t']).ends_with("]:");
    // The last `[` on the line opens a footnote label (non-empty).
    let is_footnote = |l: &str| {
        l.rfind('[').is_some_and(|i| {
            l[i..].starts_with("[^")
                && l[i + 2..]
                    .split(']')
                    .next()
                    .is_some_and(|s| !s.trim().is_empty())
        })
    };
    let refdef_without_destination = |l: &str| {
        let l = l.trim_end_matches('\r');
        ends_after_colon(l) && !is_footnote(l)
    };
    if md.split('\n').rev().skip(1).any(refdef_without_destination) {
        // A definition whose destination is on the next (possibly lazy) line;
        // the reference parses definitions from the whole paragraph content.
        return Some("definition destination on a continuation line");
    }
    let empty_footnote = |l: &str| {
        let l = l.trim_end_matches('\r');
        ends_after_colon(l) && is_footnote(l)
    };
    if md.split('\n').any(empty_footnote) && md.contains(['-', '+', '*', '.', ')']) {
        // pulldown-cmark counts an empty footnote definition line (`[^a]:`)
        // as a blank line, which makes an enclosing list loose.
        return Some("empty footnote definition in a list");
    }
    if md.contains("]: /u") && (md.contains("\n\t") || md.contains("\n    \n")) {
        // A definition followed by a whitespace-only line: pulldown-cmark
        // mis-parses what follows (0.13.4 even panicked on some of these).
        return Some("definition followed by a whitespace-only line");
    }
    if md.contains("[r]: /u\n") && md.matches("[r]:").count() > 1 {
        // A repeated definition is still a definition (first one wins) and
        // renders nothing; pulldown-cmark emits a paragraph for some of them.
        return Some("duplicate definition");
    }
    if line_after_alert_tag_is_a_block(md) {
        // pulldown-cmark parses the line after `> [!NOTE]` as a new block
        // with its indentation stripped (type 7 HTML, indented `***` as a
        // thematic break, ...). The native parser treats the tag line as a
        // paragraph line, as GitHub does, so such a line is paragraph text.
        return Some("block after an alert tag");
    }
    if md.split(['\n', '\r']).any(|l| {
        let l = l.trim_start_matches(['>', ' ', '\t']);
        l.starts_with(':')
            && !l[1..].starts_with([' ', '\t'])
            && l.contains('-')
            && l.bytes()
                .all(|b| matches!(b, b'|' | b':' | b'-' | b' ' | b'\t'))
    }) {
        // The old `:x` guard leaves delimiter-like lines (`:-:|--:`) alone
        // even when they are not under a table header, so pulldown-cmark
        // reads them as definitions. A definition marker needs whitespace
        // after `:`, so the native parser keeps such a line as text.
        return Some("delimiter-like `:` line that is not a table");
    }
    let lines: Vec<&str> = md.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    if lines
        .iter()
        .any(|l| l.trim_start_matches([' ', '\t', '>']).trim_end() == ":")
    {
        // An empty definition (`:`). Like an empty list item it ends at a
        // following blank line, so a later `: d` is a new definition.
        // pulldown-cmark keeps the "empty item" state until a later
        // paragraph, which it then pops (`: d` becomes a paragraph).
        return Some("empty definition");
    }
    if lazy_table_header(md) {
        // A header row on a lazy continuation line: like cmark-gfm, the
        // native parser takes the paragraph's last line as the header in the
        // delimiter row's container; pulldown-cmark ends the paragraph at the
        // header line and builds the table outside the container (or none).
        return Some("table header on a lazy continuation line");
    }
    if md.lines().any(prefixed_directive_close) {
        // The old directive prepass closes a directive on `> :::`, `- :::`
        // or `    :::` whatever the prefix is (even a marker that opens a new
        // container, which is then dropped). The native parser closes a
        // directive only at its own level, like a closing code fence
        // (parsing-spec 4.4); see the unit tests in `parser::block`.
        return Some("directive close after a container prefix");
    }
    None
}

/// A line with a `|` followed by a delimiter-like row (only `|:-` and
/// whitespace after its prefix) with more `>` markers or more indentation:
/// the header line may be a lazy continuation of a paragraph in a container.
fn lazy_table_header(md: &str) -> bool {
    let md = md.replace("\r\n", "\n");
    let lines: Vec<&str> = md.split(['\n', '\r']).collect();
    // (`>` markers, indentation columns after them, rest of the line)
    fn prefix(l: &str) -> (usize, usize, &str) {
        let after = l.trim_start_matches(['>', ' ', '\t']);
        let lead = &l[..l.len() - after.len()];
        let gt = lead.matches('>').count();
        let tail = &lead[lead.rfind('>').map_or(0, |i| i + 1)..];
        let cols: usize = tail.bytes().map(|b| if b == b'\t' { 4 } else { 1 }).sum();
        (gt, cols, after)
    }
    lines.windows(2).any(|w| {
        let (hg, hc, h) = prefix(w[0]);
        let (dg, dc, d) = prefix(w[1]);
        let delimiter_like = d.contains(['|'])
            && d.bytes()
                .all(|b| matches!(b, b'|' | b':' | b'-' | b' ' | b'\t'));
        h.contains('|') && delimiter_like && (hg < dg || (hg == dg && hc < dc))
    })
}

/// An alert tag line followed by a line that is indented 4+ columns (after
/// any `>`) or starts with `<`.
fn line_after_alert_tag_is_a_block(md: &str) -> bool {
    let md = md.replace("\r\n", "\n");
    let lines: Vec<&str> = md.split(['\n', '\r']).collect();
    lines.windows(2).any(|w| {
        if !w[0].contains("[!") {
            return false;
        }
        let after = w[1].trim_start_matches(['>', ' ']);
        let lead = &w[1][..w[1].len() - after.len()];
        after.trim_start_matches('\t').starts_with('<')
            || after.starts_with('\t')
            || lead.matches(' ').count() >= 4
    })
}

/// A line such as `> :::`, `- :::/note`, `1. ::::` or `    :::`: a `>` or
/// list marker, or 4+ columns of indentation, before a directive close.
fn prefixed_directive_close(line: &str) -> bool {
    let mut rest = line;
    let indent: usize = line
        .bytes()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .map(|b| if b == b'\t' { 4 } else { 1 })
        .sum();
    let mut marker = indent >= 4;
    loop {
        let r = rest.trim_start_matches([' ', '\t']);
        let digits = r.bytes().take_while(u8::is_ascii_digit).count();
        if let Some(x) = r.strip_prefix('>') {
            rest = x;
        } else if let Some(x) = r.strip_prefix(['-', '+', '*']) {
            rest = x;
        } else if digits > 0 && r[digits..].starts_with(['.', ')']) {
            rest = &r[digits + 1..];
        } else {
            rest = r;
            break;
        }
        marker = true;
    }
    let after = rest.trim_start_matches(':');
    marker && rest.len() - after.len() >= 3 && (after.trim().is_empty() || after.starts_with('/'))
}
