//! Runs the `grep` tool and the standalone `ocean-search` engine on the same
//! folders and compares what they find.
//!
//! Every case is recorded as `Same`, or as `Differs` with the reason and both
//! results written out. A new difference fails the test, and so does a listed
//! one that is gone: a change that closes a gap also moves its case to `Same`.
#![cfg(unix)]

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use ocean_runtime::tools::grep::GrepTool;
use ocean_runtime::types::AgentTool;
use ocean_search::{
    search_path, PathOptions, PathOutput, PatternInterpretation, PatternMode, SearchError,
    SearchLimits, SearchOptions,
};
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// One search, in one shape for both.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Row {
    /// Relative to the search root; the file name when the root is a file.
    path: String,
    line: u64,
    text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Found {
    /// In the order the search returned them.
    rows: Vec<Row>,
    /// Number of matches, and whether it is exact.
    total: usize,
    exact: bool,
    /// The pattern was searched as plain text.
    literal: bool,
    /// How the search says that it could not look everywhere.
    failure: Option<&'static str>,
}

impl Found {
    /// The recorded form: sorted rows, then whatever else stands out. The order
    /// of the files is checked where the search runs, see `in_disk_order`.
    fn lines(&self) -> Vec<String> {
        let mut rows: Vec<_> = self.rows.iter().collect();
        rows.sort();
        let mut lines: Vec<String> = rows
            .into_iter()
            .map(|row| {
                let text = match row.text.chars().count() {
                    0..=40 => row.text.escape_debug().to_string(),
                    count if row.text.ends_with(" [line clipped]") => {
                        format!("<{count} characters, clipped>")
                    }
                    count => format!("<{count} characters>"),
                };
                format!("{}:{}:{text}", row.path, row.line)
            })
            .collect();
        let rising = |pair: &[Row]| pair[0].path != pair[1].path || pair[0].line < pair[1].line;
        if !self.rows.windows(2).all(rising) {
            lines.push("lines of a file out of order".into());
        }
        if self.literal {
            lines.push("literal".into());
        }
        if let Some(failure) = self.failure {
            lines.push(failure.into());
        } else if !self.exact {
            lines.push(format!("total at least {}", self.total));
        } else if self.total != self.rows.len() {
            lines.push(format!("total {}", self.total));
        }
        lines
    }
}

/// Which matches to ask for.
#[derive(Clone, Copy)]
enum Page {
    All,
    /// One page: how many matches to skip and how many to return.
    One(usize, usize),
    /// Pages of this size until none is left, joined.
    Every(usize),
}

/// One call of the `grep` tool. Returns the rows and the next offset.
fn grep_page(
    root: &Path,
    pattern: &str,
    offset: usize,
    limit: usize,
) -> Result<(Found, Option<usize>), String> {
    let result = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(GrepTool::for_cwd(root.to_path_buf()).execute(
            "parity",
            json!({"pattern": pattern, "path": root, "offset": offset, "max_matches": limit}),
        ))?;
    let records = &result.details["records"];
    let number = |value: &Value| value.as_u64().unwrap() as usize;
    let shown = number(&records["shown"]["end"]) - number(&records["shown"]["start"]);
    let output = result.content[0].as_text().unwrap();
    let note = "(pattern is not valid regex; searched as a literal substring)\n";
    let rows = output.strip_prefix(note).unwrap_or(output);
    let prefix = root.display().to_string();
    let rows = rows
        .split('\n')
        .take(shown)
        .map(|row| {
            let row = row.strip_prefix(&prefix).expect("row under the root");
            // The first number between colons; a file name may hold a colon.
            let (path, line, text) = row
                .match_indices(':')
                .find_map(|(at, _)| {
                    let (line, text) = row[at + 1..].split_once(':')?;
                    Some((&row[..at], line.parse().ok()?, text))
                })
                .expect("path:line:text");
            Row {
                path: relative(root, path),
                line,
                text: text.to_owned(),
            }
        })
        .collect();
    let found = Found {
        rows,
        total: number(&records["observed"]),
        exact: !records["total"].is_null(),
        literal: output.starts_with(note),
        failure: records["total"].is_null().then_some("incomplete"),
    };
    Ok((
        found,
        records["next_offset"].as_u64().map(|next| next as usize),
    ))
}

fn relative(root: &Path, path: &str) -> String {
    match path.trim_start_matches('/') {
        "" => root.file_name().unwrap().to_str().unwrap().to_owned(),
        path => path.to_owned(),
    }
}

/// `grep` returns at most 20,000 bytes at a time, so "all" is several pages.
fn grep(root: &Path, pattern: &str, page: Page) -> Found {
    let (offset, limit) = match page {
        Page::All => (0, usize::MAX),
        Page::One(offset, limit) => (offset, limit),
        Page::Every(limit) => (0, limit),
    };
    let (mut found, mut next) = grep_page(root, pattern, offset + 1, limit).unwrap();
    while let (Some(offset), Page::All | Page::Every(_)) = (next, page) {
        let more;
        (more, next) = grep_page(root, pattern, offset, limit).unwrap();
        found.rows.extend(more.rows);
    }
    found
}

fn engine_page(
    root: &Path,
    pattern: &str,
    offset: usize,
    limit: usize,
    limits: &SearchLimits,
) -> Found {
    let mut options = PathOptions::new(
        root,
        SearchOptions {
            pattern: pattern.to_owned(),
            pattern_mode: PatternMode::RegexOrLiteral,
            offset: offset as u64,
            limit: limit as u64,
            limits: limits.clone(),
            ..SearchOptions::default()
        },
    );
    options.include_hidden = false;
    options.use_gitignore = true;
    let result = match search_path(&options) {
        Ok(result) => result,
        Err(error) => {
            return Found {
                failure: Some(match error {
                    SearchError::Root { .. } => "error: root",
                    SearchError::InvalidRequest(_) => "error: request",
                    _ => "error: other",
                }),
                ..Found::default()
            }
        }
    };
    let PathOutput::Content(rows) = result.output else {
        unreachable!("content was requested");
    };
    let skipped = result.summary.skipped;
    Found {
        rows: rows
            .into_iter()
            .map(|row| Row {
                path: row.file.display_relative,
                line: row.matched.line.line_number,
                text: row.matched.line.text,
            })
            .collect(),
        total: result.summary.matches_seen as usize,
        exact: !result.summary.limit_reached,
        literal: result.interpretation != PatternInterpretation::Regex,
        failure: (skipped.open_errors + skipped.read_errors + skipped.search_errors > 0)
            .then_some("incomplete"),
    }
}

fn engine(root: &Path, pattern: &str, page: Page, limits: &SearchLimits) -> Found {
    match page {
        Page::All => engine_page(root, pattern, 0, limits.max_global_items, limits),
        Page::One(offset, limit) => engine_page(root, pattern, offset, limit, limits),
        Page::Every(limit) => {
            let mut found = engine_page(root, pattern, 0, limit, limits);
            let mut last = found.rows.len();
            while last == limit {
                let more = engine_page(root, pattern, found.rows.len(), limit, limits);
                last = more.rows.len();
                found.rows.extend(more.rows);
                (found.total, found.exact) = (more.total, more.exact);
            }
            found
        }
    }
}

// ---------------------------------------------------------------------------
// Cases.
// ---------------------------------------------------------------------------

enum Expect {
    Same(&'static [&'static str]),
    /// The reason, what `grep` finds and what the engine finds.
    Differs(
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
    ),
}
use Expect::{Differs, Same};

struct Case {
    name: String,
    /// What the folder holds: `path=content` gets a final newline, `link->to`
    /// is a link.
    layout: &'static str,
    extra: Box<dyn Fn(&Path)>,
    path: &'static str,
    pattern: &'static str,
    page: Page,
    limits: SearchLimits,
    expect: Expect,
}

/// Search the whole folder for `foo`, unless the methods below say otherwise.
fn case(name: impl Into<String>, layout: &'static str, expect: Expect) -> Case {
    Case {
        name: name.into(),
        layout,
        extra: Box::new(|_| {}),
        path: "",
        pattern: "foo",
        page: Page::All,
        limits: SearchLimits::default(),
        expect,
    }
}

impl Case {
    fn at(self, path: &'static str) -> Self {
        Self { path, ..self }
    }

    fn pattern(self, pattern: &'static str) -> Self {
        Self { pattern, ..self }
    }

    fn page(self, page: Page) -> Self {
        Self { page, ..self }
    }

    fn limits(self, limits: SearchLimits) -> Self {
        Self { limits, ..self }
    }

    fn extra(self, extra: impl Fn(&Path) + 'static) -> Self {
        Self {
            extra: Box::new(extra),
            ..self
        }
    }

    /// One more file, written byte for byte.
    fn file(self, path: &'static str, content: impl AsRef<[u8]> + 'static) -> Self {
        self.extra(move |dir| write(dir, path, &content))
    }

    fn run(&self) -> (Found, Found) {
        let (_guard, dir) = temporary_folder();
        for entry in self.layout.split_whitespace() {
            if let Some((link, target)) = entry.split_once("->") {
                fs::create_dir_all(dir.join(link).parent().unwrap()).unwrap();
                symlink(target, dir.join(link)).unwrap();
            } else {
                let (path, content) = entry.split_once('=').unwrap();
                write(&dir, path, format!("{content}\n"));
            }
        }
        (self.extra)(&dir);
        let root = dir.join(self.path);
        let found = grep(&root, self.pattern, self.page);
        assert_eq!(files(&found), in_disk_order(&root, &found), "{}", self.name);
        let engine = engine(&root, self.pattern, self.page, &self.limits);
        let mut sorted = files(&engine);
        sorted.sort();
        assert_eq!(files(&engine), sorted, "{}: not in path order", self.name);
        // Let the temporary folder go, whatever a case locked in it.
        let _ = fs::set_permissions(dir.join("locked"), fs::Permissions::from_mode(0o700));
        (found, engine)
    }

    fn check(&self, grep: &Found, engine: &Found) -> Result<(), String> {
        let (grep, engine) = (grep.lines(), engine.lines());
        let (reason, expected_grep, expected_engine) = match self.expect {
            Same(rows) => ("same", rows, rows),
            Differs(reason, grep, engine) => (reason, grep, engine),
        };
        if grep == expected_grep && engine == expected_engine {
            // A listed difference must be one.
            if matches!(self.expect, Differs(..)) == (grep != engine) {
                return Ok(());
            }
        }
        Err(format!(
            "{} ({reason})\n  grep   {grep:?}\n  engine {engine:?}\n",
            self.name
        ))
    }
}

/// The files of a result, each once, in the order they were returned.
fn files(found: &Found) -> Vec<&str> {
    let mut files: Vec<&str> = found.rows.iter().map(|row| row.path.as_str()).collect();
    files.dedup();
    files
}

/// The same files in the order the file system lists them. `grep` keeps that
/// order; the engine sorts by path. This is an accepted difference.
fn in_disk_order<'a>(root: &Path, found: &'a Found) -> Vec<&'a str> {
    fn walk(root: &Path, folder: &Path, listed: &mut Vec<String>) {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            if entry.file_type().unwrap().is_dir() {
                walk(root, &entry.path(), listed);
            } else {
                let path = entry.path();
                let path = path.strip_prefix(root).unwrap();
                listed.push(path.to_str().unwrap().to_owned());
            }
        }
    }
    let files = files(found);
    if files.len() < 2 {
        return files;
    }
    let mut listed = Vec::new();
    walk(root, root, &mut listed);
    listed
        .iter()
        .filter_map(|path| files.iter().find(|file| *file == path).copied())
        .collect()
}

/// An empty folder that is in no repository, as the cases expect.
fn temporary_folder() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    // One spelling of the folder, whatever the temporary folder links to.
    let path = dir.path().canonicalize().unwrap();
    let in_repository = path.ancestors().any(|above| above.join(".git").exists());
    assert!(!in_repository, "{TMPDIR_IN_REPOSITORY}");
    (dir, path)
}

const TMPDIR_IN_REPOSITORY: &str =
    "the temporary folder is inside a git repository; set TMPDIR to a folder outside one";

fn write(dir: &Path, path: &str, content: impl AsRef<[u8]>) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

const NONE: &[&str] = &[];

/// `.git/HEAD=x` makes a folder a repository for both searches.
fn ignore_rules() -> Vec<Case> {
    vec![
        case(
            ".gitignore inside a repository",
            ".git/HEAD=x .gitignore=skip skip=foo keep=foo",
            Same(&["keep:1:foo"]),
        ),
        case(
            ".gitignore outside a repository",
            ".gitignore=skip skip=foo keep=foo",
            Differs(
                "only the engine applies .gitignore outside a repository",
                &["keep:1:foo", "skip:1:foo"],
                &["keep:1:foo"],
            ),
        ),
        case(
            "nested repository",
            ".git/HEAD=x .gitignore=outer in/.git/HEAD=x in/.gitignore=inner in/outer=foo in/inner=foo",
            Differs(
                "the engine applies the outer repository's rules in the inner one",
                &["in/outer:1:foo"],
                NONE,
            ),
        ),
        case(
            "info/exclude of a linked worktree",
            "main/.git/HEAD=x main/.git/info/exclude=skip main/.git/worktrees/t/commondir=../.. \
             tree/skip=foo tree/keep=foo",
            Differs(
                "the engine does not find the exclude file of a linked worktree",
                &["keep:1:foo"],
                &["keep:1:foo", "skip:1:foo"],
            ),
        )
        .at("tree")
        .extra(|dir| {
            let git = dir.join("main/.git/worktrees/t");
            write(dir, "tree/.git", format!("gitdir: {}\n", git.display()));
        }),
        case(
            ".ignore above the root",
            ".ignore=skip root/skip=foo root/keep=foo",
            Differs(
                "the engine does not look for .ignore above the root",
                &["keep:1:foo"],
                &["keep:1:foo", "skip:1:foo"],
            ),
        )
        .at("root"),
        case(
            "re-included hidden file",
            ".ignore=!.shown .shown=foo .hidden=foo",
            Differs(
                "the engine skips hidden files that a rule includes again",
                &[".shown:1:foo"],
                NONE,
            ),
        ),
        case(
            "!.* with a .git folder",
            ".git/HEAD=x .git/note=foo .ignore=!.* keep=foo",
            Differs(
                "the engine never searches a .git folder",
                &[".git/note:1:foo", "keep:1:foo"],
                &["keep:1:foo"],
            ),
        ),
        case(
            "naming an ignored folder, rule target/",
            ".git/HEAD=x .gitignore=target/ target/out=foo",
            Same(&["out:1:foo"]),
        )
        .at("target"),
        case(
            "naming an ignored folder, rule target/**",
            ".git/HEAD=x .gitignore=target/** target/out=foo",
            Same(NONE),
        )
        .at("target"),
        case(
            "naming a folder inside an ignored one, rule target/**",
            ".git/HEAD=x .gitignore=target/** target/debug/out=foo",
            Differs(
                "the engine drops a rule that matches the root itself",
                NONE,
                &["out:1:foo"],
            ),
        )
        .at("target/debug"),
        case(
            "node_modules that is not ignored",
            "node_modules/m/index.js=foo",
            Differs(
                "the engine always skips node_modules",
                &["node_modules/m/index.js:1:foo"],
                NONE,
            ),
        ),
    ]
}

fn typed_paths() -> Vec<Case> {
    const TYPED: &str = "the engine looks for rules along the path as typed";
    vec![
        case(
            "a rule beside a folder that the path leaves again",
            ".git/HEAD=x s/pkg/.gitignore=a s/lib/a=foo",
            Differs(TYPED, &["a:1:foo"], NONE),
        )
        .at("s/pkg/../lib"),
        case(
            "a folder below a linked folder",
            ".git/HEAD=x real/.gitignore=one real/folder/sub/one=foo real/folder/sub/two=foo \
             links/.gitignore=two links/link->../real/folder",
            Differs(TYPED, &["two:1:foo"], &["one:1:foo"]),
        )
        .at("links/link/sub"),
    ]
}

fn file_kinds() -> Vec<Case> {
    const LIMIT: usize = 4 * 1024 * 1024;
    let sized = |size: usize| {
        let mut content = b"foo\n".to_vec();
        content.resize(size, b'x');
        content
    };
    let long = format!("foo{}\n", "x".repeat(597));
    vec![
        case("hidden file", ".hidden=foo", Same(NONE)),
        case(
            "zero byte",
            "",
            Differs(
                "the engine treats a zero byte as binary",
                &["a:1:foo\\0bar"],
                NONE,
            ),
        )
        .file("a", "foo\0bar\n"),
        case(
            "Latin-1",
            "",
            Differs(
                "grep skips a file that is not UTF-8",
                NONE,
                &["a:1:foo", "a:2:caf\u{fffd} foo"],
            ),
        )
        .file("a", b"foo\ncaf\xe9 foo\n"),
        case(
            "UTF-8 with a byte-order mark",
            "",
            Differs(
                "grep keeps the byte-order mark in the first line",
                NONE,
                &["a:1:foo"],
            ),
        )
        .file("a", "\u{feff}foo\n")
        .pattern("^foo"),
        case("UTF-16", "", Same(NONE)).file("a", b"\xff\xfef\0o\0o\0\n\0"),
        case("no final newline", "", Same(&["a:2:foo"])).file("a", "bar\nfoo"),
        case("exactly 4 MiB", "", Same(&["a:1:foo"])).file("a", sized(LIMIT)),
        case("4 MiB and one byte", "", Same(NONE)).file("a", sized(LIMIT + 1)),
        case(
            "a line over 500 characters",
            "",
            Differs(
                "grep shows the first 500 characters of a line",
                &["a:1:<516 characters, clipped>"],
                &["a:1:<600 characters>"],
            ),
        )
        .file("a", long),
    ]
}

fn links() -> Vec<Case> {
    vec![
        case(
            "link to a file",
            "a=foo link->a",
            Differs(
                "the engine does not read links to files",
                &["a:1:foo", "link:1:foo"],
                &["a:1:foo"],
            ),
        ),
        case(
            "link to a folder",
            "real/a=foo link->real",
            Same(&["real/a:1:foo"]),
        ),
        case("broken link", "a=foo link->missing", Same(&["a:1:foo"])),
        case(
            "the root is a link",
            "real/a=foo link->real",
            Differs("the engine does not follow the root", &["a:1:foo"], NONE),
        )
        .at("link"),
    ]
}

fn paging() -> Vec<Case> {
    const FIVE: &[&str] = &["a:1:foo", "a:2:foo", "b:1:foo", "b:2:foo", "c:1:foo"];
    let five = |case: Case| {
        case.extra(|dir| {
            write(dir, "a", "foo\nfoo\n");
            write(dir, "b", "foo\nfoo\n");
        })
    };
    vec![
        // Every case checks the order too, see `in_disk_order`.
        case(
            "order",
            "a-b/x=foo a/x=foo a.rs=foo",
            Same(&["a-b/x:1:foo", "a.rs:1:foo", "a/x:1:foo"]),
        ),
        case(
            "limit 0",
            "",
            Differs(
                "the engine does not search for a limit of 0",
                &["total 2"],
                NONE,
            ),
        )
        .file("a", "foo\nfoo\n")
        .page(Page::One(0, 0)),
        case(
            "limit 1",
            "",
            Differs(
                "the engine's total is not exact",
                &["a:1:foo", "total 2"],
                &["a:1:foo", "total at least 2"],
            ),
        )
        .file("a", "foo\nfoo\n")
        .page(Page::One(0, 1)),
        five(case("offsets across files", "c=foo", Same(FIVE))).page(Page::Every(1)),
        case(
            "the last of 31,251 matches in one file",
            "",
            Differs(
                "the engine keeps a limited number of matches per file",
                &["a:31251:foo", "total 31251"],
                &["total at least 31251"],
            ),
        )
        .file("a", "foo\n".repeat(31_251))
        .page(Page::One(31_250, 1))
        // The most per file that the engine accepts for 32 files at a time.
        .limits(SearchLimits {
            path_window: 32,
            max_matches_per_file: 31_250,
            ..SearchLimits::default()
        }),
        five(case(
            "more files than the engine accepts",
            "c=foo",
            Differs(
                "the engine refuses a folder with too many files",
                FIVE,
                &["error: request"],
            ),
        ))
        .limits(SearchLimits {
            max_global_items: 2,
            ..SearchLimits::default()
        }),
    ]
}

fn carriage_returns() -> Vec<Case> {
    const FOO: &[&str] = &["a:1:foo"];
    const FOO_R: &[&str] = &["a:1:foo\\r"];
    const FOO_BAR: &[&str] = &["a:1:foo\\rbar"];
    const KEPT: &str = "the engine keeps the carriage return of a Windows line ending";
    [
        ("foo\r\n", "foo$", Differs(KEPT, FOO, NONE)),
        ("foo\r\n", "^bar", Same(NONE)),
        ("foo\r\n", "foo.bar", Same(NONE)),
        ("foo\r\n", "foo\\s", Differs(KEPT, NONE, FOO)),
        ("foo\r\n", "foo[^z]bar", Same(NONE)),
        ("foo\r\n", "foo\\r", Differs(KEPT, NONE, FOO)),
        ("foo\rbar\n", "foo$", Same(NONE)),
        ("foo\rbar\n", "^bar", Same(NONE)),
        ("foo\rbar\n", "foo.bar", Same(FOO_BAR)),
        ("foo\rbar\n", "foo\\s", Same(FOO_BAR)),
        ("foo\rbar\n", "foo[^z]bar", Same(FOO_BAR)),
        ("foo\rbar\n", "foo\\r", Same(FOO_BAR)),
        ("foo\r", "foo$", Same(NONE)),
        ("foo\r", "^bar", Same(NONE)),
        ("foo\r", "foo.bar", Same(NONE)),
        ("foo\r", "foo\\s", Same(FOO_R)),
        ("foo\r", "foo[^z]bar", Same(NONE)),
        ("foo\r", "foo\\r", Same(FOO_R)),
        ("foo\r\r\n", "foo$", Same(NONE)),
        ("foo\r\r\n", "^bar", Same(NONE)),
        ("foo\r\r\n", "foo.bar", Same(NONE)),
        ("foo\r\r\n", "foo\\s", Same(FOO_R)),
        ("foo\r\r\n", "foo[^z]bar", Same(NONE)),
        ("foo\r\r\n", "foo\\r", Same(FOO_R)),
    ]
    .into_iter()
    .map(|(content, pattern, expect)| {
        case(format!("{content:?} with {pattern}"), "", expect)
            .file("a", content)
            .pattern(pattern)
    })
    .collect()
}

fn patterns() -> Vec<Case> {
    const NEWLINE: &str = "the engine reads \\n as plain text";
    const GROUP: &str = "the engine compiles a pattern inside a group, which closes this one";
    [
        ("^foo", Same(&["a:1:foo", "a:4:foo( a)|(b"])),
        ("^$", Same(&["a:3:"])),
        (
            "",
            Same(&[
                "a:1:foo",
                "a:2:bar",
                "a:3:",
                "a:4:foo( a)|(b",
                "a:5:FOOD",
                "a:6:\u{e9}",
            ]),
        ),
        ("foo\\nbar", Differs(NEWLINE, NONE, &["literal"])),
        (
            "foo\\n?",
            Differs(NEWLINE, &["a:1:foo", "a:4:foo( a)|(b"], &["literal"]),
        ),
        ("foo(", Same(&["a:4:foo( a)|(b", "literal"])),
        (
            "a)|(b",
            Differs(
                GROUP,
                &["a:4:foo( a)|(b", "literal"],
                &["a:2:bar", "a:4:foo( a)|(b"],
            ),
        ),
        ("\\bfoo\\b", Same(&["a:1:foo", "a:4:foo( a)|(b"])),
        ("(?i)foo", Same(&["a:1:foo", "a:4:foo( a)|(b", "a:5:FOOD"])),
        ("foo\\z", Same(&["a:1:foo"])),
        (
            "\\p{L}+",
            Same(&[
                "a:1:foo",
                "a:2:bar",
                "a:4:foo( a)|(b",
                "a:5:FOOD",
                "a:6:\u{e9}",
            ]),
        ),
    ]
    .into_iter()
    .map(|(pattern, expect)| {
        case(format!("pattern {pattern:?}"), "", expect)
            .file("a", "foo\nbar\n\nfoo( a)|(b\nFOOD\n\u{e9}\n")
            .pattern(pattern)
    })
    .collect()
}

fn errors() -> Vec<Case> {
    let mut cases = vec![case(
        "missing root",
        "",
        Differs(
            "grep reports an incomplete result, the engine an error",
            &["incomplete"],
            &["error: root"],
        ),
    )
    .at("missing")];
    // Root can read every folder.
    if unsafe { libc::geteuid() } != 0 {
        cases.push(
            case(
                "unreadable folder",
                "a=foo locked/b=foo",
                Differs(
                    "the engine does not report a folder that it cannot read",
                    &["a:1:foo", "incomplete"],
                    &["a:1:foo"],
                ),
            )
            .extra(|dir| {
                let locked = fs::Permissions::from_mode(0o000);
                fs::set_permissions(dir.join("locked"), locked).unwrap();
            }),
        );
    }
    cases
}

/// Run a test again in a child process with an empty home, so that neither
/// search sees the ignore rules of whoever runs it.
fn in_an_empty_home(test: &str, body: impl FnOnce()) {
    const CHILD: &str = "OCEAN_SEARCH_PARITY_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return body();
    }
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, "1")
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn corpus() {
    in_an_empty_home("corpus", || {
        let mut wrong = String::new();
        for case in [
            ignore_rules(),
            typed_paths(),
            file_kinds(),
            links(),
            paging(),
            carriage_returns(),
            patterns(),
            errors(),
        ]
        .into_iter()
        .flatten()
        {
            let (grep, engine) = case.run();
            if let Err(difference) = case.check(&grep, &engine) {
                wrong.push_str(&difference);
            }
        }
        assert!(wrong.is_empty(), "not as recorded:\n{wrong}");
    });
}

/// Planted: a row the engine loses, a row it invents, lines of one file in the
/// wrong order in either search, and a listed difference that is gone.
#[test]
fn an_unlisted_difference_fails() {
    let rows = &["a:1:foo", "a:2:foo", "b:1:foo"];
    let same = case("same", "b=foo", Same(rows)).file("a", "foo\nfoo\n");
    let (grep, engine) = same.run();
    assert_eq!(same.check(&grep, &engine), Ok(()));
    let mut shorter = engine.clone();
    shorter.rows.pop();
    assert!(same.check(&grep, &shorter).is_err());
    let mut longer = engine.clone();
    longer.rows.push(longer.rows[0].clone());
    assert!(same.check(&grep, &longer).is_err());
    let swapped = |found: &Found| {
        let mut found = found.clone();
        let first = found.rows.iter().position(|row| row.path == "a").unwrap();
        found.rows.swap(first, first + 1);
        found
    };
    assert!(same.check(&grep, &swapped(&engine)).is_err());
    assert!(same.check(&swapped(&grep), &engine).is_err());

    let listed = case("listed", "", Differs("reason", rows, rows));
    assert!(listed.check(&grep, &engine).is_err());
}

/// Inside a repository the cases outside one would fail without a reason.
#[test]
fn a_temporary_folder_inside_a_repository_is_named_as_the_cause() {
    let repository = tempfile::tempdir().unwrap();
    write(repository.path(), ".git/HEAD", "x");
    for test in ["corpus", "replay_output_is_private"] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env("TMPDIR", repository.path())
            .output()
            .unwrap();
        assert!(!output.status.success());
        // A failed test prints on either stream.
        let printed = [output.stdout, output.stderr].concat();
        let printed = String::from_utf8_lossy(&printed);
        assert!(printed.contains(TMPDIR_IN_REPOSITORY), "{printed}");
    }
}

// ---------------------------------------------------------------------------
// Replaying recorded searches on a real folder.
// ---------------------------------------------------------------------------

/// `grep` searches again for every 20,000 bytes of output, so a replay stops
/// reading its rows here.
const REPLAY_PAGES: usize = 50;

/// Why the engine has no row for a line that `grep` found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cause {
    Link,
    ZeroByte,
    /// Unexplained.
    Neither,
}

fn cause(root: &Path, path: &str) -> Cause {
    let mut file = root.to_path_buf();
    let linked = Path::new(path).components().any(|component| {
        file.push(component);
        file.is_symlink()
    });
    if linked {
        Cause::Link
    } else if fs::read(&file).is_ok_and(|content| content.contains(&0)) {
        Cause::ZeroByte
    } else {
        Cause::Neither
    }
}

/// Run every `{"pattern", "path"}` line of `replay` in both. The report names
/// a search only by its line number, so it can be shared when the searches and
/// the folder cannot.
fn replay(root: &Path, replay: &str) -> String {
    let limits = SearchLimits {
        max_global_matches: 1_000_000,
        max_global_items: 1_000_000,
        max_matches_per_file: 31_250,
        max_reported_files: 1_000_000,
        max_line_bytes: 4 * 1024 * 1024,
        max_result_text_bytes: 256 * 1024 * 1024,
        path_window: 32,
        ..SearchLimits::default()
    };
    let mut report = String::new();
    let mut unexplained = 0;
    for (index, line) in replay.lines().enumerate() {
        write!(report, "line {}: ", index + 1).unwrap();
        let search: Value = serde_json::from_str(line).unwrap_or_default();
        let (Some(pattern), Some(path)) = (search["pattern"].as_str(), search["path"].as_str())
        else {
            report.push_str("not a pattern and a path\n");
            continue;
        };
        let root = root.join(path);

        let start = Instant::now();
        let Ok((mut found, mut next)) = grep_page(&root, pattern, 1, usize::MAX) else {
            report.push_str("grep failed\n");
            continue;
        };
        let grep_time = start.elapsed().as_millis();
        for _ in 1..REPLAY_PAGES {
            let Some(offset) = next else { break };
            let Ok((more, after)) = grep_page(&root, pattern, offset, usize::MAX) else {
                break;
            };
            found.rows.extend(more.rows);
            next = after;
        }
        let start = Instant::now();
        let engine = engine(&root, pattern, Page::All, &limits);
        let engine_time = start.elapsed().as_millis();

        let key = |row: &Row| (row.path.clone(), row.line);
        let in_grep: HashSet<_> = found.rows.iter().map(key).collect();
        let in_engine: HashSet<_> = engine.rows.iter().map(key).collect();
        let causes: Vec<_> = in_grep
            .difference(&in_engine)
            .map(|(path, _)| cause(&root, path))
            .collect();
        let count = |cause| causes.iter().filter(|other| **other == cause).count();
        unexplained += count(Cause::Neither);
        for (name, found, time) in [
            ("grep", &found, grep_time),
            ("engine", &engine, engine_time),
        ] {
            let exact = if found.exact { "" } else { "at least " };
            write!(report, "{name} {exact}{} in {time} ms", found.total).unwrap();
            if let Some(failure) = found.failure {
                write!(report, " ({failure})").unwrap();
            }
            report.push_str("; ");
        }
        write!(
            report,
            "only grep {} (link {}, zero byte {}, neither {}); only engine ",
            causes.len(),
            count(Cause::Link),
            count(Cause::ZeroByte),
            count(Cause::Neither),
        )
        .unwrap();
        if found.rows.len() == found.total {
            writeln!(report, "{}", in_engine.difference(&in_grep).count()).unwrap();
        } else {
            writeln!(report, "unknown, compared {} rows", found.rows.len()).unwrap();
        }
    }
    writeln!(report, "unexplained rows: {unexplained}").unwrap();
    report
}

#[test]
fn replay_output_is_private() {
    in_an_empty_home("replay_output_is_private", || {
        let (_guard, root) = temporary_folder();
        let secret = "secret-word\n";
        write(&root, "secret-folder/secret-a", secret);
        write(&root, "secret-folder/secret-zero", "secret-word\0\n");
        symlink("secret-a", root.join("secret-folder/secret-link")).unwrap();
        // The planted difference: only the engine applies this rule here.
        write(&root, "secret-folder/.gitignore", "secret-ignored\n");
        write(&root, "secret-folder/secret-ignored", secret.repeat(2));
        let searches = [
            r#"{"pattern": "secret-word", "path": "secret-folder"}"#,
            r#"{"pattern": "secret-word", "path": "secret-missing"}"#,
            r#"{"pattern": "secret-word""#,
        ];
        let report = replay(&root, &searches.join("\n"));
        let lines: Vec<&str> = report.lines().collect();
        assert_eq!(lines.len(), 4, "{report}");
        assert!(
            lines[0].contains("only grep 4 (link 1, zero byte 1, neither 2); only engine 0"),
            "{report}"
        );
        assert!(lines[1].contains("(incomplete)") && lines[1].contains("(error: root)"));
        assert_eq!(lines[2], "line 3: not a pattern and a path");
        assert_eq!(lines[3], "unexplained rows: 2");
        assert!(!report.contains("secret"), "{report}");
        assert!(!report.contains(root.to_str().unwrap()), "{report}");
    });
}

/// `OCEAN_SEARCH_REPLAY` is a file kept outside the repository, with one
/// `{"pattern", "path"}` object per line.
#[test]
#[ignore = "replays a private list of searches on a folder you choose"]
fn real_folder() {
    let setting = |name| std::env::var_os(name).unwrap_or_else(|| panic!("set {name}"));
    let root = PathBuf::from(setting("OCEAN_SEARCH_PARITY_ROOT"));
    let searches = fs::read_to_string(setting("OCEAN_SEARCH_REPLAY"));
    let searches = searches.expect("OCEAN_SEARCH_REPLAY is readable");
    println!("{}", replay(&root, &searches));
}
