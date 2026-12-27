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

//! Unified `{ #id .class key=val }` attribute syntax, extension names, and
//! fence / directive / widget info strings (docs/parsing-spec.md §3).

use serde_json::{Map, Value};

/// An attribute block `{…}` must close within this many bytes (it may span soft line breaks).
/// Bounding the search keeps unclosed `{` linear instead of rescanning the document.
pub(crate) const MAX_ATTR_BLOCK_LEN: usize = 1024;

/// Structured attributes extracted from `{ #id .class key=val }` syntax.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct ParsedAttrs {
    pub(crate) id: Option<String>,
    pub(crate) classes: Vec<String>,
    pub(crate) attrs: Map<String, Value>,
}

impl ParsedAttrs {
    pub(crate) fn is_empty(&self) -> bool {
        self.id.is_none() && self.classes.is_empty() && self.attrs.is_empty()
    }

    pub(crate) fn merge_from(&mut self, other: ParsedAttrs) {
        if other.id.is_some() {
            self.id = other.id;
        }
        self.classes.extend(other.classes);
        for (k, v) in other.attrs {
            self.attrs.insert(k, v);
        }
    }

    /// Apply optional `id`, `classes`, and `attrs` onto an AST node map.
    /// When `always_include_attrs` is `true` (e.g. `widget`), `"attrs"` is always emitted.
    pub(crate) fn apply_to_node(&self, node: &mut Map<String, Value>, always_include_attrs: bool) {
        if let Some(ref id) = self.id {
            node.insert("id".into(), Value::String(id.clone()));
        }
        if !self.classes.is_empty() {
            let arr = self
                .classes
                .iter()
                .map(|c| Value::String(c.clone()))
                .collect();
            node.insert("classes".into(), Value::Array(arr));
        }
        if always_include_attrs || !self.attrs.is_empty() {
            node.insert("attrs".into(), Value::Object(self.attrs.clone()));
        }
    }
}

/// Find the byte index of the closing `}` matching the opening `{` at byte 0,
/// respecting `'...'`, `"..."`, backslash escapes, and nested `{...}`.
pub(crate) fn find_closing_brace(s: &str) -> Option<usize> {
    if !s.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escape = false;

    for (idx, ch) in s.char_indices() {
        if idx > MAX_ATTR_BLOCK_LEN {
            return None;
        }
        if escape {
            escape = false;
            continue;
        }
        if let Some(q) = quote {
            if ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\\' => escape = true,
            '"' | '\'' => quote = Some(ch),
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Unified Attribute Tokenizer & Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct RawAttrToken {
    text: String,
    value_quoted: bool,
    any_quoted: bool,
}

fn tokenize_attr_items(s: &str) -> Vec<RawAttrToken> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut bracket_depth = 0usize;
    let mut escape = false;
    let mut saw_eq = false;
    let mut has_token = false;
    let mut value_quoted = false;
    let mut any_quoted = false;

    for ch in s.chars() {
        if escape {
            current.push(ch);
            escape = false;
            has_token = true;
            continue;
        }

        if let Some(q) = quote {
            if ch == '\\' {
                if bracket_depth > 0 {
                    current.push(ch);
                }
                escape = true;
            } else if ch == q {
                if bracket_depth > 0 {
                    current.push(ch);
                }
                quote = None;
            } else {
                current.push(ch);
                has_token = true;
            }
            continue;
        }

        match ch {
            '\\' => {
                if bracket_depth > 0 {
                    current.push(ch);
                } else {
                    escape = true;
                }
                has_token = true;
            }
            '"' | '\'' => {
                if bracket_depth > 0 {
                    current.push(ch);
                    quote = Some(ch);
                } else {
                    quote = Some(ch);
                    any_quoted = true;
                    if saw_eq {
                        value_quoted = true;
                    }
                }
                has_token = true;
            }
            '[' if saw_eq => {
                bracket_depth += 1;
                current.push('[');
                has_token = true;
            }
            ']' if bracket_depth > 0 => {
                bracket_depth -= 1;
                current.push(']');
                has_token = true;
            }
            ' ' | '\t' | '\n' | '\r' | ',' if bracket_depth == 0 => {
                if has_token {
                    tokens.push(RawAttrToken {
                        text: std::mem::take(&mut current),
                        value_quoted,
                        any_quoted,
                    });
                    saw_eq = false;
                    has_token = false;
                    value_quoted = false;
                    any_quoted = false;
                }
            }
            '=' if !saw_eq => {
                saw_eq = true;
                current.push('=');
                has_token = true;
            }
            other => {
                current.push(other);
                has_token = true;
            }
        }
    }

    if has_token {
        tokens.push(RawAttrToken {
            text: current,
            value_quoted,
            any_quoted,
        });
    }

    tokens
}

#[cfg(test)]
pub(crate) fn tokenize_attrs(s: &str) -> Vec<String> {
    tokenize_attr_items(s).into_iter().map(|t| t.text).collect()
}

fn parse_string_array_items(inner: &str) -> Vec<Value> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escape = false;
    let mut was_quoted = false;
    let mut has_item = false;

    for ch in inner.chars() {
        if escape {
            current.push(ch);
            escape = false;
            has_item = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '\\' => {
                escape = true;
                has_item = true;
            }
            '"' | '\'' => {
                if !was_quoted && current.trim().is_empty() {
                    current.clear();
                }
                quote = Some(ch);
                was_quoted = true;
                has_item = true;
            }
            ',' => {
                let val = if was_quoted {
                    std::mem::take(&mut current)
                } else {
                    std::mem::take(&mut current).trim().to_owned()
                };
                if was_quoted || !val.is_empty() {
                    items.push(Value::String(val));
                }
                was_quoted = false;
                has_item = false;
            }
            other => {
                if !(was_quoted && other.is_whitespace()) {
                    current.push(other);
                    has_item = true;
                }
            }
        }
    }

    if has_item || was_quoted {
        let val = if was_quoted {
            current
        } else {
            current.trim().to_owned()
        };
        if was_quoted || !val.is_empty() {
            items.push(Value::String(val));
        }
    }

    items
}

/// Lossless coercion of an attribute value token into typed JSON
/// (`string | number | boolean | string[]`). Numbers only coerce when round-tripping
/// preserves the exact source text (`02134`, `1.10`, and 20-digit ints stay strings).
pub(crate) fn parse_typed_attr_value(raw: &str, value_quoted: bool) -> Value {
    if value_quoted {
        return Value::String(raw.to_owned());
    }
    if raw == "true" {
        return Value::Bool(true);
    }
    if raw == "false" {
        return Value::Bool(false);
    }
    if raw.starts_with('[') && raw.ends_with(']') && raw.len() >= 2 {
        let inner = &raw[1..raw.len() - 1];
        return Value::Array(parse_string_array_items(inner));
    }
    if let Ok(n) = raw.parse::<i64>()
        && n.to_string() == raw
    {
        return Value::Number(n.into());
    }
    if let Ok(f) = raw.parse::<f64>()
        && f.is_finite()
        && let Some(num) = serde_json::Number::from_f64(f)
        && num.to_string() == raw
    {
        return Value::Number(num);
    }
    Value::String(raw.to_owned())
}

/// Attribute keys in `{…}` contents `s` that are not names
/// (`[A-Za-z_:][A-Za-z0-9_.:-]*`, like HTML attribute names), including empty
/// keys (`=v`, which are dropped). Keys are kept in the AST; the native parser
/// reports them as `attrs.invalid_key`.
pub(crate) fn invalid_attr_keys(s: &str) -> Vec<String> {
    let is_name = |k: &str| {
        let mut c = k.chars();
        c.next()
            .is_some_and(|f| f.is_ascii_alphabetic() || f == '_' || f == ':')
            && c.all(|x| x.is_ascii_alphanumeric() || matches!(x, '_' | '.' | ':' | '-'))
    };
    let mut bad = Vec::new();
    for token in tokenize_attr_items(s) {
        let key = match token.text.split_once('=') {
            Some((k, _)) => k.to_string(),
            None if token.any_quoted => continue,
            None if token.text.starts_with(['#', '.']) => continue,
            None => token.text.clone(),
        };
        if !is_name(&key) {
            bad.push(key);
        }
    }
    bad
}

/// The attribute part of a fence or directive info string (after the name).
pub(crate) fn info_attr_part(info: &str) -> &str {
    let info = info.trim();
    match info.find(|c: char| c.is_whitespace() || c == '{') {
        Some(i) => info[i..].trim(),
        None => "",
    }
}

/// `attrs.invalid_key` warnings for the attribute text `s` (a `{…}` block,
/// braces optional) reported at `range`.
pub(crate) fn attr_key_diagnostics(s: &str, range: [usize; 2], out: &mut Vec<crate::Diagnostic>) {
    let s = s.trim();
    let inner = match s.strip_prefix('{') {
        Some(rest) => match find_closing_brace(s) {
            Some(end) => {
                let mut v = s[1..end].to_string();
                v.push(' ');
                v.push_str(&s[end + 1..]);
                v
            }
            None => rest.to_string(),
        },
        None => s.to_string(),
    };
    for key in invalid_attr_keys(&inner) {
        out.push(crate::Diagnostic::warning(
            "attrs.invalid_key",
            if key.is_empty() {
                "empty attribute key before `=` (the entry is dropped)".to_string()
            } else {
                format!("attribute key `{key}` is not a name (letters, digits, `_`, `.`, `:`, `-`)")
            },
            Some(range),
        ));
    }
}

/// Parse `{ #id .class key=val flag }` contents into structured [`ParsedAttrs`].
pub(crate) fn parse_attr_block_v2(s: &str) -> ParsedAttrs {
    let mut parsed = ParsedAttrs::default();
    for token in tokenize_attr_items(s) {
        if let Some((k, v)) = token.text.split_once('=') {
            if !k.is_empty() {
                parsed
                    .attrs
                    .insert(k.to_owned(), parse_typed_attr_value(v, token.value_quoted));
            }
        } else if !token.any_quoted
            && let Some(id) = token.text.strip_prefix('#')
        {
            if !id.is_empty() {
                parsed.id = Some(id.to_owned());
            }
        } else if !token.any_quoted
            && let Some(cls) = token.text.strip_prefix('.')
        {
            if !cls.is_empty() {
                parsed.classes.push(cls.to_owned());
            }
        } else if !token.text.is_empty() {
            parsed.attrs.insert(token.text, Value::Bool(true));
        }
    }
    parsed
}

pub(crate) fn is_valid_extension_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn split_info_head_and_attrs(info: &str) -> (&str, ParsedAttrs) {
    let info = info.trim();
    if info.is_empty() {
        return ("", ParsedAttrs::default());
    }

    let split_idx = info.find(|c: char| c.is_whitespace() || c == '{');
    let (name, mut rest) = match split_idx {
        Some(idx) => (&info[..idx], info[idx..].trim()),
        None => (info, ""),
    };

    if rest.starts_with('{')
        && let Some(end) = find_closing_brace(rest)
    {
        let trailing = rest[end + 1..].trim();
        let inner = &rest[1..end];
        let mut parsed = parse_attr_block_v2(inner);
        if !trailing.is_empty() {
            parsed.merge_from(parse_attr_block_v2(trailing));
        }
        return (name, parsed);
    }

    if rest.starts_with('{') && rest.ends_with('}') && rest.len() >= 2 {
        rest = rest[1..rest.len() - 1].trim();
    }

    (name, parse_attr_block_v2(rest))
}

/// Parse fenced info string (`<name> [attrs]` or `<name>{attrs}`).
/// Language tags like `c++`, `c#` remain valid for fenced code blocks.
pub(crate) fn parse_info_and_attrs(info: &str) -> (String, ParsedAttrs) {
    let (name, attrs) = split_info_head_and_attrs(info);
    (name.to_owned(), attrs)
}

/// Parse directive opening info string, requiring a valid extension identifier name.
pub(crate) fn parse_directive_info(info: &str) -> (String, ParsedAttrs) {
    let (name, attrs) = split_info_head_and_attrs(info);
    if !is_valid_extension_name(name) {
        return (String::new(), ParsedAttrs::default());
    }
    (name.to_owned(), attrs)
}

/// Directives whose body is another language, not Markdown. Fixed by
/// parsing-spec 4.4, so parsing does not depend on the installed plugins;
/// any other directive asks for the same with a `raw` attribute.
const RAW_DIRECTIVES: [&str; 2] = ["mermaid", "wavedrom"];

/// Whether a block with this name and these attributes is written as
/// `:::name` with a verbatim body (a `fenced` node in the AST).
pub(crate) fn is_raw_directive(name: &str, raw_attr: Option<&Value>) -> bool {
    RAW_DIRECTIVES.contains(&name)
        || (raw_attr == Some(&Value::Bool(true)) && is_valid_extension_name(name))
}

/// Parse inline widget `{name #id .cls key=val}`, requiring a valid unquoted widget identifier.
pub(crate) fn parse_widget_info(inner: &str) -> (String, ParsedAttrs) {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return (String::new(), ParsedAttrs::default());
    }
    let (name, rest) = match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
        None => (trimmed, ""),
    };
    if !is_valid_extension_name(name) {
        return (String::new(), ParsedAttrs::default());
    }
    (name.to_owned(), parse_attr_block_v2(rest))
}
