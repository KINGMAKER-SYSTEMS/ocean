//! A turn waits until the disk with its folder answers.

use std::{
    path::Path,
    pin::pin,
    time::{Duration, Instant},
};

use ocean_runtime::{
    agent_loop::announce_waiting,
    types::{AgentEvent, WaitPhase},
    AgentError,
};
use ocean_spawn::folder::{look_at, PATIENCE};
use tokio::time::sleep;

use crate::{turn_hooks::notice_silent_disk, PromptControl};

/// A turn that was stopped goes on for so long. If its disk answers, it ends like any
/// other, with its message in the chat.
const LAST_LOOK: Duration = Duration::from_secs(1);

/// Wait until the disk with the folder of a turn answers, whether the folder is there or
/// not. The turn and its hooks read there on async threads, and one that waits for a dead
/// disk is lost to the daemon. A disk that only has to wake up is not worth a word; about
/// one that does not answer, clients and hooks hear why nothing happens.
pub(crate) async fn wait_for_folder(
    folder: &str,
    control: &PromptControl,
) -> Result<(), AgentError> {
    let cancel = control.cancel.clone().unwrap_or_default();
    let mut stopped = pin!(async {
        cancel.cancelled().await;
        sleep(LAST_LOOK).await;
    });
    let begun = Instant::now();
    let mut answer = pin!(look_at(Path::new(folder)));
    tokio::select! {
        biased;
        _ = &mut answer => return Ok(()),
        () = &mut stopped => return Err(AgentError::Cancelled),
        () = sleep(PATIENCE) => {}
    }
    tracing::warn!(folder, "a turn waits for a disk that does not answer");
    let sink = &control.event_sink;
    tokio::select! {
        biased;
        _ = answer => {}
        () = stopped => return Err(AgentError::Cancelled),
        never = announce_waiting(sink, &None, WaitPhase::Folder, begun, || None) => match never {},
        never = notice_silent_disk(control.notices.as_ref()) => match never {},
    }
    if let Some(sink) = sink {
        let _ = sink.send(AgentEvent::ProviderWaiting {
            session_id: None,
            phase: WaitPhase::Over,
            elapsed_s: begun.elapsed().as_secs(),
            ahead: None,
        });
    }
    Ok(())
}
