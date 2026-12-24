//! The options that select the line, ignore and root rules of the agent's `grep`
//! tool, and the counters for what a search leaves out.

use ocean_search::{
    search_bytes, search_path, ContentMatch, IgnoreRules, LineRule, MemoryOutput, OutputMode,
    PathOptions, PathOutput, PathSearchResult, PatternInterpretation, PatternMode, SearchError,
    SearchOptions,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

fn rust_lines(pattern: &str) -> SearchOptions {
    SearchOptions {
        pattern: pattern.into(),
        line_rule: LineRule::RustLines,
        ..SearchOptions::default()
    }
}

fn content(text: &str, options: &SearchOptions) -> Vec<ContentMatch> {
    match search_bytes(text.as_bytes(), options).unwrap().output {
        MemoryOutput::Content(rows) => rows,
        other => panic!("expected content, got {other:?}"),
    }
}

fn lines(text: &str, options: &SearchOptions) -> Vec<(u64, String)> {
    content(text, options)
        .into_iter()
        .map(|row| (row.line.line_number, row.line.text))
        .collect()
}

#[test]
fn rust_lines_finds_what_str_lines_and_regex_find() {
    for text in [
        "foo\r\n",
        "foo\rbar\n",
        "foo\r",
        "foo\r\r\n",
        "\r\nfoo\r\n\r\nbar\nfoo\r\nbar",
    ] {
        for pattern in [
            "foo$",
            "^bar",
            "foo.bar",
            "foo\\s",
            "foo[^z]bar",
            "foo\\r",
            "^$",
            "",
            "foo\\n?",
            "foo\\r?\\n?bar",
            "foo\\r(?mR:$)",
            // A comment that nothing but the end of the pattern ends.
            "(?x)foo # note",
            "(?x)foo\\n? # note",
            "(?x)# note",
        ] {
            let regex = regex::Regex::new(pattern).unwrap();
            let expected: Vec<_> = (1u64..)
                .zip(text.lines())
                .filter(|(_, line)| regex.is_match(line))
                .map(|(number, line)| (number, line.to_owned()))
                .collect();
            let mut options = rust_lines(pattern);
            assert_eq!(lines(text, &options), expected, "{pattern} in {text:?}");
            options.output_mode = OutputMode::Count;
            assert_eq!(
                search_bytes(text.as_bytes(), &options).unwrap().output,
                MemoryOutput::Count(expected.len() as u64),
                "{pattern} counted in {text:?}"
            );
        }
    }
}

#[test]
fn only_rust_lines_leaves_a_windows_line_ending_out_of_the_line() {
    let found = vec![(1, "foo".to_owned())];
    for (pattern, newline, rust) in [("foo$", vec![], found.clone()), ("foo\\s", found, vec![])] {
        let mut options = rust_lines(pattern);
        assert_eq!(lines("foo\r\n", &options), rust, "{pattern}");
        options.line_rule = LineRule::Newline;
        assert_eq!(lines("foo\r\n", &options), newline, "{pattern}");
    }
}

#[test]
fn a_carriage_return_inside_a_line_ends_nothing() {
    let found = vec![(1, "foo\rbar".to_owned())];
    assert_eq!(lines("foo\rbar\n", &rust_lines("foo.bar")), found);
    assert_eq!(lines("foo\rbar\n", &rust_lines("foo$")), vec![]);
}

#[test]
fn rust_lines_context_and_position() {
    let mut options = rust_lines("foo");
    options.context_before = 1;
    options.context_after = 1;
    let rows = content("a\r\r\nfoo\r\nb\rc\r\n", &options);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].context_before[0].text, "a\r");
    assert_eq!(rows[0].line.text, "foo");
    assert_eq!(rows[0].context_after[0].text, "b\rc");
    assert_eq!(rows[0].match_position, "a\r\n".len() as u64);
}

#[test]
fn a_pattern_with_a_line_break_is_tested_against_one_line() {
    let text = "foo\nbar\n";
    let foo = vec![(1, "foo".to_owned())];
    for (pattern, expected) in [
        ("foo\\n?", foo),
        ("foo\\nbar", vec![]),
        ("foo\nbar", vec![]),
    ] {
        for mode in [PatternMode::Regex, PatternMode::RegexOrLiteral] {
            let mut options = rust_lines(pattern);
            options.pattern_mode = mode;
            let result = search_bytes(text.as_bytes(), &options).unwrap();
            assert_eq!(result.interpretation, PatternInterpretation::Regex);
            assert_eq!(lines(text, &options), expected, "{pattern:?} as {mode:?}");
        }
    }
    let mut literal = rust_lines("foo\nbar");
    literal.pattern_mode = PatternMode::Literal;
    assert_eq!(lines(text, &literal), vec![]);
}

// ---------------------------------------------------------------------------
// Folders.
// ---------------------------------------------------------------------------

/// A folder with these files; each holds `hit` unless it says otherwise.
fn tree(files: &[&str]) -> TempDir {
    let temp = TempDir::new().unwrap();
    for file in files {
        let (path, text) = file.split_once('=').unwrap_or((file, "hit\n"));
        let path = temp.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    temp
}

fn like_grep(root: impl AsRef<Path>) -> PathOptions {
    let mut options = PathOptions::new(root.as_ref(), rust_lines("hit"));
    options.include_hidden = false;
    options.ignore_rules = IgnoreRules::Git;
    options.skip_node_modules = false;
    options.resolve_root = true;
    options
}

fn paths(result: &PathSearchResult) -> Vec<&str> {
    match &result.output {
        PathOutput::Content(rows) => rows
            .iter()
            .map(|row| row.file.display_relative.as_str())
            .collect(),
        other => panic!("expected content, got {other:?}"),
    }
}

#[test]
fn without_the_node_modules_skip_only_ignore_rules_decide() {
    let temp = tree(&[
        "node_modules/a",
        "sub/.ignore=node_modules\n",
        "sub/b",
        "sub/node_modules/c",
    ]);
    let mut options = like_grep(temp.path());
    let result = search_path(&options).unwrap();
    assert_eq!(paths(&result), ["node_modules/a", "sub/b"]);
    options.skip_node_modules = true;
    assert_eq!(paths(&search_path(&options).unwrap()), ["sub/b"]);
}

#[test]
fn a_missing_root_is_an_error() {
    let temp = tree(&[]);
    // An empty path is not the current folder.
    for root in [temp.path().join("missing"), PathBuf::new()] {
        let result = search_path(&like_grep(root));
        assert!(matches!(result, Err(SearchError::Root { .. })));
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use ocean_search::{search_path_with_heartbeat, NativeTypeFilter};
    use std::{
        os::unix::fs::{symlink, PermissionsExt},
        sync::atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn rules_come_from_the_folder_that_the_path_leads_to() {
        let temp = tree(&[
            ".git/HEAD=x",
            "s/pkg/.gitignore=a\n",
            "s/lib/a",
            "real/.gitignore=one\n",
            "real/folder/sub/one",
            "real/folder/sub/two",
            "links/.gitignore=two\n",
        ]);
        symlink("../real/folder", temp.path().join("links/link")).unwrap();
        for (root, found) in [("s/pkg/../lib", "a"), ("links/link/sub", "two")] {
            let result = search_path(&like_grep(temp.path().join(root))).unwrap();
            assert_eq!(paths(&result), [found], "{root}");
        }
    }

    #[test]
    fn a_linked_root_is_searched_and_a_link_below_it_is_not() {
        let temp = tree(&["real/a"]);
        let real = temp.path().canonicalize().unwrap().join("real/a");
        symlink("a", temp.path().join("real/inner")).unwrap();
        symlink("real", temp.path().join("folder")).unwrap();
        symlink("real/a", temp.path().join("file")).unwrap();
        symlink("nowhere", temp.path().join("broken")).unwrap();

        for (root, name) in [("folder", "a"), ("file", "file")] {
            let result = search_path(&like_grep(temp.path().join(root))).unwrap();
            let PathOutput::Content(rows) = &result.output else {
                panic!("expected content")
            };
            assert_eq!(rows.len(), 1, "{root}");
            assert_eq!(rows[0].file.native_relative, Path::new(name));
            assert_eq!(rows[0].file.absolute, real);
        }

        // Name filters see the file name as it was typed.
        let mut file = like_grep(temp.path().join("file"));
        for (glob, found) in [("file", 1), ("a", 0)] {
            file.globs = vec![glob.into()];
            let result = search_path(&file).unwrap();
            assert_eq!(paths(&result).len(), found, "{glob}");
            assert_eq!(result.summary.skipped.filtered, 1 - found as u64);
        }

        let broken = search_path(&like_grep(temp.path().join("broken")));
        assert!(matches!(broken, Err(SearchError::Root { .. })));
    }

    #[test]
    fn a_path_that_leads_through_a_file_is_an_error() {
        let temp = tree(&["file", "lib/a"]);
        for root in ["file/../lib", "file/", "file/."] {
            let result = search_path(&like_grep(temp.path().join(root)));
            assert!(
                matches!(result, Err(SearchError::Root { .. })),
                "{root}: {result:?}"
            );
        }
    }

    #[test]
    fn links_to_files_are_counted() {
        let temp = tree(&["real/a", ".ignore=ignored\n"]);
        for (link, target) in [
            ("linked.rs", "real/a"),
            ("folder.rs", "real"),
            ("broken.rs", "nowhere"),
            (".hidden.rs", "real/a"),
            ("ignored", "real/a"),
        ] {
            symlink(target, temp.path().join(link)).unwrap();
        }
        let mut options = like_grep(temp.path());
        let linked = |options: &PathOptions| {
            let summary = search_path(options).unwrap().summary;
            assert_eq!(summary.skipped.symlinks, 0);
            assert_eq!(summary.skipped.filtered, 0);
            summary.skipped.linked_files
        };
        assert_eq!(linked(&options), 1);
        assert_eq!(paths(&search_path(&options).unwrap()), ["real/a"]);
        options.globs = vec!["*.rs".into()];
        assert_eq!(linked(&options), 1);
        options.globs = vec!["*.ts".into()];
        assert_eq!(linked(&options), 0);

        options.globs.clear();
        options.type_filter = Some(NativeTypeFilter::new(["ts".into()], []));
        let skipped = search_path(&options).unwrap().summary.skipped;
        assert_eq!(skipped.linked_files, 0);
        assert_eq!(skipped.filtered, 1, "the file, but no link");
    }

    #[test]
    fn an_unreadable_folder_is_counted_and_the_rest_is_searched() {
        // Root can read every folder.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let temp = tree(&["a", "locked/b", "z"]);
        let locked = temp.path().join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let results = [temp.path(), &locked].map(|root| search_path(&like_grep(root)));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        for (result, found) in results.into_iter().zip([vec!["a", "z"], vec![]]) {
            let result = result.unwrap();
            assert_eq!(paths(&result), found);
            assert_eq!(result.summary.skipped.directory_errors, 1);
        }
    }

    /// Swap the only file for a link at the first heartbeat, at the second, and
    /// so on. The search counts a link or reads the old file, never the new one.
    #[test]
    fn a_file_replaced_by_a_link_is_never_read_through_it() {
        let (mut listed_as_link, mut refused, mut read) = (0, 0, 0);
        for swap_at in 0.. {
            let temp = tree(&["root/file=hit old\n", "target=hit new\n"]);
            let file = temp.path().join("root/file");
            let beats = AtomicUsize::new(0);
            let result = search_path_with_heartbeat(&like_grep(temp.path().join("root")), &|| {
                if beats.fetch_add(1, Ordering::SeqCst) == swap_at {
                    fs::remove_file(&file).unwrap();
                    symlink("../target", &file).unwrap();
                }
                Ok(())
            })
            .unwrap();
            if beats.load(Ordering::SeqCst) <= swap_at {
                break;
            }
            let PathOutput::Content(rows) = &result.output else {
                panic!("expected content")
            };
            assert!(rows.iter().all(|row| row.matched.line.text == "hit old"));
            let skipped = result.summary.skipped;
            assert_eq!(
                skipped.linked_files + skipped.symlinks + rows.len() as u64,
                1,
                "swapped at heartbeat {swap_at}"
            );
            listed_as_link += skipped.linked_files;
            refused += skipped.symlinks;
            read += rows.len();
        }
        assert!(listed_as_link > 0 && refused > 0 && read > 0);
    }
}
