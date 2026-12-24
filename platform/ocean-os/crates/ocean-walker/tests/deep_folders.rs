//! Folders nested as deep as the system allows, which a checked-out repository can contain. The
//! walk must not need a call or a large buffer for each level: the end of the stack would abort the
//! whole process.

use ocean_walker::{
    walk_entries, Entry, EntryVisitor, FileType, FollowLinks, IgnoreRules, WalkControl, WalkOptions,
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    convert::Infallible,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

struct CountingAllocator;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system allocator as it is.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE_BYTES.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        System.dealloc(pointer, layout);
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Nested folders with a file in each.
struct DeepTree {
    root: PathBuf,
    deepest: PathBuf,
    levels: usize,
}

impl DeepTree {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("ocean-walker-deep-{}", std::process::id()));
        fs::create_dir(&root).expect("temporary root should be created");
        let mut tree = Self {
            deepest: root.clone(),
            root,
            levels: 0,
        };
        loop {
            tree.deepest.push("d");
            if fs::create_dir(&tree.deepest).is_err() {
                break;
            }
            if fs::write(tree.deepest.join("f"), "").is_err() {
                let _ = fs::remove_dir(&tree.deepest);
                break;
            }
            tree.levels += 1;
        }
        tree.deepest.pop();
        tree
    }
}

/// `remove_dir_all` would keep a file handle for each level.
impl Drop for DeepTree {
    fn drop(&mut self) {
        while self.deepest != self.root {
            let _ = fs::remove_file(self.deepest.join("f"));
            let _ = fs::remove_dir(&self.deepest);
            self.deepest.pop();
        }
        let _ = fs::remove_dir(&self.root);
    }
}

#[derive(Default)]
struct Count {
    folders: usize,
    files: usize,
}

impl EntryVisitor for Count {
    type Error = Infallible;

    fn visit(&mut self, entry: Entry<'_>) -> Result<WalkControl, Self::Error> {
        match entry.file_type {
            FileType::Dir => self.folders += 1,
            _ => self.files += 1,
        }
        Ok(WalkControl::Continue)
    }
}

/// Count the folders and files below `root` on a small stack and in little memory.
fn count(root: &Path, contents_first: bool) -> (usize, usize) {
    let options = WalkOptions {
        use_gitignore: true,
        ignore_rules: IgnoreRules::Git,
        follow_links: FollowLinks::Always,
        contents_first,
        ..WalkOptions::default()
    };
    let root = root.to_path_buf();
    let before = LIVE_BYTES.load(Ordering::Relaxed);
    PEAK_BYTES.store(before, Ordering::Relaxed);
    let count = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut count = Count::default();
            walk_entries(&root, options, &mut count, || Ok(())).expect("walk should succeed");
            count
        })
        .expect("thread should start")
        .join()
        .expect("walk should not panic");
    let peak = PEAK_BYTES.load(Ordering::Relaxed) - before;
    assert!(peak < 2 * 1024 * 1024, "the walk held {peak} bytes");
    (count.folders, count.files)
}

#[test]
fn deep_folders_need_neither_a_deep_stack_nor_a_buffer_for_each_level() {
    let tree = DeepTree::new();
    let levels = tree.levels;
    assert!(levels > 400, "only {levels} levels");
    for contents_first in [false, true] {
        assert_eq!(count(&tree.root, contents_first), (levels, levels));
    }
    // The ignore files of every folder above count too.
    assert_eq!(count(&tree.deepest, false), (0, 1));
}
