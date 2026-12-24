//! What a session changed, against real Git repositories in temporary folders.

use super::*;
use crate::tests::detail_fixture;
use ocean_core::SessionRunState;
use serde_json::json;
use std::{fs, process::Command};

fn git(folder: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(folder)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

/// A folder, and a session that has worked in it for a minute.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    session: SessionDetail,
}

impl Fixture {
    fn folder() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut session = detail_fixture(SessionRunState::Completed);
        session.cwd = Some(root.display().to_string());
        session.created_ms = chrono::Utc::now().timestamp_millis() - 60_000;
        Self {
            _dir: dir,
            root,
            session,
        }
    }

    /// A repository whose first commit, with `files`, is where the session
    /// started.
    fn repository(files: &[(&str, &str)]) -> Self {
        let mut fixture = Self::folder();
        git(&fixture.root, &["init", "-q", "-b", "main"]);
        for (name, text) in files {
            fixture.write(name, text);
        }
        fixture.commit();
        fixture.session.git_commit = Some(fixture.head()[..7].into());
        fixture
    }

    fn head(&self) -> String {
        git(&self.root, &["rev-parse", "HEAD"])
    }

    fn commit(&self) {
        git(&self.root, &["add", "-A"]);
        git(&self.root, &["commit", "-q", "-m", "work"]);
    }

    fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        let path = self.root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn record(&mut self, tool: &str, arguments: Value, is_error: bool, text: &str) {
        let row = |kind: &str| SessionToolContext {
            kind: kind.into(),
            tool_call_id: "call".into(),
            tool_name: tool.into(),
            arguments: None,
            is_error: None,
            text: String::new(),
        };
        self.session.tool_context.extend([
            SessionToolContext {
                arguments: Some(arguments),
                ..row("call")
            },
            SessionToolContext {
                is_error: Some(is_error),
                text: text.into(),
                ..row("result")
            },
        ]);
    }

    /// The session's `write` tool.
    fn tool_write(&mut self, name: &str, text: &str) {
        self.write(name, text);
        self.record("write", json!({"path": name, "content": text}), false, "");
    }

    async fn diff(&self) -> SessionDiff {
        Work::of(&self.session).expect("a folder").diff(true).await
    }
}

fn file<'a>(diff: &'a SessionDiff, name: &str) -> &'a DiffFile {
    let found = diff.files.iter().find(|file| file.path == name);
    found.unwrap_or_else(|| panic!("{name} is not in {diff:#?}"))
}

fn counts(added: u64, removed: u64) -> Option<LineCounts> {
    Some(LineCounts { added, removed })
}

#[tokio::test]
async fn the_sessions_own_files_come_first_with_their_diffs() {
    let mut fixture = Fixture::repository(&[
        ("a.rs", "a\n"),
        ("b.rs", "one\ntwo\nthree\n"),
        ("c.rs", "c\n"),
        ("old.rs", "old\n"),
    ]);
    let start = fixture.head();
    // Changed by hand an hour before the session.
    fixture.write("old.rs", "older\n");
    let hour_ago = SystemTime::now() - Duration::from_secs(3_600);
    let old = fs::File::options()
        .write(true)
        .open(fixture.root.join("old.rs"));
    old.unwrap().set_modified(hour_ago).unwrap();
    // Written by a tool and committed, written by a tool and new, changed back,
    // and changed by a command.
    fixture.tool_write("b.rs", "one\nTWO\nthree\n");
    git(&fixture.root, &["commit", "-q", "-m", "two", "b.rs"]);
    fixture.tool_write("src/new.rs", "x\ny\n");
    fixture.tool_write("c.rs", "c\n");
    fixture.write("a.rs", "");

    let diff = fixture.diff().await;
    assert_eq!(diff.root, fixture.root.display().to_string());
    assert_eq!(
        diff.base,
        Some(DiffBase {
            commit: start,
            session_start: true
        })
    );
    let listed: Vec<_> = diff
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.by_session, file.change, file.lines))
        .collect();
    assert_eq!(
        listed,
        [
            ("b.rs", true, FileChange::Modified, counts(1, 1)),
            ("src/new.rs", true, FileChange::Added, counts(2, 0)),
            ("a.rs", false, FileChange::Modified, counts(0, 1)),
        ]
    );
    assert_eq!(
        diff.files[0].patch,
        "@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n"
    );
    assert_eq!(diff.files[1].patch, "@@ -0,0 +1,2 @@\n+x\n+y\n");
    assert_eq!(diff.files[2].patch, "@@ -1 +0,0 @@\n-a\n");
    assert_eq!(
        diff.notes,
        ["Left out: 1 other changed file, last written before this session."]
    );

    let list = Work::of(&fixture.session).unwrap().diff(false).await;
    assert_eq!(list.files.len(), 3);
    assert_eq!(list.files[0].lines, counts(1, 1));
    assert_eq!(list.files[0].patch, "", "the handover asks for no diffs");
}

#[cfg(unix)]
#[tokio::test]
async fn what_has_no_text_to_compare_is_named() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let mut fixture = Fixture::repository(&[
        ("before é.txt", "1\n2\n3\n4\n5\n6\n7\n8\n"),
        ("same.txt", "same\nsame\n"),
        ("run.sh", "true\n"),
        ("shot.png", "a\0b"),
        ("gone.txt", "gone\n"),
    ]);
    fixture.tool_write("before é.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n");
    git(&fixture.root, &["mv", "before é.txt", "after é.txt"]);
    git(&fixture.root, &["mv", "same.txt", "moved.txt"]);
    let script = fixture.root.join("run.sh");
    fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
    fixture.write("shot.png", "a\0c");
    fixture.write("new.png", "n\0");
    fixture.write("empty.txt", "");
    fs::remove_file(fixture.root.join("gone.txt")).unwrap();
    symlink("/nowhere", fixture.root.join("link")).unwrap();
    fixture.write("nested/file.txt", "x\n");
    let nested = fixture.root.join("nested");
    git(&nested, &["init", "-q"]);
    git(&nested, &["add", "-A"]);
    git(&nested, &["commit", "-q", "-m", "nested"]);

    let diff = fixture.diff().await;
    let renamed = file(&diff, "after é.txt");
    assert_eq!(renamed.renamed_from.as_deref(), Some("before é.txt"));
    assert!(renamed.by_session, "it was edited under its old name");
    assert_eq!(renamed.lines, counts(1, 0));
    assert!(renamed.patch.ends_with(" 8\n+9\n"), "{}", renamed.patch);
    let moved = file(&diff, "moved.txt");
    assert_eq!((moved.lines, &moved.note), (counts(0, 0), &None));
    assert_eq!(file(&diff, "gone.txt").change, FileChange::Deleted);
    assert_eq!(file(&diff, "gone.txt").patch, "@@ -1 +0,0 @@\n-gone\n");
    assert_eq!(file(&diff, "empty.txt").lines, counts(0, 0));
    for (name, note) in [
        ("run.sh", "only its permissions changed"),
        ("shot.png", "a binary file"),
        ("new.png", "a binary file"),
        ("link", "a symbolic link"),
        ("nested/", "a folder with its own Git repository"),
    ] {
        let file = file(&diff, name);
        assert_eq!(file.note.as_deref(), Some(note), "{name}");
        assert_eq!(file.patch, "", "{name}");
    }
    assert_eq!(diff.files.len(), 9, "{diff:#?}");
}

#[tokio::test]
async fn a_private_file_is_named_without_its_content() {
    let mut fixture = Fixture::repository(&[
        (".env.local", "KEY=first-value\n"),
        ("sub/id.pem", "second-value\nsecond-value\n"),
        (".gitignore", "ignored/\n"),
    ]);
    fixture.write(".env.local", "KEY=third-value\n");
    git(&fixture.root, &["mv", "sub/id.pem", "sub/id.txt"]);
    fixture.tool_write(".env", "KEY=fourth-value\n");
    fixture.tool_write("ignored/.env", "KEY=fifth-value\n");

    let diff = fixture.diff().await;
    for name in [".env.local", "sub/id.txt", ".env", "ignored/.env"] {
        assert_eq!(file(&diff, name).note.as_deref(), Some(PRIVATE), "{name}");
    }
    let sent = serde_json::to_string(&diff).unwrap();
    assert!(!sent.contains("-value"), "{sent}");
}

#[tokio::test]
async fn a_file_git_does_not_compare_shows_each_edit() {
    let elsewhere = tempfile::tempdir().unwrap();
    let outside = elsewhere.path().canonicalize().unwrap().join("notes.md");
    let mut fixture = Fixture::repository(&[(".gitignore", "build/\n")]);
    fixture.tool_write("build/out.txt", "one\ntwo\n");
    fixture.write("build/out.txt", "one\nTWO\n");
    let replace = json!({"path": "build/out.txt", "old_string": "two", "new_string": "TWO"});
    fixture.record("edit", replace, false, "");
    let refused = json!({"path": "build/out.txt", "old_string": "no", "new_string": "yes"});
    fixture.record("edit", refused, true, "old_string not found");
    fixture.tool_write(outside.to_str().unwrap(), "outside\n");
    fixture.tool_write("build/gone.txt", "gone\n");
    fs::remove_file(fixture.root.join("build/gone.txt")).unwrap();

    let diff = fixture.diff().await;
    assert_eq!(diff.files.len(), 2, "{diff:#?}");
    let ignored = file(&diff, "build/out.txt");
    assert!(ignored.by_session);
    assert_eq!(
        ignored.patch,
        "@@ edit 1 of 2 @@\n+one\n+two\n@@ edit 2 of 2 @@\n-two\n+TWO\n"
    );
    assert_eq!(
        ignored.note.as_deref(),
        Some("not compared by Git, so each edit is shown as it was made")
    );
    let outside = file(&diff, outside.to_str().unwrap());
    assert_eq!(outside.patch, "@@ edit 1 of 1 @@\n+outside\n");
}

#[tokio::test]
async fn a_folder_without_git_lists_the_recorded_edits() {
    let mut fixture = Fixture::folder();
    fixture.tool_write("plan.md", "plan\n");
    fixture.write("other.md", "not known to be the session's\n");
    let diff = fixture.diff().await;
    assert_eq!(diff.base, None);
    assert!(diff.notes[0].starts_with("Git could not compare this folder"));
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].patch, "@@ edit 1 of 1 @@\n+plan\n");

    fixture.session.cwd = None;
    fixture.session.workspace_root = None;
    assert!(Work::of(&fixture.session).is_none());
}

/// The work on the other branch was there before the session moved to it.
#[tokio::test]
async fn another_branch_is_compared_with_the_commit_both_share() {
    let mut fixture = Fixture::repository(&[("a.txt", "a\n")]);
    let shared = fixture.head();
    fixture.write("main.txt", "main\n");
    fixture.commit();
    fixture.session.git_commit = Some(fixture.head());
    git(&fixture.root, &["switch", "-q", "-c", "other", &shared]);
    fixture.tool_write("a.txt", "A\n");
    let diff = fixture.diff().await;
    assert_eq!(
        diff.base,
        Some(DiffBase {
            commit: shared.clone(),
            session_start: false
        })
    );
    assert_eq!(diff.files.len(), 1, "{diff:#?}");
    assert_eq!(diff.files[0].path, "a.txt");

    // A start commit that is gone, or no commit at all, leaves the current one.
    for start in ["0123456789abcdef", "--output=x", ""] {
        fixture.session.git_commit = Some(start.into());
        let base = fixture.diff().await.base.expect("a base");
        assert_eq!((base.commit, base.session_start), (shared.clone(), false));
    }
}

#[tokio::test]
async fn a_repository_without_a_commit_has_no_base() {
    let mut fixture = Fixture::folder();
    git(&fixture.root, &["init", "-q", "-b", "main"]);
    fixture.tool_write("staged.txt", "1\n");
    git(&fixture.root, &["add", "staged.txt"]);
    fixture.tool_write("new.txt", "2\n");
    let diff = fixture.diff().await;
    assert_eq!((diff.base, diff.notes), (None, vec![]));
    let patches: Vec<_> = diff.files.iter().map(|file| file.patch.as_str()).collect();
    assert_eq!(patches, ["@@ -0,0 +1,1 @@\n+2\n", "@@ -0,0 +1 @@\n+1\n"]);
}

#[tokio::test]
async fn an_answer_keeps_its_size_whatever_changed() {
    let large = "0123456789\n".repeat(25_000);
    let fixture = Fixture::repository(&[("huge.txt", ""), ("small.txt", "")]);
    fixture.write("huge.txt", &large);
    fixture.write("new-huge.txt", &large);
    fixture.write("small.txt", "small\n");
    for n in 0..12 {
        fixture.write(&format!("part{n:02}.txt"), &large[..11 * 18_000]);
    }
    let diff = fixture.diff().await;
    assert_eq!(diff.files.len(), 15);
    assert_eq!(file(&diff, "huge.txt").note.as_deref(), Some(LEFT_OUT));
    assert_eq!(file(&diff, "huge.txt").lines, counts(25_000, 0));
    assert_eq!(file(&diff, "new-huge.txt").note.as_deref(), Some(TOO_LARGE));
    assert_eq!(file(&diff, "part00.txt").note, None);
    assert_eq!(file(&diff, "part11.txt").note.as_deref(), Some(LEFT_OUT));
    assert_eq!(
        file(&diff, "small.txt").patch,
        "@@ -0,0 +1 @@\n+small\n",
        "a small one still fits"
    );
    let shown: usize = diff.files.iter().map(|file| file.patch.len()).sum();
    assert!(shown <= MAX_PATCHES_BYTES, "{shown}");

    let mut fixture = Fixture::repository(&[("a.txt", "a\n")]);
    for n in 0..MAX_FILES {
        fixture.write(&format!("gen/{n}.txt"), "x\n");
    }
    fixture.tool_write("z.txt", "z\n");
    let diff = fixture.diff().await;
    assert_eq!(diff.files.len(), MAX_FILES);
    assert_eq!(diff.files[0].path, "z.txt", "its own files are never cut");
    assert_eq!(diff.notes, ["Only the first 300 of 301 files are listed."]);
}

#[test]
fn every_edit_tool_is_read() {
    let mut fixture = Fixture::folder();
    fixture.record(
        "hashline_edit",
        json!({"patch": "[a.rs#1A2B]\nSWAP 2.=3:\n+new\n+\n[sub/b.rs#FFFF]\nDEL 4\n"}),
        false,
        "",
    );
    fixture.record("ast_edit", json!({"path": "c.rs"}), false, "{}");
    fixture.record(
        "ast_edit_apply",
        json!({"preview_id": "x"}),
        false,
        r#"{"applied":true,"path":"d.rs","after_version":"v"}"#,
    );
    fixture.record("read", json!({"path": "e.rs"}), false, "text");
    for first in ["renamed → new", "rename preview → old"] {
        let renamed = format!(
            "{first}\n{}/f.rs: 2 edit(s) applied\n",
            fixture.root.display()
        );
        fixture.record("lsp", json!({"action": "rename"}), false, &renamed);
    }
    let edits = Work::of(&fixture.session).unwrap().edits;
    let named: Vec<_> = edits
        .iter()
        .map(|(path, edits)| (name_in(&fixture.root, path), edits.concat()))
        .collect();
    let expected = [
        ("a.rs", " SWAP 2.=3:\n+new\n+\n"),
        ("d.rs", " rewritten by ast_edit\n"),
        ("f.rs", " lsp rename, 2 edit(s) applied\n"),
        ("sub/b.rs", " DEL 4\n"),
    ];
    assert_eq!(
        named,
        expected.map(|(name, edit)| (name.to_string(), edit.to_string()))
    );
}

/// Some providers use a call id again, and a turn may stop before a result.
#[test]
fn a_result_belongs_to_the_oldest_open_call_with_its_id() {
    let mut fixture = Fixture::folder();
    for (name, is_error) in [("a.rs", false), ("b.rs", true), ("c.rs", false)] {
        fixture.record("write", json!({"path": name, "content": ""}), is_error, "");
    }
    let rows = &mut fixture.session.tool_context;
    // The three calls first, then their three results, then one more call.
    rows.sort_by_key(|row| row.kind == "result");
    rows.push(rows[0].clone());
    let edits = Work::of(&fixture.session).unwrap().edits;
    let named: Vec<_> = edits
        .iter()
        .map(|(path, edits)| (name_in(&fixture.root, path), edits.len()))
        .collect();
    assert_eq!(named, [("a.rs".to_string(), 1), ("c.rs".to_string(), 1)]);
}
