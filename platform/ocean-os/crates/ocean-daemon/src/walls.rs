//! Recording walls: which wall stands around the commands of the factory, and the one
//! `log stream` that says what these walls saw. Only macOS can record, so elsewhere
//! nothing has a wall and the record says why.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ocean_agent::walls::WallRecord;
use ocean_agent::{Settings, Walls};
use ocean_runtime::tools::delete_guard;
use ocean_spawn::walls::{Mode, Network, Wall};
use ocean_spawn::{command, Group, Purpose};
use ocean_store::places;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::{interval_at, timeout, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

/// Where the terminal, too, finds AgentsWorld unless its `AGENTSWORLD_URL` says more.
const AGENTSWORLD: u16 = 4795;
/// The server of sccache, which compiles outside the wall what it is asked to.
const SCCACHE: u16 = 4226;

/// A stream that nobody reads any more, because the daemon was killed, ends by then.
const STREAM_LIMIT: &str = "1h";
const TRY_AGAIN: Duration = Duration::from_secs(300);
const SAVE_EVERY: Duration = Duration::from_secs(30);
/// How long the end of the daemon waits for the last save.
const LAST_SAVE: Duration = Duration::from_secs(2);

pub(crate) struct Recorder {
    wall: Wall,
    home: PathBuf,
    file: PathBuf,
}

/// A recorder at work.
pub(crate) struct Recording {
    stop: CancellationToken,
    work: JoinHandle<()>,
}

impl Recording {
    /// Save what was counted. Commands that go on are not recorded any more.
    pub(crate) async fn finish(self) {
        self.stop.cancel();
        if timeout(LAST_SAVE, self.work).await.is_err() {
            tracing::warn!("the last counts of the walls are missing");
        }
    }
}

impl Recorder {
    /// `None` when the owner did not ask for it. `ports` are the daemon's own.
    pub(crate) fn new(settings: &Settings, config: &Path, ports: Vec<u16>) -> Option<Self> {
        if settings.config.walls.factory == Walls::Off {
            return None;
        }
        let state = ocean_providers::default_state_dir();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let (Some(state), Some(home)) = (state, home) else {
            tracing::warn!("no home folder, so no wall records anything");
            return None;
        };
        let folder = places::walls(&state, config)
            .inspect_err(|error| tracing::warn!(%error, "no wall records anything"))
            .ok()?;
        let (guards, written) = delete_guard::needs(&state);
        let wall = Wall {
            mode: Mode::Record,
            home: home.clone(),
            // Each turn has its own.
            project: PathBuf::new(),
            writable: written.into(),
            // Not logins, but commands run what is in these private folders.
            logins: vec![guards, places::skills(config), places::agents(config)],
            private: crate::filesystem::own_folders(),
            network: Network::Open,
            closed_ports: [ports, vec![AGENTSWORLD, SCCACHE]].concat(),
            // Several Oceans can run on one computer, and all read the same log.
            tag: folder.file_name()?.to_string_lossy().into_owned(),
        };
        Some(Self {
            wall,
            // The log has no links.
            home: home.canonicalize().unwrap_or(home),
            file: folder.join("record.json"),
        })
    }

    pub(crate) fn wall(&self) -> Wall {
        self.wall.clone()
    }

    pub(crate) fn start(self) -> Recording {
        let stop = CancellationToken::new();
        let work = tokio::spawn(self.run(stop.clone()));
        Recording { stop, work }
    }

    async fn run(self, stop: CancellationToken) {
        let mut record = loop {
            match WallRecord::load(&self.file) {
                Ok(record) => break record,
                // It can hold a week of counts, so nothing takes its place.
                Err(error) => {
                    let file = self.file.display();
                    tracing::warn!(%error, %file, "no wall records anything until this can be read");
                }
            }
            if stopped(&stop).await {
                return;
            }
        };
        let wall = self.wall.clone();
        let can_record = tokio::task::spawn_blocking(move || wall.can_record()).await;
        if !can_record.unwrap_or(false) {
            record.problem = Some("this computer has no wall that only records".into());
            self.save(&record).await;
            return;
        }
        while !stop.is_cancelled() {
            let begin = Instant::now();
            if let Err(problem) = self.listen(log_stream(), &mut record, &stop).await {
                tracing::warn!(problem, "what walls see is not recorded");
                record.problem = Some(problem);
            }
            self.save(&record).await;
            // Not after its hour.
            if begin.elapsed() < TRY_AGAIN {
                stopped(&stop).await;
            }
        }
    }

    /// Count what `log` says until it ends or `stop`.
    async fn listen(
        &self,
        mut log: Command,
        record: &mut WallRecord,
        stop: &CancellationToken,
    ) -> Result<(), String> {
        let (mut child, mut group) = Group::start(&mut log).map_err(|error| error.to_string())?;
        let output = child.stdout.take().ok_or("no output")?;
        let mut lines = BufReader::new(output).lines();
        let (begin, before) = (Instant::now(), record.seconds);
        let works = |record: &mut WallRecord| record.works(before + begin.elapsed().as_secs());
        let mut save = interval_at(begin + SAVE_EVERY, SAVE_EVERY);
        save.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = stop.cancelled() => {
                    works(record);
                    return Ok(());
                }
                line = lines.next_line() => match line {
                    Ok(Some(line)) => {
                        if record.count(&line, &self.wall.tag, &self.home) {
                            works(record);
                        }
                    }
                    _ => break,
                },
                // Without the right to read the log it would have ended by now.
                _ = save.tick() => {
                    works(record);
                    self.save(record).await;
                }
            }
        }
        let status = child.wait().await.map_err(|error| error.to_string())?;
        group.disarm();
        if !status.success() {
            return Err(format!(
                "`log stream` ended with {status}; it needs the account of an administrator"
            ));
        }
        works(record);
        Ok(())
    }

    async fn save(&self, record: &WallRecord) {
        let (record, file) = (record.clone(), self.file.clone());
        let saved = tokio::task::spawn_blocking(move || record.save(&file)).await;
        if let Ok(Err(error)) = saved {
            tracing::warn!(%error, "the record of the walls was not saved");
        }
    }
}

/// Wait before the next attempt. Whether `stop` came first.
async fn stopped(stop: &CancellationToken) -> bool {
    timeout(TRY_AGAIN, stop.cancelled()).await.is_ok()
}

fn log_stream() -> Command {
    const PREDICATE: &str = "processID == 0 AND senderImagePath ENDSWITH \"/Sandbox\" \
                             AND eventMessage CONTAINS \"ocean-wall \"";
    let mut log: Command = command("/usr/bin/log", Purpose::Probe).into();
    log.args(["stream", "--timeout", STREAM_LIMIT, "--style", "ndjson"]);
    log.args(["--predicate", PREDICATE]);
    log.stdin(Stdio::null()).stderr(Stdio::null());
    log.stdout(Stdio::piped());
    log
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn recorder(folder: &Path) -> Recorder {
        Recorder {
            wall: Wall {
                mode: Mode::Record,
                home: folder.into(),
                project: PathBuf::new(),
                writable: Vec::new(),
                logins: Vec::new(),
                private: Vec::new(),
                network: Network::Open,
                closed_ports: Vec::new(),
                tag: "t".into(),
            },
            home: folder.into(),
            file: folder.join("record.json"),
        }
    }

    fn prints(script: &str) -> Command {
        let mut log: Command = command("sh", Purpose::Probe).into();
        log.args(["-c", script]).stdout(Stdio::piped());
        log
    }

    const DEED: &str = r#"printf '%s\n' '{"eventMessage":"Sandbox: sh(1) allow file-write-create /a/x\nocean-wall t"}'"#;

    #[tokio::test]
    async fn only_a_stream_that_worked_counts_as_recorded() {
        let folder = tempfile::tempdir().unwrap();
        let recorder = recorder(folder.path());
        let stop = CancellationToken::new();
        let mut record = WallRecord::default();
        let ended = recorder.listen(prints("exit 77"), &mut record, &stop);
        assert!(ended.await.unwrap_err().contains("administrator"));
        assert_eq!(record, WallRecord::default());

        record.problem = Some("no log".into());
        let ended = recorder.listen(prints(DEED), &mut record, &stop).await;
        assert_eq!((ended, record.deeds.len()), (Ok(()), 1));
        assert!(record.since.is_some() && record.until >= record.since);
        assert_eq!(record.problem, None);
    }

    /// The clock jumps to whatever is waited for.
    #[tokio::test(start_paused = true)]
    async fn quiet_time_is_saved_too_and_adds_up() {
        let folder = tempfile::tempdir().unwrap();
        let recorder = recorder(folder.path());
        let mut record = WallRecord {
            seconds: 1_000,
            ..WallRecord::default()
        };
        let stop = CancellationToken::new();
        let later = async {
            tokio::time::sleep(SAVE_EVERY * 2 + Duration::from_secs(5)).await;
            stop.cancel();
        };
        let quiet = recorder.listen(prints("exec sleep 600"), &mut record, &stop);
        let (ended, ()) = tokio::join!(quiet, later);
        assert_eq!(ended, Ok(()));
        let saved = WallRecord::load(&recorder.file).unwrap();
        assert!((1_060..1_065).contains(&saved.seconds), "{saved:?}");
        assert!(record.seconds >= 1_065, "{record:?}");
        assert!(saved.until.is_some() && saved.deeds.is_empty());
    }

    #[tokio::test]
    async fn a_record_that_cannot_be_read_stays() {
        let folder = tempfile::tempdir().unwrap();
        let recorder = recorder(folder.path());
        let file = recorder.file.clone();
        std::fs::write(&file, "of a later Ocean").unwrap();
        recorder.start().finish().await;
        assert_eq!(std::fs::read_to_string(file).unwrap(), "of a later Ocean");
    }
}
