//! What a tool call reports while it runs: the files that it writes, and what it
//! prints. Pieces of that are put together here, before the channel of the turn,
//! because that channel has no limit.

use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ocean_agent_sdk::live_output::newest;
use tokio::sync::Notify;
use tokio::time::{sleep_until, Instant};

use crate::round_listener::RoundListener;

/// A piece is at most this long, and no more than that waits to be sent.
const PIECE_BYTES: usize = 8 * 1024;
/// Room in a piece for the note on skipped text.
const NOTE_BYTES: usize = 64;

/// How long output waits, so that what is printed together is sent together.
const PIECE_AFTER: Duration = Duration::from_millis(50);
/// The shortest time between two pieces of a call.
const PIECE_EVERY: Duration = Duration::from_millis(250);

/// Where a running tool reports. Nobody listens to a default one.
///
/// A handle is for one stream of output, because a character can arrive in two
/// parts. Clone it for another stream of the same call.
#[derive(Default)]
pub struct ToolProgress {
    shared: Arc<Shared>,
    /// The start of a character whose end is still to come.
    cut: Vec<u8>,
}

#[derive(Default)]
struct Shared {
    listeners: Vec<Arc<dyn RoundListener>>,
    waiting: Mutex<Waiting>,
    arrived: Notify,
}

/// Text that has not been sent.
#[derive(Default)]
struct Waiting {
    text: String,
    /// How many bytes before `text` were left out.
    skipped: usize,
    /// Whether the call printed something that is no text, which ends its live
    /// output.
    binary: bool,
}

impl Clone for ToolProgress {
    fn clone(&self) -> Self {
        Self {
            shared: self.shared.clone(),
            cut: Vec::new(),
        }
    }
}

impl ToolProgress {
    pub fn heard_by(listeners: Vec<Arc<dyn RoundListener>>) -> Self {
        let shared = Shared {
            listeners,
            ..Shared::default()
        };
        Self {
            shared: Arc::new(shared),
            cut: Vec::new(),
        }
    }

    pub(crate) fn reporter(&self) -> Reporter {
        Reporter(self.shared.clone())
    }

    /// Report a file as soon as it is written. The listeners have heard of it when
    /// this returns, whether the call then succeeds, fails or is stopped. A file that is
    /// as before is not reported. A file that gets another name is reported with both.
    pub fn wrote(&self, path: &Path) {
        for listener in &self.shared.listeners {
            listener.wrote(path);
        }
    }

    /// Report what the tool has just printed. This never waits.
    pub fn output(&mut self, bytes: &[u8]) {
        let mut waiting = self.shared.waiting();
        if waiting.binary {
            return;
        }
        let nul = bytes.iter().position(|byte| *byte == 0);
        self.cut
            .extend_from_slice(&bytes[..nul.unwrap_or(bytes.len())]);
        let whole = whole_characters(&self.cut);
        waiting.add(&String::from_utf8_lossy(&self.cut[..whole]));
        self.cut.drain(..whole);
        if nul.is_some() {
            waiting.binary = true;
            waiting.add("\n[binary output]\n");
        }
        drop(waiting);
        self.shared.arrived.notify_one();
    }
}

impl Shared {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Waiting {
    fn add(&mut self, text: &str) {
        self.text.push_str(text);
        let old = self.text.len() - newest(&self.text, PIECE_BYTES - NOTE_BYTES).len();
        self.text.drain(..old);
        self.skipped += old;
    }

    fn take(&mut self) -> String {
        let text = std::mem::take(&mut self.text);
        match std::mem::take(&mut self.skipped) {
            0 => text,
            skipped => format!("[… {skipped} bytes skipped …]\n{text}"),
        }
    }
}

/// The length of `bytes` without a last character that is not complete.
fn whole_characters(bytes: &[u8]) -> usize {
    let end = bytes.utf8_chunks().last().map_or(&[][..], |c| c.invalid());
    match std::str::from_utf8(end) {
        Err(error) if error.error_len().is_none() => bytes.len() - end.len(),
        _ => bytes.len(),
    }
}

/// Sends what the handles of one call report.
pub(crate) struct Reporter(Arc<Shared>);

impl Reporter {
    /// Give `send` each piece, and where it starts in the text sent before it. Runs
    /// until it is dropped, and what waits then is in the result of the call.
    pub(crate) async fn run(self, mut send: impl FnMut(u64, String)) -> Infallible {
        let mut offset = 0;
        let mut next = Instant::now();
        loop {
            self.0.arrived.notified().await;
            sleep_until((Instant::now() + PIECE_AFTER).max(next)).await;
            let piece = self.0.waiting().take();
            if piece.is_empty() {
                continue;
            }
            next = Instant::now() + PIECE_EVERY;
            let start = offset;
            offset += piece.len() as u64;
            send(start, piece);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::sleep;

    /// Every piece that `tool` leads to, with the time since the start in
    /// milliseconds. The clock is a test clock, so the times are exact.
    async fn pieces<F: std::future::Future>(
        tool: impl FnOnce(ToolProgress) -> F,
    ) -> Vec<(u128, u64, String)> {
        let start = Instant::now();
        let progress = ToolProgress::default();
        let reporter = progress.reporter();
        let mut pieces = Vec::new();
        let report = reporter.run(|offset, piece| {
            pieces.push((start.elapsed().as_millis(), offset, piece));
        });
        let call = async {
            tool(progress).await;
            sleep(Duration::from_secs(1)).await;
        };
        tokio::select! {
            () = call => {}
            never = report => match never {},
        }
        pieces
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_line_comes_at_once_and_later_ones_together() {
        let pieces = pieces(|mut progress| async move {
            for line in ["a\n", "b\n", "c\n", "d\n"] {
                progress.output(line.as_bytes());
                sleep(Duration::from_millis(60)).await;
            }
            sleep(Duration::from_secs(5)).await;
            progress.output(b"e\n");
        })
        .await;
        let pieces: Vec<_> = pieces
            .iter()
            .map(|(at, from, text)| (*at, *from, text.as_str()))
            .collect();
        assert_eq!(
            pieces,
            [(50, 0, "a\n"), (300, 2, "b\nc\nd\n"), (5290, 8, "e\n")]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn endless_output_gives_few_small_pieces() {
        let pieces = pieces(|mut progress| async move {
            for _ in 0..1000 {
                progress.output(&b"y\n".repeat(4096));
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await;
        assert!((4..=5).contains(&pieces.len()), "{}", pieces.len());
        let mut end = 0;
        let mut lines = 0;
        for (_, offset, piece) in &pieces {
            assert_eq!(*offset, end);
            end += piece.len() as u64;
            assert!(piece.len() <= PIECE_BYTES, "{}", piece.len());
            let (note, text) = piece.split_once('\n').unwrap();
            let skipped = note.strip_prefix("[… ").unwrap();
            let skipped = skipped.strip_suffix(" bytes skipped …]").unwrap();
            lines += skipped.parse::<usize>().unwrap() + text.len();
            assert!(text.lines().all(|line| line == "y"));
        }
        assert_eq!(lines, 1000 * 8192, "every byte is shown or counted");
    }

    #[tokio::test(start_paused = true)]
    async fn a_character_in_two_parts_stays_whole() {
        let pieces = pieces(|progress| async move {
            let (mut stdout, mut stderr) = (progress.clone(), progress);
            stdout.output(b"caf\xc3");
            stderr.output(b"[\xe2\x82");
            sleep(Duration::from_millis(400)).await;
            stdout.output(b"\xa9 ");
            stderr.output(b"\xac] \xff!");
        })
        .await;
        let text: Vec<_> = pieces.into_iter().map(|(_, _, text)| text).collect();
        assert_eq!(text, ["caf[", "é €] \u{fffd}!"]);
    }

    #[tokio::test(start_paused = true)]
    async fn binary_output_ends_the_pieces() {
        let pieces = pieces(|mut progress| async move {
            progress.output(b"PK\x03\0\x04");
            progress.clone().output(b"more");
            sleep(Duration::from_secs(1)).await;
            progress.output(b"and more");
        })
        .await;
        assert_eq!(pieces, [(50, 0, "PK\x03\n[binary output]\n".to_owned())]);
    }
}
