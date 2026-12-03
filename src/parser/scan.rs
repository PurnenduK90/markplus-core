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

//! Shared scanners for the native parser: escapes, entities, link labels,
//! link reference definitions, and HTML block start conditions.

use super::entities;

/// ASCII punctuation as defined by CommonMark (escapable with `\`).
pub(crate) fn is_ascii_punct(b: u8) -> bool {
    b.is_ascii_punctuation()
}

/// Decodes one character reference starting at `s[0] == '&'`.
/// Returns the expansion and the number of bytes consumed.
pub(crate) fn decode_entity(s: &str) -> Option<(String, usize)> {
    let b = s.as_bytes();
    if b.first() != Some(&b'&') {
        return None;
    }
    if b.get(1) == Some(&b'#') {
        let (hex, digits_start) = match b.get(2) {
            Some(b'x' | b'X') => (true, 3),
            _ => (false, 2),
        };
        let max = if hex { 6 } else { 7 };
        let mut i = digits_start;
        while i < b.len()
            && i - digits_start < max
            && (if hex {
                b[i].is_ascii_hexdigit()
            } else {
                b[i].is_ascii_digit()
            })
        {
            i += 1;
        }
        if i == digits_start || b.get(i) != Some(&b';') {
            return None;
        }
        let n = u32::from_str_radix(&s[digits_start..i], if hex { 16 } else { 10 }).ok()?;
        let c = match n {
            0 => '\u{FFFD}',
            n => char::from_u32(n).unwrap_or('\u{FFFD}'),
        };
        return Some((c.to_string(), i + 1));
    }
    let mut i = 1;
    while i < b.len() && i <= 32 && b[i].is_ascii_alphanumeric() {
        i += 1;
    }
    if i == 1 || b.get(i) != Some(&b';') {
        return None;
    }
    entities::lookup(&s[1..i]).map(|e| (e.to_string(), i + 1))
}

/// Resolves backslash escapes of ASCII punctuation and character references.
pub(crate) fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    let mut lit = 0;
    while i < b.len() {
        match b[i] {
            b'\\' if b.get(i + 1).is_some_and(|&c| is_ascii_punct(c)) => {
                out.push_str(&s[lit..i]);
                out.push(b[i + 1] as char);
                i += 2;
                lit = i;
            }
            b'&' => {
                if let Some((text, len)) = decode_entity(&s[i..]) {
                    out.push_str(&s[lit..i]);
                    out.push_str(&text);
                    i += len;
                    lit = i;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out.push_str(&s[lit..]);
    out
}

/// Normalizes a link label for matching: Unicode case fold (approximated as
/// lower-then-upper, which maps `ẞ` and `ß` to `SS`), whitespace collapsed.
pub(crate) fn normalize_label(label: &str) -> String {
    let collapsed: Vec<&str> = label.split_whitespace().collect();
    collapsed.join(" ").to_lowercase().to_uppercase()
}

/// Scans a link label `[...]` at the start of `s`; returns the inner text and
/// the byte length including both brackets.
pub(crate) fn scan_link_label(s: &str) -> Option<(&str, usize)> {
    let b = s.as_bytes();
    if b.first() != Some(&b'[') {
        return None;
    }
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'\\' if b.get(i + 1).is_some_and(|&c| is_ascii_punct(c)) => i += 2,
            b'[' => return None,
            b']' => {
                let inner = &s[1..i];
                if i - 1 > 999 || inner.trim().is_empty() {
                    return None;
                }
                return Some((inner, i + 1));
            }
            _ => i += 1,
        }
    }
    None
}

/// Scans a link destination at the start of `s`. Returns the raw destination
/// (without `<>`) and its byte length.
/// Scans a footnote definition marker `[^label]:` at the start of `s`.
/// Returns the label (trimmed, whitespace runs collapsed to one space) and the
/// length of the marker. As in pulldown-cmark's GFM footnotes, the label
/// cannot contain `[` or a line break, and the length limit counts only
/// whitespace, escapes and non-ASCII bytes.
pub(crate) fn scan_footnote_marker(s: &str) -> Option<(String, usize)> {
    let b = s.as_bytes();
    if !s.starts_with("[^") {
        return None;
    }
    let mut i = 2;
    let mut counted = 0;
    let mut label = String::new();
    let mut only_space = true;
    loop {
        if counted >= 1000 {
            return None;
        }
        match *b.get(i)? {
            b'[' | b'\n' | b'\r' => return None,
            b']' => break,
            b'\\' if b.get(i + 1).is_some_and(|&c| is_ascii_punct(c)) => {
                label.push_str(&s[i..i + 2]);
                i += 2;
                counted += 2;
                only_space = false;
            }
            b' ' | b'\t' | b'\x0c' | b'\x0b' => {
                let start = i;
                while matches!(b.get(i), Some(b' ' | b'\t' | b'\x0c' | b'\x0b')) {
                    i += 1;
                }
                if matches!(b.get(i), Some(b'\n' | b'\r')) {
                    return None;
                }
                label.push(' ');
                counted += if i - start > 1 || b[start] != b' ' {
                    i - start
                } else {
                    1
                };
            }
            c => {
                let len = s[i..].chars().next().map_or(1, char::len_utf8);
                label.push_str(&s[i..i + len]);
                counted += if c >= 0x80 { len } else { 0 };
                i += len;
                only_space = false;
            }
        }
    }
    if only_space || b.get(i + 1) != Some(&b':') {
        return None;
    }
    Some((label.trim_matches(' ').to_string(), i + 2))
}

pub(crate) fn scan_link_destination(s: &str) -> Option<(&str, usize)> {
    let b = s.as_bytes();
    if b.first() == Some(&b'<') {
        let mut i = 1;
        while i < b.len() {
            match b[i] {
                b'\\' if b.get(i + 1).is_some_and(|&c| is_ascii_punct(c)) => i += 2,
                b'\n' | b'\r' | b'<' => return None,
                b'>' => return Some((&s[1..i], i + 1)),
                _ => i += 1,
            }
        }
        return None;
    }
    let mut depth = 0usize;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' if b.get(i + 1).is_some_and(|&c| is_ascii_punct(c)) => i += 2,
            b'(' => {
                depth += 1;
                if depth > 32 {
                    return None;
                }
                i += 1;
            }
            b')' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                i += 1;
            }
            c if c <= b' ' || c == 0x7f => break,
            _ => i += 1,
        }
    }
    if i == 0 || depth != 0 {
        return None;
    }
    Some((&s[..i], i))
}

/// Scans a link title (`"..."`, `'...'` or `(...)`) at the start of `s`;
/// returns the raw inner text and the byte length. A blank line ends it.
pub(crate) fn scan_link_title(s: &str) -> Option<(&str, usize)> {
    let b = s.as_bytes();
    let close = match b.first()? {
        b'"' => b'"',
        b'\'' => b'\'',
        b'(' => b')',
        _ => return None,
    };
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'\\' if b.get(i + 1).is_some_and(|&c| is_ascii_punct(c)) => i += 2,
            c if c == close => return Some((&s[1..i], i + 1)),
            b'(' if close == b')' => return None,
            b'\n' => {
                // A blank line (only spaces/tabs) cannot be inside a title.
                let mut j = i + 1;
                while j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
                    j += 1;
                }
                if j >= b.len() || b[j] == b'\n' {
                    return None;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Skips spaces/tabs and at most one line ending. Returns the new position
/// and whether anything was skipped.
fn skip_spnl(b: &[u8], mut i: usize) -> (usize, bool) {
    let start = i;
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    if i < b.len() && b[i] == b'\n' {
        i += 1;
        while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
            i += 1;
        }
    }
    (i, i > start)
}

/// Skips spaces/tabs; returns the position after the line ending if the rest
/// of the line is blank.
fn rest_of_line_blank(b: &[u8], mut i: usize) -> Option<usize> {
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
        i += 1;
    }
    match b.get(i) {
        None => Some(i),
        Some(b'\n') => Some(i + 1),
        _ => None,
    }
}

/// A parsed link reference definition.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RefDef {
    /// Normalized label ([`normalize_label`]).
    pub label: String,
    /// Destination with escapes and entities resolved.
    pub dest: String,
    /// Title with escapes and entities resolved (empty if none).
    pub title: String,
}

/// Parses one link reference definition at the start of `s` (paragraph content,
/// lines joined with `\n`). Returns the definition and the bytes consumed,
/// including the final line ending.
pub(crate) fn parse_ref_def(s: &str) -> Option<(RefDef, usize)> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && i < 3 && b[i] == b' ' {
        i += 1;
    }
    let (label, len) = scan_link_label(&s[i..])?;
    i += len;
    if b.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    let (after_ws, _) = skip_spnl(b, i);
    i = after_ws;
    let (dest_raw, dlen) = scan_link_destination(&s[i..])?;
    // `<>` is an empty but valid destination; a bare empty one is not.
    i += dlen;
    let before_title = i;
    let (after_ws, had_ws) = skip_spnl(b, i);
    let mut title = String::new();
    let mut end = None;
    if had_ws
        && let Some((raw_title, tlen)) = scan_link_title(&s[after_ws..])
        && let Some(e) = rest_of_line_blank(b, after_ws + tlen)
    {
        title = unescape(raw_title);
        end = Some(e);
    }
    let end = match end {
        Some(e) => e,
        None => rest_of_line_blank(b, before_title)?,
    };
    Some((
        RefDef {
            label: normalize_label(label),
            dest: unescape(dest_raw),
            title,
        },
        end,
    ))
}

// ---------------------------------------------------------------------------
// HTML block start conditions (CommonMark 4.6)
// ---------------------------------------------------------------------------

const TYPE1_TAGS: [&str; 4] = ["pre", "script", "style", "textarea"];

const TYPE6_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "base",
    "basefont",
    "blockquote",
    "body",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "iframe",
    "legend",
    "li",
    "link",
    "main",
    "menu",
    "menuitem",
    "nav",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "p",
    "param",
    "search",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
];

fn tag_name_len(b: &[u8]) -> usize {
    if !b.first().is_some_and(u8::is_ascii_alphabetic) {
        return 0;
    }
    1 + b[1..]
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || **c == b'-')
        .count()
}

/// Returns the HTML block type (1–7) that `line` (from its first non-space
/// character) starts, if any. Type 7 cannot interrupt a paragraph.
pub(crate) fn html_block_start(line: &str, can_interrupt_paragraph_only: bool) -> Option<u8> {
    let b = line.as_bytes();
    if b.first() != Some(&b'<') {
        return None;
    }
    let rest = &line[1..];
    let lower_starts = |pat: &str| {
        rest.len() >= pat.len() && rest.as_bytes()[..pat.len()].eq_ignore_ascii_case(pat.as_bytes())
    };
    for tag in TYPE1_TAGS {
        if lower_starts(tag) {
            match rest.as_bytes().get(tag.len()) {
                None | Some(b' ' | b'\t' | b'>' | b'\n' | b'\r') => return Some(1),
                _ => {}
            }
        }
    }
    if rest.starts_with("!--") {
        return Some(2);
    }
    if rest.starts_with('?') {
        return Some(3);
    }
    if rest.starts_with("![CDATA[") {
        return Some(5);
    }
    if rest.starts_with('!') && rest.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic) {
        return Some(4);
    }
    let (closing, name_start) = match rest.strip_prefix('/') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let nlen = tag_name_len(name_start.as_bytes());
    if nlen > 0 {
        let name = &name_start[..nlen];
        let after = &name_start.as_bytes()[nlen..];
        if TYPE6_TAGS.iter().any(|t| t.eq_ignore_ascii_case(name)) {
            match after.first() {
                None | Some(b' ' | b'\t' | b'>' | b'\n' | b'\r') => return Some(6),
                Some(b'/') if after.get(1) == Some(&b'>') => return Some(6),
                _ => {}
            }
        }
        if !can_interrupt_paragraph_only
            && !TYPE1_TAGS.iter().any(|t| t.eq_ignore_ascii_case(name))
            && complete_tag_then_blank(line, closing)
        {
            return Some(7);
        }
    }
    None
}

/// Type 7: the line is one complete open or closing tag followed only by
/// whitespace.
fn complete_tag_then_blank(line: &str, closing: bool) -> bool {
    let b = line.as_bytes();
    let mut i = if closing { 2 } else { 1 };
    let n = tag_name_len(&b[i..]);
    if n == 0 {
        return false;
    }
    i += n;
    if closing {
        while i < b.len() && is_html_ws(b[i]) {
            i += 1;
        }
        if b.get(i) != Some(&b'>') {
            return false;
        }
        i += 1;
    } else {
        loop {
            let ws_start = i;
            while i < b.len() && is_html_ws(b[i]) {
                i += 1;
            }
            match b.get(i) {
                Some(b'>') => {
                    i += 1;
                    break;
                }
                Some(b'/') if b.get(i + 1) == Some(&b'>') => {
                    i += 2;
                    break;
                }
                Some(c)
                    if i > ws_start && (c.is_ascii_alphabetic() || *c == b'_' || *c == b':') =>
                {
                    match scan_attribute(b, i) {
                        Some(next) => i = next,
                        None => return false,
                    }
                }
                _ => return false,
            }
        }
    }
    b[i..].iter().all(|c| is_html_ws(*c))
}

fn is_html_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

fn scan_attribute(b: &[u8], mut i: usize) -> Option<usize> {
    i += 1;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'.' | b':' | b'-'))
    {
        i += 1;
    }
    let mut j = i;
    while j < b.len() && is_html_ws(b[j]) {
        j += 1;
    }
    if b.get(j) != Some(&b'=') {
        return Some(i);
    }
    j += 1;
    while j < b.len() && is_html_ws(b[j]) {
        j += 1;
    }
    match b.get(j)? {
        q @ (b'"' | b'\'') => {
            let close = b[j + 1..].iter().position(|c| c == q)?;
            Some(j + 1 + close + 1)
        }
        _ => {
            let start = j;
            while j < b.len()
                && !is_html_ws(b[j])
                && !matches!(b[j], b'"' | b'\'' | b'=' | b'<' | b'>' | b'`')
            {
                j += 1;
            }
            (j > start).then_some(j)
        }
    }
}

/// Whether `line` satisfies the end condition of HTML block `kind` (1–5).
pub(crate) fn html_block_ends(kind: u8, line: &str) -> bool {
    match kind {
        1 => {
            let lower = line.to_ascii_lowercase();
            TYPE1_TAGS
                .iter()
                .any(|t| lower.contains(&format!("</{t}>")))
        }
        2 => line.contains("-->"),
        3 => line.contains("?>"),
        4 => line.contains('>'),
        5 => line.contains("]]>"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entities_and_escapes() {
        assert_eq!(
            unescape(r"a\*b &amp; &copy; &#35; &#x22; &#0; \q"),
            "a*b & © # \" \u{FFFD} \\q"
        );
        assert_eq!(
            unescape("&nosuch; &#xFFFFFFFF; &"),
            "&nosuch; &#xFFFFFFFF; &"
        );
        assert_eq!(decode_entity("&#1234567;"), Some(("\u{FFFD}".into(), 10)));
    }

    #[test]
    fn label_normalization_folds_case_and_whitespace() {
        assert_eq!(normalize_label("  Foo \n  BAR "), "FOO BAR");
        assert_eq!(normalize_label("ẞ"), normalize_label("SS"));
        assert_eq!(scan_link_label("[a\\]b]: x"), Some(("a\\]b", 6)));
        assert_eq!(scan_link_label("[a[b]"), None);
        assert_eq!(scan_link_label("[  ]"), None);
    }

    #[test]
    fn reference_definitions() {
        let (d, n) = parse_ref_def("[Foo]: /url \"title\"\nrest").unwrap();
        assert_eq!(
            (d.label.as_str(), d.dest.as_str(), d.title.as_str(), n),
            ("FOO", "/url", "title", 20)
        );
        let (d, _) = parse_ref_def("[foo]:\n   <my url>\n   'multi\n   line'\n").unwrap();
        assert_eq!(
            (d.dest.as_str(), d.title.as_str()),
            ("my url", "multi\n   line")
        );
        // Title invalid -> definition ends after the destination line.
        let (d, n) = parse_ref_def("[foo]: /url\n\"title\" ok\n").unwrap();
        assert_eq!((d.title.as_str(), n), ("", 12));
        assert!(parse_ref_def("[foo]: /url \"title\" ok\n").is_none());
        assert!(parse_ref_def("[foo]:\n").is_none());
        assert!(parse_ref_def("[foo]: <bar>(baz)\n").is_none());
        let (d, _) = parse_ref_def("[foo]: <>\n").unwrap();
        assert_eq!(d.dest, "");
    }

    #[test]
    fn html_block_starts() {
        assert_eq!(html_block_start("<pre>", false), Some(1));
        assert_eq!(html_block_start("<!-- x", false), Some(2));
        assert_eq!(html_block_start("<?php", false), Some(3));
        assert_eq!(html_block_start("<!DOCTYPE html>", false), Some(4));
        assert_eq!(html_block_start("<![CDATA[", false), Some(5));
        assert_eq!(html_block_start("<div class=x>", false), Some(6));
        assert_eq!(html_block_start("</DIV>", false), Some(6));
        assert_eq!(html_block_start("<my-el a=\"1\" b>", false), Some(7));
        assert_eq!(html_block_start("<my-el a=\"1\" b>", true), None);
        assert_eq!(html_block_start("</pre>", false), None);
        assert_eq!(html_block_start("<a href=x> text", false), None);
        assert!(html_block_ends(1, "x </SCRIPT> y"));
        assert!(!html_block_ends(6, "anything"));
    }
}
