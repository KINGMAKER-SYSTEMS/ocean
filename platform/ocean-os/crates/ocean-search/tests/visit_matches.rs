//! `visit_path_matches`, which delivers every match, and `max_candidates`.

use ocean_search::{
    search_path, visit_path_matches, ContentMatch, FileContentMatch, FileCount, IgnoreRules,
    Interruption, LineRule, OutputMode, PathEvent, PathOptions, PathOutput, PathVisitResult,
    SearchError, SearchLimits, SearchOptions, SkipCounters, Wanted,
};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};
use tempfile::TempDir;

/// A folder with these files.
fn tree(files: &[(&str, &str)]) -> TempDir {
    let temp = TempDir::new().unwrap();
    for (path, text) in files {
        let path = temp.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    temp
}

fn hits(root: &Path) -> PathOptions {
    PathOptions::new(
        root,
        SearchOptions {
            pattern: "hit".into(),
            ..SearchOptions::default()
        },
    )
}

struct Visited {
    result: PathVisitResult,
    rows: Vec<FileContentMatch>,
    files: Vec<FileCount>,
}

/// Collect every event. A file's matches must come right before its `FileDone`.
fn visit(options: &PathOptions) -> Visited {
    let mut rows = Vec::<FileContentMatch>::new();
    let mut files = Vec::new();
    let mut finished = 0;
    let result = visit_path_matches(options, &|| Ok(()), |event| {
        match event {
            PathEvent::Match { file, matched } => rows.push(FileContentMatch {
                file: file.clone(),
                matched,
            }),
            PathEvent::FileDone { file, matches } => {
                if options.search.output_mode == OutputMode::Content {
                    assert_eq!(rows.len() - finished, matches as usize);
                    assert!(rows[finished..].iter().all(|row| row.file == *file));
                }
                finished = rows.len();
                files.push(FileCount {
                    file: file.clone(),
                    count: matches,
                });
            }
        }
        Wanted::AsRequested
    })
    .unwrap();
    assert_eq!(rows.len(), finished);
    Visited {
        result,
        rows,
        files,
    }
}

fn counts(visited: &Visited) -> Vec<(&str, u64)> {
    visited
        .files
        .iter()
        .map(|file| (file.file.display_relative.as_str(), file.count))
        .collect()
}

fn line_numbers(rows: &[FileContentMatch], path: &str) -> Vec<u64> {
    rows.iter()
        .filter(|row| row.file.display_relative == path)
        .map(|row| row.matched.line.line_number)
        .collect()
}

/// A visit with these options finds, in every output mode, what `search_path`
/// finds with `limits` that cut nothing.
fn assert_same_as_search_path(options: &PathOptions, limits: &SearchLimits) {
    for mode in [
        OutputMode::Content,
        OutputMode::Count,
        OutputMode::FilesWithMatches,
    ] {
        let mut options = options.clone();
        options.search.output_mode = mode;
        let visited = visit(&options);
        options.search.limits = limits.clone();
        let expected = search_path(&options).unwrap();
        assert!(expected.summary.units_returned > 0 && !expected.summary.limit_reached);
        assert_eq!(visited.result.summary, expected.summary, "{mode:?}");
        assert_eq!(visited.result.interpretation, expected.interpretation);
        match expected.output {
            PathOutput::Content(rows) => assert_eq!(visited.rows, rows),
            PathOutput::Count(files) => assert_eq!(visited.files, files),
            PathOutput::FilesWithMatches(files) => {
                assert!(visited.files.iter().all(|file| file.count == 1));
                let visited = visited.files.iter().map(|file| &file.file);
                assert!(visited.eq(files.iter().map(|file| &file.file)));
            }
        }
    }
}

#[test]
fn max_candidates_sets_its_own_limit_on_files() {
    let temp = TempDir::new().unwrap();
    for index in 0..10_001 {
        let text = if index % 5_000 == 0 {
            "hit\n"
        } else {
            "miss\n"
        };
        fs::write(temp.path().join(format!("{index:05}")), text).unwrap();
    }
    let mut options = hits(temp.path());
    // Large enough for the windows to run in parallel.
    options.search.limits.path_window = 512;
    let refused = |options: &PathOptions| match search_path(options) {
        Err(SearchError::InvalidRequest(message)) => message,
        other => panic!("expected an invalid request, got {other:?}"),
    };
    assert!(refused(&options).contains("max_global_items"));
    options.search.limits.max_candidates = Some(10_000);
    assert!(refused(&options).contains("10000 files to search; search a narrower folder"));

    options.search.limits.max_candidates = Some(10_001);
    let found = search_path(&options).unwrap();
    assert_eq!(found.summary.files_searched, 10_001);
    let visited = visit(&options);
    assert_eq!(visited.result.summary, found.summary);
    assert_eq!(counts(&visited), [("00000", 1), ("05000", 1), ("10000", 1)]);
}

#[test]
fn max_candidates_has_a_ceiling() {
    let temp = tree(&[("a", "hit\n")]);
    let mut options = hits(temp.path());
    for (max, valid) in [(0, false), (1, true), (1_000_000, true), (1_000_001, false)] {
        options.search.limits.max_candidates = Some(max);
        let result = search_path(&options);
        assert_eq!(result.is_ok(), valid, "{max}");
        assert!(valid || matches!(result, Err(SearchError::InvalidLimits(_))));
    }
}

#[test]
fn a_visit_delivers_what_search_path_returns() {
    let temp = tree(&[
        (".git/HEAD", "x"),
        (".gitignore", "ignored\n"),
        (".hidden", "hit\n"),
        ("a", "hit\nmiss\nhit hit\n"),
        ("b/a", "miss\n"),
        ("b/windows", "miss\r\nhit\r\nmiss\r\n"),
        ("b.txt", "hit"),
        ("ignored", "hit\n"),
        ("node_modules/a", "hit\n"),
        ("oversized", &"hit\n".repeat(100)),
        ("z", "miss\nhit\n"),
    ]);
    fs::write(temp.path().join("binary"), b"hit\0\xff").unwrap();
    #[cfg(not(unix))]
    let (roots, left_out) = (["b/windows", "b/../b"], (0, 0));
    #[cfg(unix)]
    let (roots, left_out) = {
        use std::os::unix::fs::{symlink, PermissionsExt};
        symlink("a", temp.path().join("linked")).unwrap();
        symlink("b", temp.path().join("linked_folder")).unwrap();
        let locked = temp.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(locked, fs::Permissions::from_mode(0o000)).unwrap();
        // Root can read every folder.
        let denied = u64::from(unsafe { libc::geteuid() } != 0);
        (["b/windows", "b/../b", "linked_folder"], (1, denied))
    };
    let mut options = hits(temp.path());
    options.search.context_before = 1;
    options.search.context_after = 1;
    options.search.limits.max_file_bytes = 300;
    options.search.limits.path_window = 2;
    assert_same_as_search_path(&options, &options.search.limits);

    // The rules of the `grep` tool.
    options.search.line_rule = LineRule::RustLines;
    options.search.pattern = "hit$".into();
    options.include_hidden = false;
    options.ignore_rules = IgnoreRules::Git;
    options.skip_node_modules = false;
    options.resolve_root = true;
    assert_same_as_search_path(&options, &options.search.limits);
    let visited = visit(&options);
    assert_eq!(
        counts(&visited),
        [
            ("a", 2),
            ("b.txt", 1),
            ("b/windows", 1),
            ("node_modules/a", 1),
            ("z", 1)
        ]
    );
    let skipped = visited.result.summary.skipped;
    assert_eq!((skipped.binary, skipped.oversized), (1, 1));
    assert_eq!((skipped.linked_files, skipped.directory_errors), left_out);

    for root in roots {
        options.root = temp.path().join(root);
        assert_same_as_search_path(&options, &options.search.limits);
    }
    options.root = temp.path().join("missing");
    let missing = visit_path_matches(&options, &|| Ok(()), |event| panic!("{event:?}"));
    assert!(matches!(missing, Err(SearchError::Root { .. })));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = temp.path().join("locked");
        fs::set_permissions(locked, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
fn a_visit_ignores_the_offset_and_every_result_limit() {
    let temp = tree(&[("a", "hit\nhit\n"), ("b", "hit\n")]);
    let mut options = hits(temp.path());
    options.search.offset = u64::MAX;
    for limit in [0, u64::MAX] {
        options.search.limit = limit;
        options.search.limits.max_global_matches = limit.min(1);
        options.search.limits.max_reported_files = 0;
        assert_eq!(counts(&visit(&options)), [("a", 2), ("b", 1)], "{limit}");
    }
}

#[test]
fn a_file_over_a_limit_is_delivered_whole_and_in_place() {
    let many: String = (0..100)
        .map(|n| format!("before {n}\r\nhit {n}\r\n"))
        .collect();
    let temp = tree(&[("a", "hit\n"), ("b", &many), ("c", "hit\nhit\nafter\n")]);
    let mut options = hits(temp.path());
    options.search.context_before = 2;
    options.search.context_after = 1;
    let ample = options.search.limits.clone();
    let [rows, no_rows, text, no_text] = [(2, 3000), (0, 3000), (1000, 60), (1000, 0)];
    for (max_matches_per_file, max_result_text_bytes) in [rows, no_rows, text, no_text] {
        options.search.limits.path_window = 3;
        options.search.limits.max_matches_per_file = max_matches_per_file;
        options.search.limits.max_result_text_bytes = max_result_text_bytes;
        for line_rule in [LineRule::Newline, LineRule::RustLines] {
            options.search.line_rule = line_rule;
            assert_same_as_search_path(&options, &ample);
        }
        let visited = visit(&options);
        assert_eq!(counts(&visited), [("a", 1), ("b", 100), ("c", 2)]);
        let every_second: Vec<_> = (1..=100).map(|n| 2 * n).collect();
        assert_eq!(line_numbers(&visited.rows, "b"), every_second);
    }
}

#[test]
fn no_line_is_cut_to_what_is_left_of_the_text_budget() {
    let temp = tree(&[("a", "hit 1\nhit 2 is the last line")]);
    let mut options = hits(temp.path());
    let mut ample = options.search.limits.clone();
    options.search.limits.path_window = 1;
    for budget in 0..=30 {
        options.search.limits.max_result_text_bytes = budget;
        assert_same_as_search_path(&options, &ample);
    }
    // A line over the line limit is still cut.
    options.search.limits.max_line_bytes = 7;
    ample.max_line_bytes = 7;
    assert_same_as_search_path(&options, &ample);
    assert_eq!(visit(&options).rows[1].matched.line.text, "hit 2 i");
}

#[test]
fn very_many_matches_in_one_file_are_all_delivered() {
    let block = format!("{}hit\n{}", "miss\n".repeat(20), "miss\n".repeat(20));
    let temp = tree(&[
        ("context/a", &block.repeat(763)),
        ("rows/a", &"hit\n".repeat(31_251)),
    ]);
    // The largest limits that 32 files at a time and this context allow.
    for (folder, matches, context, max_matches_per_file, first, step) in [
        ("rows", 31_251, 0, 31_250, 1, 1),
        ("context", 763, 20, 762, 21, 41),
    ] {
        let mut options = hits(&temp.path().join(folder));
        options.search.context_before = context;
        options.search.context_after = context;
        options.search.limits.path_window = 32;
        options.search.limits.max_matches_per_file = max_matches_per_file;
        let visited = visit(&options);
        assert_eq!(counts(&visited), [("a", matches)]);
        assert_eq!(visited.result.summary.matches_seen, matches);
        let expected: Vec<_> = (0..matches).map(|n| first + n * step).collect();
        assert_eq!(line_numbers(&visited.rows, "a"), expected);
        let whole = |matched: &ContentMatch| {
            matched.context_before.len() == context && matched.context_after.len() == context
        };
        assert!(visited.rows.iter().all(|row| whole(&row.matched)));
    }
}

/// `a` and `c` have one match, `b` has 100, and two matches per file are kept.
fn limited_to_two() -> (TempDir, PathOptions) {
    let temp = tree(&[("a", "hit\n"), ("b", &"hit\n".repeat(100)), ("c", "hit\n")]);
    let mut options = hits(temp.path());
    options.search.limits.max_matches_per_file = 2;
    (temp, options)
}

#[test]
fn count_mode_is_exact_and_files_mode_names_each_file_once() {
    let (_temp, mut options) = limited_to_two();
    for (mode, expected) in [
        (OutputMode::Count, [("a", 1), ("b", 100), ("c", 1)]),
        (OutputMode::FilesWithMatches, [("a", 1), ("b", 1), ("c", 1)]),
    ] {
        options.search.output_mode = mode;
        let visited = visit(&options);
        assert_eq!(counts(&visited), expected);
        assert!(visited.rows.is_empty());
    }
}

/// With `b` read a second time, `c` in the same window and `d` in the next.
#[test]
fn a_visitor_can_switch_to_counts_after_any_file() {
    let temp = tree(&[
        ("a", "hit\n"),
        ("b", &"hit\n".repeat(100)),
        ("c", "hit\nmiss\nhit\n"),
        ("d", &"hit\n".repeat(50)),
    ]);
    let mut options = hits(temp.path());
    options.search.limits.max_matches_per_file = 2;
    options.search.limits.path_window = 3;
    let files = [("a", 1), ("b", 100), ("c", 2), ("d", 50)];
    for (last, (last_with_rows, _)) in files.iter().enumerate() {
        let mut rows = 0;
        let mut done = Vec::new();
        let result = visit_path_matches(&options, &|| Ok(()), |event| {
            match event {
                PathEvent::Match { .. } => rows += 1,
                PathEvent::FileDone { file, matches } => {
                    done.push((file.display_relative.clone(), matches));
                }
            }
            if done.len() > last {
                Wanted::Counts
            } else {
                Wanted::AsRequested
            }
        })
        .unwrap();
        let expected: u64 = files[..=last].iter().map(|(_, matches)| matches).sum();
        assert_eq!(rows, expected, "{last_with_rows}");
        assert!(done
            .iter()
            .map(|(file, matches)| (file.as_str(), *matches))
            .eq(files));
        assert_eq!(result.summary.matches_seen, 153);
        assert_eq!(result.summary.files_searched, 4);
    }
}

#[test]
fn an_interruption_at_any_heartbeat_is_an_error() {
    let (_temp, mut options) = limited_to_two();
    options.search.limits.path_window = 2;
    let beats = AtomicU64::new(0);
    let stop_at = |stop: u64| {
        beats.store(0, Ordering::SeqCst);
        let heartbeat = || match beats.fetch_add(1, Ordering::SeqCst) {
            beat if beat == stop => Err(Interruption(format!("beat {beat}"))),
            _ => Ok(()),
        };
        visit_path_matches(&options, &heartbeat, |_| Wanted::AsRequested)
    };
    stop_at(u64::MAX).unwrap();
    let total = beats.load(Ordering::SeqCst);
    assert!(total > 100, "the second read of `b` is covered: {total}");
    for stop in 0..total {
        match stop_at(stop) {
            Err(SearchError::Interrupted(Interruption(message))) => {
                assert_eq!(message, format!("beat {stop}"));
            }
            other => panic!("stopped at {stop}: {other:?}"),
        }
    }
}

#[test]
fn an_interruption_ends_a_second_read() {
    let (_temp, options) = limited_to_two();
    let delivered = AtomicU64::new(0);
    let heartbeat = || match delivered.load(Ordering::SeqCst) {
        51.. => Err(Interruption("stop".into())),
        _ => Ok(()),
    };
    let mut done = Vec::new();
    let result = visit_path_matches(&options, &heartbeat, |event| {
        match event {
            PathEvent::Match { .. } => {
                delivered.fetch_add(1, Ordering::SeqCst);
            }
            PathEvent::FileDone { file, .. } => done.push(file.display_relative.clone()),
        }
        Wanted::AsRequested
    });
    assert!(matches!(result, Err(SearchError::Interrupted(_))));
    // The match of `a` and 50 of `b`: rows are passed on as they are found.
    assert_eq!(delivered.load(Ordering::SeqCst), 51);
    assert_eq!(done, ["a"]);
}

/// Change `b` after the window was read and before its turn comes.
#[test]
fn a_second_read_checks_the_file_again() {
    let visit_changed = |change: &dyn Fn(&Path)| {
        let (temp, options) = limited_to_two();
        let mut events = Vec::new();
        let result = visit_path_matches(&options, &|| Ok(()), |event| {
            match event {
                PathEvent::Match { file, matched } => {
                    events.push(format!("{} {}", file.display_relative, matched.line.text));
                }
                PathEvent::FileDone { file, matches } => {
                    events.push(format!("{} done {matches}", file.display_relative));
                    if file.display_relative == "a" {
                        let b = temp.path().join("b");
                        fs::remove_file(&b).unwrap();
                        change(&b);
                    }
                }
            }
            Wanted::AsRequested
        });
        (events.join(", "), result.unwrap().summary)
    };

    let (events, summary) = visit_changed(&|b| fs::write(b, "hit new\n").unwrap());
    assert_eq!(
        events,
        "a hit, a done 1, b hit new, b done 1, c hit, c done 1"
    );
    assert_eq!((summary.files_searched, summary.matches_seen), (3, 3));

    let (events, summary) = visit_changed(&|_| {});
    assert_eq!(events, "a hit, a done 1, c hit, c done 1");
    let gone = SkipCounters {
        vanished: 1,
        ..SkipCounters::default()
    };
    assert_eq!(summary.skipped, gone);
    assert_eq!((summary.files_searched, summary.matches_seen), (2, 2));

    #[cfg(unix)]
    {
        let link = |b: &Path| std::os::unix::fs::symlink("a", b).unwrap();
        let (events, summary) = visit_changed(&link);
        assert_eq!(events, "a hit, a done 1, c hit, c done 1");
        assert_eq!(summary.skipped.symlinks, 1);
        assert_eq!(summary.files_with_matches, 2);
    }
}
