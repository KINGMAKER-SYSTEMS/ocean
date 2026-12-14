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
    use std::fs;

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
}
