//! `grep` on the `ocean-search` engine.
//!
//! It must be no less strict than the classic search about which files it may
//! read. `tests/search_parity.rs` compares what the two find and lists every
//! accepted difference.

use std::borrow::Cow;
use std::path::Path;

use ocean_search::{
    visit_path_matches, IgnoreRules, Interruption, LineRule, PathEvent, PathOptions, PatternMode,
    SearchError, SearchLimits, SearchOptions, SearchSummary, SkipCounters,
};
use serde_json::{json, Value};

use super::grep::{push_match, MAX_FILE_BYTES};
use super::result_window::ResultWindow;
use super::walk_control::WalkControl;

/// Search every file below `path`, or `path` itself when it is a file. Also
/// returns what `details.search` says about the search.
pub(super) fn search(
    path: &Path,
    pattern: &str,
    literal: bool,
    mut window: ResultWindow,
    control: &WalkControl,
) -> Result<(ResultWindow, Value), String> {
    let root_is_file = path.is_file();
    let found = visit_path_matches(
        &options(path, pattern, literal),
        &|| control.check().map_err(Interruption),
        |event| {
            if let PathEvent::Match { file, matched } = event {
                let path = if root_is_file {
                    Cow::Borrowed(path)
                } else {
                    Cow::Owned(path.join(&file.native_relative))
                };
                push_match(
                    &mut window,
                    &path,
                    matched.line.line_number,
                    &matched.line.text,
                );
            }
        },
    );
    let summary = match found {
        Ok(found) => found.summary,
        // These come before the first match.
        Err(SearchError::Root { .. } | SearchError::Walk(_)) => {
            window.fail("walk_io");
            SearchSummary::default()
        }
        // Whatever was collected so far goes with the window.
        Err(error) => return Err(error.to_string()),
    };
    let SkipCounters {
        binary,
        oversized,
        open_errors,
        read_errors,
        not_regular,
        symlinks,
        special,
        search_errors,
        filtered,
        directory_errors,
        linked_files,
    } = summary.skipped;
    if open_errors + read_errors + search_errors + directory_errors > 0 {
        window.fail("walk_io");
    }
    let details = json!({
        "engine": "native",
        "files_searched": summary.files_searched,
        "skipped": {
            "binary": binary,
            "oversized": oversized,
            "open_errors": open_errors,
            "read_errors": read_errors,
            "not_regular": not_regular,
            "symlinks": symlinks,
            "special": special,
            "search_errors": search_errors,
            "filtered": filtered,
            "directory_errors": directory_errors,
            "linked_files": linked_files,
        },
    });
    Ok((window, details))
}

/// The line, ignore and root rules of the classic search.
fn options(path: &Path, pattern: &str, literal: bool) -> PathOptions {
    let limits = SearchLimits {
        max_pattern_bytes: 1024 * 1024,
        max_file_bytes: MAX_FILE_BYTES as usize,
        max_line_bytes: MAX_FILE_BYTES as usize,
        max_candidates: Some(250_000),
        // From 256 files on, the walker works on several at a time. A file with
        // more matches or text than its share is read again and loses nothing.
        path_window: 256,
        max_matches_per_file: 95,
        max_result_text_bytes: 128 * 1024 * 1024,
        ..SearchLimits::default()
    };
    let search = SearchOptions {
        pattern: pattern.to_owned(),
        pattern_mode: if literal {
            PatternMode::Literal
        } else {
            PatternMode::Regex
        },
        line_rule: LineRule::RustLines,
        limits,
        ..SearchOptions::default()
    };
    PathOptions {
        include_hidden: false,
        ignore_rules: IgnoreRules::Git,
        skip_node_modules: false,
        resolve_root: true,
        ..PathOptions::new(path, search)
    }
}
