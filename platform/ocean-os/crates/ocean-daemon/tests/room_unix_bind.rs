#![cfg(target_os = "macos")]

#[path = "../src/room_unix_bind.rs"]
mod room_unix_bind;

use std::{
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{symlink, PermissionsExt},
    },
    path::Path,
};

#[test]
fn helper_binds_unique_relative_sockets_without_changing_parent_cwd() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(4)
        .unwrap();
    let temp = tempfile::Builder::new()
        .prefix(".u")
        .rand_bytes(4)
        .tempdir_in(repo)
        .unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = std::fs::canonicalize(temp.path()).unwrap();
    let helper = Path::new(env!("CARGO_BIN_EXE_ocean-room-bind-helper"));
    let cwd = std::env::current_dir().unwrap();
    let (first, name) = room_unix_bind::bind(helper, &dir).unwrap();
    assert_eq!(std::env::current_dir().unwrap(), cwd);
    assert!(name.starts_with("room-"));
    assert!(dir.join(&name).exists());
    let flags = unsafe { libc::fcntl(first.as_raw_fd(), libc::F_GETFD) };
    assert_ne!(flags & libc::FD_CLOEXEC, 0);
    first.set_nonblocking(false).unwrap();
    let mut client = std::os::unix::net::UnixStream::connect(dir.join(&name)).unwrap();
    let (mut accepted, _) = first.accept().unwrap();
    client.write_all(b"ok").unwrap();
    let mut bytes = [0u8; 2];
    accepted.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"ok");
    let (second, second_name) = room_unix_bind::bind(helper, &dir).unwrap();
    assert_ne!(name, second_name);
    assert!(dir.join(&second_name).exists());
    drop((first, second));
    // The helper never unlinks, including after the listener closes.
    assert!(dir.join(name).exists());
    assert!(dir.join(second_name).exists());
}

#[test]
fn helper_refuses_symlinked_or_nonprivate_directories() {
    let temp = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(temp.path()).unwrap();
    let real = dir.join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    let link = dir.join("link");
    symlink(&real, &link).unwrap();
    let helper = Path::new(env!("CARGO_BIN_EXE_ocean-room-bind-helper"));
    assert!(room_unix_bind::bind(helper, &link).is_err());
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(room_unix_bind::bind(helper, &real).is_err());
    assert!(std::fs::read_dir(&real).unwrap().next().is_none());
}
