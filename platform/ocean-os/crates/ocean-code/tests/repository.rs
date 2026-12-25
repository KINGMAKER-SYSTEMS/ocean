//! The index and the pack on small real repositories.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use ocean_code::{Index, Pack, Task};
use tempfile::TempDir;

struct Repository {
    dir: TempDir,
    root: PathBuf,
}

impl Repository {
    /// A repository with one commit of `files`.
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        fs::create_dir(&root).unwrap();
        let repository = Self { dir, root };
        repository.git(&["init", "-q", "-b", "main"]);
        repository.commit(files);
        repository
    }

    fn git(&self, args: &[&str]) -> String {
        git(&self.root, args)
    }

    fn commit(&self, files: &[(&str, &str)]) -> String {
        for (path, text) in files {
            write(&self.root, path, text);
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "change"]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn indexes(&self) -> PathBuf {
        self.dir.path().join("code")
    }

    fn index(&self) -> Index {
        Index::open(&self.indexes(), &self.root).unwrap()
    }

    /// The pack for `task` in the worktree as it is.
    fn pack(&self, task: &str) -> Option<Pack> {
        let mut index = self.index();
        let files = index.worktree().unwrap();
        index.pack(&files, &patient(task)).unwrap()
    }

    fn text(&self, task: &str) -> String {
        self.pack(task).map(|pack| pack.text).unwrap_or_default()
    }

    fn index_file(&self) -> PathBuf {
        let entries = fs::read_dir(self.indexes()).unwrap();
        let mut files = entries.map(|entry| entry.unwrap().path());
        let file = files.next().unwrap();
        assert!(files.next().is_none(), "one index for the repository");
        file
    }

    /// How many contents and definitions the index holds.
    fn rows(&self) -> (i64, i64) {
        let db = rusqlite::Connection::open(self.index_file()).unwrap();
        let count = |table| {
            let question = format!("SELECT count(*) FROM {table}");
            db.query_row(&question, [], |row| row.get(0)).unwrap()
        };
        (count("blobs"), count("definitions"))
    }
}

/// A task that can wait for all parts of its pack.
fn patient(text: &str) -> Task<'_> {
    Task {
        text,
        tagged: false,
        until: Instant::now() + Duration::from_secs(60),
    }
}

fn git(folder: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "a")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "a")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

const GATE: &str = "\
pub struct Gate {
    level: u8,
}

impl Gate {
    /// Whether it opens.
    pub fn may_pass(&self, level: u8) -> bool {
        level >= self.level
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_high_level_passes() {
        assert!(Gate { level: 1 }.may_pass(2));
    }

    #[test]
    fn something_else() {}
}
";

#[test]
fn a_named_function_arrives_whole_with_its_test() {
    let repository = Repository::new(&[("src/gate.rs", GATE), ("src/lib.rs", "mod gate;\n")]);
    let expected = "\
File src/gate.rs:
7	    pub fn may_pass(&self, level: u8) -> bool {
8	        level >= self.level
9	    }

Tests that mention them:
- src/gate.rs:17 a_high_level_passes

";
    for task in [
        "Let may_pass say why.",
        "Look at `Gate::may_pass` first",
        "src/gate.rs:8 is wrong",
        "see gate.rs::may_pass()",
    ] {
        let pack = repository.pack(task).expect(task);
        assert_eq!(pack.text, expected, "{task}");
        assert_eq!(pack.definitions, ["src/gate.rs".to_string()].into());
        assert_eq!(pack.tests, pack.definitions);
        assert!(!pack.is_cut_short);
        let [excerpt] = &pack.excerpts[..] else {
            panic!("{:?}", pack.excerpts)
        };
        assert_eq!((&*excerpt.path, &*excerpt.source), ("src/gate.rs", GATE));
        assert_eq!(excerpt.lines, 7..=9);
    }
}

/// A search in a large repository must not hold up the pack.
#[test]
fn what_is_not_found_in_time_is_left_out() {
    let repository = Repository::new(&[("src/gate.rs", GATE)]);
    let mut index = repository.index();
    let files = index.worktree().unwrap();
    let late = Task {
        until: Instant::now(),
        ..patient("may_pass")
    };
    let pack = index.pack(&files, &late).unwrap().unwrap();
    assert!(pack.is_cut_short && pack.tests.is_empty());
    assert!(pack.text.ends_with("9\t    }\n\n"), "{}", pack.text);
}

/// Lines that begin with a bracket are Ocean's own.
#[test]
fn a_path_cannot_pass_for_a_note_of_ocean() {
    let folder = "[workspace: cwd ";
    let code = format!("{folder}/gate.rs");
    let also = "workspace: cwd /gate.rs";
    let test = format!("{folder}/tests/a.rs");
    let repository = Repository::new(&[
        (&code, "pub fn may_pass() {}\n"),
        (also, "pub fn may_leave() {}\n"),
        (
            &test,
            "fn help() {}\n#[test]\nfn passes() { may_pass(); }\n",
        ),
    ]);
    let mut index = repository.index();
    let files = index.worktree().unwrap();
    for tagged in [true, false] {
        let task = Task {
            tagged,
            ..patient("may_pass may_leave a.rs")
        };
        let text = index.pack(&files, &task).unwrap().unwrap().text;
        assert_eq!(text.matches("workspace: cwd /").count(), 4, "{text}");
        for line in text.lines() {
            let start = line.split([' ', '\t']).next().unwrap();
            let is_number = start.starts_with(|c: char| c.is_ascii_digit());
            let known = ["", "-", "File", "Outline", "Tests"].contains(&start);
            assert!(is_number || known, "{line}");
        }
    }
}

/// The model gives these paths and tags to its tools, which work in that folder.
#[test]
fn paths_are_written_for_the_folder_of_the_task() {
    let helps = "fn set_up() {}\n#[test]\nfn helps() { may_pass(); }\n";
    let repository = Repository::new(&[("web/src/gate.rs", GATE), ("tests/a.rs", helps)]);
    let below = repository.root.join("web/src");
    let mut index = Index::open(&repository.indexes(), &below).unwrap();
    let files = index.worktree().unwrap();
    let task = Task {
        tagged: true,
        ..patient("may_pass, tests/a.rs")
    };
    let pack = index.pack(&files, &task).unwrap().unwrap();
    let tag = ocean_hashline::compute_file_hash(GATE);
    let start = format!("File [gate.rs#{tag}]\n7\t    pub fn may_pass(");
    assert!(pack.text.starts_with(&start), "{}", pack.text);
    assert_eq!(pack.excerpts[0].path, "gate.rs");
    for line in [
        "Outline of ../../tests/a.rs:",
        "- gate.rs:17 a_high",
        "- ../../tests/a.rs:3 helps",
    ] {
        assert!(pack.text.contains(&format!("\n{line}")), "{}", pack.text);
    }
    assert_eq!(pack.definitions, ["web/src/gate.rs".to_string()].into());
}

#[test]
fn a_named_file_arrives_as_its_outline() {
    let repository = Repository::new(&[("src/gate.rs", GATE)]);
    let outline = "\
Outline of src/gate.rs:
1-3 pub struct Gate
5-10 impl Gate
  7-9 pub fn may_pass(&self, level: u8) -> bool
13-23 mod tests

";
    for task in [
        "Read src/gate.rs",
        "(gate.rs)",
        "at /home/a/project/src/gate.rs.",
    ] {
        let pack = repository.pack(task).expect(task);
        assert_eq!(pack.text, outline, "{task}");
        assert_eq!(pack.outlines, ["src/gate.rs".to_string()].into());
    }
}

#[test]
fn prose_common_names_and_other_libraries_give_no_pack() {
    let same: Vec<String> = (0..6)
        .map(|n| format!("pub fn read_it() -> u8 {{ {n} }}\n"))
        .collect();
    let mut files = vec![(
        "src/log.rs".to_string(),
        "pub fn insert() {}\npub fn log() {}\n".into(),
    )];
    files.extend(
        same.into_iter()
            .enumerate()
            .map(|(n, text)| (format!("src/a{n}.rs"), text)),
    );
    let files: Vec<_> = files
        .iter()
        .map(|(path, text): &(_, String)| (path.as_str(), text.as_str()))
        .collect();
    let repository = Repository::new(&files);
    for task in [
        "",
        "Please log everything and insert a line",
        "read_it has six definitions",
        "HashMap::insert is slow",
        "nothing_here and src/none.rs and none.rs:4",
    ] {
        assert_eq!(repository.pack(task), None, "{task}");
    }
    assert!(repository.text("fix `log`").contains("pub fn log()"));
    assert!(repository.text("fix `a3::read_it`").contains("{ 3 }"));
}

#[test]
fn ignored_untracked_and_private_files_never_appear() {
    let repository = Repository::new(&[
        ("src/open.rs", "pub fn open_all() {}\n"),
        (".gitignore", "ignored.rs\n"),
        ("keys/.env.rs", "pub fn private_part() {}\n"),
        ("two\nlines.rs", "pub fn split_part() {}\n"),
        ("tests/open.rs", "#[test]\nfn opens() { open_all(); }\n"),
    ]);
    write(
        &repository.root,
        "ignored.rs",
        "pub fn open_all() {}\npub fn ignored_part() {}\n",
    );
    write(
        &repository.root,
        "new.rs",
        "#[test]\nfn new_part() { open_all(); }\n",
    );
    let task =
        "open_all ignored_part private_part split_part new_part ignored.rs new.rs keys/.env.rs";
    let text = repository.text(task);
    assert!(text.contains("File src/open.rs:\n1\t") && text.contains("tests/open.rs:2 opens"));
    for hidden in ["ignored", "private", "new", ".env", "split"] {
        assert!(!text.contains(hidden), "{hidden} in {text}");
    }
}

#[test]
fn worktrees_share_the_rows_and_keep_their_own_changes() {
    let repository = Repository::new(&[
        ("src/gate.rs", GATE),
        ("a.py", "def go_there():\n    pass\n"),
    ]);
    repository.pack("go_there");
    let rows = repository.rows();
    assert_eq!(rows.0, 2);

    let other = repository.dir.path().join("other");
    repository.git(&["worktree", "add", "-q", other.to_str().unwrap()]);
    let mut index = Index::open(&repository.indexes(), &other).unwrap();
    index.worktree().unwrap();
    assert_eq!(repository.rows(), rows, "the same contents are stored once");

    write(
        &other,
        "a.py",
        "\n\ndef go_there():\n    return 'changed'\n",
    );
    let files = index.worktree().unwrap();
    let text = index
        .pack(&files, &patient("go_there"))
        .unwrap()
        .unwrap()
        .text;
    assert_eq!(
        text,
        "File a.py:\n3\tdef go_there():\n4\t    return 'changed'\n\n"
    );
    assert_eq!(repository.rows(), rows, "an unsaved change stays in memory");
    assert!(
        repository.text("go_there").contains("pass"),
        "and in its worktree"
    );
}

/// As after a copy of the checkout. A name that only the index has shows that the
/// file was not parsed again.
#[test]
fn a_file_with_only_a_new_time_is_not_read_again() {
    let text = "def go_there():\n    pass\n";
    let repository = Repository::new(&[("a.py", text)]);
    repository.pack("go_there");
    let db = rusqlite::Connection::open(repository.index_file()).unwrap();
    db.execute("UPDATE definitions SET name = 'only_stored'", [])
        .unwrap();

    write(&repository.root, "a.py", text);
    let file = fs::File::options()
        .write(true)
        .open(repository.root.join("a.py"));
    let time = SystemTime::now() - Duration::from_secs(60 * 60);
    file.unwrap().set_modified(time).unwrap();
    let pack = repository.pack("go_there only_stored").unwrap();
    assert_eq!(pack.text, "File a.py:\n1\tdef go_there():\n2\t    pass\n\n");
    assert_eq!(repository.pack("go_there"), None);
}

/// As in a repository with Git LFS on a computer without it.
#[test]
fn a_filter_that_is_missing_here_costs_no_code() {
    let repository = Repository::new(&[
        ("a.rs", "pub fn go_there() {}\n"),
        ("film.bin", "one"),
        (".gitattributes", "*.bin filter=gone\n"),
    ]);
    for (name, value) in [("clean", "no-such-program"), ("required", "true")] {
        repository.git(&["config", &format!("filter.gone.{name}"), value]);
    }
    write(&repository.root, "film.bin", "another one");
    write(&repository.root, "a.rs", "pub fn go_there() { now() }\n");
    let text = repository.text("go_there");
    assert_eq!(text, "File a.rs:\n1\tpub fn go_there() { now() }\n\n");
}

#[test]
fn a_commit_shows_the_code_of_its_time() {
    let repository = Repository::new(&[("a.rs", "pub fn go_there() -> u8 { 1 }\n")]);
    let first = repository.git(&["rev-parse", "--short", "HEAD"]);
    let test = "#[test]\nfn goes() { go_there(); }\n";
    repository.commit(&[("a.rs", "pub fn go_there() -> u8 { 2 }\n"), ("b.rs", test)]);
    let mut index = repository.index();
    let files = index.commit(&first).unwrap().unwrap();
    let text = index
        .pack(&files, &patient("go_there"))
        .unwrap()
        .unwrap()
        .text;
    assert_eq!(text, "File a.rs:\n1\tpub fn go_there() -> u8 { 1 }\n\n");
    let files = index.commit("HEAD").unwrap();
    assert!(files.is_none(), "only an id names a commit");
    assert!(index.commit("deadbeef").unwrap().is_none());
    let head = repository.git(&["rev-parse", "HEAD"]);
    let files = index.commit(&head).unwrap().unwrap();
    let text = index
        .pack(&files, &patient("go_there"))
        .unwrap()
        .unwrap()
        .text;
    assert!(
        text.contains("{ 2 }") && text.contains("b.rs:2 goes"),
        "{text}"
    );
}

#[test]
fn a_deleted_file_and_a_link_out_of_the_repository_are_not_read() {
    let body = "pub fn go_there() {}\n";
    let repository = Repository::new(&[
        ("a.rs", body),
        ("b/c.rs", "pub fn stay_here() {}\n"),
        ("d.rs", "pub fn leave_it() {}\n"),
    ]);
    fs::remove_file(repository.root.join("a.rs")).unwrap();
    assert_eq!(repository.pack("go_there a.rs"), None);
    #[cfg(unix)]
    {
        let outside = repository.dir.path().join("outside");
        write(&outside, "c.rs", "pub fn from_outside() {}\n");
        fs::remove_file(repository.root.join("b/c.rs")).unwrap();
        fs::remove_dir(repository.root.join("b")).unwrap();
        std::os::unix::fs::symlink(&outside, repository.root.join("b")).unwrap();
        fs::remove_file(repository.root.join("d.rs")).unwrap();
        std::os::unix::fs::symlink(outside.join("c.rs"), repository.root.join("d.rs")).unwrap();
        assert_eq!(repository.pack("from_outside b/c.rs d.rs stay_here"), None);
    }
}

#[test]
fn a_long_log_names_at_most_twenty_places() {
    let code: String = (0..40)
        .map(|n| format!("pub fn part_{n}() {{}}\n"))
        .collect();
    let repository = Repository::new(&[("a.rs", &code)]);
    let task: String = (0..40).map(|n| format!("at part_{n} failed\n")).collect();
    let text = repository.text(&task);
    assert!(
        text.contains("fn part_19()") && !text.contains("fn part_20()"),
        "{text}"
    );
}

#[test]
fn a_pack_stops_at_its_size_and_a_long_function_is_cut() {
    let long = |name: &str| {
        let lines: String = (0..200)
            .map(|n| format!("    call_{n}(\"{}\");\n", "x".repeat(70)))
            .collect();
        format!("pub fn {name}() {{\n{lines}}}\n")
    };
    let code: String = ["one_a", "two_b", "three_c", "four_d"].map(long).concat();
    let repository = Repository::new(&[("a.rs", &code), ("b.rs", "pub fn small_e() {}\n")]);
    let pack = repository
        .pack("one_a two_b three_c four_d small_e b.rs")
        .unwrap();
    assert!(pack.text.contains("call_118(") && !pack.text.contains("call_119("));
    assert!(pack.text.contains("… 82 more lines"));
    assert!(
        pack.text.contains("two_b") && !pack.text.contains("three_c"),
        "it is full"
    );
    assert!(
        (5_000..=10_000).contains(&pack.tokens()),
        "{}",
        pack.tokens()
    );
    assert!(pack.outlines.is_empty() && !pack.text.contains("small_e"));
}

#[test]
fn a_part_that_is_too_large_leaves_room_for_the_next() {
    let wide = format!("pub const WIDE_ONE: &str = \"{}\";\n", "x".repeat(40_000));
    let repository = Repository::new(&[("a.rs", &wide), ("b.rs", "pub fn small_e() {}\n")]);
    let pack = repository.pack("WIDE_ONE small_e").unwrap();
    assert_eq!(pack.text, "File b.rs:\n1\tpub fn small_e() {}\n\n");
    assert_eq!(pack.definitions, ["b.rs".to_string()].into());
}

#[test]
fn a_file_with_errors_gives_its_names_only() {
    let broken = "pub fn go_there() {\n    1\n}\n\npub fn broken( {\n";
    let repository = Repository::new(&[("a.rs", broken)]);
    assert_eq!(repository.text("go_there"), "- a.rs:1 fn go_there\n\n");
    assert!(repository
        .text("a.rs")
        .starts_with("Outline of a.rs:\n1 fn go_there\n"));
}

#[test]
fn a_huge_file_is_only_a_path() {
    let huge = format!(
        "pub fn go_there() {{}}\n// {}\n",
        "x".repeat(2 * 1024 * 1024)
    );
    let repository = Repository::new(&[("a.rs", &huge), ("b.rs", "pub fn small_e() {}\n")]);
    assert_eq!(repository.pack("go_there a.rs"), None);
    assert_eq!(repository.rows(), (2, 1), "and is not looked at again");
    write(&repository.root, "b.rs", &huge);
    assert_eq!(repository.pack("go_there small_e b.rs"), None);
}

#[test]
fn an_outline_drops_the_deepest_first() {
    let methods: String = (0..150)
        .map(|n| format!("    fn part_{n}(&self) {{}}\n"))
        .collect();
    let code = format!("struct First;\nimpl First {{\n{methods}}}\nfn last_one() {{}}\n");
    let text = Repository::new(&[("a.rs", &code)]).text("a.rs");
    assert!(
        text.contains("fn last_one()") && text.contains("fn part_96("),
        "{text}"
    );
    assert!(
        !text.contains("fn part_97(") && text.contains("… 53 more"),
        "{text}"
    );
}

#[test]
fn files_that_change_together_are_named() {
    let first = [
        ("a.rs", "pub fn go_there() {}\n"),
        ("b.md", "1"),
        ("c.md", "1"),
        (".env", "1"),
    ];
    let repository = Repository::new(&first);
    for n in 0..3 {
        let code = format!("pub fn go_there() {{ {n}; }}\n");
        repository.commit(&[("a.rs", &code), ("b.md", &code), (".env", &code)]);
    }
    let many: Vec<String> = (0..31).map(|n| format!("many/{n}.md")).collect();
    for n in 0..3 {
        let code = format!("pub fn go_there() {{ {n} + 1; }}\n");
        let mut files = vec![("a.rs", code.as_str())];
        files.extend(many.iter().map(|path| (path.as_str(), code.as_str())));
        repository.commit(&files);
    }
    let pack = repository.pack("go_there").unwrap();
    assert!(
        pack.text
            .ends_with("Files that usually change with them:\n- b.md\n\n"),
        "{}",
        pack.text
    );
    assert_eq!(pack.related, ["b.md".to_string()].into());
}

/// `app/[id]/page.ts` is a path and not a pattern.
#[test]
fn a_path_with_brackets_has_a_history_of_its_own() {
    let page = |n| format!("export function showPage() {{ return {n}; }}\n");
    let repository = Repository::new(&[("app/[id]/page.ts", &page(0)), ("a.md", "0")]);
    for n in 1..3 {
        repository.commit(&[("app/[id]/page.ts", &page(n)), ("a.md", &page(n))]);
    }
    let related = repository.pack("showPage").unwrap().related;
    assert_eq!(related, ["a.md".to_string()].into());
}

#[test]
fn a_test_file_without_named_tests_is_named_itself() {
    let repository = Repository::new(&[
        ("src/a.ts", "export function goThere() { return 1; }\n"),
        ("src/a.test.ts", "it('goes', () => { goThere(); });\n"),
        ("src/b.ts", "import { goThere } from './a';\ngoThere();\n"),
    ]);
    let text = repository.text("goThere");
    assert!(
        text.ends_with("Tests that mention them:\n- src/a.test.ts\n\n"),
        "{text}"
    );
}

#[test]
fn two_builds_at_once_store_each_content_once() {
    let code: Vec<(String, String)> = (0..60)
        .map(|n| (format!("src/a{n}.rs"), format!("pub fn part_{n}() {{}}\n")))
        .collect();
    let files: Vec<_> = code.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let repository = Repository::new(&files);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| repository.index().worktree().unwrap());
        }
    });
    assert_eq!(repository.rows(), (60, 60));
}

#[test]
fn a_damaged_or_older_index_is_built_again() {
    let repository = Repository::new(&[("a.rs", "pub fn go_there() {}\n")]);
    let text = repository.text("go_there");
    let file = repository.index_file();
    fs::write(&file, "x".repeat(9000)).unwrap();
    assert_eq!(repository.text("go_there"), text);
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch("PRAGMA user_version = 99; DROP TABLE definitions;")
        .unwrap();
    drop(db);
    assert_eq!(repository.text("go_there"), text);
    assert_eq!(repository.rows(), (1, 1));

    // Damage to the definitions shows only when a name is looked up.
    let db = rusqlite::Connection::open(&file).unwrap();
    let place = "SELECT (rootpage - 1) * page_size, page_size
        FROM sqlite_schema, pragma_page_size WHERE name = 'definitions_by_name'";
    let place = db.query_row(place, [], |row| Ok((row.get(0)?, row.get(1)?)));
    let (at, size): (usize, usize) = place.unwrap();
    drop(db);
    let mut bytes = fs::read(&file).unwrap();
    bytes[at..at + size].fill(b'x');
    fs::write(&file, bytes).unwrap();
    let mut index = repository.index();
    let files = index.worktree().unwrap();
    assert!(index.pack(&files, &patient("go_there")).is_err());
    assert_eq!(repository.text("go_there"), text);
}

#[test]
fn what_nobody_uses_for_a_month_goes() {
    let repository = Repository::new(&[("a.rs", "pub fn go_there() {}\n")]);
    repository.pack("go_there");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(repository.index_file())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let old = SystemTime::now() - Duration::from_secs(31 * 24 * 60 * 60);
    let place = |name: &str, time| {
        let file = repository.indexes().join(name);
        fs::write(&file, "").unwrap();
        fs::File::options()
            .append(true)
            .open(&file)
            .unwrap()
            .set_modified(time)
            .unwrap();
        file
    };
    let gone = place(&format!("{}.db", "a".repeat(64)), old);
    let recent = place(&format!("{}.db", "b".repeat(64)), SystemTime::now());
    let foreign = place("notes.db", old);
    // A content that no worktree has any more.
    let own = fs::read_dir(repository.indexes())
        .unwrap()
        .map(|entry| entry.unwrap().path());
    let own = own.filter(|path| ![&gone, &recent, &foreign].contains(&path));
    let db = rusqlite::Connection::open(own.last().unwrap()).unwrap();
    db.execute_batch("UPDATE blobs SET used = used - 1; INSERT INTO blobs VALUES (9, 'old', 'rust', 1); INSERT INTO definitions VALUES (9, 'x', '', 'fn', 0, 1, 1, '', 0);").unwrap();
    repository.pack("go_there");
    assert!(!gone.exists() && recent.exists() && foreign.exists());
    let count = |table| {
        let question = format!("SELECT count(*) FROM {table}");
        db.query_row(&question, [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!((count("blobs"), count("definitions")), (1, 1));
}
