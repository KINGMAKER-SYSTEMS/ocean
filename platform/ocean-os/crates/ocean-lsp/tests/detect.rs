//! `detect` / `binary_on_path` against a fake `$PATH`.
//!
//! Single `#[test]` because it mutates the process-wide `PATH`; this file is
//! its own test binary, so nothing else races it.

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

use ocean_lsp::servers::binary_on_path;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ocean-lsp-detect-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Restores `PATH` even if an assertion panics.
struct PathGuard(Option<OsString>);

impl Drop for PathGuard {
    fn drop(&mut self) {
        match self.0.take() {
            Some(p) => std::env::set_var("PATH", p),
            None => std::env::remove_var("PATH"),
        }
    }
}

#[test]
fn detect_and_binary_on_path_follow_fake_path() {
    let _guard = PathGuard(std::env::var_os("PATH"));

    let project = scratch("project");
    fs::write(project.join("go.mod"), "module example.com/x\n").unwrap();
    let sub = project.join("pkg").join("inner");
    fs::create_dir_all(&sub).unwrap();

    let bin = scratch("bin");
    fs::write(bin.join("gopls"), "").unwrap();
    let empty = scratch("empty");

    // PATH holds a `gopls` file: root marker + binary => exactly the gopls def.
    std::env::set_var("PATH", &bin);
    assert!(binary_on_path("gopls"));
    assert!(!binary_on_path("definitely-not-a-real-binary"));
    let found = ocean_lsp::detect(&sub);
    assert_eq!(found.len(), 1, "only gopls is usable: {found:?}");
    let (def, root) = &found[0];
    assert_eq!(def.name, "gopls");
    assert_eq!(def.command, "gopls");
    let expected = ocean_lsp::SERVERS
        .iter()
        .find(|d| d.name == "gopls")
        .unwrap();
    assert_eq!(def.root_markers, expected.root_markers);
    assert_eq!(def.extensions, expected.extensions);
    assert_eq!(def.args, expected.args);
    assert_eq!(root, &project);

    // PATH is an empty dir: marker present but binary missing => nothing.
    std::env::set_var("PATH", &empty);
    assert!(!binary_on_path("gopls"));
    assert!(ocean_lsp::detect(&sub).is_empty());

    // PATH unset: never found.
    std::env::remove_var("PATH");
    assert!(!binary_on_path("gopls"));
    assert!(ocean_lsp::detect(&sub).is_empty());

    for d in [&project, &bin, &empty] {
        let _ = fs::remove_dir_all(d);
    }
}
