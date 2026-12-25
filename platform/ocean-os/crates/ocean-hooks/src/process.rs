//! Runs the program of one hook to its end.

use std::{
    io,
    path::Path,
    process::{ExitStatus, Stdio},
    thread,
    time::Duration,
};

use ocean_spawn::{
    command,
    folder::{look_in_time, PATIENCE},
    stay_if_the_process_ends, Group, Purpose,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    runtime::Handle,
    sync::oneshot,
    time,
};

use crate::{Failure, HookCommand, HookEvent};

/// How long output may still arrive after the program has ended. A program that
/// it left running can hold the pipe open for longer.
const LAST_OUTPUT: Duration = Duration::from_millis(200);
/// How long a killed program may take to end. One that waits for a disk that does not
/// answer only ends when that does.
const LAST_BREATH: Duration = Duration::from_secs(1);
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

/// How the program of a hook ended, and what it printed.
#[derive(Debug)]
pub struct Finished {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

/// Start the program and give it `payload` on stdin. It runs in a session of its
/// own, which is gone afterwards.
pub(crate) async fn run(
    hook: &HookCommand,
    event: HookEvent,
    cwd: &str,
    payload: &[u8],
) -> Result<Finished, Failure> {
    let finished = run_to_the_end(hook, event, cwd, payload).await;
    // A daemon that is ending kills its hooks. That is no answer, and nothing may
    // happen because of it.
    stay_if_the_process_ends().await;
    finished
}

async fn run_to_the_end(
    hook: &HookCommand,
    event: HookEvent,
    cwd: &str,
    payload: &[u8],
) -> Result<Finished, Failure> {
    // `Stop` hooks are older than these limits: they get the whole environment
    // and may leave a program running.
    let limited = event != HookEvent::Stop;

    let not_started = |error: &dyn std::fmt::Display| Failure::new("it did not start", error);
    let program = hook.program().map_err(|error| not_started(&error))?;
    let mut command: Command = command(program, Purpose::Hook).into();
    command
        .args(&hook.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The turn may have removed its own folder, or the disk with it does not answer.
    if let Ok(Some(_)) = look_in_time(Path::new(cwd)).await {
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
    command.env("CLAUDE_PROJECT_DIR", cwd);

    let limit = Duration::from_secs(hook.timeout_secs.max(1));
    let started = time::timeout(limit.max(PATIENCE), start(command)).await;
    let started = started.unwrap_or_else(|late| Err(late.into()));
    let (mut child, mut group) = started.map_err(|error| not_started(&error))?;

    let mut child_stdin = child.stdin.take().expect("hook stdin is piped");
    let child_stdout = child.stdout.take().expect("hook stdout is piped");
    let child_stderr = child.stderr.take().expect("hook stderr is piped");
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let in_time = {
        let write = async move {
            // A program that does not read its stdin has not failed.
            let _ = child_stdin.write_all(payload).await;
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
                () = has_ended(&mut child, &group) => false,
                () = &mut pipes => {
                    has_ended(&mut child, &group).await;
                    true
                }
            }
        })
        .await;
        if let Ok(false) = ended {
            let _ = time::timeout(LAST_OUTPUT, pipes).await;
        }
        ended.is_ok()
    };
    if limited || !in_time {
        group.kill();
    }
    if !in_time {
        // Without Unix sessions the group has killed nothing.
        let _ = child.start_kill();
        let _ = time::timeout(LAST_BREATH, child.wait()).await;
        group.disarm();
        let secs = limit.as_secs();
        return Err(Failure::new(format!("it timed out after {secs}s"), ""));
    }
    let status = child.wait().await;
    let status = status.map_err(|error| Failure::new("nobody saw how it ended", error))?;
    group.disarm();
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    Ok(Finished {
        status,
        stdout: text(stdout),
        stderr: text(stderr),
    })
}

/// Start the program on a thread of its own, which can be lost: its file, or its folder in
/// spite of what was just heard of it, can be on a disk that does not answer. A program that
/// starts when nobody waits for it any more is killed at once.
async fn start(mut command: Command) -> io::Result<(Child, Group)> {
    let (tell, told) = oneshot::channel();
    let runtime = Handle::current();
    let thread = thread::Builder::new().name("ocean-hook".into());
    thread.spawn(move || {
        let _runtime = runtime.enter();
        let _ = tell.send(Group::start(&mut command));
    })?;
    told.await.map_err(io::Error::other)?
}

/// Returns once the program has ended. On Unix it is not reaped by that, because
/// its id says which processes it left running.
async fn has_ended(child: &mut Child, group: &Group) {
    if cfg!(unix) {
        let mut pause = Duration::from_millis(1);
        while !group.leader_has_ended() {
            time::sleep(pause).await;
            pause = (pause * 2).min(Duration::from_millis(20));
        }
    } else {
        let _ = child.wait().await;
    }
}

/// Read to the end and keep the first [`MAX_OUTPUT`] bytes.
async fn collect(mut pipe: impl AsyncRead + Unpin, output: &mut Vec<u8>) {
    let mut chunk = [0; 4096];
    while let Ok(count @ 1..) = pipe.read(&mut chunk).await {
        let room = MAX_OUTPUT - output.len();
        output.extend_from_slice(&chunk[..count.min(room)]);
    }
}
