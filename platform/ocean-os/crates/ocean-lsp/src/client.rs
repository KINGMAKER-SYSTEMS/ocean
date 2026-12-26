//! The LSP client: spawns one language-server child, runs the
//! `initialize` → `initialized` handshake, and multiplexes requests over the
//! Content-Length-framed stdio stream.
//!
//! Concurrency mirrors `ocean-mcp`'s client: a dedicated background **I/O
//! task** is the only owner of the child's stdout; callers allocate a request
//! id (atomic), register a `oneshot` waiter under a brief registry lock, queue
//! the framed line to a writer channel, and await the waiter lock-free — so two
//! concurrent requests overlap instead of serializing, and a slow request never
//! head-of-line blocks its neighbours.
//!
//! `textDocument/publishDiagnostics` notifications are folded into a per-file
//! diagnostics store; a `tokio::sync::Notify` wakes any `wait_for_diagnostics`
//! caller so post-edit diagnostics can be awaited with a bounded timeout.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use ocean_spawn::{folder::start_in, Group, Purpose};
use serde_json::{json, Value};
use tokio::io::BufReader;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::AbortHandle;
use tokio::time::timeout;
use url::Url;

use crate::framing::{read_frame, write_frame};
use crate::servers::find_root;

/// Per-request deadline. A language server that never answers must not hang a
/// turn — the request errors out and the tool surfaces it.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// One diagnostic, flattened from the LSP shape to what the tool renders.
#[derive(Debug, Clone)]
pub struct Diagnostic {
    /// 1-based line.
    pub line: u32,
    /// "error" | "warning" | "information" | "hint"
    pub severity: &'static str,
    pub message: String,
    /// As the server sent it, because it wants that back when it is asked for a repair.
    pub raw: Value,
}

impl Diagnostic {
    fn from_lsp(v: &Value) -> Option<Self> {
        let range = v.get("range")?;
        let line = range.get("start")?.get("line")?.as_u64()? as u32 + 1;
        let severity = match v.get("severity").and_then(|s| s.as_u64()).unwrap_or(1) {
            1 => "error",
            2 => "warning",
            3 => "information",
            _ => "hint",
        };
        let message = v.get("message")?.as_str()?.to_string();
        Some(Self {
            line,
            severity,
            message,
            raw: v.clone(),
        })
    }
}

type ResponseSlot = oneshot::Sender<std::result::Result<Value, String>>;
type Pending = Arc<Mutex<HashMap<u64, ResponseSlot>>>;
/// Keep the last publish for timeout fallback, but invalidate its freshness
/// before each document sync.
#[derive(Default)]
struct PublishedDiagnostics {
    /// Latest document version queued while holding this store's lock.
    synced_version: Option<i64>,
    /// `None` until the server has published any.
    diagnostics: Option<Vec<Diagnostic>>,
    fresh_since_sync: bool,
}

type DiagStore = Arc<Mutex<HashMap<PathBuf, PublishedDiagnostics>>>;

/// Server busy-ness derived from `$/progress` begin/end notifications. Real
/// servers (rust-analyzer especially) answer `null` to queries that arrive
/// while they are still indexing — a fresh client must be able to wait for
/// quiescence before its first real question.
#[derive(Default)]
struct Progress {
    /// Tokens currently between a `begin` and an `end`.
    active: usize,
    /// The latest `experimental/serverStatus quiescent` of rust-analyzer, the
    /// authoritative word when the server gives one. It turns false again when the
    /// server loads the project once more.
    quiescent: Option<bool>,
    /// Instant of the last active-count change, for the sustained-idle check.
    last_change: Option<Instant>,
}

impl Progress {
    /// Whether a server that `started` then has nothing left to load.
    fn is_settled(&self, started: Instant) -> bool {
        // How long `active == 0` must HOLD before we call the server settled.
        // Progress cycles have gaps (metadata-fetch ends before indexing
        // begins); returning in a gap hands the caller a server that still
        // answers `null`. rust-analyzer's explicit signal skips this.
        const SETTLE: Duration = Duration::from_millis(750);
        // A fresh server needs a beat to BEGIN reporting progress: none right after
        // initialize usually means "not started", not "already done".
        const GRACE: Duration = Duration::from_millis(500);
        self.quiescent.unwrap_or_else(|| {
            let (from, long) = match self.last_change {
                Some(changed) => (changed, SETTLE),
                None => (started, GRACE),
            };
            self.active == 0 && from.elapsed() >= long
        })
    }
}

/// What the server has heard of a file.
struct Document {
    version: i64,
    /// The hash of its text.
    text: u64,
    /// Whether it was told that this text was saved.
    saved: bool,
}

/// The hashes of the texts that a server had at one time.
pub(crate) struct Sent(HashMap<PathBuf, u64>);

impl Sent {
    fn has(&self, path: &Path, text: &str) -> bool {
        self.0.get(path) == Some(&hash_of(text))
    }
}

struct Lifecycle {
    /// The server, and what it started. Both end together.
    child: Mutex<Option<(Child, Group)>>,
    /// When it stopped, by itself or not.
    stopped: OnceLock<Instant>,
    pending: Pending,
    tasks: Mutex<Vec<AbortHandle>>,
}

impl Lifecycle {
    fn register_task(&self, task: AbortHandle) {
        let mut tasks = self.tasks.lock().unwrap_or_else(|p| p.into_inner());
        // A terminal reader/writer can stop before its handle is registered.
        if self.stopped.get().is_some() {
            task.abort();
        } else {
            tasks.push(task);
        }
    }

    /// Whether the server itself has ended. What it started can still be there.
    fn has_ended(&self) -> bool {
        let mut running = self.child.lock().unwrap_or_else(|p| p.into_inner());
        running.as_mut().is_none_or(|(child, group)| {
            // Asking the child would reap it before its group is killed.
            group.leader_has_ended() || (cfg!(not(unix)) && !matches!(child.try_wait(), Ok(None)))
        })
    }

    fn stop(&self) {
        if self.stopped.set(Instant::now()).is_err() {
            return;
        }
        let running = self.child.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some((child, group)) = running {
            // The group kills by the id of the child, so the child is reaped after it.
            // Dropping the kill-on-drop handle hands that to Tokio.
            drop(group);
            drop(child);
        }
        let tasks = std::mem::take(&mut *self.tasks.lock().unwrap_or_else(|p| p.into_inner()));
        for task in tasks {
            task.abort();
        }
        for (_, slot) in self
            .pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain()
        {
            let _ = slot.send(Err(STOPPED.into()));
        }
    }
}

pub(crate) const STOPPED: &str =
    "the language server has stopped; repeat the call to start it again";

struct StopOnDrop<'a>(&'a LspClient);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.lifecycle.stop();
    }
}

pub struct LspClient {
    /// Server name, for logs ("rust-analyzer").
    pub server: String,
    /// Workspace root the server was initialized against.
    pub root: PathBuf,
    /// The same folder with all links followed.
    pub(crate) real_root: PathBuf,
    /// The repository around it, or the same folder where there is none. The server
    /// changes nothing outside.
    pub(crate) project: PathBuf,
    /// What the server said that it can do.
    capabilities: Value,
    outbound: mpsc::UnboundedSender<String>,
    lifecycle: Arc<Lifecycle>,
    next_id: AtomicU64,
    pending: Pending,
    diagnostics: DiagStore,
    diag_notify: Arc<Notify>,
    progress: Arc<Mutex<Progress>>,
    progress_notify: Arc<Notify>,
    /// Files we have `didOpen`-ed.
    open_docs: Mutex<HashMap<PathBuf, Document>>,
    /// When it was ready to begin with the project.
    started: Instant,
    /// When it was last sent something.
    last_used: Mutex<Instant>,
}

impl LspClient {
    /// Spawn `command args…` in `root`, run the handshake, and return a live
    /// client. The child and all that it started die with the client handle.
    pub async fn start(server: &str, command: &str, args: &[String], root: &Path) -> Result<Self> {
        let mut program = Command::from(ocean_spawn::command(command, Purpose::LanguageServer));
        program
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let started = start_in(root, program, Group::start).await;
        let (mut child, group) =
            started.with_context(|| format!("spawning {server} ({command})"))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;

        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics: DiagStore = Arc::new(Mutex::new(HashMap::new()));
        let diag_notify = Arc::new(Notify::new());
        let progress: Arc<Mutex<Progress>> = Arc::new(Mutex::new(Progress::default()));
        let progress_notify = Arc::new(Notify::new());
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();

        let lifecycle = Arc::new(Lifecycle {
            child: Mutex::new(Some((child, group))),
            stopped: OnceLock::new(),
            pending: pending.clone(),
            tasks: Mutex::new(Vec::new()),
        });

        // Writer task: sole owner of stdin. Serializes writes without callers
        // holding a lock across their response wait.
        let writer_lifecycle = Arc::downgrade(&lifecycle);
        let writer_task = tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = out_rx.recv().await {
                if write_frame(&mut stdin, &line).await.is_err() {
                    break;
                }
            }
            if let Some(lifecycle) = writer_lifecycle.upgrade() {
                lifecycle.stop();
            }
        });
        lifecycle.register_task(writer_task.abort_handle());

        // Reader task: sole owner of stdout. Routes responses to waiters,
        // folds publishDiagnostics into the store, answers server→client
        // requests, and tracks $/progress busy-ness. The client owns the child
        // and both tasks, including while initialize is in flight.
        let reader_task = {
            let pending = pending.clone();
            let diagnostics = diagnostics.clone();
            let diag_notify = diag_notify.clone();
            let progress = progress.clone();
            let progress_notify = progress_notify.clone();
            let outbound = out_tx.downgrade();
            let server_name = server.to_string();
            let reader_lifecycle = Arc::downgrade(&lifecycle);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                loop {
                    match read_frame(&mut reader).await {
                        Ok(Some(text)) => {
                            let Ok(msg) = serde_json::from_str::<Value>(&text) else {
                                continue;
                            };
                            route_incoming(
                                &server_name,
                                msg,
                                &pending,
                                &diagnostics,
                                &diag_notify,
                                &progress,
                                &progress_notify,
                                &outbound,
                            );
                        }
                        Ok(None) => break, // clean EOF — server exited
                        Err(e) => {
                            tracing::warn!(server = %server_name, error = %e, "LSP read error; closing");
                            break;
                        }
                    }
                }
                // EOF and framing errors are terminal even if the server
                // process remains alive and registry/callers retain the client.
                if let Some(lifecycle) = reader_lifecycle.upgrade() {
                    lifecycle.stop();
                }
            })
        };
        lifecycle.register_task(reader_task.abort_handle());

        let real_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let mut client = Self {
            server: server.to_string(),
            root: root.to_path_buf(),
            project: find_root(&real_root, &[".git"]).unwrap_or_else(|| real_root.clone()),
            real_root,
            capabilities: Value::Null,
            outbound: out_tx,
            lifecycle,
            next_id: AtomicU64::new(1),
            pending,
            diagnostics,
            diag_notify,
            progress,
            progress_notify,
            open_docs: Mutex::new(HashMap::new()),
            started: Instant::now(),
            last_used: Mutex::new(Instant::now()),
        };

        // Handshake. We consume publishDiagnostics, ask questions, and apply edits by
        // ourselves. So a server has to give us the edit of a repair and not a command
        // that makes it.
        let root_uri = uri_for(root);
        let answer = client
            .request(
                "initialize",
                json!({
                    "processId": std::process::id(),
                    "rootUri": root_uri,
                    "workspaceFolders": [{ "uri": root_uri, "name": "workspace" }],
                    "capabilities": {
                        "textDocument": {
                            "synchronization": { "didSave": true },
                            "publishDiagnostics": { "relatedInformation": false, "dataSupport": true },
                            "codeAction": {
                                "codeActionLiteralSupport": {
                                    "codeActionKind": { "valueSet": ["quickfix", "source"] }
                                },
                                "dataSupport": true,
                                "disabledSupport": true,
                                "resolveSupport": { "properties": ["edit"] }
                            },
                            "hover": { "contentFormat": ["plaintext", "markdown"] }
                        },
                        "workspace": {
                            "workspaceFolders": true,
                            "configuration": true,
                            "fileOperations": { "willRename": true, "didRename": true }
                        },
                        // Without window.workDoneProgress a server sends NO
                        // $/progress at all — quiescence tracking would never
                        // see indexing start. serverStatusNotification is
                        // rust-analyzer's direct "quiescent" signal.
                        "window": { "workDoneProgress": true },
                        "experimental": { "serverStatusNotification": true }
                    }
                }),
            )
            .await
            .map_err(|e| anyhow!("initialize failed: {e}"))?;
        client.capabilities = answer["capabilities"].clone();
        client.notify("initialized", json!({}))?;
        client.started = Instant::now();
        Ok(client)
    }

    /// Whether the server said that it can do what stands in this place of its
    /// capabilities.
    pub(crate) fn offers(&self, what: &str) -> bool {
        let offered = self.capabilities.pointer(what);
        offered.is_some_and(|offered| !offered.is_null() && *offered != json!(false))
    }

    /// Best-effort protocol shutdown for reload, with a bounded kill fallback.
    /// Also stops clients still held by an in-flight tool call.
    pub async fn shutdown(&self) {
        let _stop = StopOnDrop(self);
        const GRACE: Duration = Duration::from_secs(2);
        let _ = timeout(GRACE, self.request("shutdown", Value::Null)).await;
        let _ = self.notify("exit", Value::Null);
        let _ = timeout(GRACE, async {
            loop {
                if self.lifecycle.has_ended() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }

    /// Shut down a removed registry batch. Guard every client before the first
    /// await so cancellation also stops clients not yet visited by this loop.
    pub async fn shutdown_all(clients: Vec<Arc<Self>>) {
        let _stops: Vec<_> = clients.iter().map(|client| StopOnDrop(client)).collect();
        for client in &clients {
            client.shutdown().await;
        }
    }

    /// Send a request and await its response, bounded by [`REQUEST_TIMEOUT`].
    pub async fn request(&self, method: &str, params: Value) -> std::result::Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
            // Check under the registry lock so stop() cannot drain just before
            // a retained client registers a new waiter on the aborted reader.
            if self.stopped_at().is_some() {
                return Err(STOPPED.into());
            }
            pending.insert(id, tx);
        }
        self.touch();
        let frame = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if self.outbound.send(frame.to_string()).is_err() {
            self.pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&id);
            return Err("language server connection closed".into());
        }
        match timeout(REQUEST_TIMEOUT, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("language server dropped the request".into()),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                Err(format!(
                    "{} did not answer {method} within {}s",
                    self.server,
                    REQUEST_TIMEOUT.as_secs()
                ))
            }
        }
    }

    /// Send a notification (no response expected).
    pub fn notify(&self, method: &str, params: Value) -> Result<()> {
        if self.stopped_at().is_some() {
            return Err(anyhow!(STOPPED));
        }
        self.touch();
        let frame = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        self.outbound
            .send(frame.to_string())
            .map_err(|_| anyhow!("language server connection closed"))
    }

    /// When the server stopped, by itself or because somebody stopped it.
    pub fn stopped_at(&self) -> Option<Instant> {
        self.lifecycle.stopped.get().copied()
    }

    /// When the server was last sent something.
    pub fn last_used(&self) -> Instant {
        *self.last_used.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn touch(&self) {
        *self.last_used.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
    }

    /// Ensure `path` is open on the server (LSP requires `didOpen` before
    /// document requests). Re-opening after an on-disk change bumps the version
    /// via `didChange` with full content, so the server sees current bytes. What it
    /// sees always comes from the disk, so a new text is also told as saved.
    pub async fn ensure_open(&self, path: &Path) -> Result<()> {
        self.sync(path, false).await
    }

    /// The text of `path` as it is now, after the server has heard of it.
    pub(crate) async fn current(&self, path: &Path) -> Result<String> {
        let text = read(path).await?;
        let known = self.documents().get(path).map(|document| document.text);
        if known != Some(hash_of(&text)) {
            self.tell(path, &text, false)?;
        }
        Ok(text)
    }

    /// Tell the server that a tool has written `path`. Servers run their slow checks,
    /// such as `cargo check`, when they hear this.
    pub async fn saved(&self, path: &Path) -> Result<()> {
        self.sync(path, true).await
    }

    async fn sync(&self, path: &Path, written: bool) -> Result<()> {
        self.tell(path, &read(path).await?, written)
    }

    fn tell(&self, path: &Path, text: &str, written: bool) -> Result<()> {
        let hash = hash_of(text);
        let mut docs = self.documents();
        let uri = uri_for(path);
        // Hold the store lock through queueing the sync so a fast publish cannot
        // race with invalidation. Keep the old value only as a timeout fallback.
        let mut store = self.diagnostics.lock().unwrap_or_else(|p| p.into_inner());
        let published = store.entry(path.to_path_buf()).or_default();
        let tell_saved = match docs.get_mut(path) {
            None => {
                self.notify(
                    "textDocument/didOpen",
                    json!({ "textDocument": {
                        "uri": uri,
                        "languageId": language_id(path),
                        "version": 1,
                        "text": text
                    }}),
                )?;
                let document = Document {
                    version: 1,
                    text: hash,
                    saved: written,
                };
                docs.insert(path.to_path_buf(), document);
                published.synced_version = Some(1);
                written
            }
            Some(document) => {
                let is_new = document.text != hash;
                if written && document.saved && !is_new {
                    return Ok(());
                }
                document.version += 1;
                self.notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": { "uri": uri, "version": document.version },
                        "contentChanges": [{ "text": text }]
                    }),
                )?;
                document.text = hash;
                document.saved |= is_new || written;
                published.synced_version = Some(document.version);
                is_new || written
            }
        };
        published.fresh_since_sync = false;
        if tell_saved {
            self.notify(
                "textDocument/didSave",
                json!({ "textDocument": { "uri": uri } }),
            )?;
        }
        Ok(())
    }

    /// The texts that the server has now. All chats share it, so they can be others when
    /// it answers.
    pub(crate) fn sent(&self) -> Sent {
        let docs = self.documents();
        let texts = docs.iter().map(|(path, doc)| (path.clone(), doc.text));
        Sent(texts.collect())
    }

    fn documents(&self) -> MutexGuard<'_, HashMap<PathBuf, Document>> {
        self.open_docs.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether the server counted in these texts when it was asked and had `sent`. It
    /// reads a file that it has not open by itself, and perhaps too late, so it gets the
    /// ones that it did not have.
    pub(crate) async fn knew<'a>(
        &self,
        sent: &Sent,
        texts: impl Iterator<Item = (&'a Path, &'a str)>,
    ) -> Result<bool> {
        let mut knew = true;
        for (path, text) in texts {
            if !sent.has(path, text) {
                knew = false;
                self.current(path).await?;
            }
        }
        Ok(knew)
    }

    /// Tell the server that the file `from` is called `to` now.
    pub(crate) async fn renamed(&self, from: &Path, to: &Path) -> Result<()> {
        self.close(from)?;
        if self.offers("/workspace/fileOperations/didRename") {
            self.notify("workspace/didRenameFiles", rename_params(from, to))?;
        }
        self.saved(to).await
    }

    fn close(&self, path: &Path) -> Result<()> {
        let mut docs = self.documents();
        if docs.remove(path).is_some() {
            self.notify(
                "textDocument/didClose",
                json!({ "textDocument": { "uri": uri_for(path) } }),
            )?;
        }
        Ok(())
    }

    /// Tell the server what has changed on the disk in the files that it has open. It
    /// takes our word for those, so a rename could otherwise count its places in a
    /// text that a shell command has changed since.
    pub async fn refresh_open(&self) -> Result<()> {
        for path in self.sent().0.into_keys() {
            if self.current(&path).await.is_err() {
                // It is gone, or no text any more.
                self.close(&path)?;
            }
        }
        Ok(())
    }

    /// Whether the server has loaded the project, so that its answers are whole.
    pub fn is_settled(&self) -> bool {
        self.progress
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_settled(self.started)
    }

    /// Wait until the server reports no active `$/progress` work, or `wait`
    /// elapses, and say whether it has settled. Real servers (rust-analyzer) answer
    /// `null` to queries that arrive mid-indexing, so callers should settle a FRESH
    /// server before its first real question. Servers that never emit progress (the
    /// fake test server, simple servers) pass through after a short grace period.
    pub async fn wait_quiescent(&self, wait: Duration) -> bool {
        let asked = Instant::now();
        loop {
            let notified = self.progress_notify.notified();
            if self.is_settled() {
                return true;
            }
            if asked.elapsed() >= wait || self.stopped_at().is_some() {
                return false;
            }
            // Wake on the next progress event or a short poll tick, whichever
            // comes first — the settle check is time-based, so we must re-check
            // even without new events.
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
        }
    }

    /// The last report on `path`, or `None` when the server has never made one. An
    /// empty report says that the file is fine; none says nothing.
    pub fn last_report(&self, path: &Path) -> Option<Vec<Diagnostic>> {
        let store = self.diagnostics.lock().unwrap_or_else(|p| p.into_inner());
        store.get(path)?.diagnostics.clone()
    }

    /// The report on the text of `path` that the server was sent last, once it came.
    pub fn fresh_report(&self, path: &Path) -> Option<Vec<Diagnostic>> {
        let store = self.diagnostics.lock().unwrap_or_else(|p| p.into_inner());
        let published = store.get(path)?;
        let fresh = published.fresh_since_sync;
        fresh.then(|| published.diagnostics.clone()).flatten()
    }

    /// Diagnostics currently known for `path` (may be empty).
    pub fn diagnostics_for(&self, path: &Path) -> Vec<Diagnostic> {
        self.last_report(path).unwrap_or_default()
    }

    /// Wait up to `wait` for a publish since the latest document sync for
    /// `path`. Only on timeout fall back to the last cached diagnostics.
    pub async fn wait_for_diagnostics(&self, path: &Path, wait: Duration) -> Vec<Diagnostic> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = self.diag_notify.notified();
            tokio::pin!(notified);
            // Register before checking the store: notify_waiters does not save
            // a permit for a future that has not yet been polled or enabled.
            notified.as_mut().enable();
            if let Some(report) = self.fresh_report(path) {
                return report;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.diagnostics_for(path);
            }
        }
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.lifecycle.stop();
    }
}

/// Route one incoming message: a response to a waiter, a server→client
/// request (answered so the server never stalls on us), or a notification.
#[allow(clippy::too_many_arguments)]
fn route_incoming(
    server: &str,
    msg: Value,
    pending: &Pending,
    diagnostics: &DiagStore,
    diag_notify: &Arc<Notify>,
    progress: &Arc<Mutex<Progress>>,
    progress_notify: &Arc<Notify>,
    outbound: &mpsc::WeakUnboundedSender<String>,
) {
    // Response: has an id and result/error, no method.
    if msg.get("method").is_none() {
        let Some(id) = msg.get("id").and_then(|i| i.as_u64()) else {
            return;
        };
        let slot = pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&id);
        if let Some(slot) = slot {
            let outcome = if let Some(err) = msg.get("error") {
                let message = err
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("unknown error");
                Err(format!("{server}: {message}"))
            } else {
                Ok(msg.get("result").cloned().unwrap_or(Value::Null))
            };
            let _ = slot.send(outcome);
        }
        return;
    }
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    // Server → client request. MUST be answered — rust-analyzer stalls its
    // startup pipeline waiting on `window/workDoneProgress/create` and
    // `workspace/configuration`. `configuration` expects one entry per asked
    // item (all null = "use your defaults"); everything else takes null.
    if let Some(id) = msg.get("id") {
        let result = if method == "workspace/configuration" {
            let n = msg
                .get("params")
                .and_then(|p| p.get("items"))
                .and_then(|i| i.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            Value::Array(vec![Value::Null; n])
        } else {
            Value::Null
        };
        let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result });
        if let Some(outbound) = outbound.upgrade() {
            let _ = outbound.send(reply.to_string());
        }
        return;
    }
    // Notifications.
    match method {
        "textDocument/publishDiagnostics" => {
            let Some(params) = msg.get("params") else {
                return;
            };
            let Some(path) = params
                .get("uri")
                .and_then(|u| u.as_str())
                .and_then(path_from_uri)
            else {
                return;
            };
            let diags: Vec<Diagnostic> = params
                .get("diagnostics")
                .and_then(|d| d.as_array())
                .map(|arr| arr.iter().filter_map(Diagnostic::from_lsp).collect())
                .unwrap_or_default();
            let mut store = diagnostics.lock().unwrap_or_else(|p| p.into_inner());
            let published = store.entry(path).or_default();
            // A delayed reply to an earlier sync must not replace current or
            // fallback diagnostics, nor satisfy the latest sync's waiter.
            // Versionless servers retain the publish-after-sync behavior.
            if let (Some(version), Some(synced)) = (
                params.get("version").and_then(Value::as_i64),
                published.synced_version,
            ) {
                if version < synced {
                    return;
                }
            }
            published.diagnostics = Some(diags);
            published.fresh_since_sync = true;
            drop(store);
            diag_notify.notify_waiters();
        }
        // rust-analyzer's direct readiness signal (requires the
        // serverStatusNotification client capability). quiescent:true means
        // "everything loaded, answers are real now".
        "experimental/serverStatus" => {
            let quiescent = msg["params"]["quiescent"].as_bool();
            if quiescent.is_some() {
                progress.lock().unwrap_or_else(|p| p.into_inner()).quiescent = quiescent;
                progress_notify.notify_waiters();
            }
        }
        "$/progress" => {
            let kind = msg
                .get("params")
                .and_then(|p| p.get("value"))
                .and_then(|v| v.get("kind"))
                .and_then(|k| k.as_str())
                .unwrap_or("");
            let mut p = progress.lock().unwrap_or_else(|p| p.into_inner());
            match kind {
                "begin" => {
                    p.active += 1;
                    p.last_change = Some(Instant::now());
                }
                "end" => {
                    p.active = p.active.saturating_sub(1);
                    p.last_change = Some(Instant::now());
                }
                _ => {}
            }
            drop(p);
            progress_notify.notify_waiters();
        }
        _ => {}
    }
}

async fn read(path: &Path) -> Result<String> {
    let text = tokio::fs::read_to_string(path).await;
    text.with_context(|| format!("read {}", path.display()))
}

fn hash_of(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

pub(crate) fn rename_params(from: &Path, to: &Path) -> Value {
    json!({ "files": [{ "oldUri": uri_for(from), "newUri": uri_for(to) }] })
}

/// `file://` URI for an absolute filesystem path.
pub fn uri_for(path: &Path) -> String {
    Url::from_file_path(path)
        .expect("LSP file paths must be absolute")
        .into()
}

/// Local filesystem path from a `file://` URI, percent-decoded exactly once.
pub fn path_from_uri(uri: &str) -> Option<PathBuf> {
    Url::parse(uri).ok()?.to_file_path().ok()
}

/// LSP languageId from the file extension.
pub fn language_id(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "py" => "python",
        "go" => "go",
        "json" => "json",
        "toml" => "toml",
        "md" => "markdown",
        _ => "plaintext",
    }
}

/// UTF-16 code-unit column (LSP's default position encoding) for a byte offset
/// `col_bytes` into `line`.
pub fn utf16_col(line: &str, col_bytes: usize) -> u32 {
    line[..col_bytes.min(line.len())]
        .chars()
        .map(|c| c.len_utf16() as u32)
        .sum()
}

/// Byte offset in `line` for a UTF-16 code-unit column. Saturates at line end.
pub fn byte_col_from_utf16(line: &str, utf16: u32) -> usize {
    let mut units: u32 = 0;
    for (byte_idx, ch) in line.char_indices() {
        if units >= utf16 {
            return byte_idx;
        }
        units += ch.len_utf16() as u32;
    }
    line.len()
}

/// The set of file extensions a client's open-tracking considers; exposed for
/// the tool's file routing.
pub fn known_extensions() -> &'static HashSet<&'static str> {
    static EXTS: std::sync::OnceLock<HashSet<&'static str>> = std::sync::OnceLock::new();
    EXTS.get_or_init(|| {
        [
            "rs", "ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs", "py", "go",
        ]
        .into_iter()
        .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_id_maps_every_extension_arm() {
        let cases = [
            ("a.rs", "rust"),
            ("a.ts", "typescript"),
            ("a.mts", "typescript"),
            ("a.cts", "typescript"),
            ("a.tsx", "typescriptreact"),
            ("a.js", "javascript"),
            ("a.mjs", "javascript"),
            ("a.cjs", "javascript"),
            ("a.jsx", "javascriptreact"),
            ("a.py", "python"),
            ("a.go", "go"),
            ("a.json", "json"),
            ("a.toml", "toml"),
            ("a.md", "markdown"),
            ("src/dir.d/lib.rs", "rust"),
        ];
        for (path, expected) in cases {
            assert_eq!(language_id(Path::new(path)), expected, "{path}");
        }
    }

    #[test]
    fn language_id_falls_back_to_plaintext() {
        for path in ["Makefile", "a.txt", "a.unknown", "a.", "a.RS", "a.Ts"] {
            assert_eq!(language_id(Path::new(path)), "plaintext", "{path}");
        }
    }

    #[test]
    fn known_extensions_lists_routed_language_server_extensions() {
        let exts = known_extensions();
        let expected = [
            "rs", "ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs", "py", "go",
        ];
        for ext in expected {
            assert!(exts.contains(ext), "missing {ext}");
        }
        assert_eq!(exts.len(), expected.len());
        for ext in ["json", "toml", "md"] {
            assert!(!exts.contains(ext), "unexpected {ext}");
        }
    }

    #[tokio::test]
    async fn terminal_cleanup_before_task_registration_aborts_late_task() {
        let lifecycle = Lifecycle {
            child: Mutex::new(None),
            stopped: OnceLock::new(),
            pending: Arc::new(Mutex::new(HashMap::new())),
            tasks: Mutex::new(Vec::new()),
        };
        lifecycle.stop();
        let task = tokio::spawn(std::future::pending::<()>());
        lifecycle.register_task(task.abort_handle());
        assert!(task.await.unwrap_err().is_cancelled());
    }

    fn diagnostics_client(root: &Path) -> (LspClient, mpsc::UnboundedReceiver<String>) {
        let (outbound, received) = mpsc::unbounded_channel();
        let pending = Arc::new(Mutex::new(HashMap::new()));
        (
            LspClient {
                server: "diagnostics-fixture".into(),
                root: root.to_path_buf(),
                real_root: root.to_path_buf(),
                project: PathBuf::new(),
                capabilities: Value::Null,
                outbound,
                lifecycle: Arc::new(Lifecycle {
                    child: Mutex::new(None),
                    stopped: OnceLock::new(),
                    pending: pending.clone(),
                    tasks: Mutex::new(Vec::new()),
                }),
                next_id: AtomicU64::new(1),
                pending,
                diagnostics: Arc::new(Mutex::new(HashMap::new())),
                diag_notify: Arc::new(Notify::new()),
                progress: Arc::new(Mutex::new(Progress::default())),
                progress_notify: Arc::new(Notify::new()),
                open_docs: Mutex::new(HashMap::new()),
                started: Instant::now(),
                last_used: Mutex::new(Instant::now()),
            },
            received,
        )
    }

    fn publish(client: &LspClient, file: &Path, version: Option<i64>, message: Option<&str>) {
        let diagnostics = message.map(|message| vec![json!({
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}},
            "severity": 1, "message": message
        })]).unwrap_or_default();
        let mut params = json!({"uri": uri_for(file), "diagnostics": diagnostics});
        if let Some(version) = version {
            params["version"] = json!(version);
        }
        route_incoming(
            &client.server,
            json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": params}),
            &client.pending,
            &client.diagnostics,
            &client.diag_notify,
            &client.progress,
            &client.progress_notify,
            &client.outbound.downgrade(),
        );
    }

    async fn synced_diagnostics_client(tag: &str) -> (LspClient, PathBuf) {
        let root =
            std::env::temp_dir().join(format!("ocean-diagnostics-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("lib.rs");
        std::fs::write(&file, "old\n").unwrap();
        let (client, mut received) = diagnostics_client(&root);
        client.ensure_open(&file).await.unwrap();
        let open: Value = serde_json::from_str(&received.recv().await.unwrap()).unwrap();
        assert_eq!(open["params"]["textDocument"]["version"], 1);
        publish(&client, &file, Some(1), Some("cached fallback"));
        std::fs::write(&file, "new\n").unwrap();
        client.ensure_open(&file).await.unwrap();
        let change: Value = serde_json::from_str(&received.recv().await.unwrap()).unwrap();
        assert_eq!(change["params"]["textDocument"]["version"], 2);
        // Keep the receiver alive through both real sync notifications above.
        (client, file)
    }

    #[tokio::test]
    async fn diagnostics_older_publish_preserves_cache_and_waits_for_timeout() {
        let (client, file) = synced_diagnostics_client("stale").await;
        publish(&client, &file, Some(1), Some("late stale result"));
        let wait = Duration::from_millis(30);
        let started = tokio::time::Instant::now();
        let diagnostics = client.wait_for_diagnostics(&file, wait).await;
        let elapsed = started.elapsed();
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
        assert!(elapsed >= wait, "stale version returned after {elapsed:?}");
        assert_eq!(diagnostics[0].message, "cached fallback");
    }

    #[tokio::test]
    async fn diagnostics_current_publish_arriving_before_wait_is_fresh() {
        let (client, file) = synced_diagnostics_client("current").await;
        publish(&client, &file, Some(2), Some("current result"));
        publish(&client, &file, Some(1), Some("late stale result"));
        let diagnostics = timeout(
            Duration::from_millis(100),
            client.wait_for_diagnostics(&file, Duration::from_secs(1)),
        )
        .await
        .expect("fresh publish must return before fallback timeout");
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
        assert_eq!(diagnostics[0].message, "current result");
    }

    #[tokio::test]
    async fn diagnostics_current_empty_publish_wakes_waiter_and_stays_empty() {
        let (client, file) = synced_diagnostics_client("empty").await;
        let waiter = client.wait_for_diagnostics(&file, Duration::from_secs(1));
        tokio::pin!(waiter);
        tokio::select! {
            biased;
            _ = &mut waiter => panic!("cached result returned before new publish"),
            _ = tokio::task::yield_now() => {}
        }
        publish(&client, &file, Some(2), None);
        assert!(timeout(Duration::from_millis(100), &mut waiter)
            .await
            .unwrap()
            .is_empty());
        publish(&client, &file, Some(1), Some("late stale error"));
        let diagnostics = client.diagnostics_for(&file);
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
        assert!(
            diagnostics.is_empty(),
            "older errors must not replace a current empty result"
        );
    }

    #[tokio::test]
    async fn diagnostics_versionless_publish_remains_accepted() {
        let (client, file) = synced_diagnostics_client("versionless").await;
        publish(&client, &file, None, Some("versionless result"));
        let diagnostics = timeout(
            Duration::from_millis(100),
            client.wait_for_diagnostics(&file, Duration::from_secs(1)),
        )
        .await
        .expect("fresh publish must return before fallback timeout");
        assert_eq!(diagnostics[0].message, "versionless result");
        publish(&client, &file, None, None);
        assert!(client
            .wait_for_diagnostics(&file, Duration::ZERO)
            .await
            .is_empty());
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn utf16_columns_round_trip() {
        let line = "let café = 1;"; // 'é' is 1 UTF-16 unit, 2 bytes
        let byte = line.find('=').unwrap();
        let utf16 = utf16_col(line, byte);
        assert_eq!(byte_col_from_utf16(line, utf16), byte);

        let emoji = "x 😀 y"; // 😀 is 2 UTF-16 units, 4 bytes
        let byte_y = emoji.find('y').unwrap();
        let utf16_y = utf16_col(emoji, byte_y);
        assert_eq!(utf16_y, 5); // x, space, 2 units, space
        assert_eq!(byte_col_from_utf16(emoji, utf16_y), byte_y);
    }

    #[test]
    fn uri_round_trip() {
        let root = std::env::temp_dir();
        for name in [
            "main.rs",
            "my project.rs",
            "café 中文 😀.rs",
            "a#b%c?d.rs",
            "%20.rs",
        ] {
            let path = root.join(name);
            assert_eq!(path_from_uri(&uri_for(&path)).unwrap(), path);
        }
    }

    #[test]
    fn uri_encodes_unicode_and_reserved_characters() {
        let path = std::env::temp_dir().join("café #100%? %20.rs");
        let uri = uri_for(&path);
        assert!(
            uri.ends_with("/caf%C3%A9%20%23100%25%3F%20%2520.rs"),
            "{uri}"
        );
        assert_eq!(path_from_uri(&uri).unwrap(), path);
    }

    #[test]
    fn decodes_server_uri_including_lowercase_escapes() {
        let root = uri_for(&std::env::temp_dir());
        let uri = format!(
            "{}/caf%c3%a9%20%23%25%3f%2520.rs",
            root.trim_end_matches('/')
        );
        assert_eq!(
            path_from_uri(&uri).unwrap(),
            std::env::temp_dir().join("café #%?%20.rs")
        );
    }

    #[test]
    fn rejects_non_file_uris() {
        for uri in ["https://example.com/a.rs", "untitled:main.rs", "not a uri"] {
            assert_eq!(path_from_uri(uri), None, "{uri}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_path_round_trip() {
        use std::os::unix::ffi::OsStrExt;

        let path = std::env::temp_dir().join(std::ffi::OsStr::from_bytes(b"file-\xff.rs"));
        assert_eq!(path_from_uri(&uri_for(&path)).unwrap(), path);
    }
}
