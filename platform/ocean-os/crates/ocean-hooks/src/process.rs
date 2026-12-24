//! Runs the program of one hook to its end.

use std::{path::Path, process::Stdio, time::Duration};

use anyhow::Context;
use serde::Serialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    time,
};

use crate::{HookCommand, HookEvent};

/// How long output may still arrive after the program has ended. A program that
/// it left running can hold the pipe open for longer.
const LAST_OUTPUT: Duration = Duration::from_millis(200);
/// How much of the output is kept.
const MAX_OUTPUT: usize = 1024 * 1024;

/// What a program needs to work and to reach the user's desktop. Everything else
/// in the daemon's environment, such as keys, has to be named in `env`.
const BASIC_ENVIRONMENT: [&str; 24] = [
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TMPDIR",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    // Windows
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "COMSPEC",
    "PATHEXT",
    "USERPROFILE",
    "USERNAME",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
];

/// Start the program, give it `payload` as JSON on stdin and return what it
/// printed. It runs in a process group of its own, which is gone afterwards.
pub(crate) async fn run(
    hook: &HookCommand,
    event: HookEvent,
    cwd: &str,
    payload: &impl Serialize,
) -> anyhow::Result<String> {
    let payload = serde_json::to_vec(payload).context("serialize hook payload")?;
    // `Stop` hooks are older than these limits: they get the whole environment
    // and may leave a program running.
    let limited = event != HookEvent::Stop;

    let mut command = Command::new(hook.program()?);
    command
        .args(&hook.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // The turn may have removed its own folder.
    if Path::new(cwd).is_dir() {
        command.current_dir(cwd);
    }
    if limited {
        let names = BASIC_ENVIRONMENT
            .into_iter()
            .chain(hook.env.iter().map(String::as_str));
        command
            .env_clear()
            .envs(names.filter_map(|name| Some((name, std::env::var_os(name)?))));
    }
    #[cfg(unix)]
    command.process_group(0);

    let mut child = command
        .spawn()
        .with_context(|| format!("spawn hook `{}`", hook.command))?;
    let mut group = Group(child.id());
    let limit = Duration::from_secs(hook.timeout_secs.max(1));

    let mut child_stdin = child.stdin.take().expect("hook stdin is piped");
    let child_stdout = child.stdout.take().expect("hook stdout is piped");
    let child_stderr = child.stderr.take().expect("hook stderr is piped");
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let ended = {
        let write = async move {
            // A program that does not read its stdin has not failed.
            let _ = child_stdin.write_all(&payload).await;
        };
        let pipes = async {
            tokio::join!(
                write,
                collect(child_stdout, &mut stdout),
                collect(child_stderr, &mut stderr),
            );
        };
        tokio::pin!(pipes);
        let ended = time::timeout(limit, async {
            tokio::select! {
                status = child.wait() => (status, false),
                () = &mut pipes => (child.wait().await, true),
            }
        })
        .await;
        if let Ok((_, false)) = ended {
            let _ = time::timeout(LAST_OUTPUT, pipes).await;
        }
        ended
    };
    let Ok((status, _)) = ended else {
        drop(group);
        child.kill().await.context("stop timed-out hook")?;
        anyhow::bail!("timed out after {}s", limit.as_secs());
    };
    if !limited {
        group.0 = None;
    }

    let status = status.context("wait for hook")?;
    if !status.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        let stderr = stderr.trim();
        let separator = if stderr.is_empty() { "" } else { ": " };
        anyhow::bail!("exited with status {status}{separator}{stderr}");
    }
    Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
}

/// Read to the end and keep the first [`MAX_OUTPUT`] bytes.
async fn collect(mut pipe: impl AsyncRead + Unpin, output: &mut Vec<u8>) {
    let mut chunk = [0; 4096];
    while let Ok(count @ 1..) = pipe.read(&mut chunk).await {
        let room = MAX_OUTPUT - output.len();
        output.extend_from_slice(&chunk[..count.min(room)]);
    }
}

/// Ends the process group of a hook, whose number is that of the hook.
struct Group(Option<u32>);

impl Drop for Group {
    fn drop(&mut self) {
        #[cfg(not(unix))]
        let _ = self.0; // `kill_on_drop` ends the program alone.
        #[cfg(unix)]
        if let Some(group) = self.0.and_then(|id| i32::try_from(id).ok()) {
            // macOS misses a process that starts at the same moment, so this goes on
            // there until the group is gone, for 0.1 seconds at most. It does not
            // count what has ended already. Linux does, but misses nothing.
            let pauses: &[u64] = if cfg!(target_os = "macos") {
                &[0, 1, 2, 4, 8, 16, 32, 64]
            } else {
                &[0]
            };
            for &pause in pauses {
                std::thread::sleep(Duration::from_millis(pause));
                // SAFETY: kill only takes numbers. The group is the one that
                // `process_group(0)` made for our child.
                if unsafe { libc::kill(-group, libc::SIGKILL) } != 0 {
                    break;
                }
            }
        }
    }
}
