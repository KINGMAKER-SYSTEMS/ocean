//! `grep` on the `ocean-search` engine, and the options that it adds to the tool.
//!
//! It must be no less strict than the classic search about which files it may
//! read. `tests/search_parity.rs` compares what the two find and lists every
//! accepted difference.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::{Component, Path};

use ocean_search::{
    visit_path_matches, ContentMatch, IgnoreRules, Interruption, LineRule, OutputMode, PathEvent,
    PathOptions, PatternMode, SearchError, SearchLimits, SearchOptions, SearchSummary,
    SkipCounters, TextLine, Wanted,
};
use serde_json::{json, Value};

use super::grep::{clip_line, MAX_FILE_BYTES};
use super::result_window::{ResultWindow, PREVIEW_BYTES};

const MAX_CONTEXT: u64 = 20;

/// Half a page. A match that fits on no page would hide the matches after it.
const MAX_RECORD_BYTES: usize = PREVIEW_BYTES / 2;

/// Add the parameters that only this engine has.
pub(super) fn add_options(properties: &mut Value) {
    properties["glob"] = json!({
        "type": "string",
        "description": "Search only files that match: *.rs at any depth, or src/**/*.rs relative to path",
    });
    properties["context"] = json!({
        "type": "integer",
        "minimum": 0,
        "maximum": MAX_CONTEXT,
        "default": 0,
        "description": "Lines to show before and after each match",
    });
    properties["ignore_case"] = json!({"type": "boolean", "default": false});
    properties["output"] = json!({
        "type": "string",
        "enum": ["lines", "files", "counts"],
        "default": "lines",
        "description": "lines: matching lines; files: paths of files with a match; counts: path:number of matching lines. With files or counts, max_matches and offset count files",
    });
}

/// The value of an option, if there is one. `read` returns `None` for a value
/// that it cannot use.
fn option<'a, T>(
    args: &'a Value,
    name: &str,
    expected: &str,
    read: impl FnOnce(&'a Value) -> Option<T>,
) -> Result<Option<T>, String> {
    args.get(name)
        .filter(|value| !value.is_null())
        .map(|value| read(value).ok_or_else(|| format!("'{name}' must be {expected}")))
        .transpose()
}

/// What a call of the tool asks for, under the line, ignore and root rules of
/// the classic search.
pub(super) fn request(
    args: &Value,
    root: &Path,
    pattern: &str,
    literal: bool,
    window: &mut ResultWindow,
) -> Result<PathOptions, String> {
    let glob = option(args, "glob", "a string", Value::as_str)?;
    if let Some(glob) = glob.filter(|glob| glob.starts_with('!')) {
        let error = SearchError::Glob {
            pattern: glob.into(),
            message: "exclusions are not supported".into(),
        };
        return Err(error.to_string());
    }
    let context = option(args, "context", "a non-negative integer", Value::as_u64)?.unwrap_or(0);
    if context > MAX_CONTEXT {
        window.note(&format!("(context reduced to {MAX_CONTEXT} lines)"));
    }
    let context = context.min(MAX_CONTEXT) as usize;
    let ignore_case = option(args, "ignore_case", "true or false", Value::as_bool)?;
    let output_mode = option(
        args,
        "output",
        "lines, files or counts",
        |value| match value.as_str()? {
            "lines" => Some(OutputMode::Content),
            "files" => Some(OutputMode::FilesWithMatches),
            "counts" => Some(OutputMode::Count),
            _ => None,
        },
    )?;
    let limits = SearchLimits {
        max_pattern_bytes: 1024 * 1024,
        max_file_bytes: MAX_FILE_BYTES as usize,
        max_line_bytes: MAX_FILE_BYTES as usize,
        max_candidates: Some(250_000),
        // From 256 files on, several are searched at a time. The engine holds at
        // most a quarter of a million lines for them, context included. A file
        // with more matches or text than its share is read again and loses nothing.
        path_window: 256,
        max_matches_per_file: 250_000 / 256 / (2 * context + 1),
        max_result_text_bytes: 32 * 1024 * 1024,
        ..SearchLimits::default()
    };
    let search = SearchOptions {
        pattern: pattern.to_owned(),
        pattern_mode: if literal {
            PatternMode::Literal
        } else {
            PatternMode::Regex
        },
        output_mode: output_mode.unwrap_or(OutputMode::Content),
        ignore_case: ignore_case.unwrap_or(false),
        line_rule: LineRule::RustLines,
        context_before: context,
        context_after: context,
        limits,
        ..SearchOptions::default()
    };
    Ok(PathOptions {
        globs: glob.map(str::to_owned).into_iter().collect(),
        include_hidden: false,
        ignore_rules: IgnoreRules::Git,
        skip_node_modules: false,
        resolve_root: true,
        ..PathOptions::new(root, search)
    })
}

/// Search every file below the root, or the root itself when it is a file. An
/// error of `check` ends the search. Also returns what `details.search` says
/// about it.
pub(super) fn search(
    request: &PathOptions,
    cwd: Option<&Path>,
    mut window: ResultWindow,
    check: impl Fn() -> Result<(), String> + Sync,
) -> Result<(ResultWindow, Value), String> {
    let root = shown_path(&request.root, cwd);
    let root_is_file = request.root.is_file();
    let mut wanted = Wanted::AsRequested;
    let found = visit_path_matches(request, &|| check().map_err(Interruption), |event| {
        let (PathEvent::Match { file, .. } | PathEvent::FileDone { file, .. }) = event;
        let path = || {
            if root_is_file {
                Cow::Borrowed(root)
            } else {
                Cow::Owned(root.join(&file.native_relative))
            }
        };
        match event {
            PathEvent::Match { matched, .. } => push_match(&mut window, path, &matched),
            PathEvent::FileDone { matches, .. } => match request.search.output_mode {
                OutputMode::Content => {
                    if wanted == Wanted::Counts {
                        window.count(matches);
                    } else if window.only_counts() {
                        wanted = Wanted::Counts;
                    }
                }
                OutputMode::FilesWithMatches => {
                    let row = || format!("{}\n", path().display());
                    window.push(row, row);
                }
                OutputMode::Count => {
                    let row = || format!("{}:{matches}\n", path().display());
                    window.push(row, row);
                }
            },
        }
        wanted
    });
    let summary = match found {
        Ok(found) => found.summary,
        // These come before the first match.
        Err(SearchError::Root { .. } | SearchError::Walk(_)) => SearchSummary {
            skipped: SkipCounters {
                directory_errors: 1,
                ..SkipCounters::default()
            },
            ..SearchSummary::default()
        },
        // Whatever was collected so far goes with the window.
        Err(error) => return Err(error.to_string()),
    };
    let SkipCounters {
        binary,
        oversized,
        vanished,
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
    } else if !request.globs.is_empty() && summary.candidates + linked_files == 0 {
        window.note("(no file matches the glob; hidden and ignored files are left out)");
    }
    let skipped: Vec<_> = [
        (linked_files, "symlinked"),
        (binary, "binary"),
        (oversized, "over 4 MiB"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, kind)| format!("{count} {kind}"))
    .collect();
    if !skipped.is_empty() {
        window.note(&format!("(skipped files: {})", skipped.join(", ")));
    }
    let details = json!({
        "engine": "native",
        "files_searched": summary.files_searched,
        "skipped": {
            "binary": binary,
            "oversized": oversized,
            "vanished": vanished,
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

/// A path inside the session folder is shown relative to it.
fn shown_path<'a>(path: &'a Path, cwd: Option<&Path>) -> &'a Path {
    cwd.and_then(|cwd| path.strip_prefix(cwd).ok())
        .filter(|inside| !inside.components().any(|part| part == Component::ParentDir))
        .unwrap_or(path)
}

/// Record a match with its context, whole for recovery. The page gets clipped
/// lines, and of a record that is still too large only those nearest the match.
fn push_match<'a>(
    window: &mut ResultWindow,
    path: impl Fn() -> Cow<'a, Path>,
    matched: &ContentMatch,
) {
    let record = |before: &[TextLine], after: &[TextLine], text: fn(&str) -> Cow<'_, str>| {
        let path = path();
        let path = path.display();
        let mut record = String::new();
        let mut row = |mark: char, line: &TextLine| {
            let (number, text) = (line.line_number, text(&line.text));
            let _ = writeln!(record, "{path}{mark}{number}{mark}{text}");
        };
        before.iter().for_each(|line| row('-', line));
        row(':', &matched.line);
        after.iter().for_each(|line| row('-', line));
        record
    };
    let (mut before, mut after) = (&matched.context_before[..], &matched.context_after[..]);
    let whole = || {
        record(&matched.context_before, &matched.context_after, |text| {
            text.into()
        })
    };
    window.push(whole, || {
        let mut preview = record(before, after, clip_line);
        while preview.len() > MAX_RECORD_BYTES && !(before.is_empty() && after.is_empty()) {
            if before.len() >= after.len() {
                before = &before[1..];
            } else {
                after = &after[..after.len() - 1];
            }
            preview = record(before, after, clip_line) + "[context shortened]\n";
        }
        preview
    });
}

#[cfg(test)]
mod tests {
    use std::{
        fs, iter,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
    };

    use proptest::{collection::vec, prelude::*, sample::select};
    use tempfile::TempDir;

    use super::*;
    use crate::artifacts::{new_shared, SharedArtifacts};
    use crate::capability::{BuiltinProvider, CapabilityRegistry, SessionContext};
    use crate::tools::grep::{GrepTool, SearchEngine};
    use crate::types::{AgentTool, AgentToolResult};

    fn folder(files: &[(&str, &str)]) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        dir
    }

    /// Search for `needle` in a session whose folder is `dir`.
    fn call(
        dir: &TempDir,
        options: &Value,
        artifacts: SharedArtifacts,
    ) -> Result<AgentToolResult, String> {
        let tool = GrepTool::for_cwd(dir.path().into())
            .with_engine(SearchEngine::Native)
            .with_artifacts(artifacts);
        let mut args = options.clone();
        args["pattern"] = json!("needle");
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(tool.execute("test", args))
    }

    fn text(dir: &TempDir, options: Value) -> String {
        let result = call(dir, &options, new_shared()).unwrap();
        result.content[0].as_text().unwrap().to_owned()
    }

    #[test]
    fn each_option_does_its_part() {
        let dir = folder(&[
            ("a.rs", "one\nneedle\nthree\nNeedle\n"),
            ("b.md", "needle\n"),
            ("other.rs", "other\n"),
            ("src/c.rs", "needle\nneedle\n"),
        ]);
        let plain = "a.rs:2:needle\nb.md:1:needle\nsrc/c.rs:1:needle\nsrc/c.rs:2:needle\n";
        for (options, expected) in [
            (json!({}), plain),
            (
                json!({"glob": "*.rs"}),
                "a.rs:2:needle\nsrc/c.rs:1:needle\nsrc/c.rs:2:needle\n",
            ),
            (
                json!({"glob": "src/*.{rs,md}"}),
                "src/c.rs:1:needle\nsrc/c.rs:2:needle\n",
            ),
            (
                json!({"context": 1}),
                "a.rs-1-one\na.rs:2:needle\na.rs-3-three\n\
                 b.md:1:needle\nsrc/c.rs:1:needle\nsrc/c.rs:2:needle\n",
            ),
            (
                json!({"ignore_case": true}),
                "a.rs:2:needle\na.rs:4:Needle\n\
                 b.md:1:needle\nsrc/c.rs:1:needle\nsrc/c.rs:2:needle\n",
            ),
            (json!({"output": "files"}), "a.rs\nb.md\nsrc/c.rs\n"),
            (json!({"output": "counts"}), "a.rs:1\nb.md:1\nsrc/c.rs:2\n"),
            (
                json!({"output": "counts", "ignore_case": true, "glob": "*.rs", "context": 1}),
                "a.rs:2\nsrc/c.rs:2\n",
            ),
            // How some models leave an option out.
            (
                json!({"glob": "", "context": null, "ignore_case": null, "output": null}),
                plain,
            ),
        ] {
            assert_eq!(text(&dir, options.clone()), expected, "{options}");
        }
        for output in ["files", "counts"] {
            let options = json!({"output": output, "offset": 2, "max_matches": 1});
            let page = call(&dir, &options, new_shared()).unwrap();
            assert_eq!(page.details["records"]["total"], 3, "{output}");
            assert_eq!(page.details["records"]["next_offset"], 3, "{output}");
        }
    }

    #[test]
    fn an_option_that_cannot_be_used_is_an_error() {
        let dir = folder(&[("a.txt", "needle\n")]);
        for (options, error) in [
            (
                json!({"glob": "[a"}),
                "glob error in '[a': unclosed character class; missing ']'",
            ),
            (
                json!({"glob": "!*.md"}),
                "glob error in '!*.md': exclusions are not supported",
            ),
            (json!({"glob": ["*.rs"]}), "'glob' must be a string"),
            (
                json!({"context": -1}),
                "'context' must be a non-negative integer",
            ),
            (
                json!({"ignore_case": "yes"}),
                "'ignore_case' must be true or false",
            ),
            (
                json!({"output": "count"}),
                "'output' must be lines, files or counts",
            ),
        ] {
            assert_eq!(call(&dir, &options, new_shared()).unwrap_err(), error);
        }
    }

    #[test]
    fn a_glob_without_a_file_is_not_taken_for_an_absent_pattern() {
        let dir = folder(&[
            ("src/a.rs", "needle\n"),
            ("b.md", "other\n"),
            (".hidden/c.py", "needle\n"),
        ]);
        for options in [
            json!({"glob": "./src/*.rs"}),
            json!({"glob": "*.rs", "path": "b.md"}),
            json!({"glob": "*.py"}),
        ] {
            assert_eq!(
                text(&dir, options),
                "(no matches)\n(no file matches the glob; hidden and ignored files are left out)"
            );
        }
        assert_eq!(text(&dir, json!({"glob": "*.md"})), "(no matches)");
        let missing = text(&dir, json!({"path": "missing", "glob": "*.rs"}));
        assert!(missing.ends_with("; capture incomplete (walk_io)]"));
    }

    #[cfg(unix)]
    #[test]
    fn a_backslash_in_a_glob_makes_the_next_character_count_as_itself() {
        let dir = folder(&[
            ("app/[id]/page.tsx", "needle\n"),
            ("app/i/page.tsx", "needle\n"),
            ("a{b}.txt", "needle\n"),
        ]);
        for (glob, found) in [
            (r"app/\[id\]/page.tsx", "app/[id]/page.tsx\n"),
            ("app/[id]/page.tsx", "app/i/page.tsx\n"),
            (r"a\{b\}.txt", "a{b}.txt\n"),
        ] {
            let options = json!({"glob": glob, "output": "files"});
            assert_eq!(text(&dir, options), found, "{glob}");
        }
    }

    /// Each search may hold this much in memory, however much it finds.
    #[test]
    fn a_window_has_at_most_a_quarter_of_a_million_lines() {
        for context in 0..=MAX_CONTEXT {
            let mut window = ResultWindow::new(1, 200, false);
            let options = json!({"context": context});
            let request = request(&options, Path::new("."), "needle", false, &mut window).unwrap();
            let limits = request.search.limits;
            let lines_per_match = 2 * context as usize + 1;
            let lines = limits.path_window * limits.max_matches_per_file * lines_per_match;
            assert!((240_000..=250_000).contains(&lines), "{context}: {lines}");
            assert_eq!(limits.max_result_text_bytes, 32 * 1024 * 1024);
        }
    }

    /// Editors and builds replace files all the time. At each check of the search
    /// in turn, `b` is deleted.
    #[test]
    fn a_file_that_disappears_leaves_the_result_complete() {
        let mut vanished = 0;
        for last in 0.. {
            let dir = folder(&[("a", "needle\n"), ("b", "needle\n"), ("c", "needle\n")]);
            let mut window = ResultWindow::new(1, 200, false);
            let mut options =
                request(&json!({}), dir.path(), "needle", false, &mut window).unwrap();
            options.search.limits.path_window = 1;
            let checks = AtomicUsize::new(0);
            let delete_b = || {
                if checks.fetch_add(1, Ordering::Relaxed) == last {
                    fs::remove_file(dir.path().join("b")).unwrap();
                }
                Ok(())
            };
            let (window, details) = search(&options, Some(dir.path()), window, delete_b).unwrap();
            let result = window.finish("grep", None, "", "");
            let text = result.content[0].as_text().unwrap();
            let without_b = "a:1:needle\nc:1:needle\n";
            assert!(
                text == without_b || text == "a:1:needle\nb:1:needle\nc:1:needle\n",
                "{text}"
            );
            vanished += details["skipped"]["vanished"].as_u64().unwrap();
            if checks.into_inner() <= last {
                break;
            }
        }
        assert!(vanished > 0);
    }

    /// Counting a match takes one check of the search, and delivering it a second.
    #[test]
    fn matches_that_are_neither_shown_nor_saved_are_not_delivered() {
        const MATCHES: usize = 900;
        let dir = folder(&[("a", "needle\n"), ("b", &"needle\n".repeat(MATCHES))]);
        let mut window = ResultWindow::new(1, 1, false);
        let mut options = request(&json!({}), dir.path(), "needle", false, &mut window).unwrap();
        options.search.limits.path_window = 1;
        let checks = AtomicUsize::new(0);
        let check = || {
            checks.fetch_add(1, Ordering::Relaxed);
            Ok(())
        };
        let (window, _) = search(&options, Some(dir.path()), window, check).unwrap();
        let result = window.finish("grep", None, "", "");
        assert_eq!(result.details["records"]["total"], MATCHES + 1);
        let checks = checks.into_inner();
        assert!(checks < 2 * MATCHES, "{checks}");
    }

    /// The records for one file: every match with the lines around it, but each
    /// line only once, with the first match that is near enough.
    fn records(lines: &[&str], context: usize) -> Vec<String> {
        let matches: Vec<_> = (0..lines.len())
            .filter(|&line| lines[line].contains("needle"))
            .collect();
        let mut free = 0;
        let mut records = Vec::new();
        for (index, &matched) in matches.iter().enumerate() {
            let next = matches.get(index + 1).copied().unwrap_or(lines.len());
            let start = free.max(matched.saturating_sub(context));
            free = next.min(matched + context + 1);
            let row = |line| {
                let mark = if line == matched { ':' } else { '-' };
                format!("a.txt{mark}{}{mark}{}\n", line + 1, lines[line])
            };
            records.push((start..free).map(row).collect());
        }
        records
    }

    fn one_file(lines: &[&str]) -> TempDir {
        folder(&[("a.txt", &(lines.join("\n") + "\n"))])
    }

    /// Follow the offsets and check that each page has the next records whole.
    fn check_pages(dir: &TempDir, options: Value, records: &[String]) {
        let mut offset = 1;
        loop {
            let mut options = options.clone();
            options["offset"] = json!(offset);
            let page = call(dir, &options, new_shared()).unwrap();
            let shown = &page.details["records"]["shown"];
            let [start, end] = ["start", "end"].map(|key| shown[key].as_u64().unwrap() as usize);
            assert_eq!(start, offset);
            let text = page.content[0].as_text().unwrap();
            let rows = text
                .split_once("\n[records ")
                .map_or(text, |(rows, _)| rows);
            assert_eq!(rows, records[start - 1..end - 1].concat());
            match page.details["records"]["next_offset"].as_u64() {
                Some(next) => offset = next as usize,
                None => return assert_eq!(end, records.len() + 1),
            }
            assert!(offset > start);
        }
    }

    #[test]
    fn every_match_of_a_file_with_many_is_on_one_page() {
        let around = || iter::repeat_n("other", 20);
        let lines: Vec<_> = (0..763)
            .flat_map(|_| around().chain(["needle"]).chain(around()))
            .collect();
        let dir = one_file(&lines);
        let records = records(&lines, 20);
        assert_eq!(records.len(), 763);
        check_pages(&dir, json!({"context": 20}), &records);
        assert_eq!(text(&dir, json!({"output": "counts"})), "a.txt:763\n");
    }

    proptest! {
        #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::with_cases(64) })]
        #[test]
        fn random_matches_keep_their_context_over_pages(
            mut lines in vec(select(&["needle", "other", "", "x\r"][..]), 0..200),
            context in 0..=20usize,
            limit in 1..=20usize,
        ) {
            lines.push("needle");
            let dir = one_file(&lines);
            // A line that ends in `\r\n` is shown without either.
            let lines: Vec<_> = lines.iter().map(|line| line.trim_end()).collect();
            let options = json!({"context": context, "max_matches": limit});
            check_pages(&dir, options, &records(&lines, context));
        }
    }

    #[test]
    fn a_large_record_keeps_the_lines_nearest_to_its_match() {
        let long = "€".repeat(500);
        for (before, after, kept_before, kept_after) in
            [(20, 20, 3, 3), (1, 20, 1, 5), (20, 1, 5, 1), (20, 0, 6, 0)]
        {
            let around = |count| iter::repeat_n(long.as_str(), count);
            let mut lines: Vec<_> = around(before)
                .chain(["needle"])
                .chain(around(after))
                .collect();
            lines.push("needle");
            let dir = one_file(&lines);
            let artifacts = new_shared();
            let options = json!({"context": 20, "max_matches": 1});
            let page = call(&dir, &options, artifacts.clone()).unwrap();
            let text = page.content[0].as_text().unwrap();
            let (shown, _) = text.split_once("\n[records ").unwrap();
            let whole = records(&lines, 20);
            let rows: Vec<_> = whole[0].split_inclusive('\n').collect();
            let kept = rows[before - kept_before..=before + kept_after].concat();
            assert_eq!(shown, kept + "[context shortened]\n");
            assert!(shown.len() <= MAX_RECORD_BYTES);
            assert_eq!(page.details["records"]["next_offset"], 2);

            let id = page.details["records"]["recovery"]["id"].as_str().unwrap();
            let store = artifacts.lock().unwrap();
            assert_eq!(store.get(id).unwrap().bytes, whole.concat().as_bytes());

            let next = call(&dir, &json!({"context": 20, "offset": 2}), new_shared()).unwrap();
            assert!(next.content[0].as_text().unwrap().starts_with(&whole[1]));
        }
    }

    #[test]
    fn more_context_than_20_lines_is_reduced_with_a_note() {
        let around = || iter::repeat_n("other", 30);
        let lines: Vec<_> = around().chain(["needle"]).chain(around()).collect();
        assert_eq!(
            text(&one_file(&lines), json!({"context": 21})),
            records(&lines, 20).concat() + "\n(context reduced to 20 lines)"
        );
    }

    #[test]
    fn skipped_files_are_counted_in_one_line() {
        let dir = folder(&[("a.txt", "needle\n")]);
        assert_eq!(text(&dir, json!({})), "a.txt:1:needle\n");
        fs::write(dir.path().join("binary"), b"needle\0\xff").unwrap();
        for large in ["large", "larger"] {
            let file = fs::File::create(dir.path().join(large)).unwrap();
            file.set_len(MAX_FILE_BYTES + 1).unwrap();
        }
        assert_eq!(
            text(&dir, json!({})),
            "a.txt:1:needle\n\n(skipped files: 1 binary, 2 over 4 MiB)"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_file_is_counted_and_not_searched() {
        let dir = folder(&[("a.txt", "other\n")]);
        assert_eq!(text(&dir, json!({})), "(no matches)");
        std::os::unix::fs::symlink("a.txt", dir.path().join("link.md")).unwrap();
        for options in [json!({}), json!({"glob": "*.md"})] {
            assert_eq!(
                text(&dir, options),
                "(no matches)\n(skipped files: 1 symlinked)"
            );
        }
    }

    /// Only a path inside the session folder is shown relative to it, and `read`
    /// opens either kind.
    #[tokio::test]
    async fn read_opens_the_paths_that_grep_shows() {
        let dir = folder(&[("in/sub/a.txt", "needle\n"), ("out/b.txt", "needle\n")]);
        let cwd = dir.path().join("in");
        let context = SessionContext {
            cwd: cwd.clone(),
            session_id: Some("paths".into()),
            ..SessionContext::default()
        };
        let provider = BuiltinProvider::new().with_search_engine(SearchEngine::Native);
        let tools = CapabilityRegistry::new(vec![Arc::new(provider)])
            .tools_for_session(&context)
            .await;
        let run = |name: &'static str, args: Value| {
            let tool = tools.iter().find(|tool| tool.name() == name).unwrap();
            async move {
                let result = tool.execute("test", args).await.unwrap();
                result.content[0].as_text().unwrap().to_owned()
            }
        };
        let absolute = |path: &str| cwd.join(path).display().to_string();
        for (path, expected) in [
            (".".into(), "sub/a.txt".into()),
            ("sub/".into(), "sub/a.txt".into()),
            ("sub/a.txt".into(), "sub/a.txt".into()),
            (absolute(""), "sub/a.txt".into()),
            (absolute("sub"), "sub/a.txt".into()),
            ("../out".into(), absolute("../out/b.txt")),
            (absolute("../out/b.txt"), absolute("../out/b.txt")),
        ] {
            let args = json!({"pattern": "needle", "path": path, "output": "files"});
            assert_eq!(run("grep", args).await, format!("{expected}\n"), "{path}");
            assert!(run("read", json!({"path": expected}))
                .await
                .contains("needle"));
        }
    }
}
