//! A disk that is slow or does not answer at all, for tests.

use std::{
    sync::Mutex,
    thread::sleep,
    time::{Duration, Instant},
};

use super::{lock, PATIENCE};

/// A test that is wrong ends all the same.
const TOO_LONG: Duration = Duration::from_secs(60);

/// While this lives, a look at a folder whose path has this part takes so long.
#[derive(Debug)]
pub struct DeadDisk(&'static str);

#[derive(Debug, Default)]
struct Asked {
    part: &'static str,
    answers_after: Duration,
    /// It answers at once from then on.
    awake_at: Option<Instant>,
    looks: usize,
    now: usize,
    most: usize,
}

static ASKED: Mutex<Vec<Asked>> = Mutex::new(Vec::new());

impl DeadDisk {
    /// It does not answer until this is dropped.
    pub fn with(part: &'static str) -> Self {
        Self::slow(part, TOO_LONG)
    }

    pub fn slow(part: &'static str, answers_after: Duration) -> Self {
        lock(&ASKED).push(Asked {
            part,
            answers_after,
            ..Asked::default()
        });
        Self(part)
    }

    /// It needs so long to wake up from now on.
    pub fn waking(part: &'static str, needs: Duration) -> Self {
        let disk = Self::slow(part, needs);
        let mut asked = lock(&ASKED);
        let own = asked.iter_mut().find(|asked| asked.part == part);
        own.expect("it is new").awake_at = Some(Instant::now() + needs);
        drop(asked);
        disk
    }

    /// How often somebody has looked there, and how many at the same time at most.
    pub fn looks(&self) -> (usize, usize) {
        let asked = lock(&ASKED);
        let own = asked.iter().find(|asked| asked.part == self.0);
        own.map_or((0, 0), |own| (own.looks, own.most))
    }
}

impl Drop for DeadDisk {
    fn drop(&mut self) {
        lock(&ASKED).retain(|asked| asked.part != self.0);
    }
}

/// Tokio's clock runs ahead in a test that has paused it, unless a blocking task runs. A
/// disk that answers at once must not seem to have taken long.
pub(super) fn stop_the_clock(is_open: impl Fn() -> bool + Send + 'static) {
    let begun = Instant::now();
    tokio::task::spawn_blocking(move || {
        while is_open() && begun.elapsed() < PATIENCE {
            sleep(Duration::from_millis(1));
        }
    });
}

/// Call this before the disk is asked about a folder.
pub fn wait_for(folder: &str) {
    let asked = |change: &dyn Fn(&mut Asked)| {
        let mut asked = lock(&ASKED);
        let there = asked.iter_mut().find(|asked| folder.contains(asked.part));
        there.map(|there| {
            change(there);
            let now = Instant::now();
            let left = |at: Instant| at.saturating_duration_since(now);
            there.awake_at.map_or(there.answers_after, left)
        })
    };
    let begun = Instant::now();
    let begin = asked(&|asked| {
        asked.looks += 1;
        asked.now += 1;
        asked.most = asked.most.max(asked.now);
    });
    let Some(answers_after) = begin else { return };
    while begun.elapsed() < answers_after && asked(&|_| {}).is_some() {
        sleep(Duration::from_millis(5));
    }
    asked(&|asked| asked.now -= 1);
}
