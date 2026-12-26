//! `docs/file-size-limits.txt` says how many lines the longest files may have. A
//! number there may only fall, so new code goes into files of its own.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

pub const LIST: &str = "docs/file-size-limits.txt";

/// Compare `list` with the length of its files, and with `before`, the same list on
/// the main branch. Returns the files that are shorter than their number.
pub fn check(
    list: &str,
    before: &str,
    lines_of: impl Fn(&str) -> Option<usize>,
    errors: &mut Vec<String>,
) -> Vec<String> {
    let limits = numbers(list, errors);
    let mut shorter = Vec::new();
    for (path, limit) in &limits {
        match lines_of(path) {
            None => errors.push(format!("{LIST} has {path}, which is gone: take it out")),
            Some(lines) if lines > *limit => errors.push(format!(
                "{path} has {lines} lines and may have {limit} ({LIST}): put new code into a file of its own"
            )),
            Some(lines) if lines < *limit => shorter.push(format!("{path} {lines}")),
            Some(_) => {}
        }
    }
    for (path, limit) in numbers(before, &mut Vec::new()) {
        match limits.get(&path) {
            Some(now) if *now > limit => errors.push(format!(
                "{LIST} gives {path} {now} lines and main gives it {limit}: a number may only fall"
            )),
            None if lines_of(&path).is_some() => {
                errors.push(format!("{LIST} must keep {path} as long as it exists"));
            }
            _ => {}
        }
    }
    shorter
}

fn numbers(list: &str, errors: &mut Vec<String>) -> BTreeMap<String, usize> {
    let mut limits = BTreeMap::new();
    for line in list.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let entry = line.rsplit_once(' ');
        match entry.and_then(|(path, limit)| Some((path.trim_end(), limit.parse().ok()?))) {
            Some((path, limit)) if !limits.contains_key(path) => {
                limits.insert(path.to_owned(), limit);
            }
            _ => errors.push(format!("{LIST} needs one path and one number: {line}")),
        }
    }
    limits
}

/// The list where this work left `branch`; empty if it was not there yet.
pub fn list_on(root: &Path, branch: &str) -> Result<String, String> {
    let git = |args: &[&str]| {
        let output = Command::new("git").arg("-C").arg(root).args(args).output();
        match output {
            Ok(output) if output.status.success() => {
                Ok(String::from_utf8_lossy(&output.stdout).into_owned())
            }
            Ok(output) => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
            Err(error) => Err(format!("git: {error}")),
        }
    };
    let base = git(&["merge-base", "HEAD", branch])?;
    let base = base.trim();
    if git(&["ls-tree", "--name-only", base, "--", LIST])?.is_empty() {
        return Ok(String::new());
    }
    git(&["show", &format!("{base}:./{LIST}")])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// What is wrong when `a.rs` has 10 lines, `b.rs` has 20 and no other file exists.
    fn errors(list: &str, before: &str) -> Vec<String> {
        let mut errors = Vec::new();
        let lines_of = |path: &str| match path {
            "a.rs" => Some(10),
            "b.rs" => Some(20),
            _ => None,
        };
        check(list, before, lines_of, &mut errors);
        errors
    }

    #[test]
    fn a_listed_file_that_grew_fails() {
        assert!(errors("# Why.\n\na.rs 10\nb.rs 25\n", "").is_empty());
        assert_eq!(
            errors("a.rs 9\nb.rs 20\n", ""),
            [format!(
                "a.rs has 10 lines and may have 9 ({LIST}): put new code into a file of its own"
            )]
        );
    }

    #[test]
    fn a_number_may_fall_and_never_rise() {
        assert!(errors("a.rs 10\nb.rs 20\n", "a.rs 12\n").is_empty());
        assert_eq!(
            errors("a.rs 13\n", "a.rs 12\n"),
            [format!(
                "{LIST} gives a.rs 13 lines and main gives it 12: a number may only fall"
            )]
        );
        assert_eq!(
            errors("", "a.rs 12\ngone.rs 5\n"),
            [format!("{LIST} must keep a.rs as long as it exists")]
        );
    }

    #[test]
    fn a_line_without_a_file_or_a_number_fails() {
        assert_eq!(
            errors("gone.rs 5\n", ""),
            [format!("{LIST} has gone.rs, which is gone: take it out")]
        );
        for line in ["a.rs", "a.rs many", "b.rs 20\nb.rs 20"] {
            assert_eq!(errors(line, "").len(), 1, "{line}");
        }
    }

    #[test]
    fn a_file_that_got_shorter_is_named_with_its_new_number() {
        let shorter = check("a.rs 12\nb.rs 20\n", "", |_| Some(10), &mut Vec::new());
        assert_eq!(shorter, ["a.rs 10", "b.rs 10"]);
    }

    #[test]
    fn the_numbers_of_main_are_those_where_the_work_began() {
        let root = std::env::temp_dir().join(format!("ocean-file-sizes-{}", std::process::id()));
        let component = root.join("component");
        fs::create_dir_all(component.join("docs")).expect("create fixture");
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(["-c", "user.name=x", "-c", "user.email=x@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .current_dir(&root)
                .output()
                .expect("run git");
            assert!(output.status.success(), "{args:?}: {output:?}");
        };
        let commit = |text: &str| {
            fs::write(component.join(LIST), text).expect("write list");
            git(&["add", "."]);
            git(&["commit", "--quiet", "--message", "Change"]);
        };
        git(&["init", "--quiet", "--initial-branch", "main"]);
        git(&["commit", "--quiet", "--allow-empty", "--message", "Begin"]);
        assert_eq!(list_on(&component, "main"), Ok(String::new()));
        commit("a.rs 12\n");
        git(&["checkout", "--quiet", "-b", "work"]);
        commit("a.rs 13\n");
        git(&["checkout", "--quiet", "main"]);
        commit("a.rs 11\n");
        git(&["checkout", "--quiet", "work"]);
        assert_eq!(list_on(&component, "main"), Ok("a.rs 12\n".into()));
        assert!(list_on(&component, "origin/main").is_err());
        fs::remove_dir_all(root).expect("remove fixture");
    }
}
