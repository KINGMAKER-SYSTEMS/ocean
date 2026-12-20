use std::{fs, path::PathBuf};

use ocean_walker::{is_path_on_root_file_system, root_device_id, WalkOptions};

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ocean-walker-{name}-{}", std::process::id()));
        fs::create_dir(&path).expect("create temporary root");
        Self(path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn missing_path_has_no_device_and_passes_without_a_filter() {
    let root = TempRoot::new("unfiltered");
    let missing = root.0.join("missing");
    let links = WalkOptions::default().follow_links;

    assert_eq!(root_device_id(&missing, links), None);
    assert!(is_path_on_root_file_system(&missing, 1, links, None));
}

#[cfg(unix)]
#[test]
fn root_device_matches_child_file_and_rejects_missing_path() {
    let root = TempRoot::new("filtered");
    let file = root.0.join("file");
    fs::write(&file, b"fixture").expect("create child file");
    let links = WalkOptions::default().follow_links;
    let device = root_device_id(&root.0, links).expect("temporary root has a device");

    assert!(is_path_on_root_file_system(&file, 1, links, Some(device)));
    assert!(!is_path_on_root_file_system(
        &root.0.join("missing"),
        1,
        links,
        Some(device)
    ));
}
