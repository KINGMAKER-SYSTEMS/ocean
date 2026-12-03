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

fn parse(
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
    let tree = tree.ok_or("Tree-sitter returned no parse")?;
    if tree.root_node().has_error() {
        return Err("source contains syntax errors".into());
    }
    Ok(tree)
}

fn cancellation(check: &impl Fn() -> Result<(), String>) -> ControlFlow<()> {
    if check().is_ok() {
        ControlFlow::Continue(())
    } else {
        ControlFlow::Break(())
    }
}
