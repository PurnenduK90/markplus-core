//! Test-only reference renderer: MarkPlus AST v2.0 -> HTML in the shape the
//! `markplus-spec-tests` spec files expect.
//!
//! This is deliberately minimal and mechanical so that a spec failure points at
//! the parser, not at rendering choices. It is not `markplus-render`.

use serde_json::Value;
use std::collections::HashMap;

pub fn render(ast: &[Value]) -> String {
    let mut r = Renderer::default();
    r.blocks(ast);
    r.out
}

#[derive(Default)]
struct Renderer {
    out: String,
    footnotes: HashMap<String, usize>,
}

fn s<'a>(n: &'a Value, k: &str) -> &'a str {
    n.get(k).and_then(Value::as_str).unwrap_or("")
}

fn arr<'a>(n: &'a Value, k: &str) -> &'a [Value] {
    n.get(k)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn is_inline(t: &str) -> bool {
    matches!(
        t,
        "text"
            | "em"
            | "strong"
            | "del"
            | "sup"
            | "sub"
            | "code_span"
            | "math_inline"
            | "link"
            | "image"
            | "widget"
            | "footnote_ref"
            | "task_marker"
            | "hard_break"
            | "raw_html"
    )
}

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            _ => o.push(c),
        }
    }
    o
}

/// URL escaping as done by commonmark.js / cmark (mdurl `encode`): keep
/// reserved/unreserved characters and existing `%XX`, percent-encode the rest.
pub fn escape_href(url: &str) -> String {
    const SAFE: &str = ";/?:@&=+$,-_.!~*'()#";
    let mut o = String::with_capacity(url.len());
    let b = url.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'%'
            && b.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
            && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            o.push('%');
        } else if c.is_ascii_alphanumeric() || SAFE.as_bytes().contains(&c) {
            o.push(c as char);
        } else {
            o.push_str(&format!("%{c:02X}"));
        }
        i += 1;
    }
    escape(&o)
}

fn plain_text(nodes: &[Value], out: &mut String) {
    for n in nodes {
        match s(n, "t") {
            "text" | "code_span" => out.push_str(s(n, "text")),
            "math_inline" => out.push_str(s(n, "src")),
            "raw_html" => out.push_str(s(n, "html")),
            "hard_break" => out.push('\n'),
            _ => plain_text(arr(n, "children"), out),
        }
    }
}

fn common_attrs(n: &Value) -> String {
    let mut a = String::new();
    let id = s(n, "id");
    if !id.is_empty() {
        a.push_str(&format!(" id=\"{}\"", escape(id)));
    }
    let classes: Vec<&str> = arr(n, "classes").iter().filter_map(Value::as_str).collect();
    if !classes.is_empty() {
        a.push_str(&format!(" class=\"{}\"", escape(&classes.join(" "))));
    }
    a
}

/// Where attributes go: extension elements write every attribute as
/// `data-<key>`; links and images keep only the safe ones (see
/// `markplus-spec-tests/specs/attributes.txt`).
#[derive(Clone, Copy, PartialEq)]
enum AttrTarget {
    Extension,
    Link,
    Image,
}

fn safe_attr(key: &str, target: AttrTarget) -> bool {
    let k = key.to_ascii_lowercase();
    k.starts_with("data-")
        || k.starts_with("aria-")
        || matches!(
            k.as_str(),
            "lang" | "dir" | "role" | "hidden" | "tabindex" | "title"
        )
        || match target {
            AttrTarget::Link => matches!(
                k.as_str(),
                "target" | "rel" | "hreflang" | "type" | "download" | "referrerpolicy"
            ),
            AttrTarget::Image => matches!(
                k.as_str(),
                "width" | "height" | "loading" | "decoding" | "fetchpriority" | "referrerpolicy"
            ),
            AttrTarget::Extension => true,
        }
}

/// ` key="value"` for each attribute of `n` (sorted): `true` bare, `false`
/// left out, lists joined with spaces.
fn attr_list(n: &Value, target: AttrTarget) -> String {
    let mut out = String::new();
    let Some(map) = n.get("attrs").and_then(Value::as_object) else {
        return out;
    };
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    for key in keys {
        let valid = !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'));
        if !valid || !safe_attr(key, target) {
            continue;
        }
        let name = if target == AttrTarget::Extension && !key.starts_with("data-") {
            format!("data-{key}")
        } else {
            key.clone()
        };
        match &map[key.as_str()] {
            Value::Bool(true) => out.push_str(&format!(" {name}")),
            Value::String(v) => out.push_str(&format!(" {name}=\"{}\"", escape(v))),
            Value::Number(v) => out.push_str(&format!(" {name}=\"{v}\"")),
            Value::Array(items) => {
                let parts: Vec<String> = items
                    .iter()
                    .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
                    .collect();
                out.push_str(&format!(" {name}=\"{}\"", escape(&parts.join(" "))));
            }
            _ => {}
        }
    }
    out
}

/// ` id=… class="<base> <name base>-<name> <classes>"` plus `data-*`
/// attributes, for directives and widgets.
fn extension_attrs(n: &Value, base: &str) -> String {
    let mut classes = vec![base.to_string(), format!("{base}-{}", s(n, "name"))];
    for c in arr(n, "classes").iter().filter_map(Value::as_str) {
        if !classes.iter().any(|x| x == c) {
            classes.push(c.to_string());
        }
    }
    let mut a = String::new();
    let id = s(n, "id");
    if !id.is_empty() {
        a.push_str(&format!(" id=\"{}\"", escape(id)));
    }
    a.push_str(&format!(" class=\"{}\"", escape(&classes.join(" "))));
    a.push_str(&attr_list(n, AttrTarget::Extension));
    a
}

impl Renderer {
    fn footnote_number(&mut self, label: &str) -> usize {
        let next = self.footnotes.len() + 1;
        *self.footnotes.entry(label.to_string()).or_insert(next)
    }

    /// Renders a child list that may mix inline runs (tight list items,
    /// definition bodies) and blocks.
    fn mixed(&mut self, nodes: &[Value]) {
        for n in nodes {
            if is_inline(s(n, "t")) {
                self.inline(n);
            } else {
                self.block(n);
            }
        }
    }

    fn blocks(&mut self, nodes: &[Value]) {
        for n in nodes {
            self.block(n);
        }
    }

    fn block(&mut self, n: &Value) {
        match s(n, "t") {
            "paragraph" => {
                self.out.push_str("<p>");
                self.inlines(arr(n, "children"));
                self.out.push_str("</p>\n");
            }
            "heading" => {
                let level = n.get("level").and_then(Value::as_u64).unwrap_or(1);
                self.out.push_str(&format!("<h{level}{}>", common_attrs(n)));
                self.inlines(arr(n, "children"));
                self.out.push_str(&format!("</h{level}>\n"));
            }
            "fenced" => {
                let name = s(n, "name");
                let raw = s(n, "raw");
                if name.is_empty() {
                    self.out.push_str("<pre><code>");
                } else {
                    self.out
                        .push_str(&format!("<pre><code class=\"language-{}\">", escape(name)));
                }
                self.out.push_str(&escape(raw));
                if !raw.is_empty() && !raw.ends_with('\n') {
                    self.out.push('\n');
                }
                self.out.push_str("</code></pre>\n");
            }
            "blockquote" => {
                let kind = s(n, "kind");
                if kind.is_empty() {
                    self.out.push_str("<blockquote>\n");
                } else {
                    self.out.push_str(&format!(
                        "<blockquote class=\"markdown-alert-{}\">\n",
                        escape(&kind.to_ascii_lowercase())
                    ));
                }
                self.blocks(arr(n, "children"));
                self.out.push_str("</blockquote>\n");
            }
            "list" => {
                let ordered = n.get("ordered").and_then(Value::as_bool).unwrap_or(false);
                if ordered {
                    match n.get("start").and_then(Value::as_u64) {
                        Some(start) if start != 1 => {
                            self.out.push_str(&format!("<ol start=\"{start}\">\n"))
                        }
                        _ => self.out.push_str("<ol>\n"),
                    }
                } else {
                    self.out.push_str("<ul>\n");
                }
                for item in arr(n, "items") {
                    self.out.push_str("<li>");
                    self.mixed(arr(item, "children"));
                    self.out.push_str("</li>\n");
                }
                self.out
                    .push_str(if ordered { "</ol>\n" } else { "</ul>\n" });
            }
            "table" => {
                let align: Vec<&str> = arr(n, "align")
                    .iter()
                    .map(|a| a.as_str().unwrap_or(""))
                    .collect();
                let cell_open = |tag: &str, i: usize| match align.get(i).copied() {
                    Some(a @ ("left" | "right" | "center")) => format!("<{tag} align=\"{a}\">"),
                    _ => format!("<{tag}>"),
                };
                self.out.push_str("<table>\n<thead>\n<tr>\n");
                for (i, c) in arr(n, "headers").iter().enumerate() {
                    self.out.push_str(&cell_open("th", i));
                    self.inlines(arr(c, "children"));
                    self.out.push_str("</th>\n");
                }
                self.out.push_str("</tr>\n</thead>\n");
                let rows = arr(n, "rows");
                if !rows.is_empty() {
                    self.out.push_str("<tbody>\n");
                    for row in rows {
                        self.out.push_str("<tr>\n");
                        for (i, c) in row
                            .as_array()
                            .map_or(&[][..], Vec::as_slice)
                            .iter()
                            .enumerate()
                        {
                            self.out.push_str(&cell_open("td", i));
                            self.inlines(arr(c, "children"));
                            self.out.push_str("</td>\n");
                        }
                        self.out.push_str("</tr>\n");
                    }
                    self.out.push_str("</tbody>\n");
                }
                self.out.push_str("</table>\n");
            }
            "definition_list" => {
                self.out.push_str("<dl>\n");
                for item in arr(n, "items") {
                    let tag = if s(item, "t") == "_def_title" {
                        "dt"
                    } else {
                        "dd"
                    };
                    self.out.push_str(&format!("<{tag}>"));
                    self.mixed(arr(item, "children"));
                    self.out.push_str(&format!("</{tag}>\n"));
                }
                self.out.push_str("</dl>\n");
            }
            "hr" => self.out.push_str("<hr />\n"),
            "html_block" => self.out.push_str(s(n, "html")),
            "footnote_def" => {
                let label = s(n, "label");
                let num = self.footnote_number(label);
                self.out.push_str(&format!(
                    "<div class=\"footnote-definition\" id=\"{}\"><sup class=\"footnote-definition-label\">{num}</sup>\n",
                    escape(label)
                ));
                self.blocks(arr(n, "children"));
                self.out.push_str("</div>\n");
            }
            "math_block" => {
                self.out.push_str(&format!(
                    "<p><span class=\"math math-display\">{}</span></p>\n",
                    escape(s(n, "src"))
                ));
            }
            "directive" => {
                let header = n
                    .get("attrs")
                    .and_then(|a| a.get("title"))
                    .and_then(Value::as_str)
                    .filter(|t| !t.is_empty())
                    .map_or_else(|| s(n, "name").to_uppercase(), str::to_string);
                self.out.push_str(&format!(
                    "<div{}>\n<div class=\"mp-directive-header\">{}</div>\n<div class=\"mp-directive-body\">\n",
                    extension_attrs(n, "mp-directive"),
                    escape(&header)
                ));
                self.blocks(arr(n, "children"));
                self.out.push_str("</div>\n</div>\n");
            }
            t if is_inline(t) => {
                // Stray inline at block level: render as its own paragraph.
                self.out.push_str("<p>");
                self.inline(n);
                self.out.push_str("</p>\n");
            }
            other => self
                .out
                .push_str(&format!("<!-- unknown block {other} -->\n")),
        }
    }

    fn inlines(&mut self, nodes: &[Value]) {
        for n in nodes {
            self.inline(n);
        }
    }

    fn wrap(&mut self, tag: &str, n: &Value) {
        self.out.push_str(&format!("<{tag}>"));
        self.inlines(arr(n, "children"));
        self.out.push_str(&format!("</{tag}>"));
    }

    fn inline(&mut self, n: &Value) {
        match s(n, "t") {
            "text" => self.out.push_str(&escape(s(n, "text"))),
            "em" => self.wrap("em", n),
            "strong" => self.wrap("strong", n),
            "del" => self.wrap("del", n),
            "sup" => self.wrap("sup", n),
            "sub" => self.wrap("sub", n),
            "code_span" => self
                .out
                .push_str(&format!("<code>{}</code>", escape(s(n, "text")))),
            "math_inline" => self.out.push_str(&format!(
                "<span class=\"math math-inline\">{}</span>",
                escape(s(n, "src"))
            )),
            "hard_break" => self.out.push_str("<br />\n"),
            "raw_html" => self.out.push_str(s(n, "html")),
            "link" => {
                self.out
                    .push_str(&format!("<a href=\"{}\"", escape_href(s(n, "href"))));
                let title = s(n, "title");
                if !title.is_empty() {
                    self.out.push_str(&format!(" title=\"{}\"", escape(title)));
                }
                self.out.push_str(&common_attrs(n));
                self.out.push_str(&attr_list(n, AttrTarget::Link));
                self.out.push('>');
                self.inlines(arr(n, "children"));
                self.out.push_str("</a>");
            }
            "image" => {
                let mut alt = String::new();
                plain_text(arr(n, "children"), &mut alt);
                self.out.push_str(&format!(
                    "<img src=\"{}\" alt=\"{}\"",
                    escape_href(s(n, "src")),
                    escape(&alt)
                ));
                let title = s(n, "title");
                if !title.is_empty() {
                    self.out.push_str(&format!(" title=\"{}\"", escape(title)));
                }
                self.out.push_str(&common_attrs(n));
                self.out.push_str(&attr_list(n, AttrTarget::Image));
                self.out.push_str(" />");
            }
            "footnote_ref" => {
                let label = s(n, "label");
                let num = self.footnote_number(label);
                self.out.push_str(&format!(
                    "<sup class=\"footnote-reference\"><a href=\"#{}\">{num}</a></sup>",
                    escape(label)
                ));
            }
            "task_marker" => {
                let checked = n.get("checked").and_then(Value::as_bool).unwrap_or(false);
                self.out.push_str(if checked {
                    "<input checked=\"\" disabled=\"\" type=\"checkbox\" /> "
                } else {
                    "<input disabled=\"\" type=\"checkbox\" /> "
                });
            }
            "widget" => {
                self.out
                    .push_str(&format!("<span{}>", extension_attrs(n, "mp-widget")));
                self.inlines(arr(n, "children"));
                self.out.push_str("</span>");
            }
            other => self
                .out
                .push_str(&format!("<!-- unknown inline {other} -->")),
        }
    }
}
