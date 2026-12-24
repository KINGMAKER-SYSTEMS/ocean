//! What an earlier Ocean left behind because it was killed: private directories,
//! and the Chromes still running on those that are profiles.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::launch::{PrivateDir, PROFILE_PREFIX};

/// End the Chromes and delete the private directories under `root` whose Ocean
/// is gone. Call it before this process starts its first browser: a directory
/// that carries this process's own number is then an older one too.
///
/// A folder counts only when it is ours by its whole name, a real directory and
/// owned by this user. A process is ended only when one of its arguments is
/// exactly that folder as its user data directory: the folder's name is unique,
/// so only the Chrome that Ocean started on it can have that argument.
pub fn remove_leftovers(root: &Path) {
    let Ok(root) = root.canonicalize() else {
        return;
    };
    for entry in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        let path = entry.path();
        let ours = entry.metadata().is_ok_and(|folder| {
            // SAFETY: geteuid has no preconditions.
            folder.is_dir() && folder.uid() == unsafe { libc::geteuid() }
        });
        if !ours || !maker(&entry.file_name()).is_some_and(is_gone) {
            continue;
        }
        if end_chromes(&path) {
            drop(PrivateDir { path });
            tracing::info!("removed a private browser directory that an earlier Ocean left");
        } else {
            tracing::warn!(
                "a Chrome that an earlier Ocean left did not end; keeping its directory"
            );
        }
    }
}

/// The number of the process that made this private profile, if it is one.
fn maker(name: &OsStr) -> Option<libc::pid_t> {
    let mut parts = name.to_str()?.strip_prefix(PROFILE_PREFIX)?.split('-');
    let pid = parts.next()?.parse().ok().filter(|pid| *pid > 0)?;
    let unique: Vec<_> = parts.collect();
    let is_hex = |part: &&str| u128::from_str_radix(part, 16).is_ok();
    (unique.len() == 2 && unique.iter().all(is_hex)).then_some(pid)
}

fn is_gone(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    pid as u32 == std::process::id()
        || (unsafe { libc::kill(pid, 0) } != 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
}

/// Kill every process on this profile until none is left. False when that did
/// not work or could not be found out.
fn end_chromes(profile: &Path) -> bool {
    let argument = [b"--user-data-dir=", profile.as_os_str().as_bytes()].concat();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(2) {
        let Some(pids) = pids() else {
            return false;
        };
        let mut found = false;
        for pid in pids {
            if has_argument(pid, &argument) {
                found = true;
                // SAFETY: the process has just proven to be this profile's Chrome.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
        if !found {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[cfg(target_os = "linux")]
fn pids() -> Option<Vec<libc::pid_t>> {
    let entries = std::fs::read_dir("/proc").ok()?.flatten();
    let pid = |entry: std::fs::DirEntry| entry.file_name().to_str()?.parse().ok();
    Some(entries.filter_map(pid).collect())
}

#[cfg(target_os = "linux")]
fn has_argument(pid: libc::pid_t, argument: &[u8]) -> bool {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .is_ok_and(|line| line.split(|byte| *byte == 0).any(|part| part == argument))
}

#[cfg(target_os = "macos")]
fn pids() -> Option<Vec<libc::pid_t>> {
    // Room for the processes that start between the two calls.
    // SAFETY: without a buffer the call only returns how many there are.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let mut pids: Vec<libc::pid_t> = vec![0; usize::try_from(count).ok()? + 64];
    let size = std::mem::size_of_val(pids.as_slice()) as libc::c_int;
    // SAFETY: `pids` is writable and `size` is its length in bytes.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(usize::try_from(count).ok().filter(|count| *count > 0)?);
    Some(pids)
}

#[cfg(target_os = "macos")]
fn has_argument(pid: libc::pid_t, argument: &[u8]) -> bool {
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut read = |buffer: *mut libc::c_void, size: &mut usize| {
        // SAFETY: `name` has three parts; `buffer` is null or `size` bytes long.
        unsafe { libc::sysctl(name.as_mut_ptr(), 3, buffer, size, std::ptr::null_mut(), 0) == 0 }
    };
    let mut size = 0;
    if !read(std::ptr::null_mut(), &mut size) {
        return false;
    }
    let mut bytes = vec![0; size];
    if !read(bytes.as_mut_ptr().cast(), &mut size) {
        return false;
    }
    bytes.truncate(size);
    // The number of arguments, the program's path, zeros, then the arguments
    // and, after those, the environment.
    let Some((count, rest)) = bytes.split_first_chunk::<4>() else {
        return false;
    };
    let count = usize::try_from(i32::from_ne_bytes(*count)).unwrap_or(0);
    rest.iter()
        .position(|byte| *byte == 0)
        .and_then(|end| Some(end + rest[end..].iter().position(|byte| *byte != 0)?))
        .is_some_and(|first| {
            rest[first..]
                .split(|byte| *byte == 0)
                .take(count)
                .any(|part| part == argument)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_whole_private_profile_name_counts() {
        let made_by = |name: &str| maker(OsStr::new(name));
        assert_eq!(made_by("ocean-chrome-421-18ab3f-0"), Some(421));
        for other in [
            "ocean-chrome-421",
            "ocean-chrome-421-18ab3f",
            "ocean-chrome-421-18ab3f-0-copy",
            "ocean-chrome-421-notes-0",
            "ocean-chrome-0-18ab3f-0",
            "ocean-chrome--421-18ab3f-0",
            "ocean-chrome-99999999999-18ab3f-0",
            "my-ocean-chrome-421-18ab3f-0",
            "chrome-profile",
        ] {
            assert_eq!(made_by(other), None, "{other}");
        }
    }
}
