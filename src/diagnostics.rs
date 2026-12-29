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

//! Non-fatal parser diagnostics and combined parse output wire types.

use serde::{Deserialize, Serialize};

use crate::json::SiteAsset;
use crate::parser::frontmatter::frontmatter_prepass;

/// Severity level for a parser [`Diagnostic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticSeverity {
    /// Non-fatal fallback or syntax anomaly during parsing.
    Warning,
    /// Structural error reported as a diagnostic.
    Error,
}

/// A diagnostic emitted during parsing (e.g. unclosed directive, max depth,
/// malformed widget attributes, or display math normalized inside an inline span).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub severity: DiagnosticSeverity,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<[usize; 2]>,
}

impl Diagnostic {
    /// Construct a warning diagnostic with optional document-relative byte range.
    pub fn warning(
        code: impl Into<String>,
        message: impl Into<String>,
        range: Option<[usize; 2]>,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Warning,
            code: code.into(),
            message: message.into(),
            range,
        }
    }
}

/// A place in a file as editors count it: both numbers start at 1, and the
/// column counts characters, not bytes. Printed as `line:column`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

impl std::fmt::Display for Position {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.line, self.column)
    }
}

/// Finds the [`Position`] in the file of a [`Diagnostic::range`] or an AST
/// `range`, which count bytes from the end of the frontmatter.
///
/// ```
/// use markplus_core::{LineIndex, parse_document_with_diagnostics};
///
/// let source = "---\ntitle: Demo\n---\nText\n\n:::note\n";
/// let out = parse_document_with_diagnostics(source)?;
/// let [start, _] = out.diagnostics[0].range.unwrap();
/// assert_eq!(LineIndex::new(source).position(start).to_string(), "6:1");
/// # Ok::<(), markplus_core::CompileError>(())
/// ```
#[derive(Debug, Clone)]
pub struct LineIndex<'a> {
    /// The file without its BOM, which editors do not show.
    text: &'a str,
    /// Where the body starts in `text`.
    body: usize,
    /// Where each line starts in `text`.
    lines: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    /// Index the whole file, with its frontmatter.
    pub fn new(raw_md: &'a str) -> Self {
        let text = raw_md.strip_prefix('\u{FEFF}').unwrap_or(raw_md);
        let body = text.len() - frontmatter_prepass(raw_md).0.len();
        let bytes = text.as_bytes();
        // `\n`, `\r\n` and a lone `\r` end a line, as in the parser.
        let ends = (0..bytes.len()).filter(|&i| {
            bytes[i] == b'\n' || (bytes[i] == b'\r' && bytes.get(i + 1) != Some(&b'\n'))
        });
        let lines = std::iter::once(0).chain(ends.map(|i| i + 1)).collect();
        Self { text, body, lines }
    }

    /// The position of byte `offset` of the body. An offset past the end
    /// gives the end of the file.
    pub fn position(&self, offset: usize) -> Position {
        let at = self.body.saturating_add(offset).min(self.text.len());
        let line = self.lines.partition_point(|&start| start <= at);
        let start = self.lines[line - 1];
        let before = self.text[start..]
            .char_indices()
            .take_while(|(i, _)| start + i < at)
            .count();
        Position {
            line,
            column: before + 1,
        }
    }
}

/// Complete result of parsing a MarkPlus document with diagnostics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParseOutput {
    pub asset: SiteAsset,
    pub diagnostics: Vec<Diagnostic>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(raw: &str, offset: usize) -> String {
        LineIndex::new(raw).position(offset).to_string()
    }

    #[test]
    fn positions_count_the_frontmatter_and_characters() {
        let raw = "\u{FEFF}---\ntitle: T\n---\nüü x\n\nend";
        assert_eq!(at(raw, 0), "4:1", "the body starts after the frontmatter");
        assert_eq!(at(raw, 5), "4:4", "`ü` is one column but two bytes");
        assert_eq!(at(raw, 3), "4:3", "inside a character: the next column");
        assert_eq!(at(raw, 8), "6:1");
        assert_eq!(at(raw, 11), "6:4", "the end of the file");
        assert_eq!(at(raw, usize::MAX), "6:4");
    }

    #[test]
    fn every_kind_of_line_break_counts_once() {
        assert_eq!(at("a\r\nb\rc\nd", 3), "2:1");
        assert_eq!(at("a\r\nb\rc\nd", 5), "3:1");
        assert_eq!(at("a\r\nb\rc\nd", 7), "4:1");
        assert_eq!(at("---\r\na: 1\r\n---\r\nx", 0), "4:1");
        assert_eq!(at("\u{FEFF}x", 0), "1:1", "the BOM is not a column");
        assert_eq!(at("", 0), "1:1");
    }
}
