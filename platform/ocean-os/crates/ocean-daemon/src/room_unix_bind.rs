//! Descriptor-anchored Unix socket binding experiment. No listener uses this
//! in production; client discovery and worker isolation remain unresolved.
#![allow(dead_code)]

#[cfg(target_os = "macos")]
mod macos {
    use anyhow::{ensure, Context};
    use std::{
        ffi::{CString, OsStr},
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::{
                ffi::OsStrExt,
                net::{UnixListener, UnixStream},
            },
        },
        path::{Component, Path},
        ptr,
        time::Duration,
    };

    // Present in the macOS 10.15+ SDK; the workspace-pinned libc predates
    // its Rust declaration. This fixture is never called by daemon startup.
    unsafe extern "C" {
        fn posix_spawn_file_actions_addfchdir_np(
            actions: *mut libc::posix_spawn_file_actions_t,
            fd: libc::c_int,
        ) -> libc::c_int;
    }

    fn cstr(value: &OsStr) -> anyhow::Result<CString> {
        Ok(CString::new(value.as_bytes())?)
    }

    /// Walk every component using no-follow directory descriptors. The final
    /// directory must be owned by this user and inaccessible to other users.
    fn open_private_dir(path: &Path) -> anyhow::Result<OwnedFd> {
        ensure!(path.is_absolute(), "socket directory must be absolute");
        let root = CString::new("/")?;
        let raw = unsafe {
            libc::open(
                root.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut dir = unsafe { OwnedFd::from_raw_fd(raw) };
        for component in path.components() {
            let name = match component {
                Component::RootDir => continue,
                Component::Normal(name) => cstr(name)?,
                _ => anyhow::bail!("unsafe socket directory component"),
            };
            let raw = unsafe {
                libc::openat(
                    dir.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if raw < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            dir = unsafe { OwnedFd::from_raw_fd(raw) };
        }
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(dir.as_raw_fd(), &mut stat) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        ensure!(
            stat.st_uid == unsafe { libc::geteuid() } && stat.st_mode & 0o077 == 0,
            "socket directory must be owner-only"
        );
        Ok(dir)
    }

    fn valid_name(name: &str) -> bool {
        name.len() == 37
            && name.starts_with("room-")
            && name[5..]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    /// A helper run after posix_spawn fchdir binds only its generated relative
    /// name and sends the actual listener descriptor on a private socketpair.
    pub(crate) fn helper(name: &str, control: &UnixStream) -> anyhow::Result<()> {
        ensure!(valid_name(name), "invalid socket name");
        let listener = UnixListener::bind(name)?;
        listener.set_nonblocking(true)?;
        send_fd(control, listener.as_raw_fd())
    }

    fn send_fd(control: &UnixStream, fd: i32) -> anyhow::Result<()> {
        let mut byte = [1u8];
        let mut iov = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: 1,
        };
        let mut buffer = [0usize; 8];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = buffer.as_mut_ptr().cast();
        msg.msg_controllen = unsafe { libc::CMSG_SPACE(std::mem::size_of::<i32>() as _) } as _;
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            ensure!(!cmsg.is_null(), "socket control unavailable");
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<i32>() as _) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(cmsg).cast::<i32>(), fd);
            if libc::sendmsg(control.as_raw_fd(), &msg, 0) != 1 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        Ok(())
    }

    fn receive_fd(control: &UnixStream) -> anyhow::Result<OwnedFd> {
        control.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut byte = [0u8];
        let mut iov = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: 1,
        };
        let mut buffer = [0usize; 8];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = buffer.as_mut_ptr().cast();
        // Reserve space for exactly one descriptor. Any additional descriptor
        // is truncated by the kernel; retain and close the delivered one even
        // when the message is otherwise rejected.
        msg.msg_controllen = unsafe { libc::CMSG_SPACE(std::mem::size_of::<i32>() as _) } as _;
        let count = unsafe { libc::recvmsg(control.as_raw_fd(), &mut msg, 0) };
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            ensure!(
                !cmsg.is_null()
                    && (*cmsg).cmsg_level == libc::SOL_SOCKET
                    && (*cmsg).cmsg_type == libc::SCM_RIGHTS
                    && (*cmsg).cmsg_len as usize
                        >= libc::CMSG_LEN(std::mem::size_of::<i32>() as _) as usize,
                "invalid socket helper descriptor"
            );
            let raw = std::ptr::read_unaligned(libc::CMSG_DATA(cmsg).cast::<i32>());
            ensure!(raw >= 0, "invalid socket helper descriptor");
            let fd = OwnedFd::from_raw_fd(raw);
            ensure!(
                count == 1
                    && byte[0] == 1
                    && msg.msg_flags & libc::MSG_CTRUNC == 0
                    && (*cmsg).cmsg_len as usize
                        == libc::CMSG_LEN(std::mem::size_of::<i32>() as _) as usize,
                "invalid socket helper response"
            );
            let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFD);
            if flags < 0 || libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC) < 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            let mut stat: libc::stat = std::mem::zeroed();
            if libc::fstat(fd.as_raw_fd(), &mut stat) != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            ensure!(
                (stat.st_mode & libc::S_IFMT) == libc::S_IFSOCK,
                "helper returned a non-socket descriptor"
            );
            let mut kind: libc::c_int = 0;
            let mut length = std::mem::size_of_val(&kind) as libc::socklen_t;
            if libc::getsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&mut kind as *mut libc::c_int).cast(),
                &mut length,
            ) != 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            ensure!(
                kind == libc::SOCK_STREAM && length as usize == std::mem::size_of_val(&kind),
                "helper returned a non-stream socket"
            );
            // Darwin does not support SO_ACCEPTCONN on Unix sockets. Probe a
            // nonblocking accept instead; any already-queued peer fails closed.
            let status = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
            ensure!(
                status >= 0 && status & libc::O_NONBLOCK != 0,
                "helper returned a blocking socket"
            );
            let accepted = libc::accept(fd.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut());
            if accepted >= 0 {
                libc::close(accepted);
                anyhow::bail!("socket already has a peer");
            }
            let error = std::io::Error::last_os_error();
            ensure!(
                error.kind() == std::io::ErrorKind::WouldBlock,
                "helper returned a non-listening socket"
            );
            Ok(fd)
        }
    }

    /// Return a randomly named listener and its name only to the spawning
    /// process. Nothing is unlinked, chmodded, or published to a path.
    pub(crate) fn bind(
        helper_exe: &Path,
        directory: &Path,
    ) -> anyhow::Result<(UnixListener, String)> {
        let dir = open_private_dir(directory)?;
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|_| anyhow::anyhow!("socket name unavailable"))?;
        let name = format!(
            "room-{}",
            random
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        // The helper can bind a short relative name even when the absolute
        // address is unusable by clients; reject that before creating it.
        let address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        ensure!(
            directory.join(&name).as_os_str().as_bytes().len() < address.sun_path.len(),
            "socket address too long for clients"
        );
        let (parent, child) = UnixStream::pair()?;
        let duplicate = unsafe { libc::fcntl(child.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
        if duplicate < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let child_fd = unsafe { OwnedFd::from_raw_fd(duplicate) };
        let executable = cstr(helper_exe.as_os_str())?;
        let argument = CString::new(name.clone())?;
        let argv: [*mut libc::c_char; 3] = [
            executable.as_ptr().cast_mut(),
            argument.as_ptr().cast_mut(),
            ptr::null_mut(),
        ];
        // The helper receives no inherited provider credentials or environment.
        let envp: [*mut libc::c_char; 1] = [ptr::null_mut()];
        let mut actions: libc::posix_spawn_file_actions_t = unsafe { std::mem::zeroed() };
        let init = unsafe { libc::posix_spawn_file_actions_init(&mut actions) };
        ensure!(init == 0, "socket helper setup failed: {init}");
        let mut attr: libc::posix_spawnattr_t = unsafe { std::mem::zeroed() };
        let attr_init = unsafe { libc::posix_spawnattr_init(&mut attr) };
        if attr_init != 0 {
            unsafe {
                libc::posix_spawn_file_actions_destroy(&mut actions);
            }
            anyhow::bail!("socket helper attributes failed: {attr_init}");
        }
        let mut pid = 0;
        let status = unsafe {
            let a = posix_spawn_file_actions_addfchdir_np(&mut actions, dir.as_raw_fd());
            let b = if a == 0 {
                libc::posix_spawn_file_actions_adddup2(&mut actions, child_fd.as_raw_fd(), 3)
            } else {
                a
            };
            let c = if b == 0 {
                libc::posix_spawnattr_setflags(&mut attr, libc::POSIX_SPAWN_CLOEXEC_DEFAULT as _)
            } else {
                b
            };
            let result = if c == 0 {
                libc::posix_spawn(
                    &mut pid,
                    executable.as_ptr(),
                    &actions,
                    &attr,
                    argv.as_ptr(),
                    envp.as_ptr(),
                )
            } else {
                c
            };
            libc::posix_spawn_file_actions_destroy(&mut actions);
            libc::posix_spawnattr_destroy(&mut attr);
            result
        };
        ensure!(status == 0, "socket helper spawn failed: {status}");
        drop(child);
        drop(child_fd);
        let received = receive_fd(&parent);
        if received.is_err() {
            // PID is our unreaped posix_spawn child and cannot have been reused.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, ptr::null_mut(), 0);
            }
            return Err(received.err().context("socket helper failed")?);
        }
        let mut child_status = 0;
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            let waited = unsafe { libc::waitpid(pid, &mut child_status, libc::WNOHANG) };
            if waited == pid {
                break;
            }
            if waited < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            if std::time::Instant::now() >= deadline {
                // PID remains our unreaped child throughout this loop.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                    libc::waitpid(pid, ptr::null_mut(), 0);
                }
                anyhow::bail!("socket helper did not exit");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        ensure!(
            libc::WIFEXITED(child_status) && libc::WEXITSTATUS(child_status) == 0,
            "socket helper exited unsuccessfully"
        );
        let listener: UnixListener = received?.into();
        Ok((listener, name))
    }
}

#[cfg(target_os = "macos")]
pub(crate) use macos::{bind, helper};
