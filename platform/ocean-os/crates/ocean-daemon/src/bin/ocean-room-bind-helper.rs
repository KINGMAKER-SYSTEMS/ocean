//! Minimal helper for the disabled descriptor-anchored Unix socket experiment.
#[cfg(target_os = "macos")]
#[path = "../room_unix_bind.rs"]
mod room_unix_bind;

#[cfg(target_os = "macos")]
fn main() {
    use std::os::fd::{AsRawFd, FromRawFd};
    let mut args = std::env::args();
    let _exe = args.next();
    let Some(name) = args.next() else {
        std::process::exit(2)
    };
    if args.next().is_some() {
        std::process::exit(2);
    }
    // The parent supplies this connected socket with posix_spawn dup2. It is
    // never a pathname or a user-provided identity assertion.
    let control = unsafe { std::os::unix::net::UnixStream::from_raw_fd(3) };
    let mut uid = 0;
    let mut gid = 0;
    if unsafe { libc::getpeereid(control.as_raw_fd(), &mut uid, &mut gid) } != 0
        || uid != unsafe { libc::geteuid() }
    {
        std::process::exit(2);
    }
    if room_unix_bind::helper(&name, &control).is_err() {
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    std::process::exit(2);
}
