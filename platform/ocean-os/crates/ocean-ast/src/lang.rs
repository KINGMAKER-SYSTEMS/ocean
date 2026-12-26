//! Supported languages, their file extensions and their grammars.

use tree_sitter::Language;

/// A language whose source Ocean can parse.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Lang {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Go,
    Bash,
    Toml,
    Json,
}

impl Lang {
    /// Resolve a language from a bare file extension (no leading dot), case
    /// insensitively. Returns `None` for anything outside the bundled grammar set.
    pub fn from_extension(ext: &str) -> Option<Self> {
        let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        Some(match ext.as_str() {
            "rs" => Self::Rust,
            "ts" | "mts" | "cts" => Self::TypeScript,
            "tsx" => Self::Tsx,
            "js" | "mjs" | "cjs" | "jsx" => Self::JavaScript,
            "py" | "pyi" => Self::Python,
            "go" => Self::Go,
            "sh" | "bash" | "zsh" => Self::Bash,
            "toml" => Self::Toml,
            "json" => Self::Json,
            _ => return None,
        })
    }

    /// Canonical lowercase name (used in diagnostics / tests).
    pub fn name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::Tsx => "tsx",
            Self::JavaScript => "javascript",
            Self::Python => "python",
            Self::Go => "go",
            Self::Bash => "bash",
            Self::Toml => "toml",
            Self::Json => "json",
        }
    }

    /// The tree-sitter grammar for this language.
    pub(crate) fn ts_language(self) -> Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::Go => tree_sitter_go::LANGUAGE.into(),
            Self::Bash => tree_sitter_bash::LANGUAGE.into(),
            Self::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
            Self::Json => tree_sitter_json::LANGUAGE.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Lang;

    #[test]
    fn extensions_map_to_languages_case_insensitively() {
        for (extension, language) in [
            ("rs", Lang::Rust),
            ("ts", Lang::TypeScript),
            ("mts", Lang::TypeScript),
            ("cts", Lang::TypeScript),
            ("tsx", Lang::Tsx),
            ("js", Lang::JavaScript),
            ("mjs", Lang::JavaScript),
            ("cjs", Lang::JavaScript),
            ("jsx", Lang::JavaScript),
            ("py", Lang::Python),
            ("pyi", Lang::Python),
            ("go", Lang::Go),
            ("sh", Lang::Bash),
            ("bash", Lang::Bash),
            ("zsh", Lang::Bash),
            ("toml", Lang::Toml),
            ("json", Lang::Json),
        ] {
            assert_eq!(
                Lang::from_extension(extension),
                Some(language),
                "{extension}"
            );
            assert_eq!(
                Lang::from_extension(&extension.to_ascii_uppercase()),
                Some(language)
            );
        }
        for extension in ["", "txt", "md", "rsx"] {
            assert_eq!(Lang::from_extension(extension), None, "{extension}");
        }
        // Leading dots are stripped, composing with case normalization.
        assert_eq!(Lang::from_extension(".rs"), Some(Lang::Rust));
        assert_eq!(Lang::from_extension(".RS"), Some(Lang::Rust));
    }

    #[test]
    fn names_are_distinct() {
        let names = [
            Lang::Rust.name(),
            Lang::TypeScript.name(),
            Lang::Tsx.name(),
            Lang::JavaScript.name(),
            Lang::Python.name(),
            Lang::Go.name(),
            Lang::Bash.name(),
            Lang::Toml.name(),
            Lang::Json.name(),
        ];
        for (index, name) in names.iter().enumerate() {
            assert!(!names[..index].contains(name), "duplicate name {name}");
        }
    }

    #[test]
    fn ts_language_parses_valid_snippets_without_error() {
        // Each snippet must be valid in its own grammar, and where a sibling
        // grammar could silently accept it, invalid there: a TypeScript type
        // annotation is a syntax error for the JavaScript grammar, and Tsx JSX
        // is a syntax error for the (non-JSX) TypeScript grammar.
        for (language, snippet) in [
            (Lang::Rust, "fn main() {}"),
            (Lang::TypeScript, "let x: number = 1;"),
            (Lang::Tsx, "const x = <div/>;"),
            (Lang::JavaScript, "const x = 1;"),
            (Lang::Python, "def f():\n    pass\n"),
            (Lang::Go, "package main\n"),
            (Lang::Bash, "echo hi\n"),
            (Lang::Toml, "a = 1\n"),
            (Lang::Json, "{\"a\": 1}"),
        ] {
            let mut parser = tree_sitter::Parser::new();
            parser
                .set_language(&language.ts_language())
                .unwrap_or_else(|error| {
                    panic!("{} grammar failed to load: {error:?}", language.name())
                });
            let tree = parser
                .parse(snippet, None)
                .unwrap_or_else(|| panic!("{} grammar returned no tree", language.name()));
            assert!(
                !tree.root_node().has_error(),
                "{} grammar reported an error parsing {snippet:?}",
                language.name()
            );
        }
    }
}
