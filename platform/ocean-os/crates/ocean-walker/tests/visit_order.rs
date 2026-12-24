//! The exact order of visits and errors around links, link loops and folders that cannot be read.
#![cfg(unix)]

use ocean_walker::{
    walk_entries, DirectoryError, DirectoryErrorMode, Entry, EntryVisitor, FollowLinks,
    WalkControl, WalkOptions, WalkOrder,
};
use std::{
    convert::Infallible,
    fs::{self, Permissions},
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
};

struct Trace<'a> {
    root: &'a Path,
    lines: Vec<String>,
}

impl EntryVisitor for Trace<'_> {
    type Error = Infallible;

    fn visit(&mut self, entry: Entry<'_>) -> Result<WalkControl, Self::Error> {
        self.lines
            .push(format!("{} {}", entry.depth, entry.display_relative));
        Ok(WalkControl::Continue)
    }

    fn visit_directory_error(
        &mut self,
        error: DirectoryError<'_>,
    ) -> Result<WalkControl, Self::Error> {
        let path = error.path.strip_prefix(self.root).unwrap();
        self.lines
            .push(format!("{} {:?}", path.display(), error.error.kind()));
        Ok(WalkControl::Continue)
    }
}

#[test]
fn links_loops_and_closed_folders_keep_their_place_in_either_order() {
    let root = std::env::temp_dir().join(format!("ocean-walker-order-{}", std::process::id()));
    let closed = root.join("a/closed");
    for folder in ["a/b", "a/closed", "c"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    for file in ["a/b/f", "c/g"] {
        fs::write(root.join(file), "").unwrap();
    }
    for (target, link) in [
        ("../..", "a/b/up"),
        ("gone", "a/dangling"),
        ("../c", "a/link"),
    ] {
        symlink(target, root.join(link)).unwrap();
    }
    fs::set_permissions(&closed, Permissions::from_mode(0o000)).unwrap();
    let root_user = fs::read_dir(&closed).is_ok();

    let trace = |contents_first, directory_errors| {
        let options = WalkOptions {
            follow_links: FollowLinks::Always,
            order: WalkOrder::Path,
            emit_root: true,
            min_depth: 0,
            contents_first,
            directory_errors,
            ..WalkOptions::default()
        };
        let mut trace = Trace {
            root: &root,
            lines: Vec::new(),
        };
        walk_entries(&root, options, &mut trace, || Ok(())).unwrap();
        trace.lines
    };
    let traces = [false, true].map(|contents_first| {
        [DirectoryErrorMode::Visit, DirectoryErrorMode::SkipSkippable]
            .map(|directory_errors| trace(contents_first, directory_errors))
    });
    fs::set_permissions(&closed, Permissions::from_mode(0o700)).unwrap();
    fs::remove_dir_all(&root).unwrap();

    let expected = [
        [
            "0 ",
            "1 a",
            "2 a/b",
            "3 a/b/f",
            "a/b/up Other",
            "2 a/closed",
            "a/closed PermissionDenied",
            "a/dangling NotFound",
            "2 a/link",
            "3 a/link/g",
            "1 c",
            "2 c/g",
        ],
        [
            "3 a/b/f",
            "a/b/up Other",
            "2 a/b",
            "a/closed PermissionDenied",
            "2 a/closed",
            "a/dangling NotFound",
            "3 a/link/g",
            "2 a/link",
            "1 a",
            "2 c/g",
            "1 c",
            "0 ",
        ],
    ];
    for ([visited, skipped], mut expected) in traces.into_iter().zip(expected.map(Vec::from)) {
        // The root user may read every folder.
        expected.retain(|line| !(root_user && line.starts_with("a/closed")));
        assert_eq!(visited, expected);
        expected.retain(|line| line.starts_with(|first: char| first.is_ascii_digit()));
        assert_eq!(skipped, expected);
    }
}
