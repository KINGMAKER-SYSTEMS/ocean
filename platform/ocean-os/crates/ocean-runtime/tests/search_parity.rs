//! Runs the `grep` tool with each of its two engines on the same folders and
//! compares what they find.
//!
//! Every case is recorded as `Same`, or as `Differs` with the reason and both
//! results written out. A new difference fails the test, and so does a listed
//! one that is gone: a change that closes a gap also moves its case to `Same`.
//! Random folders and patterns look for a difference that no case lists.
#![cfg(unix)]

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use ocean_runtime::artifacts::read_durable_artifact;
use ocean_runtime::capability::{BuiltinProvider, CapabilityRegistry, SessionContext};
use ocean_runtime::tools::grep::{
    GrepTool,
    SearchEngine::{self, Classic, Native},
};
use ocean_runtime::types::{AgentTool, AgentToolResult};
use proptest::{collection::vec, prelude::*, sample::select};
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// One search.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Row {
    /// Relative to the search root; the file name when the root is a file.
    path: String,
    line: u64,
    text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Found {
    /// In the order the search returned them.
    rows: Vec<Row>,
    /// Number of matches.
    total: usize,
    /// The pattern was searched as plain text.
    literal: bool,
    /// False when the search says that it could not look everywhere.
    complete: bool,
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
        if !self.complete {
            lines.push("incomplete".into());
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

/// One call of the `grep` tool.
fn call(
    engine: SearchEngine,
    root: &Path,
    pattern: &str,
    offset: usize,
    limit: usize,
) -> Result<AgentToolResult, String> {
    // Without a session folder, `native` shows absolute paths too.
    let tool = GrepTool::new().with_engine(engine);
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(tool.execute(
            "parity",
            json!({"pattern": pattern, "path": root, "offset": offset, "max_matches": limit}),
        ))
}

/// What one call found, and the next offset.
fn grep_page(
    engine: SearchEngine,
    root: &Path,
    pattern: &str,
    offset: usize,
    limit: usize,
) -> Result<(Found, Option<usize>), String> {
    call(engine, root, pattern, offset, limit).map(|result| read(&result, root))
}

fn read(result: &AgentToolResult, root: &Path) -> (Found, Option<usize>) {
    let records = &result.details["records"];
    let number = |value: &Value| value.as_u64().unwrap() as usize;
    let shown = number(&records["shown"]["end"]) - number(&records["shown"]["start"]);
    let output = result.content[0].as_text().unwrap();
    let note = "(pattern is not valid regex; searched as a literal substring)\n";
    let page = output.strip_prefix(note).unwrap_or(output);
    let page: String = page.split_inclusive('\n').take(shown).collect();
    let found = Found {
        rows: rows(&page, root),
        total: number(&records["observed"]),
        literal: output.starts_with(note),
        complete: !records["total"].is_null(),
    };
    let next = records["next_offset"].as_u64().map(|next| next as usize);
    (found, next)
}

fn rows(output: &str, root: &Path) -> Vec<Row> {
    let prefix = root.display().to_string();
    output
        .split_terminator('\n')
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
        .collect()
}

fn relative(root: &Path, path: &str) -> String {
    match path.trim_start_matches('/') {
        "" => root.file_name().unwrap().to_str().unwrap().to_owned(),
        path => path.to_owned(),
    }
}

/// `grep` returns at most 20,000 bytes at a time, so "all" is several pages.
fn grep(engine: SearchEngine, root: &Path, pattern: &str, page: Page) -> Found {
    let (offset, limit) = match page {
        Page::All => (0, usize::MAX),
        Page::One(offset, limit) => (offset, limit),
        Page::Every(limit) => (0, limit),
    };
    let (mut found, mut next) = grep_page(engine, root, pattern, offset + 1, limit).unwrap();
    while let (Some(offset), Page::All | Page::Every(_)) = (next, page) {
        let more;
        (more, next) = grep_page(engine, root, pattern, offset, limit).unwrap();
        found.rows.extend(more.rows);
    }
    found
}

// ---------------------------------------------------------------------------
// Cases.
// ---------------------------------------------------------------------------

enum Expect {
    Same(&'static [&'static str]),
    /// The reason, what `classic` finds and what `native` finds.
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
        let classic = grep(Classic, &root, self.pattern, self.page);
        let listed = in_disk_order(&root, &classic);
        assert_eq!(files(&classic), listed, "{}", self.name);
        let native = grep(Native, &root, self.pattern, self.page);
        let mut sorted = files(&native);
        sorted.sort();
        assert_eq!(files(&native), sorted, "{}: not in path order", self.name);
        // Let the temporary folder go, whatever a case locked in it.
        let _ = fs::set_permissions(dir.join("locked"), fs::Permissions::from_mode(0o700));
        (classic, native)
    }

    fn check(&self, classic: &Found, native: &Found) -> Result<(), String> {
        let (classic, native) = (classic.lines(), native.lines());
        let (reason, expected_classic, expected_native) = match self.expect {
            Same(rows) => ("same", rows, rows),
            Differs(reason, classic, native) => (reason, classic, native),
        };
        if classic == expected_classic && native == expected_native {
            // A listed difference must be one.
            if matches!(self.expect, Differs(..)) == (classic != native) {
                return Ok(());
            }
        }
        Err(format!(
            "{} ({reason})\n  classic {classic:?}\n  native  {native:?}\n",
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

/// The same files in the order the file system lists them. `classic` keeps that
/// order; `native` sorts by path. This is an accepted difference.
fn in_disk_order<'a>(root: &Path, found: &'a Found) -> Vec<&'a str> {
    let files = files(found);
    if files.len() < 2 {
        return files;
    }
    let mut listed = Vec::new();
    list(root, root, &mut listed);
    listed
        .iter()
        .filter_map(|path| files.iter().find(|file| *file == path).copied())
        .collect()
}

/// Everything below `folder`, relative to `root`. Links are not followed.
fn list(root: &Path, folder: &Path, listed: &mut Vec<String>) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        listed.push(path.strip_prefix(root).unwrap().to_str().unwrap().into());
        if entry.file_type().unwrap().is_dir() {
            list(root, &path, listed);
        }
    }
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

/// `.git/HEAD=x` makes a folder a repository for both engines.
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
            Same(&["keep:1:foo", "skip:1:foo"]),
        ),
        case(
            "nested repository",
            ".git/HEAD=x .gitignore=outer in/.git/HEAD=x in/.gitignore=inner in/outer=foo in/inner=foo",
            Same(&["in/outer:1:foo"]),
        ),
        case(
            "info/exclude of a linked worktree",
            "main/.git/HEAD=x main/.git/info/exclude=skip main/.git/worktrees/t/commondir=../.. \
             tree/skip=foo tree/keep=foo",
            Same(&["keep:1:foo"]),
        )
        .at("tree")
        .extra(|dir| {
            let git = dir.join("main/.git/worktrees/t");
            write(dir, "tree/.git", format!("gitdir: {}\n", git.display()));
        }),
        case(
            ".ignore above the root",
            ".ignore=skip root/skip=foo root/keep=foo",
            Same(&["keep:1:foo"]),
        )
        .at("root"),
        case(
            "a broken rule above the root",
            ".git/HEAD=x .gitignore={a root/keep=foo",
            Differs(
                "classic calls a result incomplete when it cannot read a rule above the root",
                &["keep:1:foo", "incomplete"],
                &["keep:1:foo"],
            ),
        )
        .at("root"),
        case(
            "a broken rule in the root",
            ".git/HEAD=x .gitignore={a keep=foo",
            Same(&["keep:1:foo"]),
        ),
        case(
            "re-included hidden file",
            ".ignore=!.shown .shown=foo .hidden=foo",
            Same(&[".shown:1:foo"]),
        ),
        case(
            "!.* with a .git folder",
            ".git/HEAD=x .git/note=foo .ignore=!.* keep=foo",
            Differs(
                "native searches no .git folder that it finds",
                &[".git/note:1:foo", "keep:1:foo"],
                &["keep:1:foo"],
            ),
        ),
        case(
            "naming the .git folder",
            ".git/HEAD=x .git/note=foo",
            Same(&["note:1:foo"]),
        )
        .at(".git"),
        case(
            ".gitignore inside a Jujutsu repository",
            ".jj/repo/x=x .gitignore=skip skip=foo keep=foo",
            Same(&["keep:1:foo"]),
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
            Same(NONE),
        )
        .at("target/debug"),
        case(
            "node_modules that is not ignored",
            "node_modules/m/index.js=foo",
            Same(&["node_modules/m/index.js:1:foo"]),
        ),
    ]
}

/// Opening a named pipe for reading waits for a writer.
fn pipe(dir: &Path) {
    let path = std::ffi::CString::new(dir.join("pipe").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
}

fn typed_paths() -> Vec<Case> {
    vec![
        case(
            "a rule beside a folder that the path leaves again",
            ".git/HEAD=x s/pkg/.gitignore=a s/lib/a=foo",
            Same(&["a:1:foo"]),
        )
        .at("s/pkg/../lib"),
        case(
            "a folder below a linked folder",
            ".git/HEAD=x real/.gitignore=one real/folder/sub/one=foo real/folder/sub/two=foo \
             links/.gitignore=two links/link->../real/folder",
            Same(&["two:1:foo"]),
        )
        .at("links/link/sub"),
        case("a hidden file", ".hidden=foo", Same(&[".hidden:1:foo"])).at(".hidden"),
        case(
            "an ignored file",
            ".git/HEAD=x .gitignore=skip skip=foo",
            Same(&["skip:1:foo"]),
        )
        .at("skip"),
        case("a file with a slash", "a=foo", Same(&["incomplete"])).at("a/"),
        case("a named pipe", "", Same(NONE)).at("pipe").extra(pipe),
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
        case("zero byte in text", "", Same(&["a:1:foo\\0bar"])).file("a", "foo\0bar\n"),
        case("zero byte in other data", "", Same(NONE)).file("a", b"foo\0\xff\n"),
        case(
            "Latin-1",
            "",
            Differs(
                "classic skips a file that is not UTF-8",
                NONE,
                &["a:1:foo", "a:2:caf\u{fffd} foo"],
            ),
        )
        .file("a", b"foo\ncaf\xe9 foo\n"),
        case(
            "UTF-8 with a byte-order mark",
            "",
            Differs(
                "classic keeps the byte-order mark in the first line",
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
            Same(&["a:1:<516 characters, clipped>"]),
        )
        .file("a", long),
        case("named pipe", "a=foo", Same(&["a:1:foo"])).extra(pipe),
    ]
}

fn links() -> Vec<Case> {
    vec![
        case(
            "link to a file",
            "a=foo link->a",
            Differs(
                "native does not read links to files",
                &["a:1:foo", "link:1:foo"],
                &["a:1:foo"],
            ),
        ),
        case(
            "link to a file outside the root",
            "a=foo root/link->../a",
            Differs("native does not read links to files", &["link:1:foo"], NONE),
        )
        .at("root"),
        case(
            "link to a folder",
            "real/a=foo link->real",
            Same(&["real/a:1:foo"]),
        ),
        case("broken link", "a=foo link->missing", Same(&["a:1:foo"])),
        case(
            "the root is a link",
            "real/a=foo link->real",
            Same(&["a:1:foo"]),
        )
        .at("link"),
        case(
            "the root is a link to a file",
            "a=foo link->a",
            Same(&["link:1:foo"]),
        )
        .at("link"),
        case(
            "the root is a broken link",
            "link->missing",
            Same(&["incomplete"]),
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
        case("limit 0", "", Same(&["total 2"]))
            .file("a", "foo\nfoo\n")
            .page(Page::One(0, 0)),
        case("limit 1", "", Same(&["a:1:foo", "total 2"]))
            .file("a", "foo\nfoo\n")
            .page(Page::One(0, 1)),
        five(case("offsets across files", "c=foo", Same(FIVE))).page(Page::Every(1)),
        case(
            "the last of 31,251 matches in one file",
            "",
            Same(&["a:31251:foo", "total 31251"]),
        )
        .file("a", "foo\n".repeat(31_251))
        .page(Page::One(31_250, 1)),
        case("one match in 10,001 files", "z=foo", Same(&["z:1:foo"])).extra(|dir| {
            for file in 0..10_000 {
                write(dir, &file.to_string(), "bar\n");
            }
        }),
    ]
}

fn carriage_returns() -> Vec<Case> {
    const FOO: &[&str] = &["a:1:foo"];
    const FOO_R: &[&str] = &["a:1:foo\\r"];
    const FOO_BAR: &[&str] = &["a:1:foo\\rbar"];
    [
        ("foo\r\n", "foo$", Same(FOO)),
        ("foo\r\n", "^bar", Same(NONE)),
        ("foo\r\n", "foo.bar", Same(NONE)),
        ("foo\r\n", "foo\\s", Same(NONE)),
        ("foo\r\n", "foo[^z]bar", Same(NONE)),
        ("foo\r\n", "foo\\r", Same(NONE)),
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
    let mut cases = vec![
        // Valid only for bytes that need not be UTF-8.
        case("any byte", "", Same(&["a:1:(?-u:.)foo", "literal"]))
            .file("a", "(?-u:.)foo\nxfoo\n")
            .pattern("(?-u:.)foo"),
        case(
            "a comment at the end",
            "",
            Same(&["a:1:foo", "a:2:foo # note"]),
        )
        .file("a", "foo\nfoo # note\nbar\n")
        .pattern("(?x)foo # note"),
        case(
            "between the two bytes of a character",
            "",
            Differs(
                "classic finds an empty match only between characters",
                NONE,
                &["a:1:a\u{e9}a"],
            ),
        )
        .file("a", "a\u{e9}a\n")
        .pattern("(?-u:\\B)"),
    ];
    let one_file = [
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
        ("foo\\nbar", Same(NONE)),
        ("foo\\n?", Same(&["a:1:foo", "a:4:foo( a)|(b"])),
        ("foo(", Same(&["a:4:foo( a)|(b", "literal"])),
        ("a)|(b", Same(&["a:4:foo( a)|(b", "literal"])),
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
    ];
    cases.extend(one_file.into_iter().map(|(pattern, expect)| {
        case(format!("pattern {pattern:?}"), "", expect)
            .file("a", "foo\nbar\n\nfoo( a)|(b\nFOOD\n\u{e9}\n")
            .pattern(pattern)
    }));
    cases
}

fn errors() -> Vec<Case> {
    let mut cases = vec![case("missing root", "", Same(&["incomplete"])).at("missing")];
    // Root can read everything.
    if unsafe { libc::geteuid() } != 0 {
        let lock = |dir: &Path| {
            let locked = fs::Permissions::from_mode(0o000);
            fs::set_permissions(dir.join("locked"), locked).unwrap();
        };
        cases.extend([
            case(
                "unreadable folder",
                "a=foo locked/b=foo",
                Same(&["a:1:foo", "incomplete"]),
            )
            .extra(lock),
            case(
                "the root is unreadable",
                "locked/b=foo",
                Same(&["incomplete"]),
            )
            .at("locked")
            .extra(lock),
            case(
                "unreadable file",
                "a=foo locked=foo",
                Same(&["a:1:foo", "incomplete"]),
            )
            .extra(lock),
            case(
                "unreadable file over 4 MiB",
                "a=foo",
                Differs(
                    "native opens a file before it looks at the size",
                    &["a:1:foo"],
                    &["a:1:foo", "incomplete"],
                ),
            )
            .extra(move |dir| {
                let file = fs::File::create(dir.join("locked")).unwrap();
                file.set_len(4 * 1024 * 1024 + 1).unwrap();
                lock(dir);
            }),
        ]);
    }
    cases
}

/// Run a test again in a child process with an empty home, so that neither
/// engine sees the ignore rules of whoever runs it.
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
            let (classic, native) = case.run();
            if let Err(difference) = case.check(&classic, &native) {
                wrong.push_str(&difference);
            }
        }
        assert!(wrong.is_empty(), "not as recorded:\n{wrong}");
    });
}

/// Planted: a row `native` loses, a row it invents, lines of one file in the
/// wrong order in either engine, and a listed difference that is gone.
#[test]
fn an_unlisted_difference_fails() {
    let rows = &["a:1:foo", "a:2:foo", "b:1:foo"];
    let same = case("same", "b=foo", Same(rows)).file("a", "foo\nfoo\n");
    let (classic, native) = same.run();
    assert_eq!(same.check(&classic, &native), Ok(()));
    let mut shorter = native.clone();
    shorter.rows.pop();
    assert!(same.check(&classic, &shorter).is_err());
    let mut longer = native.clone();
    longer.rows.push(longer.rows[0].clone());
    assert!(same.check(&classic, &longer).is_err());
    let swapped = |found: &Found| {
        let mut found = found.clone();
        let first = found.rows.iter().position(|row| row.path == "a").unwrap();
        found.rows.swap(first, first + 1);
        found
    };
    assert!(same.check(&classic, &swapped(&native)).is_err());
    assert!(same.check(&swapped(&classic), &native).is_err());

    let listed = case("listed", "", Differs("reason", rows, rows));
    assert!(listed.check(&classic, &native).is_err());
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
// Random searches.
// ---------------------------------------------------------------------------

/// `native` finds exactly what `classic` finds outside of `.git` folders and
/// links to files, so it shows no line that `classic` does not. The folders here
/// hold nothing unreadable.
fn assert_as_strict(root: &Path, pattern: &str) -> Result<(), TestCaseError> {
    let sorted = |engine| {
        let mut found = grep(engine, root, pattern, Page::All);
        found.rows.sort();
        found
    };
    let mut expected = sorted(Classic);
    if root.is_dir() {
        expected.rows.retain(|row| {
            let in_git = row.path.split('/').any(|name| name == ".git");
            !in_git && !root.join(&row.path).is_symlink()
        });
        expected.total = expected.rows.len();
    }
    // `classic` also calls a result incomplete for a broken rule above the root.
    expected.complete = root.exists();
    prop_assert_eq!(expected, sorted(Native), "{}", root.display());
    Ok(())
}

fn random() -> ProptestConfig {
    ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

fn random_text(pieces: &'static [&'static str]) -> impl Strategy<Value = String> {
    vec(select(pieces), 0..9).prop_map(|pieces| pieces.concat())
}

fn random_path() -> impl Strategy<Value = String> {
    const NAMES: &[&str] = &[
        ".git",
        ".jj",
        ".hidden",
        "node_modules",
        "global",
        "a",
        "b",
        "a.b",
        "\u{e9}",
    ];
    vec(select(NAMES), 1..4).prop_map(|names| names.join("/"))
}

/// A path and its content.
fn random_file() -> impl Strategy<Value = (String, String)> {
    const STARTS: &[&str] = &["", "!", "/", "!/", "**/", "!**/", "a/", "\\"];
    const NAMES: &[&str] = &[
        "a", "b", "a.b", "\u{e9}", ".git", ".hidden", "global", "*", ".*", "*.b", "a*", "[ab]",
        "[!a]", "{a,b}", "?", "#",
    ];
    const ENDS: &[&str] = &["", "/", "/*", "/**", "/b", "/**/b", " "];
    const IGNORE_FILES: &[&str] = &[".gitignore", ".ignore", ".git/info/exclude"];
    let rule = (select(STARTS), select(NAMES), select(ENDS))
        .prop_map(|(start, name, end)| format!("{start}{name}{end}\n"));
    let folder = || prop_oneof![Just(String::from(".")), random_path()];
    let rules = (folder(), select(IGNORE_FILES), vec(rule, 1..4))
        .prop_map(|(folder, name, rules)| (format!("{folder}/{name}"), rules.concat()));
    let repository = folder().prop_map(|folder| (format!("{folder}/.git/HEAD"), "foo\n".into()));
    let file = random_path().prop_map(|path| (path, "foo\n".into()));
    prop_oneof![4 => file, 2 => rules, 1 => repository]
}

#[test]
fn random_folders() {
    in_an_empty_home("random_folders", || {
        // Git's own ignore file, for every repository of this child process.
        let settings = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap());
        write(&settings, "git/ignore", "global\n");
        proptest!(random(), |(
            files in vec(random_file(), 1..16),
            links in vec((random_path(), random_path()), 0..3),
            root in any::<prop::sample::Index>(),
            suffix in select(&["", "/", "/.", "/..", "/../a"][..]),
        )| {
            let (_guard, dir) = temporary_folder();
            // One folder down, so that `..` stays in the temporary folder.
            let top = dir.join("top");
            // Not every file fits: `a` and `a/b` cannot both be one.
            for (path, content) in files {
                let path = top.join(path);
                if fs::create_dir_all(path.parent().unwrap()).is_ok() {
                    let _ = fs::write(path, content);
                }
            }
            for (path, target) in links {
                let path = top.join(path);
                if fs::create_dir_all(path.parent().unwrap()).is_ok() {
                    let _ = symlink(top.join(target), path);
                }
            }
            let mut roots = vec![String::from(".")];
            list(&top, &top, &mut roots);
            roots.sort();
            let root = top.join(root.get(&roots));
            // At random, macOS says that `link/` is there when it links to a file.
            let suffix = if root.is_symlink() && root.is_file() { "" } else { suffix };
            let root = PathBuf::from(format!("{}{suffix}", root.display()));
            assert_as_strict(&root, "foo")?;
        });
    });
}

/// More files than one window of `native` holds, and more matches in one file
/// than its share of a window.
#[test]
fn several_windows_of_files() {
    let (_guard, dir) = temporary_folder();
    for file in 0..600 {
        let path = format!("{}/{file}", file % 7);
        write(&dir, &path, "foo\n".repeat(file % 5));
    }
    write(&dir, "3/many", "foo\n".repeat(1_000));
    assert_as_strict(&dir, "foo").unwrap();
}

/// The output for one file is the same, byte for byte.
#[test]
fn random_patterns() {
    const PATTERN: &[&str] = &[
        "a", "b", "\u{e9}", "\\x{e9}", ".", "^", "$", "\\b", "\\B", "\\A", "\\z", "\\s", "\\S",
        "\\w", "\\pL", "\\r", "\\n", "\r", "\n", " ", "#", "|", "(", ")", "*", "+", "?", "{2}",
        "[^a]", "[", "]", "\\", "(?i)", "(?m)", "(?s)", "(?x)", "(?R)", "(?U)", "(?-u)", "(?:",
        "(?mR:$)", "\\x00",
    ];
    const TEXT: &[&str] = &[
        "a", "b", "A", "\u{e9}", "\u{c9}", "\u{85}", "\u{2028}", "\r", "\n", "\r\n", "\r\r\n", " ",
        "#", "(", ")", "\\", "\0",
    ];
    in_an_empty_home("random_patterns", || {
        let (_guard, dir) = temporary_folder();
        let file = dir.join("a");
        proptest!(random(), |(pattern in random_text(PATTERN), text in random_text(TEXT))| {
            // The listed difference between the bytes of one character.
            if pattern.contains("(?-u)") && pattern.contains("\\B") {
                return Ok(());
            }
            fs::write(&file, text).unwrap();
            let output = |engine| {
                let result = call(engine, &file, &pattern, 1, 200).unwrap();
                let text = result.content[0].as_text().unwrap().to_owned();
                (text, result.details["records"].clone())
            };
            prop_assert_eq!(output(Classic), output(Native));
        });
    });
}

// ---------------------------------------------------------------------------
// Replaying recorded searches on a real folder.
// ---------------------------------------------------------------------------

/// Why only one engine has a row.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cause {
    /// `native` does not read links to files.
    Link,
    /// `classic` skips a file that is not UTF-8, and keeps a byte-order mark in
    /// the first line.
    Encoding,
    /// Unexplained.
    Neither,
}

fn cause(root: &Path, row: &Row, found_by: SearchEngine) -> Cause {
    // The path of a root that is a file is its name.
    if root.is_file() {
        return cause(root.parent().unwrap(), row, found_by);
    }
    let mut file = root.to_path_buf();
    let linked = Path::new(&row.path).components().any(|component| {
        file.push(component);
        file.is_symlink()
    });
    let content = fs::read(&file).unwrap_or_default();
    let marked = row.line == 1 && content.starts_with("\u{feff}".as_bytes());
    match found_by {
        Classic if linked => Cause::Link,
        Native if std::str::from_utf8(&content).is_err() => Cause::Encoding,
        _ if marked => Cause::Encoding,
        _ => Cause::Neither,
    }
}

/// Every row that one search finds, read from its saved output when they do not
/// fit on a page, and the milliseconds it takes. Rows are missing when they fit
/// whole in neither.
fn timed(engine: SearchEngine, root: &Path, pattern: &str) -> Result<(Found, u128), String> {
    let state = tempfile::tempdir().unwrap();
    let session = SessionContext {
        cwd: state.path().into(),
        session_id: Some("replay".into()),
        artifacts: true,
        ..SessionContext::default()
    };
    let provider = BuiltinProvider::with_artifact_state(state.path()).with_search_engine(engine);
    let args = json!({"pattern": pattern, "path": root});
    let (result, time) = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let tools = CapabilityRegistry::new(vec![Arc::new(provider)])
                .tools_for_session(&session)
                .await;
            let grep = tools.iter().find(|tool| tool.name() == "grep").unwrap();
            let start = Instant::now();
            let result = grep.execute("replay", args).await;
            (result, start.elapsed().as_millis())
        });
    let result = result.map_err(|error| match error.as_str() {
        "filesystem walk exceeded its time budget" => format!("out of time after {time} ms"),
        _ => String::from("failed"),
    })?;
    let (mut found, _) = read(&result, root);
    let records = &result.details["records"];
    if let Some(id) = records["recovery"]["id"].as_str() {
        let (_, saved) = read_durable_artifact(state.path(), "replay", id).unwrap();
        found.rows = rows(&String::from_utf8(saved).unwrap(), root);
    } else if records["rows_clipped"] == true {
        found.rows.clear();
    }
    Ok((found, time))
}

/// Run every `{"pattern", "path"}` line of `replay` once in both. The report
/// names a search only by its line number, so it can be shared when the searches
/// and the folder cannot. A speed test repeats a line, so that the files are in
/// the cache.
fn replay(root: &Path, replay: &str) -> String {
    let mut report = String::new();
    let mut unexplained = 0;
    let mut not_compared = 0;
    for (index, line) in replay.lines().enumerate() {
        write!(report, "line {}: ", index + 1).unwrap();
        let search: Value = serde_json::from_str(line).unwrap_or_default();
        let (Some(pattern), Some(path)) = (search["pattern"].as_str(), search["path"].as_str())
        else {
            report.push_str("not a pattern and a path\n");
            continue;
        };
        let root = root.join(path);
        let mut both = Vec::new();
        for (name, engine) in [("classic", Classic), ("native", Native)] {
            let (found, time) = match timed(engine, &root, pattern) {
                Ok(found) => found,
                Err(error) => {
                    write!(report, "{name} {error}; ").unwrap();
                    continue;
                }
            };
            let incomplete = if found.complete { "" } else { " (incomplete)" };
            write!(report, "{name} {} in {time} ms{incomplete}; ", found.total).unwrap();
            // The two orders differ, so only all rows can be compared.
            if found.rows.len() == found.total {
                both.push(found.rows.into_iter().collect::<HashSet<_>>());
            }
        }
        let [classic, native] = &both[..] else {
            report.push_str("rows not compared\n");
            not_compared += 1;
            continue;
        };
        for (name, engine, one, other) in [
            ("classic", Classic, classic, native),
            ("native", Native, native, classic),
        ] {
            let causes: Vec<_> = one
                .difference(other)
                .map(|row| cause(&root, row, engine))
                .collect();
            let count = |cause| causes.iter().filter(|other| **other == cause).count();
            unexplained += count(Cause::Neither);
            write!(
                report,
                "only {name} {} (link {}, encoding {}, neither {}); ",
                causes.len(),
                count(Cause::Link),
                count(Cause::Encoding),
                count(Cause::Neither),
            )
            .unwrap();
        }
        report.push('\n');
    }
    writeln!(
        report,
        "unexplained rows: {unexplained}; searches not compared: {not_compared}"
    )
    .unwrap();
    report
}

#[test]
fn replay_output_is_private() {
    in_an_empty_home("replay_output_is_private", || {
        let (_guard, root) = temporary_folder();
        let secret = "secret-word\n";
        write(&root, "secret-folder/secret-a", secret);
        write(&root, "secret-folder/secret-mark", "\u{feff}secret-word\n");
        write(&root, "secret-folder/secret-latin", b"secret-word \xe9\n");
        symlink("secret-a", root.join("secret-folder/secret-link")).unwrap();
        // The planted difference: only `classic` searches a .git folder.
        write(&root, "secret-folder/.ignore", "!.*\n");
        write(&root, "secret-folder/.git/secret-note", secret.repeat(2));
        // More rows than fit on a page, and more than an artifact may hold.
        write(&root, "secret-many", secret.repeat(2_000));
        let line = format!("secret-word{}\n", "x".repeat(100_000));
        for file in 0..3 {
            write(&root, &format!("secret-large/{file}"), line.repeat(30));
        }
        // Clipped, all rows fit on a page. Whole, an artifact cannot hold them.
        let line = format!("secret-word{}\n", "x".repeat(1024 * 1024));
        for file in 0..3 {
            write(&root, &format!("secret-long/{file}"), line.repeat(3));
        }
        let searches = [
            r#"{"pattern": "secret-word", "path": "secret-folder"}"#,
            r#"{"pattern": "secret-word", "path": "secret-missing"}"#,
            r#"{"pattern": "secret-word", "path": "secret-many"}"#,
            r#"{"pattern": "secret-word", "path": "secret-large"}"#,
            r#"{"pattern": "secret-word", "path": "secret-long"}"#,
            r#"{"pattern": "secret-word""#,
        ];
        let report = replay(&root, &searches.join("\n"));
        let lines: Vec<&str> = report.lines().collect();
        assert_eq!(lines.len(), 7, "{report}");
        let (_, only) = lines[0].split_once("only classic ").unwrap();
        assert_eq!(
            only,
            "4 (link 1, encoding 1, neither 2); \
             only native 2 (link 0, encoding 2, neither 0); "
        );
        assert_eq!(lines[1].matches("(incomplete)").count(), 2, "{report}");
        assert_eq!(lines[2].matches(" 2000 in ").count(), 2, "{report}");
        assert!(lines[2].contains("only classic 0 "), "{report}");
        assert!(lines[2].contains("only native 0 "), "{report}");
        assert_eq!(lines[3].matches(" 90 in ").count(), 2, "{report}");
        assert!(lines[3].ends_with("rows not compared"), "{report}");
        assert_eq!(lines[4].matches(" 9 in ").count(), 2, "{report}");
        assert!(lines[4].ends_with("rows not compared"), "{report}");
        assert_eq!(lines[5], "line 6: not a pattern and a path");
        assert_eq!(lines[6], "unexplained rows: 2; searches not compared: 2");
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
