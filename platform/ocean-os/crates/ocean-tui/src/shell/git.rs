//! Lightweight git surface: shells out to `git` (no libgit2 dependency) for
//! branch status and per-line gutter marks.
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mark {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub is_repo: bool,
    pub branch: String,
    pub dirty: usize,
    pub ahead: usize,
    pub behind: usize,
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .env_remove(super::resume::TOKEN_ENV)
        // A background status must not refresh the index under index.lock.
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        None
    }
}

pub fn status(root: &Path) -> Status {
    let Some(branch) = git(root, &["rev-parse", "--abbrev-ref", "HEAD"]) else {
        return Status::default();
    };
    let branch = branch.trim().to_string();
    let dirty = git(root, &["status", "--porcelain"])
        .map(|s| s.lines().filter(|l| !l.is_empty()).count())
        .unwrap_or(0);
    let (mut ahead, mut behind) = (0, 0);
    if let Some(lr) = git(
        root,
        &["rev-list", "--left-right", "--count", "@{u}...HEAD"],
    ) {
        let mut it = lr.split_whitespace();
        behind = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
        ahead = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    }
    Status {
        is_repo: true,
        branch,
        dirty,
        ahead,
        behind,
    }
}

/// Per-line gutter marks for one file (0-based rows), from `git diff -U0`.
pub fn changed_lines(root: &Path, file: &Path) -> HashMap<usize, Mark> {
    let f = file.to_string_lossy().to_string();
    match git(root, &["diff", "HEAD", "-U0", "--", &f]) {
        Some(out) => parse_hunks(&out),
        None => HashMap::new(),
    }
}

/// Parse `git diff -U0` hunk headers into per-row gutter marks (pure, testable).
pub fn parse_hunks(diff: &str) -> HashMap<usize, Mark> {
    let mut marks = HashMap::new();
    for line in diff.lines() {
        if !line.starts_with("@@") {
            continue;
        }
        // @@ -oldStart,oldCount +newStart,newCount @@
        let Some(plus) = line.split('+').nth(1) else {
            continue;
        };
        let newspec = plus.split('@').next().unwrap_or("").trim();
        let mut parts = newspec.split(',');
        let new_start: usize = parts
            .next()
            .and_then(|x| x.trim().parse().ok())
            .unwrap_or(0);
        let new_count: usize = parts
            .next()
            .and_then(|x| x.trim().parse().ok())
            .unwrap_or(1);
        let oldspec = line.split('-').nth(1).unwrap_or("");
        let old_count: usize = oldspec
            .split(' ')
            .next()
            .and_then(|s| s.split(',').nth(1))
            .and_then(|x| x.parse().ok())
            .unwrap_or(1);
        if new_count == 0 {
            marks.insert(new_start.saturating_sub(1), Mark::Deleted);
        } else {
            let kind = if old_count == 0 {
                Mark::Added
            } else {
                Mark::Modified
            };
            for r in 0..new_count {
                marks.insert((new_start + r).saturating_sub(1), kind);
            }
        }
    }
    marks
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::fs;

    fn expect_marks(pairs: &[(usize, Mark)]) -> HashMap<usize, Mark> {
        pairs.iter().copied().collect()
    }

    #[test]
    fn git_status_poll_does_not_refresh_the_index() {
        let root = std::env::temp_dir().join(format!("ocean-git-status-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let run = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .env("GIT_OPTIONAL_LOCKS", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(&["init", "--initial-branch=poll-test"]);
        fs::write(root.join("tracked"), "tracked file").unwrap();
        run(&["add", "tracked"]);
        run(&[
            "-c",
            "user.name=Ocean Test",
            "-c",
            "user.email=ocean@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=.git/disabled-hooks",
            "commit",
            "-m",
            "fixture",
        ]);
        let index_path = root.join(".git/index");
        // Rebuild the index without stat data so plain status would refresh it.
        fs::remove_file(&index_path).unwrap();
        run(&["read-tree", "HEAD"]);
        let index_before = fs::read(&index_path).unwrap();
        fs::write(root.join("untracked"), "dirty file").unwrap();

        let git_status = status(&root);
        let index_after_poll = fs::read(&index_path).unwrap();
        run(&["status", "--porcelain"]);
        let index_after_plain_status = fs::read(&index_path).unwrap();
        fs::remove_dir_all(&root).unwrap();

        assert!(git_status.is_repo);
        assert_eq!(git_status.branch, "poll-test");
        assert_eq!(git_status.dirty, 1);
        assert_eq!(index_before, index_after_poll);
        assert_ne!(index_before, index_after_plain_status);
    }

    #[test]
    fn parse_hunks_marks_added_lines() {
        let diff = r#"diff --git a/notes.txt b/notes.txt
new file mode 100644
index 0000000..1111111
--- /dev/null
+++ b/notes.txt
@@ -0,0 +1,3 @@
+alpha
+beta
+gamma
"#;
        assert_eq!(
            parse_hunks(diff),
            expect_marks(&[(0, Mark::Added), (1, Mark::Added), (2, Mark::Added)])
        );
    }

    #[test]
    fn parse_hunks_marks_modified_lines() {
        let diff = r#"diff --git a/src/app.rs b/src/app.rs
index 1a2b3c4..5d6e7f8 100644
--- a/src/app.rs
+++ b/src/app.rs
@@ -5,2 +5,2 @@
-old line one
-old line two
+new line one
+new line two
"#;
        assert_eq!(
            parse_hunks(diff),
            expect_marks(&[(4, Mark::Modified), (5, Mark::Modified)])
        );
    }

    #[test]
    fn parse_hunks_marks_countless_hunk_as_one_modified_line() {
        let diff = "@@ -7 +7 @@\n+only line\n";
        assert_eq!(parse_hunks(diff), expect_marks(&[(6, Mark::Modified)]));
    }

    #[test]
    fn parse_hunks_marks_the_line_before_a_deleted_hunk() {
        let diff = r#"diff --git a/src/app.rs b/src/app.rs
index 1a2b3c4..5d6e7f8 100644
--- a/src/app.rs
+++ b/src/app.rs
@@ -10,3 +9,0 @@
-removed one
-removed two
-removed three
"#;
        assert_eq!(parse_hunks(diff), expect_marks(&[(8, Mark::Deleted)]));
    }

    #[test]
    fn parse_hunks_deletion_with_new_start_zero_does_not_underflow() {
        // A whole-file deletion reports `+0,0`; the row clamps to 0 instead of
        // underflowing usize.
        assert_eq!(
            parse_hunks("@@ -1,3 +0,0 @@\n-gone"),
            expect_marks(&[(0, Mark::Deleted)])
        );
        assert_eq!(
            parse_hunks("@@ -1,0 +0,0 @@"),
            expect_marks(&[(0, Mark::Deleted)])
        );
    }

    #[test]
    fn parse_hunks_ignores_non_hunk_lines() {
        let diff = r#"diff --git a/a.txt b/a.txt
index 1234567..89abcde 100644
--- a/a.txt
+++ b/a.txt
 unchanged
+added body
-removed body
"#;
        assert_eq!(parse_hunks(diff), expect_marks(&[]));
    }

    #[test]
    fn parse_hunks_combines_marks_across_multiple_hunks() {
        let diff = r#"diff --git a/src/lib.rs b/src/lib.rs
index 0a1b2c3..4d5e6f7 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -0,0 +1,1 @@
+new line
@@ -10,2 +10,2 @@
-old ten
+new ten
@@ -20,3 +19,0 @@
-gone one
-gone two
-gone three
"#;
        assert_eq!(
            parse_hunks(diff),
            expect_marks(&[
                (0, Mark::Added),
                (9, Mark::Modified),
                (10, Mark::Modified),
                (18, Mark::Deleted)
            ])
        );
    }

    fn git_on_path() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn repo_git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A temp repo holding one committed 3-line `notes.txt`.
    fn committed_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        repo_git(dir.path(), &["init", "--initial-branch=test-main"]);
        fs::write(dir.path().join("notes.txt"), "alpha\nbeta\ngamma\n").unwrap();
        repo_git(dir.path(), &["add", "notes.txt"]);
        repo_git(
            dir.path(),
            &[
                "-c",
                "user.name=Ocean Test",
                "-c",
                "user.email=ocean@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=.git/disabled-hooks",
                "commit",
                "-m",
                "fixture",
            ],
        );
        dir
    }

    #[test]
    fn changed_lines_marks_modified_and_appended_rows() {
        if !git_on_path() {
            eprintln!("skipping: git is not on PATH");
            return;
        }
        let dir = committed_repo();
        // Line 2 rewritten in place, line 4 appended.
        fs::write(dir.path().join("notes.txt"), "alpha\nBETA\ngamma\ndelta\n").unwrap();
        assert_eq!(
            changed_lines(dir.path(), Path::new("notes.txt")),
            expect_marks(&[(1, Mark::Modified), (3, Mark::Added)])
        );
    }

    #[test]
    fn changed_lines_is_empty_for_an_unmodified_file() {
        if !git_on_path() {
            eprintln!("skipping: git is not on PATH");
            return;
        }
        let dir = committed_repo();
        assert_eq!(
            changed_lines(dir.path(), Path::new("notes.txt")),
            expect_marks(&[])
        );
    }

    #[test]
    fn changed_lines_is_empty_outside_a_repo() {
        if !git_on_path() {
            eprintln!("skipping: git is not on PATH");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("notes.txt"), "alpha\n").unwrap();
        assert_eq!(
            changed_lines(dir.path(), Path::new("notes.txt")),
            expect_marks(&[])
        );
    }
}
