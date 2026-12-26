//! The language servers that run at this moment. All chats share them: ten chats in one
//! project have one rust-analyzer.
//!
//! A server can take gigabytes, so only [`AT_ONCE`] run, and one that nobody asks for a
//! while is closed. One that ended by itself is started again, but not for ever.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use crate::client::LspClient;
use crate::servers::{detect_among, ServerDef, SERVERS};

/// How many servers run at once, for all projects together.
pub(crate) const AT_ONCE: usize = 2;
/// How long a server may have nothing to do.
const IDLE: Duration = Duration::from_secs(10 * 60);
/// How often a server that ended by itself, or did not start, gets another try within
/// [`LATELY`].
const MORE_TRIES: usize = 3;
const LATELY: Duration = Duration::from_secs(10 * 60);

/// The name of a server and the root of its project.
pub(crate) type Key = (&'static str, PathBuf);

pub(crate) fn key(def: &ServerDef, root: &Path) -> Key {
    (def.name, root.to_path_buf())
}

pub struct Servers {
    defs: &'static [ServerDef],
    idle: Duration,
    state: Mutex<State>,
    /// Held while a server starts, so that no server starts twice and the count of
    /// those that run stays right.
    starting: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct State {
    running: HashMap<Key, (&'static ServerDef, Arc<LspClient>)>,
    /// When a server ended by itself or did not start.
    failed: Vec<(Key, Instant)>,
}

impl Servers {
    /// Servers of `defs`, each closed after `idle` without work.
    pub fn new(defs: &'static [ServerDef], idle: Duration) -> Arc<Self> {
        Arc::new(Self {
            defs,
            idle,
            state: Mutex::default(),
            starting: tokio::sync::Mutex::default(),
        })
    }

    /// Those of this process.
    pub fn shared() -> Arc<Self> {
        static SHARED: OnceLock<Arc<Servers>> = OnceLock::new();
        SHARED.get_or_init(|| Self::new(SERVERS, IDLE)).clone()
    }

    pub(crate) fn detect(&self, cwd: &Path) -> Vec<(&'static ServerDef, PathBuf)> {
        detect_among(self.defs, cwd)
    }

    /// What is true now: a server that ended by itself does not count as running.
    fn state(&self) -> MutexGuard<'_, State> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let State { running, failed } = &mut *state;
        running.retain(|key, (_, client)| {
            let stopped = client.stopped_at();
            failed.extend(stopped.map(|at| (key.clone(), at)));
            stopped.is_none()
        });
        failed.retain(|(_, at)| at.elapsed() < LATELY);
        state
    }

    /// The server if it runs. It is not closed for having nothing to do while somebody
    /// holds it.
    pub fn find(&self, def: &ServerDef, root: &Path) -> Option<Arc<LspClient>> {
        let state = self.state();
        let (_, client) = state.running.get(&key(def, root))?;
        Some(client.clone())
    }

    /// The running server for a file that a tool has written, with the server's own name
    /// for the file: a tool names it with all links followed.
    pub(crate) fn for_file(&self, file: &Path) -> Option<(Arc<LspClient>, PathBuf)> {
        let extension = file.extension()?.to_str()?;
        let state = self.state();
        let inside = state.running.values().filter_map(|(def, client)| {
            let rest = file.strip_prefix(&client.real_root).ok()?;
            let owns = def.extensions.contains(&extension);
            owns.then(|| (client, client.root.join(rest)))
        });
        let (client, name) = inside.max_by_key(|(client, _)| client.real_root.as_os_str().len())?;
        Some((client.clone(), name))
    }

    /// Why the server gets no other try now.
    pub(crate) fn refusal(&self, def: &ServerDef, root: &Path) -> Option<String> {
        let times = self.failures(def, root);
        (times > MORE_TRIES).then(|| {
            format!(
                "{} ended by itself or did not start {times} times within ten minutes, so \
                 Ocean does not start it now",
                def.name
            )
        })
    }

    fn failures(&self, def: &ServerDef, root: &Path) -> usize {
        let key = key(def, root);
        let state = self.state();
        state.failed.iter().filter(|(of, _)| *of == key).count()
    }

    pub(crate) fn status(&self, def: &ServerDef, root: &Path) -> String {
        match (self.find(def, root), self.failures(def, root)) {
            (Some(client), _) if client.is_settled() => "running".into(),
            (Some(_), _) => "running, still loading the project".into(),
            (None, 0) => "not running".into(),
            (None, times) => format!(
                "not running, ended by itself or did not start {times} time(s) in the last \
                 ten minutes"
            ),
        }
    }

    /// The server, started if it does not run. Whether it may start is for the caller to
    /// know: it can run build scripts of the project.
    pub async fn get_or_start(
        self: &Arc<Self>,
        def: &'static ServerDef,
        root: &Path,
    ) -> Result<Arc<LspClient>, String> {
        let _alone = self.starting.lock().await;
        if let Some(client) = self.find(def, root) {
            return Ok(client);
        }
        if let Some(why) = self.refusal(def, root) {
            return Err(why);
        }
        if let Some(client) = self.make_room()? {
            client.shutdown().await;
        }
        let args: Vec<String> = def.args.iter().map(|arg| arg.to_string()).collect();
        let key = key(def, root);
        let client = match LspClient::start(def.name, def.command, &args, root).await {
            Ok(client) => Arc::new(client),
            Err(error) => {
                self.state().failed.push((key, Instant::now()));
                return Err(format!("starting {}: {error:#}", def.name));
            }
        };
        let running = (def, client.clone());
        self.state().running.insert(key.clone(), running);
        let (servers, watched) = (Arc::downgrade(self), Arc::downgrade(&client));
        tokio::spawn(close_when_idle(servers, key, watched, self.idle));
        Ok(client)
    }

    /// The server to close before another one starts: the one that had nothing to do for
    /// the longest time.
    fn make_room(&self) -> Result<Option<Arc<LspClient>>, String> {
        let mut state = self.state();
        if state.running.len() < AT_ONCE {
            return Ok(None);
        }
        let unused = state
            .running
            .iter()
            .filter(|(_, (_, client))| is_unused(client));
        let oldest = unused.min_by_key(|(_, (_, client))| client.last_used());
        let key = oldest.map(|(key, _)| key.clone()).ok_or_else(|| {
            format!("{AT_ONCE} language servers are at work, and no more run at once; try again")
        })?;
        Ok(state.running.remove(&key).map(|(_, client)| client))
    }

    /// Close the servers of the project that `cwd` is in, or that is in `cwd`, and say how
    /// many.
    pub(crate) async fn close_in(&self, cwd: &Path) -> usize {
        let closed: Vec<_> = self
            .state()
            .running
            .extract_if(|(_, root), _| root.starts_with(cwd) || cwd.starts_with(root))
            .map(|(_, (_, client))| client)
            .collect();
        let count = closed.len();
        LspClient::shutdown_all(closed).await;
        count
    }

    /// Take the client out, so that it can be closed, if nothing uses it.
    fn take_idle(&self, key: &Key, watched: &Weak<LspClient>) -> Option<Arc<LspClient>> {
        let mut state = self.state();
        let (_, client) = state.running.get(key)?;
        let is_same = std::ptr::eq(Arc::as_ptr(client), watched.as_ptr());
        let is_idle = is_unused(client) && client.last_used().elapsed() >= self.idle;
        (is_same && is_idle)
            .then(|| state.running.remove(key))?
            .map(|(_, client)| client)
    }
}

/// Whoever uses a client holds it.
fn is_unused(client: &Arc<LspClient>) -> bool {
    Arc::strong_count(client) == 1
}

async fn close_when_idle(
    servers: Weak<Servers>,
    key: Key,
    client: Weak<LspClient>,
    idle: Duration,
) {
    loop {
        let rest = match client.upgrade() {
            Some(client) if client.stopped_at().is_none() => {
                idle.saturating_sub(client.last_used().elapsed())
            }
            _ => return,
        };
        if rest.is_zero() {
            let Some(servers) = servers.upgrade() else {
                return;
            };
            if let Some(client) = servers.take_idle(&key, &client) {
                return client.shutdown().await;
            }
        }
        // One that is still in use after all that time is looked at again soon.
        tokio::time::sleep(rest.max(idle / 60)).await;
    }
}
