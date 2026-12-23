//! Process identity on macOS: a pid plus the time it started, so a reused pid
//! never passes as the bound target.

use std::ffi::{CStr, c_int};

use crate::core::privacy::ProcessProbe;

pub struct ProcProbe;

impl ProcessProbe for ProcProbe {
    /// Microseconds since 1970.
    fn start_time(&self, pid: u32) -> Option<u64> {
        let size = size_of::<libc::proc_bsdinfo>() as c_int;
        // SAFETY: a plain C struct, for which all zeroes is a valid value.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is writable for `size` bytes, and the call writes no more.
        let got = unsafe { libc::proc_pidinfo(pid as c_int, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
        (got == size).then(|| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
    }
}

/// File name of the program a process runs.
pub fn exe_name(pid: u32) -> Option<String> {
    let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is writable for the length given.
    let n = unsafe { libc::proc_pidpath(pid as c_int, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    let path = CStr::from_bytes_until_nul(&buf).ok()?.to_string_lossy().into_owned();
    path.rsplit('/').next().filter(|n| !n.is_empty()).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_has_a_start_time_and_a_name() {
        let me = std::process::id();
        let start = ProcProbe.start_time(me).unwrap();
        assert_eq!(ProcProbe.start_time(me), Some(start));
        assert!(start > 1_600_000_000_000_000);
        assert!(exe_name(me).unwrap().starts_with("ocean_hands"));
        assert_eq!(ProcProbe.start_time(u32::MAX), None);
        assert_eq!(exe_name(u32::MAX), None);
    }
}
