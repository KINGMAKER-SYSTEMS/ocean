//! Structural selection using the same grammars as code summarization.

use std::collections::BTreeSet;
use std::ops::{ControlFlow, Range};

use tree_sitter::{
    Language, ParseOptions, Parser, Query, QueryCursor, QueryCursorOptions, StreamingIterator,
};

use crate::Lang;

/// Select the distinct byte ranges captured as `@target`, in source order.
/// Other captures may constrain the query through built-in text predicates.
pub fn query_targets(
    lang: Lang,
    source: &str,
    pattern: &str,
    limit: usize,
    check: impl Fn() -> Result<(), String>,
) -> Result<Vec<Range<usize>>, String> {
    check()?;
    let language = lang.ts_language();
    let query =
        Query::new(&language, pattern).map_err(|error| format!("invalid query: {error}"))?;
    let target = query
        .capture_index_for_name("target")
        .ok_or("query must capture @target")?;
    for index in 0..query.pattern_count() {
        if !query.general_predicates(index).is_empty()
            || !query.property_predicates(index).is_empty()
            || !query.property_settings(index).is_empty()
        {
            return Err("only built-in Tree-sitter text predicates are supported".into());
        }
    }

    let tree = parse(&language, source, &check)?;
    let mut cursor = QueryCursor::new();
    cursor.set_match_limit(1024);
    let mut ranges = BTreeSet::new();
    let mut progress = |_: &tree_sitter::QueryCursorState| cancellation(&check);
    {
        let mut matches = cursor.matches_with_options(
            &query,
            tree.root_node(),
            source.as_bytes(),
            QueryCursorOptions::new().progress_callback(&mut progress),
        );
        while let Some(found) = matches.next() {
            check()?;
            for capture in found
                .captures
                .iter()
                .filter(|capture| capture.index == target)
            {
                let range = capture.node.byte_range();
                if !range.is_empty() {
                    ranges.insert((range.start, range.end));
                }
                if ranges.len() > limit {
                    return Err(format!("query exceeds the {limit}-target limit"));
                }
            }
        }
    }
    check()?;
    if cursor.did_exceed_match_limit() {
        return Err("query exceeded the Tree-sitter match budget".into());
    }
    Ok(ranges.into_iter().map(|(start, end)| start..end).collect())
}

/// Require a complete parse before showing a proposed replacement.
pub fn validate_syntax(
    lang: Lang,
    source: &str,
    check: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    parse(&lang.ts_language(), source, &check).map(drop)
}

/// The line, counted from 1, near which the first syntax error is. `None` without one.
pub fn syntax_error(
    lang: Lang,
    source: &str,
    check: impl Fn() -> Result<(), String>,
) -> Result<Option<usize>, String> {
    let tree = parse_with_errors(&lang.ts_language(), source, &check)?;
    let mut node = tree.root_node();
    if !node.has_error() {
        return Ok(None);
    }
    // An error can span half the file. What it begins with says little, so the
    // innermost one counts.
    loop {
        let mut children = node.walk();
        let inner = node.children(&mut children).find(|child| child.has_error());
        match inner {
            Some(inner) => node = inner,
            None => return Ok(Some(node.start_position().row + 1)),
        }
    }
}

fn parse(
    language: &Language,
    source: &str,
    check: &impl Fn() -> Result<(), String>,
) -> Result<tree_sitter::Tree, String> {
    let tree = parse_with_errors(language, source, check)?;
    if tree.root_node().has_error() {
        return Err("source contains syntax errors".into());
    }
    Ok(tree)
}

fn parse_with_errors(
    language: &Language,
    source: &str,
    check: &impl Fn() -> Result<(), String>,
) -> Result<tree_sitter::Tree, String> {
    check()?;
    let mut parser = Parser::new();
    parser
        .set_language(language)
        .map_err(|error| error.to_string())?;
    let mut progress = |_: &tree_sitter::ParseState| cancellation(check);
    let tree = parser.parse_with_options(
        &mut |offset, _| &source.as_bytes()[offset..],
        None,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    );
    check()?;
    tree.ok_or_else(|| "Tree-sitter returned no parse".into())
}

fn cancellation(check: &impl Fn() -> Result<(), String>) -> ControlFlow<()> {
    if check().is_ok() {
        ControlFlow::Continue(())
    } else {
        ControlFlow::Break(())
    }
}

#[cfg(test)]
mod tests {
    use super::{query_targets, syntax_error, validate_syntax};
    use crate::Lang;

    const RUST_SOURCE: &str = "fn main() {}";
    const FUNCTIONS: &str = "fn first() {}\nfn second() {}";
    const RUST_NAMES: &str = "(function_item name: (identifier) @target)";

    #[test]
    fn requires_target_capture() {
        let pattern = "(function_item) @other";

        assert_eq!(
            query_targets(Lang::Rust, RUST_SOURCE, pattern, 1, || Ok(())),
            Err("query must capture @target".into())
        );
    }

    #[test]
    fn rejects_invalid_query_syntax() {
        let pattern = "(function_item @target";
        let error = query_targets(Lang::Rust, RUST_SOURCE, pattern, 1, || Ok(())).unwrap_err();

        assert!(error.starts_with("invalid query:"), "{error}");
    }

    #[test]
    fn rejects_custom_predicates() {
        let pattern = "((identifier) @target (#my-pred? @target))";

        assert_eq!(
            query_targets(Lang::Rust, RUST_SOURCE, pattern, 1, || Ok(())),
            Err("only built-in Tree-sitter text predicates are supported".into())
        );
    }

    #[test]
    fn rejects_property_settings() {
        let pattern = r#"((identifier) @target (#set! role "name"))"#;

        assert_eq!(
            query_targets(Lang::Rust, RUST_SOURCE, pattern, 1, || Ok(())),
            Err("only built-in Tree-sitter text predicates are supported".into())
        );
    }

    #[test]
    fn filters_matches_with_eq_predicate() {
        let source = "def skip():\n    pass\ndef keep():\n    pass\n";
        let pattern = r#"((function_definition name: (identifier) @target) (#eq? @target "keep"))"#;
        let start = source.find("keep").unwrap();

        let targets = query_targets(Lang::Python, source, pattern, 2, || Ok(())).unwrap();

        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0], start..start + "keep".len());
    }

    #[test]
    fn deduplicates_targets_from_distinct_patterns() {
        let pattern = "(function_item name: (identifier) @target)\n(identifier) @target";

        let targets = query_targets(Lang::Rust, RUST_SOURCE, pattern, 1, || Ok(())).unwrap();

        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0], 3..7);
    }

    #[test]
    fn returns_targets_in_source_order() {
        let pattern = r#"
            ((identifier) @target (#eq? @target "second"))
            ((identifier) @target (#eq? @target "first"))
        "#;

        assert_eq!(
            query_targets(Lang::Rust, FUNCTIONS, pattern, 2, || Ok(())),
            Ok(vec![3..8, 17..23])
        );
    }

    #[test]
    fn rejects_queries_over_target_limit() {
        let error = query_targets(Lang::Rust, FUNCTIONS, RUST_NAMES, 1, || Ok(())).unwrap_err();

        assert!(error.contains("1-target limit"), "{error}");
    }

    #[test]
    fn propagates_cancellation() {
        let check = || Err("cancelled".into());

        assert_eq!(
            query_targets(Lang::Rust, RUST_SOURCE, RUST_NAMES, 1, check),
            Err("cancelled".into())
        );
    }

    #[test]
    fn accepts_valid_rust_syntax() {
        assert_eq!(validate_syntax(Lang::Rust, RUST_SOURCE, || Ok(())), Ok(()));
    }

    #[test]
    fn names_the_line_of_the_first_syntax_error() {
        for (lang, source, line) in [
            (Lang::Rust, FUNCTIONS, None),
            (
                Lang::Rust,
                "fn a() {}\nfn b() {\n    let = 1;\n}\n",
                Some(3),
            ),
            // It begins at the comma.
            (Lang::Json, "{\n  \"a\": 1,\n  \"b\" 2\n}\n", Some(2)),
        ] {
            assert_eq!(syntax_error(lang, source, || Ok(())), Ok(line), "{source}");
        }
        let check = || Err("cancelled".into());
        assert!(syntax_error(Lang::Rust, FUNCTIONS, check).is_err());
    }

    #[test]
    fn rejects_invalid_rust_syntax() {
        assert_eq!(
            validate_syntax(Lang::Rust, "fn main( {", || Ok(())),
            Err("source contains syntax errors".into())
        );
    }
}
