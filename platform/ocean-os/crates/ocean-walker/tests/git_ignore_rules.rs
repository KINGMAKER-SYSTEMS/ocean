//! With [`IgnoreRules::Git`] the walker returns what `ignore::WalkBuilder`
//! returns with its defaults, leaving out `.git`.

use std::{
    convert::Infallible,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use ocean_walker::{FileType, IgnoreRules, ParallelWalkControl, WalkFilter, WalkRequest};

struct TempTree(PathBuf);

impl TempTree {
    /// `{base}` in a file's contents becomes the tree's own path.
    fn new(case: &str, files: &[(&str, &str)]) -> Self {
        let base =
            std::env::temp_dir().join(format!("ocean-walker-git-{case}-{}", std::process::id()));
        fs::create_dir(&base).expect("create temporary root");
        let tree = Self(base.canonicalize().expect("resolve temporary root"));
        for (path, contents) in files {
            let path = tree.0.join(path);
            fs::create_dir_all(path.parent().expect("file has a parent")).expect("create folder");
            let contents = contents.replace("{base}", tree.0.to_str().expect("UTF-8 path"));
            fs::write(path, contents).expect("write fixture file");
        }
        tree
    }

    /// Walk `root` with both walkers. `visible` lists the files both return.
    fn check(&self, root: &str, visible: &[&str]) {
        // Git rules need a resolved path.
        let root = self.0.join(root).canonicalize().expect("resolve root");
        let (expected, expected_files) = library_walk(&root);
        assert_eq!(expected_files, visible, "ignore::WalkBuilder in {root:?}");

        let collected = request(&root).collect().expect("serial walk");
        let mut entries: Vec<_> = collected
            .entries
            .into_iter()
            .map(|entry| entry.display_path)
            .collect();
        entries.sort_unstable();
        assert_eq!(entries, expected, "serial walk in {root:?}");
        assert_eq!(parallel_files(&root), visible, "parallel walk in {root:?}");
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(root: &Path) -> WalkRequest {
    WalkRequest::new(root)
        .hidden(false)
        .gitignore(true)
        .ignore_rules(IgnoreRules::Git)
        .skip_git(true)
}

/// Every entry, and the files among them, that the library returns.
fn library_walk(root: &Path) -> (Vec<String>, Vec<String>) {
    let (mut entries, mut files) = (Vec::new(), Vec::new());
    for entry in ignore::WalkBuilder::new(root).build() {
        let entry = entry.expect("library entry");
        let relative = entry.path().strip_prefix(root).expect("below the root");
        let names: Vec<_> = relative
            .iter()
            .map(|name| name.to_str().expect("UTF-8 name"))
            .collect();
        if names.is_empty() || names.contains(&".git") {
            continue;
        }
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            files.push(names.join("/"));
        }
        entries.push(names.join("/"));
    }
    entries.sort_unstable();
    files.sort_unstable();
    (entries, files)
}

fn parallel_files(root: &Path) -> Vec<String> {
    let files = Mutex::new(Vec::new());
    request(root)
        .filter(WalkFilter::files_only())
        .for_each_file_candidate_parallel(
            |candidate| {
                let mut files = files.lock().expect("file list");
                files.push(candidate.display_relative.clone());
                Ok::<_, Infallible>(ParallelWalkControl::Continue)
            },
            || Ok(()),
        )
        .expect("parallel walk");
    let mut files = files.into_inner().expect("file list");
    files.sort_unstable();
    files
}

#[test]
fn gitignore_counts_only_in_a_repository() {
    let tree = TempTree::new(
        "outside",
        &[
            ("plain/.gitignore", "skip"),
            ("plain/.ignore", "ignored"),
            ("plain/ignored", ""),
            ("plain/skip", ""),
            ("plain/repo/.git/HEAD", ""),
            ("plain/repo/.gitignore", "drop"),
            ("plain/repo/drop", ""),
            ("plain/repo/ignored", ""),
            ("plain/repo/skip", ""),
            ("jj/.jj/repo", ""),
            ("jj/.gitignore", "skip"),
            ("jj/skip", ""),
            ("jj/keep", ""),
        ],
    );
    tree.check("plain", &["repo/skip", "skip"]);
    tree.check("plain/repo", &["skip"]);
    tree.check("jj", &["keep"]);
}

#[test]
fn nested_repository_ends_the_outer_rules() {
    let tree = TempTree::new(
        "nested",
        &[
            (".git/info/exclude", "private"),
            (".gitignore", "*.out"),
            (".ignore", "*.tmp"),
            ("a.out", ""),
            ("private", ""),
            ("inner/.git/info/exclude", "inner-private"),
            ("inner/.gitignore", "drop"),
            ("inner/a.out", ""),
            ("inner/a.tmp", ""),
            ("inner/drop", ""),
            ("inner/inner-private", ""),
            ("inner/private", ""),
            ("inner/src/a.out", ""),
            ("inner/src/drop", ""),
        ],
    );
    tree.check("", &["inner/a.out", "inner/private", "inner/src/a.out"]);
    tree.check("inner", &["a.out", "private", "src/a.out"]);
    tree.check("inner/src", &["a.out"]);
}

#[test]
fn linked_worktree_uses_the_shared_exclude_file() {
    let tree = TempTree::new(
        "worktree",
        &[
            ("main/.git/info/exclude", "private"),
            ("main/.git/worktrees/dot/commondir", "../..\n"),
            ("main/.git/worktrees/full/commondir", "{base}/main/.git\n"),
            ("trees/dot/.git", "gitdir: {base}/main/.git/worktrees/dot\n"),
            ("trees/dot/keep", ""),
            ("trees/dot/private", ""),
            ("trees/dot/src/keep", ""),
            ("trees/dot/src/private", ""),
            (
                "trees/full/.git",
                "gitdir: {base}/main/.git/worktrees/full\n",
            ),
            ("trees/full/keep", ""),
            ("trees/full/private", ""),
        ],
    );
    // The `.git` file is in the root, above it, and below it.
    tree.check("trees/dot", &["keep", "src/keep"]);
    tree.check("trees/dot/src", &["keep"]);
    tree.check("trees", &["dot/keep", "dot/src/keep", "full/keep"]);
}

#[test]
fn pointer_without_a_shared_folder_gives_no_exclude_rules() {
    let tree = TempTree::new(
        "pointer",
        &[
            // A submodule: its folder has no `commondir` file.
            (".git/modules/sub/info/exclude", "private"),
            (".gitignore", "*.out"),
            ("sub/.git", "gitdir: ../.git/modules/sub\n"),
            ("sub/.gitignore", "drop"),
            ("sub/a.out", ""),
            ("sub/drop", ""),
            ("sub/private", ""),
            // The library does not follow a relative worktree pointer either.
            (".git/info/exclude", "private"),
            (".git/worktrees/tree/commondir", "../..\n"),
            ("tree/.git", "gitdir: ../.git/worktrees/tree\n"),
            ("tree/private", ""),
            ("empty/.git", ""),
            ("empty/private", ""),
            ("other/.git", "{base}/.git/worktrees/tree\n"),
            ("other/private", ""),
            ("gone/.git", "gitdir: {base}/.git/worktrees/gone\n"),
            ("gone/private", ""),
            (".git/worktrees/blank/commondir", ""),
            ("blank/.git", "gitdir: {base}/.git/worktrees/blank\n"),
            ("blank/private", ""),
        ],
    );
    tree.check("sub", &["a.out", "private"]);
    tree.check(
        "",
        &[
            "blank/private",
            "empty/private",
            "gone/private",
            "other/private",
            "sub/a.out",
            "sub/private",
            "tree/private",
        ],
    );
}

#[test]
fn ignore_files_count_in_every_parent_folder() {
    let tree = TempTree::new(
        "parents",
        &[
            (".ignore", "above\n!kept.log"),
            (".gitignore", "outside"),
            ("plain/src/above", ""),
            ("plain/src/keep", ""),
            ("plain/src/outside", ""),
            ("repo/.git/HEAD", ""),
            ("repo/.gitignore", "*.log"),
            ("repo/src/above", ""),
            ("repo/src/kept.log", ""),
            ("repo/src/other.log", ""),
            ("repo/src/outside", ""),
        ],
    );
    tree.check("plain/src", &["keep", "outside"]);
    tree.check("repo/src", &["kept.log", "outside"]);
    tree.check("repo", &["src/kept.log", "src/outside"]);
}

#[test]
fn hidden_entry_that_a_rule_brings_back_is_visited() {
    let tree = TempTree::new(
        "hidden",
        &[
            ("some/.git/HEAD", ""),
            ("some/.gitignore", "!.config\n!.env\n.config/drop"),
            ("some/.config/.cache", ""),
            ("some/.config/drop", ""),
            ("some/.config/keep", ""),
            ("some/.env", ""),
            ("some/.other", ""),
            ("every/.git/config", ""),
            ("every/.ignore", "!.*"),
            ("every/.env", ""),
            ("every/sub/.git/config", ""),
            ("every/sub/.env", ""),
        ],
    );
    tree.check("some", &[".config/keep", ".env"]);
    // `skip_git` wins over the rule that brings `.git` back.
    tree.check("every", &[".env", ".ignore", "sub/.env"]);
}

#[test]
fn parent_rule_that_covers_the_root_stays() {
    let tree = TempTree::new(
        "covered",
        &[
            (".git/HEAD", ""),
            (".gitignore", "build/\ntarget/**"),
            ("build/debug/out", ""),
            ("target/debug/out", ""),
        ],
    );
    // `target/**` also matches what is inside; `build/` matches only itself.
    tree.check("build", &["debug/out"]);
    tree.check("target", &[]);
    tree.check("target/debug", &[]);
}

#[cfg(unix)]
#[test]
fn dangling_git_link_is_no_repository() {
    let tree = TempTree::new("dangling", &[("sub/.gitignore", "skip"), ("sub/skip", "")]);
    std::os::unix::fs::symlink("nowhere", tree.0.join("sub/.git")).expect("create link");
    tree.check("", &["sub/skip"]);
    tree.check("sub", &["skip"]);
}

/// Below the root the walker knows ignore files and repositories by the names
/// in the folder listing; the library asks the file system.
#[test]
fn names_in_another_case_count_where_the_disk_ignores_case() {
    let tree = TempTree::new(
        "case",
        &[
            (".git/HEAD", ""),
            (".gitignore", "*.out"),
            ("git/.GITIGNORE", "skip"),
            ("git/skip", ""),
            ("jj/.JJ/repo", ""),
            ("jj/a.out", ""),
            ("plain/.Ignore", "skip"),
            ("plain/skip", ""),
            ("repo/.GIT/info/exclude", "private"),
            ("repo/a.out", ""),
            ("repo/private", ""),
        ],
    );
    if tree.0.join("git/.gitignore").exists() {
        tree.check("", &["jj/a.out", "repo/a.out"]);
        tree.check("repo", &["a.out"]);
    } else {
        tree.check("", &["git/skip", "plain/skip", "repo/private"]);
        tree.check("repo", &["private"]);
    }
}

#[test]
fn cached_scans_keep_the_two_rule_sets_apart() {
    let tree = TempTree::new("cache", &[(".gitignore", "skip"), ("skip", "")]);
    let files = |rules| {
        let scan = request(&tree.0).ignore_rules(rules).cache(true).collect();
        let entries = scan.expect("cached scan").entries;
        let files = entries
            .iter()
            .filter(|entry| entry.file_type == FileType::File);
        files.count()
    };
    assert_eq!(files(IgnoreRules::Donor), 0);
    assert_eq!(files(IgnoreRules::Git), 1);
}
