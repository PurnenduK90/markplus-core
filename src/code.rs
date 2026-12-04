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

//! Source-code file helpers that produce `fenced` AST nodes.
//!
//! Pure string helpers work on all targets; file-system readers require non-WASM.

use serde_json::{Value, json};

fn known_language(ext: &str) -> Option<&'static str> {
    match ext {
        "rs" => Some("rust"),
        "py" => Some("python"),
        "js" => Some("javascript"),
        "ts" => Some("typescript"),
        "jsx" => Some("jsx"),
        "tsx" => Some("tsx"),
        "c" | "h" => Some("c"),
        "cpp" | "cc" | "cxx" | "hpp" => Some("cpp"),
        "cs" => Some("csharp"),
        "java" => Some("java"),
        "go" => Some("go"),
        "rb" => Some("ruby"),
        "php" => Some("php"),
        "swift" => Some("swift"),
        "kt" | "kts" => Some("kotlin"),
        "scala" => Some("scala"),
        "sh" | "bash" => Some("bash"),
        "zsh" => Some("zsh"),
        "sql" => Some("sql"),
        "r" => Some("r"),
        "lua" => Some("lua"),
        "yaml" | "yml" => Some("yaml"),
        "toml" => Some("toml"),
        "xml" => Some("xml"),
        "html" | "htm" => Some("html"),
        "css" => Some("css"),
        "scss" => Some("scss"),
        "sass" => Some("sass"),
        "dockerfile" => Some("dockerfile"),
        "makefile" => Some("makefile"),
        "zig" => Some("zig"),
        "nim" => Some("nim"),
        "dart" => Some("dart"),
        "v" => Some("v"),
        "tf" | "hcl" => Some("hcl"),
        "proto" => Some("protobuf"),
        "graphql" | "gql" => Some("graphql"),
        _ => None,
    }
}

/// Map a file extension to its canonical language name for syntax highlighting.
pub fn extension_to_language(ext: &str) -> &str {
    known_language(ext).unwrap_or(ext)
}

/// Return `true` when the extension is recognised as a source-code file.
pub fn is_known_code_extension(ext: &str) -> bool {
    known_language(ext).is_some()
}

/// Parse a code string into a `fenced` AST node.
///
/// `extension` is the bare file extension (e.g. `"py"`, `"rs"`).
pub fn parse_code_to_fenced_ast(content: &str, extension: &str) -> Value {
    let language = extension_to_language(extension);
    json!({
        "t": "fenced",
        "name": language,
        "attrs": {},
        "raw": content.trim_end()
    })
}

/// Read a source-code file from `path` and produce a `fenced` AST node.
pub fn read_code_as_fenced_ast(path: &std::path::Path) -> Result<Value, String> {
    let content = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    Ok(parse_code_to_fenced_ast(&content, ext))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn extension_mapping_rust() {
        assert_eq!(extension_to_language("rs"), "rust");
    }

    #[test]
    fn extension_mapping_python() {
        assert_eq!(extension_to_language("py"), "python");
    }

    #[test]
    fn extension_mapping_javascript() {
        assert_eq!(extension_to_language("js"), "javascript");
    }

    #[test]
    fn extension_mapping_passthrough() {
        assert_eq!(extension_to_language("custom"), "custom");
    }

    #[test]
    fn known_code_extension_true() {
        assert!(is_known_code_extension("rs"));
        assert!(is_known_code_extension("py"));
        assert!(is_known_code_extension("cpp"));
        assert!(is_known_code_extension("yaml"));
    }

    #[test]
    fn known_code_extension_false() {
        assert!(!is_known_code_extension("md"));
        assert!(!is_known_code_extension("csv"));
        assert!(!is_known_code_extension("json"));
        assert!(!is_known_code_extension("mmd"));
        assert!(!is_known_code_extension("png"));
    }

    #[test]
    fn parse_code_basic() {
        let v = parse_code_to_fenced_ast("print('hello')\n", "py");
        assert_eq!(v["t"], "fenced");
        assert_eq!(v["name"], "python");
        assert_eq!(v["raw"], "print('hello')");
    }

    #[test]
    fn parse_code_trims_trailing_whitespace() {
        let v = parse_code_to_fenced_ast("fn main() {}\n\n\n", "rs");
        assert_eq!(v["raw"], "fn main() {}");
    }

    #[test]
    fn read_code_file_roundtrip() {
        let mut path = std::env::temp_dir();
        path.push("markplus_core_test_code.py");
        fs::write(&path, "x = 42\n").expect("write");
        let v = read_code_as_fenced_ast(&path).expect("read");
        assert_eq!(v["name"], "python");
        assert_eq!(v["raw"], "x = 42");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_code_missing_file_errs() {
        let mut path = std::env::temp_dir();
        path.push("markplus_core_nonexistent_code_999.rs");
        assert!(read_code_as_fenced_ast(&path).is_err());
    }
}
