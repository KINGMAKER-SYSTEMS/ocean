use std::{fs, path::PathBuf};

use ocean_walker::{supports_cheap_size_hints, SizeHintPolicy, WalkDetail, WalkRequest};

const FILE_LEN: usize = 123;

struct TempTree(PathBuf);

impl TempTree {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "ocean-walker-size-hints-{name}-{}",
            std::process::id()
        ));
        fs::create_dir(&root).expect("create temporary root");
        let tree = Self(root);
        fs::write(tree.0.join("fixture.txt"), [b'x'; FILE_LEN]).expect("write fixture file");
        tree
    }

    fn file_size(&self, policy: SizeHintPolicy, detail: WalkDetail) -> Option<f64> {
        let files = WalkRequest::new(&self.0)
            .cache(false)
            .detail(detail)
            .size_hints(policy)
            .collect_files()
            .expect("collect fixture file");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].display_path, "fixture.txt");
        files[0].size
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn always_populates_file_size_even_with_minimal_detail() {
    let tree = TempTree::new("always");
    assert_eq!(
        tree.file_size(SizeHintPolicy::Always, WalkDetail::Minimal),
        Some(123.0)
    );
}

#[test]
fn never_leaves_file_size_unset_with_minimal_detail() {
    let tree = TempTree::new("never");
    assert_eq!(
        tree.file_size(SizeHintPolicy::Never, WalkDetail::Minimal),
        None
    );
}

#[test]
fn when_cheap_follows_platform_support() {
    let tree = TempTree::new("when-cheap");
    // Request the opposite detail so ignoring the policy cannot pass this test.
    let (detail, expected) = if supports_cheap_size_hints() {
        (WalkDetail::Minimal, Some(123.0))
    } else {
        (WalkDetail::Full, None)
    };
    assert_eq!(tree.file_size(SizeHintPolicy::WhenCheap, detail), expected);
}
