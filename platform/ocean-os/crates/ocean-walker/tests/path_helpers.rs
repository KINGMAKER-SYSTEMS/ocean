use std::path::Path;

use ocean_walker::{
    normalize_display_relative_path, should_skip_path, CollectedEntry, CompiledWalkGlob, FileType,
};

#[test]
fn glob_preserves_pattern_order_and_respects_path_separators() {
    let patterns = ["*.rs", "docs/**"];
    let glob = CompiledWalkGlob::new(patterns).unwrap();

    assert_eq!(glob.patterns(), patterns);
    assert!(glob.is_match("a.rs"));
    assert!(!glob.is_match("src/a.rs"));
    assert!(glob.is_match("docs/x/y.md"));
}

#[test]
fn glob_rejects_unclosed_character_class() {
    assert!(CompiledWalkGlob::new(["a["]).is_err());
}

#[test]
fn entry_depth_and_absolute_path_use_the_native_path() {
    let root = Path::new("/workspace");
    for (path, depth) in [("", 0), ("a", 1), ("a/b/c", 3)] {
        let entry = CollectedEntry {
            native_relative_path: path.into(),
            display_path: "display-only".into(),
            file_type: FileType::Dir,
            mtime: None,
            size: None,
        };

        assert_eq!(entry.depth(), depth, "{path:?}");
        assert_eq!(entry.absolute_path(root), root.join(path));
    }
}

#[test]
fn display_path_strips_only_a_complete_root_prefix() {
    let root = Path::new("/workspace");
    let inside = root.join("src").join("a.rs");
    let outside = Path::new("/workspace_copy/src/a.rs");

    assert_eq!(normalize_display_relative_path(root, &inside), "src/a.rs");
    assert_eq!(
        normalize_display_relative_path(root, outside),
        "/workspace_copy/src/a.rs"
    );
}

#[test]
fn skip_rules_match_whole_components() {
    for mentions_node_modules in [false, true] {
        for path in [".git/config", "repo/.git/HEAD", "repo/.git"] {
            assert!(should_skip_path(Path::new(path), mentions_node_modules));
        }
        for path in ["gitignore", ".gitignore", "node_modules_x/index.js"] {
            assert!(!should_skip_path(Path::new(path), mentions_node_modules));
        }
    }
}

#[test]
fn node_modules_is_skipped_unless_mentioned() {
    let path = Path::new("app/node_modules/pkg/index.js");
    assert!(should_skip_path(path, false));
    assert!(!should_skip_path(path, true));
}
