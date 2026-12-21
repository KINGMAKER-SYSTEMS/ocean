//! Round-trip tests for the global approval-mode preference files.

use ocean_agent::{
    load_permission_mode, load_yolo_pref, persist_permission_mode, persist_yolo_pref,
};
use ocean_core::PermissionMode;

#[test]
fn empty_dir_has_no_saved_preference() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_permission_mode(dir.path()), None);
    assert_eq!(load_yolo_pref(dir.path()), None);
}

#[test]
fn skip_all_round_trips_and_mirrors_true() {
    let dir = tempfile::tempdir().unwrap();
    persist_permission_mode(dir.path(), PermissionMode::SkipAll).unwrap();
    assert_eq!(
        load_permission_mode(dir.path()),
        Some(PermissionMode::SkipAll)
    );
    assert_eq!(load_yolo_pref(dir.path()), Some(true));
}

#[test]
fn non_skip_modes_round_trip_and_mirror_false() {
    for mode in [PermissionMode::Manual, PermissionMode::Automatic] {
        let dir = tempfile::tempdir().unwrap();
        persist_permission_mode(dir.path(), mode).unwrap();
        assert_eq!(load_permission_mode(dir.path()), Some(mode));
        assert_eq!(load_yolo_pref(dir.path()), Some(false));
    }
}

#[test]
fn legacy_yolo_true_migrates_to_skip_all() {
    let dir = tempfile::tempdir().unwrap();
    persist_yolo_pref(dir.path(), true);
    assert_eq!(
        load_permission_mode(dir.path()),
        Some(PermissionMode::SkipAll)
    );
    assert_eq!(load_yolo_pref(dir.path()), Some(true));
}

#[test]
fn legacy_yolo_false_migrates_to_automatic() {
    let dir = tempfile::tempdir().unwrap();
    persist_yolo_pref(dir.path(), false);
    assert_eq!(
        load_permission_mode(dir.path()),
        Some(PermissionMode::Automatic)
    );
    assert_eq!(load_yolo_pref(dir.path()), Some(false));
}

#[test]
fn mode_file_overrides_stale_legacy_mirror() {
    let dir = tempfile::tempdir().unwrap();
    persist_permission_mode(dir.path(), PermissionMode::SkipAll).unwrap();
    persist_yolo_pref(dir.path(), false);
    assert_eq!(
        load_permission_mode(dir.path()),
        Some(PermissionMode::SkipAll)
    );
    assert_eq!(load_yolo_pref(dir.path()), Some(true));
}
