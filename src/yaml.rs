//    Copyright [2026] [Purnendu Kumar]
//
//    Licensed under the Apache License, Version 2.0 (the "License");
//    you may not use this file except in compliance with the License.
//    You may obtain a copy of the License at
//
//        http://www.apache.org/licenses/LICENSE-2.0
//
//    Unless required by applicable law or agreed to in writing, software
//    distributed under the License is distributed on an "AS IS" BASIS,
//    WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
//    See the License for the specific language governing permissions and
//    limitations under the License.

//! Minimal pure-Rust YAML subset parser for frontmatter.
//!
//! Replaces `serde_yml` to eliminate heavy dependencies and unify native/WASM behaviour.
//! Supports scalars (strings, quoted strings with escapes, ints, floats, bools, nulls, dates),
//! `#` comments, block maps and lists (including a list at its key's own indent), flow lists
//! (including nested and empty `[]`), the empty flow map `{}`, and block scalars (`|` literal,
//! `>` folded, with `-`/`+` chomping and an optional indentation digit), with bounded nesting
//! depth (`MAX_YAML_DEPTH`) for WASM stack safety.

use crate::CompileError;
use crate::depth::MAX_NESTING_DEPTH;
use serde_json::{Map, Value};

/// Maximum nesting depth permitted inside YAML frontmatter blocks or flow arrays.
const MAX_YAML_DEPTH: usize = MAX_NESTING_DEPTH;

/// Parse raw YAML frontmatter text into a JSON `Value`.
/// Returns `Ok(None)` for empty/missing/comment-only input.
pub(crate) fn parse_yaml_frontmatter(raw: Option<&str>) -> Result<Option<Value>, CompileError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    // Every line is kept: a block scalar's content may hold blank lines and
    // lines starting with `#`. Elsewhere such lines are skipped.
    let lines: Vec<&str> = raw.lines().collect();
    if next_significant(&lines, 0).is_none() {
        return Ok(None);
    }

    let mut idx = 0;
    match parse_block(&lines, &mut idx, 0, 0, false) {
        Ok(Value::Object(map)) if map.is_empty() => Ok(None),
        Ok(Value::Object(map)) => Ok(Some(Value::Object(map))),
        // At indent 0 a block only ends with the text, so it is a list.
        Ok(_) => Err(YamlError {
            line: next_significant(&lines, 0).unwrap_or(0),
            reason: "expected `key: value`, not a list",
        }),
        Err(e) => Err(e),
    }
    .map_err(|e| {
        // From an index to a line number, and past the opening `---`.
        CompileError::InvalidFrontmatter(format!("line {}: {}", e.line + 2, e.reason))
    })
}

/// Why the YAML is invalid, and the index of the line.
#[derive(Debug)]
struct YamlError {
    line: usize,
    reason: &'static str,
}

const TOO_DEEP: &str = "nested too deeply";
const TAB_INDENT: &str = "indented with a tab; use spaces";
const MIXED: &str = "list items (`- …`) and `key: value` lines are mixed";
const QUOTE: &str = "a value that starts with a quote must end with the same quote";
const ESCAPED_QUOTE: &str = "the closing quote is escaped with `\\`";
const LIST: &str = "brackets or quotes in the `[…]` list do not match";

/// Index of the first line at or after `from` that is neither blank nor a
/// whole-line `#` comment.
fn next_significant(lines: &[&str], from: usize) -> Option<usize> {
    (from..lines.len()).find(|&i| {
        let t = lines[i].trim();
        !t.is_empty() && !t.starts_with('#')
    })
}

fn is_list_item(trimmed: &str) -> bool {
    trimmed == "-" || trimmed.starts_with("- ")
}

/// Parses the block of lines at `current_indent`. With `items_only`, the
/// block is a list written at its key's own indent (`tags:` then `- a`), and
/// it ends at the first line that is not a list item.
fn parse_block(
    lines: &[&str],
    idx: &mut usize,
    current_indent: usize,
    depth: usize,
    items_only: bool,
) -> Result<Value, YamlError> {
    let fail = |line, reason| Err(YamlError { line, reason });
    if depth > MAX_YAML_DEPTH {
        return fail(next_significant(lines, *idx).unwrap_or(0), TOO_DEEP);
    }

    let mut map = Map::new();
    let mut list = Vec::new();
    let mut is_list: Option<bool> = None;

    while let Some(i) = next_significant(lines, *idx) {
        let line = lines[i];
        if line.starts_with('\t') {
            return fail(i, TAB_INDENT);
        }
        let indent = get_indent(line);
        if indent < current_indent {
            *idx = i;
            break;
        }
        if indent > current_indent {
            return fail(i, "unexpected indentation");
        }
        let trimmed = line[indent..].trim_end();
        if items_only && !is_list_item(trimmed) {
            *idx = i;
            break;
        }
        *idx = i + 1;

        if is_list_item(trimmed) {
            if is_list == Some(false) {
                return fail(i, MIXED);
            }
            is_list = Some(true);
            let val = trimmed.strip_prefix('-').unwrap_or("").trim();
            list.push(parse_value(lines, idx, val, current_indent, depth, false)?);
        } else if let Some((raw_key, val)) = split_key_val(trimmed) {
            if is_list == Some(true) {
                return fail(i, MIXED);
            }
            is_list = Some(false);
            let key = parse_key(raw_key).map_err(|reason| YamlError { line: i, reason })?;
            let same_indent_list = !items_only;
            let v = parse_value(lines, idx, val, current_indent, depth, same_indent_list)?;
            map.insert(key, v);
        } else {
            return fail(i, "expected `key: value`");
        }
    }

    Ok(match is_list {
        Some(true) => Value::Array(list),
        _ => Value::Object(map),
    })
}

/// The value after `key:` or `-` on a line at `indent`: a block scalar, an
/// inline scalar, or (when `val` is empty) a nested block on the following
/// lines, a list at the same indent (if `same_indent_list`), or null.
fn parse_value(
    lines: &[&str],
    idx: &mut usize,
    val: &str,
    indent: usize,
    depth: usize,
    same_indent_list: bool,
) -> Result<Value, YamlError> {
    if let Some(header) = BlockScalarHeader::parse(val) {
        return Ok(Value::String(parse_block_scalar(
            lines, idx, indent, header,
        )));
    }
    if !val.is_empty() {
        // `idx` is already past the line that holds the value.
        let line = *idx - 1;
        return parse_scalar(val, depth + 1).map_err(|reason| YamlError { line, reason });
    }
    let Some(next_i) = next_significant(lines, *idx) else {
        return Ok(Value::Null);
    };
    let next = lines[next_i];
    if next.starts_with('\t') {
        return Err(YamlError {
            line: next_i,
            reason: TAB_INDENT,
        });
    }
    let next_ind = get_indent(next);
    if next_ind > indent {
        parse_block(lines, idx, next_ind, depth + 1, false)
    } else if next_ind == indent && same_indent_list && is_list_item(next[next_ind..].trim_end()) {
        parse_block(lines, idx, indent, depth + 1, true)
    } else {
        Ok(Value::Null)
    }
}

/// How a block scalar treats its final line break and trailing empty lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chomp {
    /// `-`: no final line break.
    Strip,
    /// Default: one final line break.
    Clip,
    /// `+`: the final line break and every trailing empty line.
    Keep,
}

/// A block scalar header: `|` or `>`, then at most one chomping indicator
/// and one indentation digit (1–9) in either order, then an optional comment.
#[derive(Debug, Clone, Copy)]
struct BlockScalarHeader {
    folded: bool,
    chomp: Chomp,
    indent: Option<usize>,
}

impl BlockScalarHeader {
    fn parse(val: &str) -> Option<Self> {
        let head = match val.find(" #") {
            Some(p) => val[..p].trim_end(),
            None => val,
        };
        let mut chars = head.chars();
        let folded = match chars.next()? {
            '|' => false,
            '>' => true,
            _ => return None,
        };
        let mut chomp = None;
        let mut indent = None;
        for c in chars {
            match c {
                '-' | '+' if chomp.is_none() => {
                    chomp = Some(if c == '-' { Chomp::Strip } else { Chomp::Keep });
                }
                '1'..='9' if indent.is_none() => indent = c.to_digit(10).map(|d| d as usize),
                _ => return None,
            }
        }
        Some(Self {
            folded,
            chomp: chomp.unwrap_or(Chomp::Clip),
            indent,
        })
    }
}

/// Reads a block scalar's content lines, which follow the header on a line
/// at `parent_indent` and are indented further. The content indent is the
/// header's digit (relative to `parent_indent`) or that of the first
/// non-empty line. Lines made only of spaces count as empty.
fn parse_block_scalar(
    lines: &[&str],
    idx: &mut usize,
    parent_indent: usize,
    header: BlockScalarHeader,
) -> String {
    let mut content_indent = header.indent.map(|d| parent_indent + d);
    let mut texts: Vec<&str> = Vec::new();
    let mut i = *idx;
    while let Some(&line) = lines.get(i) {
        if line.trim_start_matches(' ').is_empty() {
            texts.push("");
            i += 1;
            continue;
        }
        let ind = get_indent(line);
        let ci = *content_indent.get_or_insert(ind);
        if ind <= parent_indent || ind < ci {
            break;
        }
        texts.push(&line[ci..]);
        i += 1;
    }
    *idx = i;

    let body_len = texts
        .iter()
        .rposition(|l| !l.is_empty())
        .map_or(0, |p| p + 1);
    let trailing = texts.len() - body_len;
    let body = &texts[..body_len];
    let mut out = if header.folded {
        fold_lines(body)
    } else {
        body.join("\n")
    };
    if !body.is_empty() && header.chomp != Chomp::Strip {
        out.push('\n');
    }
    if header.chomp == Chomp::Keep {
        out.push_str(&"\n".repeat(trailing));
    }
    out
}

/// Joins folded (`>`) content lines: a line break between two non-empty,
/// not more-indented lines becomes a space; empty lines and more-indented
/// lines keep their line breaks.
fn fold_lines(body: &[&str]) -> String {
    let more_indented = |l: &str| l.starts_with([' ', '\t']);
    let mut out = String::new();
    for (i, &line) in body.iter().enumerate() {
        if i == 0 {
            out.push_str(line);
            continue;
        }
        let prev = body[i - 1];
        if line.is_empty() {
            // The break before the first empty line folds away when it sits
            // between ordinary text lines; each empty line then gives one `\n`.
            let next_text = body[i + 1..].iter().find(|l| !l.is_empty());
            let folds = !prev.is_empty()
                && !more_indented(prev)
                && next_text.is_some_and(|n| !more_indented(n));
            if !folds {
                out.push('\n');
            }
        } else if prev.is_empty() || more_indented(prev) || more_indented(line) {
            out.push('\n');
            out.push_str(line);
        } else {
            out.push(' ');
            out.push_str(line);
        }
    }
    out
}

fn get_indent(s: &str) -> usize {
    s.bytes().take_while(|&b| b == b' ').count()
}

fn parse_key(raw_key: &str) -> Result<String, &'static str> {
    if raw_key.is_empty() {
        return Err("no key before the `:`");
    }
    if raw_key.len() >= 2 && raw_key.starts_with('"') && raw_key.ends_with('"') {
        unescape_double_quoted(&raw_key[1..raw_key.len() - 1])
    } else if raw_key.len() >= 2 && raw_key.starts_with('\'') && raw_key.ends_with('\'') {
        Ok(raw_key[1..raw_key.len() - 1].replace("''", "'"))
    } else {
        Ok(raw_key.to_string())
    }
}

fn split_key_val(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if q == b'"' && b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b':' if i + 1 == bytes.len() || bytes[i + 1] == b' ' => {
                    return Some((s[..i].trim(), s[i + 1..].trim()));
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn parse_scalar(s: &str, depth: usize) -> Result<Value, &'static str> {
    if depth > MAX_YAML_DEPTH {
        return Err(TOO_DEEP);
    }
    if s == "true" {
        Ok(Value::Bool(true))
    } else if s == "false" {
        Ok(Value::Bool(false))
    } else if s == "null" || s == "~" {
        Ok(Value::Null)
    } else if s == "{}" {
        Ok(Value::Object(Map::new()))
    } else if s.starts_with('"') {
        if s.len() < 2 || !s.ends_with('"') {
            return Err(QUOTE);
        }
        unescape_double_quoted(&s[1..s.len() - 1]).map(Value::String)
    } else if s.starts_with('\'') {
        if s.len() < 2 || !s.ends_with('\'') {
            return Err(QUOTE);
        }
        Ok(Value::String(s[1..s.len() - 1].replace("''", "'")))
    } else if s.starts_with('[') && s.ends_with(']') && s.len() >= 2 {
        let inner = s[1..s.len() - 1].trim();
        if inner.is_empty() {
            return Ok(Value::Array(Vec::new()));
        }
        let parts = split_flow_items(inner).ok_or(LIST)?;
        let mut items = Vec::with_capacity(parts.len());
        for part in parts {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return Err("empty item in the `[…]` list");
            }
            items.push(parse_scalar(trimmed, depth + 1)?);
        }
        Ok(Value::Array(items))
    } else if let Ok(i) = s.parse::<i64>() {
        Ok(Value::Number(i.into()))
    } else if let Ok(f) = s.parse::<f64>() {
        if let Some(n) = serde_json::Number::from_f64(f) {
            Ok(Value::Number(n))
        } else {
            Ok(Value::String(s.to_string()))
        }
    } else {
        Ok(Value::String(s.to_string()))
    }
}

fn unescape_double_quoted(inner: &str) -> Result<String, &'static str> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next().ok_or(ESCAPED_QUOTE)? {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '/' => out.push('/'),
                '0' => out.push('\0'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn split_flow_items(inner: &str) -> Option<Vec<&str>> {
    let bytes = inner.as_bytes();
    let mut items = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut bracket_depth: usize = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if q == b'"' && b == b'\\' {
                i += 2;
                continue;
            }
            if q == b'\'' && b == b'\'' && bytes.get(i + 1) == Some(&b'\'') {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'[' => bracket_depth += 1,
                b']' => {
                    bracket_depth = bracket_depth.checked_sub(1)?;
                }
                b',' if bracket_depth == 0 => {
                    items.push(&inner[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }

    if quote.is_some() || bracket_depth != 0 {
        return None;
    }
    items.push(&inner[start..]);
    Some(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn single_quote_and_unclosed_quotes_do_not_panic() {
        assert!(parse_yaml_frontmatter(Some("title: \"")).is_err());
        assert!(parse_yaml_frontmatter(Some("title: '")).is_err());
        assert!(parse_yaml_frontmatter(Some("tags: [\"]")).is_err());
        assert!(parse_yaml_frontmatter(Some("title: \"unterminated\\\"")).is_err());
    }

    #[test]
    fn deep_flow_and_block_nesting_are_capped_without_stack_overflow() {
        let deep_flow = format!("k: {}{}", "[".repeat(200), "]".repeat(200));
        assert!(parse_yaml_frontmatter(Some(&deep_flow)).is_err());

        let mut deep_blocks = String::new();
        for d in 0..80 {
            deep_blocks.push_str(&format!("{}k{d}:\n", "  ".repeat(d)));
        }
        deep_blocks.push_str(&format!("{}leaf: 1\n", "  ".repeat(80)));
        assert!(parse_yaml_frontmatter(Some(&deep_blocks)).is_err());
    }

    #[test]
    fn empty_flow_arrays_quoted_commas_comments_and_escapes_parse() {
        let raw = r#"
# Leading comment
empty_arr: []
quoted_items: ["a, b", 'it''s', 42]
escaped: "line1\n\"quoted\"\t\\slash"
"key: with colon": ~
bare_item_list:
  -
  - val
"#;
        let parsed = parse_yaml_frontmatter(Some(raw)).expect("valid yaml");
        assert_eq!(
            parsed,
            Some(json!({
                "empty_arr": [],
                "quoted_items": ["a, b", "it's", 42],
                "escaped": "line1\n\"quoted\"\t\\slash",
                "key: with colon": null,
                "bare_item_list": [null, "val"]
            }))
        );
    }

    #[test]
    fn invalid_nested_indentation_or_mixed_list_map_errors() {
        assert!(parse_yaml_frontmatter(Some("a: 1\n  b: 2\n")).is_err());
        assert!(parse_yaml_frontmatter(Some("nested:\n  - a\n  key: b\n")).is_err());
        assert!(parse_yaml_frontmatter(Some("\ttab_indented: 1\n")).is_err());
        assert_eq!(
            parse_yaml_frontmatter(Some("# comment only\n\n")).unwrap(),
            None
        );
    }

    #[test]
    fn list_at_its_key_indent_and_empty_flow_map_parse() {
        // `tags:` followed by `- a` at the same indent (the Obsidian / Jekyll style).
        let raw = "tags:\n- a\n- b\ntitle: T\nnested:\n  items:\n  - x\n  -\n    k: v\n  after: 1\nempty: {}\n";
        assert_eq!(
            parse_yaml_frontmatter(Some(raw)).unwrap(),
            Some(json!({
                "tags": ["a", "b"],
                "title": "T",
                "nested": { "items": ["x", { "k": "v" }], "after": 1 },
                "empty": {}
            }))
        );
        // A same-indent list still cannot be mixed into a list of its own.
        assert!(parse_yaml_frontmatter(Some("a:\n- 1\n  b: 2\n")).is_err());
    }

    #[test]
    fn errors_name_the_line_in_the_file_and_the_reason() {
        for (raw, line, reason) in [
            ("a: 1\n\n# note\n  b: 2\n", 5, "unexpected indentation"),
            ("a:\n\tb: 1\n", 3, "tab"),
            ("\tb: 1\n", 2, "tab"),
            ("a: 1\n- b\n", 3, "mixed"),
            ("n:\n  - a\n  key: b\n", 4, "mixed"),
            ("a: 1\r\njust text\r\n", 3, "expected `key: value`"),
            ("a: 1\n: x\n", 3, "no key"),
            ("a: 1\nb: \"open\n", 3, "quote"),
            ("a: 'open\n", 2, "quote"),
            ("a: \"open\\\"\n", 2, "escaped"),
            ("t:\n  - ok\n  - [a, , b]\n", 4, "empty item"),
            ("a: [x, [y]\n", 2, "do not match"),
            ("\n- a\n- b\n", 3, "not a list"),
        ] {
            let CompileError::InvalidFrontmatter(message) =
                parse_yaml_frontmatter(Some(raw)).expect_err(raw);
            assert!(
                message.starts_with(&format!("line {line}: ")) && message.contains(reason),
                "{raw:?}: {message}"
            );
        }
    }

    fn meta(raw: &str) -> Value {
        parse_yaml_frontmatter(Some(raw))
            .unwrap_or_else(|e| panic!("{raw:?}: {e}"))
            .expect("non-empty frontmatter")
    }

    #[test]
    fn literal_block_scalars_keep_lines_and_chomp() {
        let raw = "a: |\n  line 1\n    indented\n\n  # not a comment\nb: |-\n  strip\n\n\nc: |+\n  keep\n\n\nd: x\n";
        assert_eq!(
            meta(raw),
            json!({
                "a": "line 1\n  indented\n\n# not a comment\n",
                "b": "strip",
                "c": "keep\n\n\n",
                "d": "x"
            })
        );
        // Explicit indentation digit, header comment, and leading empty lines.
        assert_eq!(
            meta("a: |2 # note\n\n    two more\n  base\nb: 1\n"),
            json!({ "a": "\n  two more\nbase\n", "b": 1 })
        );
        // Empty content, and a scalar ending the frontmatter.
        assert_eq!(meta("a: |\nb: >-\n"), json!({ "a": "", "b": "" }));
    }

    #[test]
    fn folded_block_scalars_join_lines() {
        let raw = "f: >\n  one\n  two\n\n  three\n\n\n  four\n    code\n  five\nnext: 1\n";
        assert_eq!(
            meta(raw),
            json!({ "f": "one two\nthree\n\nfour\n  code\nfive\n", "next": 1 })
        );
        assert_eq!(meta("f: >-\n  a\n  b\n"), json!({ "f": "a b" }));
    }

    #[test]
    fn block_scalars_in_lists_and_nested_maps() {
        let raw = "items:\n  - |\n    first\n    second\n  - plain\nnested:\n  desc: >\n    wrapped\n    text\n  k: v\ntags:\n- |\n  same-indent list item\n";
        assert_eq!(
            meta(raw),
            json!({
                "items": ["first\nsecond\n", "plain"],
                "nested": { "desc": "wrapped text\n", "k": "v" },
                "tags": ["same-indent list item\n"]
            })
        );
        // Not a block scalar header: a plain string.
        assert_eq!(meta("a: |x\n"), json!({ "a": "|x" }));
        // Content must be indented past the key.
        assert!(parse_yaml_frontmatter(Some("a: |\nb\n")).is_err());
    }
}
