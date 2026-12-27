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

/// Complete result of parsing a MarkPlus document with diagnostics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParseOutput {
    pub asset: SiteAsset,
    pub diagnostics: Vec<Diagnostic>,
}
