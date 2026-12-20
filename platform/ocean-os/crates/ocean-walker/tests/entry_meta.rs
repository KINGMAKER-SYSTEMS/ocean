use std::{
    collections::BTreeMap,
    convert::Infallible,
    fs,
    path::{Path, PathBuf},
};

use ocean_walker::{
    Entry, EntryMeta, EntryVisitor, FileType, WalkControl, WalkDetail, WalkRequest, WalkStatus,
};

struct TempTree(PathBuf);

impl TempTree {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("ocean-walker-entry-meta-{}", std::process::id()));
        fs::create_dir(&root).expect("create temporary root");
        let tree = Self(root);
        fs::create_dir(tree.0.join("sub")).expect("create subdirectory");
        fs::write(tree.0.join("a.txt"), "a").expect("write a.txt");
        fs::write(tree.0.join("sub/b.txt"), "bb").expect("write sub/b.txt");
        tree
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct MetaVisitor<'a> {
    root: &'a Path,
    remaining: BTreeMap<&'a str, EntryMeta<'a>>,
}

impl EntryVisitor for MetaVisitor<'_> {
    type Error = Infallible;

    fn visit(&mut self, entry: Entry<'_>) -> Result<WalkControl, Self::Error> {
        let meta = EntryMeta::from_entry(self.root, &entry);
        assert_eq!(meta.display_relative_path, entry.display_relative);
        let collected = self
            .remaining
            .remove(meta.display_relative_path)
            .unwrap_or_else(|| {
                panic!("unexpected streaming entry: {}", meta.display_relative_path)
            });
        assert_eq!(meta.root, collected.root);
        assert_eq!(meta.absolute_path, collected.absolute_path);
        assert_eq!(meta.file_type, collected.file_type);
        assert_eq!(meta.depth, collected.depth);
        assert_eq!(meta.mtime, entry.mtime);
        assert_eq!(meta.size, collected.size);
        if meta.file_type == FileType::File {
            assert!(
                meta.mtime.is_some(),
                "missing mtime for {}",
                meta.display_relative_path
            );
        }
        Ok(WalkControl::Continue)
    }
}

#[test]
fn collected_and_streaming_entry_meta_agree() {
    let tree = TempTree::new();
    let root = tree.0.as_path();
    let request = WalkRequest::new(root).detail(WalkDetail::Full);
    let outcome = request.collect().expect("collect fixture entries");
    assert_eq!(outcome.entries.len(), 3);

    let mut remaining = BTreeMap::new();
    for (path, kind, depth, size) in [
        ("a.txt", FileType::File, 1, Some(1.0)),
        ("sub", FileType::Dir, 1, None),
        ("sub/b.txt", FileType::File, 2, Some(2.0)),
    ] {
        let entry = outcome
            .entries
            .iter()
            .find(|entry| entry.display_path == path)
            .unwrap_or_else(|| panic!("missing collected entry: {path}"));
        let meta = EntryMeta::from_collected(root, entry);
        assert_eq!(meta.root, root);
        assert_eq!(meta.absolute_path.as_ref(), root.join(path));
        assert_eq!(meta.display_relative_path, path);
        assert_eq!(meta.file_type, kind);
        assert_eq!(meta.depth, depth);
        assert_eq!(meta.mtime, entry.mtime);
        assert_eq!(meta.size, size);
        if size.is_some() {
            assert!(meta.mtime.is_some(), "missing mtime for {path}");
        }
        remaining.insert(path, meta);
    }

    let mut visitor = MetaVisitor { root, remaining };
    assert_eq!(
        request
            .stream(&mut visitor)
            .expect("stream fixture entries"),
        WalkStatus::Complete
    );
    assert!(visitor.remaining.is_empty());
}
