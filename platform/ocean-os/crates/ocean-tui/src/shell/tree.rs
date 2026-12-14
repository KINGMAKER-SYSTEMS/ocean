//! File tree: a flattened, expandable view of the working directory.
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
}

pub struct Tree {
    pub root: PathBuf,
    pub entries: Vec<Entry>,
    pub selected: usize,
    expanded: std::collections::HashSet<PathBuf>,
}

impl Tree {
    pub fn new(root: PathBuf) -> Self {
        let mut t = Tree {
            root: root.clone(),
            entries: Vec::new(),
            selected: 0,
            expanded: std::collections::HashSet::new(),
        };
        t.expanded.insert(root);
        t.rebuild();
        t
    }

    fn read_dir_sorted(path: &Path) -> Vec<(PathBuf, bool)> {
        let mut items: Vec<(PathBuf, bool)> = match fs::read_dir(path) {
            Ok(rd) => rd
                .filter_map(|e| e.ok())
                .filter(|e| {
                    let n = e.file_name();
                    let n = n.to_string_lossy();
                    n != ".git" && n != "target" && n != "node_modules"
                })
                .map(|e| (e.path(), e.path().is_dir()))
                .collect(),
            Err(_) => Vec::new(),
        };
        items.sort_by(|a, b| match (a.1, b.1) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => a.0.file_name().cmp(&b.0.file_name()),
        });
        items
    }

    pub fn rebuild(&mut self) {
        let mut out = Vec::new();
        self.walk(&self.root.clone(), 0, &mut out);
        self.entries = out;
        if self.selected >= self.entries.len() {
            self.selected = self.entries.len().saturating_sub(1);
        }
    }

    /// Re-read the tree from disk, preserving expansion state (already keyed by
    /// path) AND the current selection by PATH — so a file appearing above the
    /// cursor doesn't yank the selection to a different entry. Used to live-
    /// reflect files the agent (or a terminal) creates without a manual refresh.
    ///
    /// Returns whether the listing or the selection changed. The app polls this
    /// every second, so an unchanged directory must not force a repaint.
    pub fn rescan(&mut self) -> bool {
        let before = std::mem::take(&mut self.entries);
        let selected_before = self.selected;
        let sel_path = before.get(self.selected).map(|e| e.path.clone());
        self.rebuild();
        if let Some(p) = sel_path {
            if let Some(i) = self.entries.iter().position(|e| e.path == p) {
                self.selected = i;
            }
        }
        self.entries != before || self.selected != selected_before
    }

    fn walk(&self, dir: &Path, depth: usize, out: &mut Vec<Entry>) {
        for (path, is_dir) in Self::read_dir_sorted(dir) {
            let expanded = self.expanded.contains(&path);
            out.push(Entry {
                path: path.clone(),
                depth,
                is_dir,
                expanded,
            });
            if is_dir && expanded {
                self.walk(&path, depth + 1, out);
            }
        }
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        self.entries.get(self.selected)
    }

    pub fn move_sel(&mut self, delta: isize) {
        if self.entries.is_empty() {
            return;
        }
        let n = self.entries.len() as isize;
        let mut s = self.selected as isize + delta;
        if s < 0 {
            s = 0;
        }
        if s >= n {
            s = n - 1;
        }
        self.selected = s as usize;
    }

    /// Toggle a directory; returns Some(path) if a file should be opened.
    pub fn activate(&mut self) -> Option<PathBuf> {
        let (path, is_dir) = {
            let e = self.selected_entry()?;
            (e.path.clone(), e.is_dir)
        };
        if is_dir {
            if self.expanded.contains(&path) {
                self.expanded.remove(&path);
            } else {
                self.expanded.insert(path);
            }
            self.rebuild();
            None
        } else {
            Some(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Tree;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn fixture() -> (tempfile::TempDir, Tree) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("bravo")).unwrap();
        fs::write(dir.path().join("zulu.txt"), "z").unwrap();
        fs::write(dir.path().join("alpha.txt"), "a").unwrap();
        fs::write(dir.path().join("bravo/inside.txt"), "i").unwrap();
        let tree = Tree::new(dir.path().to_path_buf());
        (dir, tree)
    }

    fn names(tree: &Tree) -> Vec<PathBuf> {
        tree.entries
            .iter()
            .map(|entry| entry.path.strip_prefix(&tree.root).unwrap().to_path_buf())
            .collect()
    }

    #[test]
    fn entries_are_sorted_with_directories_first() {
        let (_dir, tree) = fixture();
        assert_eq!(
            names(&tree),
            [
                Path::new("bravo"),
                Path::new("alpha.txt"),
                Path::new("zulu.txt")
            ]
        );
    }

    #[test]
    fn move_selection_clamps_at_both_ends() {
        let (_dir, mut tree) = fixture();
        tree.move_sel(-1);
        assert_eq!(tree.selected, 0);
        tree.move_sel(isize::MAX);
        assert_eq!(tree.selected, tree.entries.len() - 1);
        tree.move_sel(1);
        assert_eq!(tree.selected, tree.entries.len() - 1);
    }

    #[test]
    fn activate_toggles_directories_and_returns_files() {
        let (_dir, mut tree) = fixture();
        assert_eq!(tree.activate(), None);
        assert_eq!(
            names(&tree),
            [
                Path::new("bravo"),
                Path::new("bravo").join("inside.txt").as_path(),
                Path::new("alpha.txt"),
                Path::new("zulu.txt"),
            ]
        );
        assert_eq!(tree.activate(), None);
        assert_eq!(
            names(&tree),
            [
                Path::new("bravo"),
                Path::new("alpha.txt"),
                Path::new("zulu.txt")
            ]
        );
        tree.selected = 1;
        assert_eq!(tree.activate(), Some(tree.root.join("alpha.txt")));
    }

    #[test]
    fn rescan_preserves_selected_path_when_new_file_is_added() {
        let (dir, mut tree) = fixture();
        tree.selected = 1;
        let selected = tree.selected_entry().unwrap().path.clone();
        fs::write(dir.path().join("aardvark.txt"), "new").unwrap();
        assert!(tree.rescan(), "a new file changes the listing");
        assert_eq!(
            names(&tree),
            [
                Path::new("bravo"),
                Path::new("aardvark.txt"),
                Path::new("alpha.txt"),
                Path::new("zulu.txt")
            ]
        );
        assert_eq!(tree.selected_entry().unwrap().path, selected);
        assert!(Path::new(&selected).exists());
    }

    #[test]
    fn rescan_reports_change_only_when_the_listing_or_selection_moves() {
        let (dir, mut tree) = fixture();
        assert!(!tree.rescan(), "an unchanged directory is not a change");
        assert!(!tree.rescan(), "repeated polls stay quiet");

        // Writing into an existing file changes no row.
        fs::write(dir.path().join("alpha.txt"), "rewritten").unwrap();
        assert!(!tree.rescan());

        // Removing the selected (last) row clamps the selection: a change.
        tree.selected = 2;
        fs::remove_file(dir.path().join("zulu.txt")).unwrap();
        assert!(tree.rescan());
        assert_eq!(tree.selected, 1);
        assert!(!tree.rescan());
    }
}
