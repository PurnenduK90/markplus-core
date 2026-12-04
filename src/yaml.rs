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
//! `#` comments, block lists, flow lists (including nested and empty `[]`), and nested objects,
//! with bounded nesting depth (`MAX_YAML_DEPTH`) for WASM stack safety.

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
    let non_empty: Vec<&str> = raw
        .lines()
        .filter(|line| {
            let t = line.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .collect();
    if non_empty.is_empty() {
        return Ok(None);
    }

    let mut idx = 0;
    match parse_block(&non_empty, &mut idx, 0, 0) {
        Some(Value::Object(map)) if idx == non_empty.len() => {
            if map.is_empty() {
                Ok(None)
            } else {
                Ok(Some(Value::Object(map)))
            }
        }
        _ => Err(CompileError::InvalidFrontmatter("invalid block".into())),
    }
}

fn parse_block(
    lines: &[&str],
    idx: &mut usize,
    current_indent: usize,
    depth: usize,
) -> Option<Value> {
    if depth > MAX_YAML_DEPTH {
        return None;
    }

    let mut map = Map::new();
    let mut list = Vec::new();
    let mut is_list: Option<bool> = None;

    while let Some(&line) = lines.get(*idx) {
        if line.starts_with('\t') {
            return None;
        }
        let indent = get_indent(line);
        if indent < current_indent {
            break;
        }
        if indent > current_indent {
            return None;
        }

        *idx += 1;
        let trimmed = line[indent..].trim_end();

        if trimmed == "-" || trimmed.starts_with("- ") {
            if is_list == Some(false) {
                return None;
            }
            is_list = Some(true);
            let val_str = trimmed.strip_prefix('-').unwrap_or("").trim();
            if val_str.is_empty() {
                if let Some(&next) = lines.get(*idx) {
                    if next.starts_with('\t') {
                        return None;
                    }
                    let next_ind = get_indent(next);
                    if next_ind > current_indent {
                        let v = parse_block(lines, idx, next_ind, depth + 1)?;
                        list.push(v);
                    } else {
                        list.push(Value::Null);
                    }
                } else {
                    list.push(Value::Null);
                }
            } else {
                list.push(parse_scalar(val_str, depth + 1)?);
            }
        } else if let Some((raw_key, val)) = split_key_val(trimmed) {
            if is_list == Some(true) {
                return None;
            }
            is_list = Some(false);
            let key = parse_key(raw_key)?;
            if val.is_empty() {
                if let Some(&next) = lines.get(*idx) {
                    if next.starts_with('\t') {
                        return None;
                    }
                    let next_ind = get_indent(next);
                    if next_ind > current_indent {
                        let v = parse_block(lines, idx, next_ind, depth + 1)?;
                        map.insert(key, v);
                    } else {
                        map.insert(key, Value::Null);
                    }
                } else {
                    map.insert(key, Value::Null);
                }
            } else {
                map.insert(key, parse_scalar(val, depth + 1)?);
            }
        } else {
            return None;
        }
    }

    match is_list {
        Some(true) => Some(Value::Array(list)),
        Some(false) => Some(Value::Object(map)),
        None => None,
    }
}

fn get_indent(s: &str) -> usize {
    s.bytes().take_while(|&b| b == b' ').count()
}

fn parse_key(raw_key: &str) -> Option<String> {
    if raw_key.is_empty() {
        return None;
    }
    if raw_key.len() >= 2 && raw_key.starts_with('"') && raw_key.ends_with('"') {
        unescape_double_quoted(&raw_key[1..raw_key.len() - 1])
    } else if raw_key.len() >= 2 && raw_key.starts_with('\'') && raw_key.ends_with('\'') {
        Some(raw_key[1..raw_key.len() - 1].replace("''", "'"))
    } else {
        Some(raw_key.to_string())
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

fn parse_scalar(s: &str, depth: usize) -> Option<Value> {
    if depth > MAX_YAML_DEPTH {
        return None;
    }
    if s == "true" {
        Some(Value::Bool(true))
    } else if s == "false" {
        Some(Value::Bool(false))
    } else if s == "null" || s == "~" {
        Some(Value::Null)
    } else if s.starts_with('"') {
        if s.len() < 2 || !s.ends_with('"') {
            return None;
        }
        unescape_double_quoted(&s[1..s.len() - 1]).map(Value::String)
    } else if s.starts_with('\'') {
        if s.len() < 2 || !s.ends_with('\'') {
            return None;
        }
        Some(Value::String(s[1..s.len() - 1].replace("''", "'")))
    } else if s.starts_with('[') && s.ends_with(']') && s.len() >= 2 {
        let inner = s[1..s.len() - 1].trim();
        if inner.is_empty() {
            return Some(Value::Array(Vec::new()));
        }
        let parts = split_flow_items(inner)?;
        let mut items = Vec::with_capacity(parts.len());
        for part in parts {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return None;
            }
            items.push(parse_scalar(trimmed, depth + 1)?);
        }
        Some(Value::Array(items))
    } else if let Ok(i) = s.parse::<i64>() {
        Some(Value::Number(i.into()))
    } else if let Ok(f) = s.parse::<f64>() {
        if let Some(n) = serde_json::Number::from_f64(f) {
            Some(Value::Number(n))
        } else {
            Some(Value::String(s.to_string()))
        }
    } else {
        Some(Value::String(s.to_string()))
    }
}

fn unescape_double_quoted(inner: &str) -> Option<String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next()? {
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
    Some(out)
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
}
