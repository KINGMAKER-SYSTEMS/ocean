//! The program that runs one job: the daemon's own program in another role. It
//! starts the command, writes what that prints, and ends it when it is asked to or
//! when the time is up. It does nothing else, so that it can go on when the daemon
//! ends, and it needs nothing from the daemon after its start.

use std::ffi::OsString;
use std::fs::File;
use std::future::Future;
use std::io::{self, Read};
use std::os::fd::AsFd;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use ocean_spawn::{command, Group, Purpose};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Child;
use tokio::signal::unix::{signal, Signal, SignalKind};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout, Instant};

use super::folder::{End, Folder, How, ShellExit, Stream, Writer, STAGES};
use super::LONGEST;
use crate::tools::bash::{hidden_failure, BACKGROUND_AFTER, KILL_LIMIT};

/// The first argument of a runner. Its folder, the time limit in milliseconds, the
/// program and its arguments follow.
pub const ROLE: &str = "--run-job";

/// How long to wait before looking again whether the shell has left something,
/// at first and at most.
const FIRST_LOOK: Duration = Duration::from_millis(10);
const LAST_LOOK: Duration = Duration::from_secs(1);

/// Run a job and end the process, if that is what this program was started for.
/// Call it before anything else, above all before there are other threads.
pub fn run_if_job(arguments: impl IntoIterator<Item = OsString>) {
    let mut arguments = arguments.into_iter();
    if arguments.next().as_deref() != Some(ROLE.as_ref()) {
        return;
    }
    let mut next = || arguments.next();
    let (folder, limit, program) = (next(), next(), next());
    let limit = limit.and_then(|limit| limit.to_str()?.parse().ok());
    let (Some(folder), Some(limit), Some(program)) = (folder, limit, program) else {
        std::process::exit(64);
    };
    let folder = Folder::at(folder.into());
    let mut command: tokio::process::Command = command(program, Purpose::Shell).into();
    command.args(arguments);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let ended = match runtime {
        Ok(runtime) => runtime.block_on(run(&folder, command, Duration::from_millis(limit))),
        Err(error) => Err(error),
    };
    std::process::exit(ended.is_err().into());
}

async fn run(
    folder: &Folder,
    mut command: tokio::process::Command,
    limit: Duration,
) -> io::Result<()> {
    let mut end = End {
        how: How::Ended,
        shell: None,
        printed: [0; 2],
        ended_ms: 0,
    };
    // The command gets neither the lock nor the pipe of this process.
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    // From before the start, or an early end would be missed.
    let children = signal(SignalKind::child())?;
    match Group::start(&mut command) {
        Ok((child, group)) => {
            // Without it a refusal of the delete guard may not be found later.
            let _ = child.id().map(|group| folder.say_group(group));
            watch(folder, child, group, children, limit, &mut end).await;
        }
        Err(error) => end.how = How::NotStarted(error.to_string()),
    }
    end.ended_ms = chrono::Utc::now().timestamp_millis();
    folder.say_exit(&end)
}

/// Wait until nothing of the command is left, and write into `end` how that came.
///
/// This never reaps the shell: its id is that of the session, which has to stay the
/// command's for as long as anything can be killed by it.
async fn watch(
    folder: &Folder,
    mut child: Child,
    mut group: Group,
    mut children: Signal,
    limit: Duration,
    end: &mut End,
) {
    let limit = sleep(limit);
    tokio::pin!(limit);
    let mut stop = stop_wanted();
    let writers = Stream::ALL.map(|stream| Arc::new(Mutex::new(Writer::new(folder, stream))));
    // Tasks of their own, because a stream without a pause would hold back the rest.
    let outputs = [
        tokio::spawn(save(child.stdout.take(), writers[0].clone())),
        tokio::spawn(save(child.stderr.take(), writers[1].clone())),
    ];
    let closed = || outputs.iter().all(JoinHandle::is_finished);
    let all_printed = async {
        while !closed() {
            sleep(Duration::from_millis(5)).await;
        }
    };
    let mut pause = FIRST_LOOK;
    let mut tell_at = None;
    while end.shell.is_none() || !closed() || !group.is_empty() {
        tokio::select! {
            biased;
            () = &mut stop => {
                end.how = How::Stopped;
                break;
            }
            () = &mut limit => {
                end.how = How::TimedOut;
                break;
            }
            _ = children.recv(), if end.shell.is_none() => {
                let Some(code) = group.leader_exit() else { continue };
                let note = hidden_failure(&folder.path().join(STAGES)).unwrap_or_default();
                end.shell = Some(ShellExit { code, note });
                tell_at = Some(Instant::now() + BACKGROUND_AFTER);
                // The limit was for the command. What it leaves behind, such as a
                // server, has as long as any other job.
                limit.as_mut().reset(Instant::now() + LONGEST);
            }
            () = sleep(pause), if end.shell.is_some() => {
                pause = (pause * 2).min(LAST_LOOK);
                if let Some(exit) = &end.shell {
                    if tell_at.take_if(|at| *at <= Instant::now()).is_some() {
                        let _ = folder.say_shell(exit);
                    }
                }
            }
        }
    }
    match end.how {
        How::TimedOut if end.shell.is_none() => group.stop(all_printed).await,
        How::TimedOut | How::Stopped => {
            group.kill();
            // A process that has left the session can keep the output open.
            let _ = timeout(KILL_LIMIT, all_printed).await;
        }
        How::Ended | How::NotStarted(_) => {}
    }
    // What is in another session goes on, and this process ends now.
    group.disarm();
    end.printed = writers.map(|writer| lock(&writer).printed);
}

/// Returns once there is a byte in the pipe, which is this process's error output.
fn stop_wanted() -> impl Future<Output = ()> + Unpin {
    let (tell, wanted) = oneshot::channel();
    std::thread::spawn(move || {
        let pipe = io::stderr().as_fd().try_clone_to_owned();
        let read = pipe.and_then(|pipe| File::from(pipe).read_exact(&mut [0]));
        if read.is_ok() {
            let _ = tell.send(());
        } else {
            // Nobody can stop the job any more, but that is no wish to stop it.
            std::mem::forget(tell);
        }
    });
    wanted.map(drop)
}

async fn save(stream: Option<impl AsyncRead + Unpin>, writer: Arc<Mutex<Writer>>) {
    let Some(mut stream) = stream else { return };
    let mut buffer = vec![0; 64 * 1024];
    while let Ok(read @ 1..) = stream.read(&mut buffer).await {
        lock(&writer).write(&buffer[..read]);
    }
}

fn lock(writer: &Mutex<Writer>) -> MutexGuard<'_, Writer> {
    writer.lock().unwrap_or_else(PoisonError::into_inner)
}
