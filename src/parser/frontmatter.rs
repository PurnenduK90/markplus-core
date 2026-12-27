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

//! Frontmatter / BOM boundary: everything after it is the document body that
//! all AST ranges refer to.

/// Strip optional UTF-8 BOM and leading YAML frontmatter block (`---` ... `---`/`...`).
///
/// Zero-copy: returns `(body_slice, Some(raw_yaml_slice), had_bom)` when a closed
/// frontmatter block is present, or `(bom_stripped_slice, None, had_bom)` otherwise.
pub(crate) fn frontmatter_prepass(raw: &str) -> (&str, Option<&str>, bool) {
    let (src, had_bom) = match raw.strip_prefix('\u{FEFF}') {
        Some(rest) => (rest, true),
        None => (raw, false),
    };

    let fm_start = if let Some(suffix) = src.strip_prefix("---\n") {
        src.len() - suffix.len()
    } else if let Some(suffix) = src.strip_prefix("---\r\n") {
        src.len() - suffix.len()
    } else {
        return (src, None, had_bom);
    };

    let mut offset = fm_start;
    while offset < src.len() {
        let remaining = &src[offset..];
        let line_len = remaining.find('\n').map_or(remaining.len(), |idx| idx + 1);
        let line = &remaining[..line_len];
        let trimmed = line.trim_end_matches(['\r', '\n']);

        if trimmed == "---" || trimmed == "..." {
            return (
                &src[offset + line_len..],
                Some(&src[fm_start..offset]),
                had_bom,
            );
        }

        offset += line_len;
    }

    (src, None, had_bom)
}
