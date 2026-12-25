//! Recording walls: which wall stands around the commands of the factory, and the one
//! `log stream` that says what these walls saw. Only macOS can record, so elsewhere
//! nothing has a wall and the record says why.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use chrono::Utc;
use ocean_agent::walls::WallRecord;
use ocean_agent::{Settings, Walls};
use ocean_runtime::tools::delete_guard;
use ocean_spawn::walls::{Mode, Network, Wall};
use ocean_spawn::{command, Group, Purpose};
use ocean_store::places;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::time::{interval, sleep, Instant};
use tokio_util::sync::CancellationToken;

/// Where the terminal, too, finds AgentsWorld unless its `AGENTSWORLD_URL` says more.
const AGENTSWORLD: u16 = 4795;
/// The server of sccache, which compiles outside the wall what it is asked to.
const SCCACHE: u16 = 4226;

/// A stream that nobody reads any more, because the daemon was killed, ends by then.
const STREAM_LIMIT: &str = "1h";
const TRY_AGAIN: Duration = Duration::from_secs(300);
const SAVE_EVERY: Duration = Duration::from_secs(30);

pub(crate) struct Recorder {
    wall: Wall,
    home: PathBuf,
    file: PathBuf,
}

impl Recorder {
    /// `None` when the owner did not ask for it. `port` is the daemon's own.
    pub(crate) fn new(settings: &Settings, config: &Path, port: u16) -> Option<Self> {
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
            closed_ports: vec![port, AGENTSWORLD, SCCACHE],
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

    /// Count until `shutdown`.
    pub(crate) async fn run(self, shutdown: CancellationToken) {
        let mut record = WallRecord::load(&self.file).unwrap_or_else(|error| {
            tracing::warn!(%error, "the record of the walls cannot be read and starts again");
            WallRecord::default()
        });
        record.since.get_or_insert_with(Utc::now);
        let wall = self.wall.clone();
        let can_record = tokio::task::spawn_blocking(move || wall.can_record()).await;
        if !can_record.unwrap_or(false) {
            record.problem = Some("this computer has no wall that only records".into());
            self.save(&record).await;
            return;
        }
        while !shutdown.is_cancelled() {
            record.problem = None;
            self.save(&record).await;
            let begin = Instant::now();
            let ended = tokio::select! {
                () = shutdown.cancelled() => Ok(()),
                ended = self.listen(&mut record) => ended,
            };
            if let Err(problem) = ended {
                tracing::warn!(problem, "what walls see is not recorded");
                record.problem = Some(problem);
            }
            self.save(&record).await;
            // Not after its hour.
            if begin.elapsed() < TRY_AGAIN {
                tokio::select! {
                    () = shutdown.cancelled() => {}
                    () = sleep(TRY_AGAIN) => {}
                }
            }
        }
    }

    /// Count what one `log stream` says until it ends.
    async fn listen(&self, record: &mut WallRecord) -> Result<(), String> {
        const PREDICATE: &str = "processID == 0 AND senderImagePath ENDSWITH \"/Sandbox\" \
                                 AND eventMessage CONTAINS \"ocean-wall \"";
        let mut log: tokio::process::Command = command("/usr/bin/log", Purpose::Probe).into();
        log.args(["stream", "--timeout", STREAM_LIMIT, "--style", "ndjson"]);
        log.args(["--predicate", PREDICATE]);
        log.stdin(Stdio::null()).stderr(Stdio::null());
        log.stdout(Stdio::piped());
        let (mut child, mut group) = Group::start(&mut log).map_err(|error| error.to_string())?;
        let output = child.stdout.take().ok_or("no output")?;
        let mut lines = BufReader::new(output).lines();
        let mut save = interval(SAVE_EVERY);
        let mut changed = false;
        loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(line)) => {
                        changed |= record.count(&line, &self.wall.tag, &self.home);
                    }
                    _ => break,
                },
                _ = save.tick(), if changed => {
                    self.save(record).await;
                    changed = false;
                }
            }
        }
        let status = child.wait().await.map_err(|error| error.to_string())?;
        group.disarm();
        match status.success() {
            true => Ok(()),
            false => Err(format!(
                "`log stream` ended with {status}; it needs the account of an administrator"
            )),
        }
    }

    async fn save(&self, record: &WallRecord) {
        let (record, file) = (record.clone(), self.file.clone());
        let saved = tokio::task::spawn_blocking(move || record.save(&file)).await;
        if let Ok(Err(error)) = saved {
            tracing::warn!(%error, "the record of the walls was not saved");
        }
    }
}
