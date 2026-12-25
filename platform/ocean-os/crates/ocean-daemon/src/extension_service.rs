//! Stage A native extension-service supervisor.
//!
//! This boundary consumes coherent activation records, owns strict stdio
//! transport, bounded lifecycle replay/live delivery, heartbeat health,
//! deterministic restart policy, sanitized stderr diagnostics, and
//! generation-safe Unix process-group cleanup. It has no registry mutation,
//! route, package acquisition, or extension-originated command authority.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    ffi::{CStr, CString, OsStr, OsString},
    fs::{self, File},
    io,
    os::fd::AsRawFd,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, RwLock,
    },
    time::Duration,
};

use chrono::{SecondsFormat, Utc};
use ocean_agent_sdk::extension_lifecycle::{
    decode_frame, encode_frame, Ack, HostHello, HostHelloFrame, Lag, LagFrame, LifecycleEvent,
    LifecycleEventKind, Ping, PingFrame, Pong, ProtocolName, ProtocolV1, Ready, ReadyFrame,
    ReplayMode, Reset, ResetFrame, ResetReason, ResumeCursor, Sequence, ServiceHello,
    ServiceIdentity, ServiceLimits, ServiceStatus, ServiceStatusCode, ServiceStatusState, Shutdown,
    ShutdownComplete, ShutdownFrame, ShutdownReason,
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
    sync::{broadcast, mpsc, oneshot, Mutex, Notify},
    task::{JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    extension_lifecycle::{ActivationScope, LifecycleAttach, LifecycleDispatcher},
    extension_registry::{
        env_secret_source, read_service_activation_generation, reserved_child_environment_name,
        transaction::{ActivitySnapshot, ServiceActivity},
        valid_child_environment_name, SecretBinding, ServiceActivation, StateError,
    },
};

const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const GRACEFUL_RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);
const DIAGNOSTIC_JOIN_TIMEOUT: Duration = Duration::from_millis(250);
const ACK_WINDOW_MAX: usize = OUTBOUND_MAX_MESSAGES;
const ACK_WINDOW_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const GROUP_TERM_TIMEOUT: Duration = Duration::from_secs(2);
const GROUP_KILL_TIMEOUT: Duration = Duration::from_secs(2);
const RECONCILE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a pass or the shutdown waits for a service that was asked to stop.
/// One that has to be killed takes about 8 s, and a pass has to answer within
/// `RECONCILE_TIMEOUT`.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const SUPERVISOR_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(15);
const RECONCILE_RETRY_INITIAL: Duration = Duration::from_millis(500);
const RECONCILE_RETRY_MAX: Duration = Duration::from_secs(30);
// A new boot-local recovery bound, aligned with the reader's 1,024 service
// grant records. Old cleanup and authority-less failures also consume a key.
const MAX_OWNED_SERVICE_KEYS: usize = 1024;
const LEADER_POLL_INTERVAL: Duration = Duration::from_millis(50);
const MAX_FRAME_BYTES: usize = ocean_agent_sdk::extension_lifecycle::MAX_FRAME_BYTES;
const OUTBOUND_MAX_MESSAGES: usize = 256;
const OUTBOUND_MAX_BYTES: usize = 1024 * 1024;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT_MAX_MISSES: u8 = 3;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);
const CIRCUIT_FAILURES: usize = 5;
const STABLE_RESET: Duration = Duration::from_secs(5 * 60);
const BACKOFF: [Duration; 8] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
    Duration::from_secs(30),
];
const STDERR_MAX_LINE: usize = 8 * 1024;
const STDERR_RING_BYTES: usize = 64 * 1024;
const STDERR_RATE_PER_SECOND: u32 = 20;
const STDERR_BURST: u32 = 40;

#[allow(dead_code)] // A2b owns transitions for the already-ratified full state vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuntimeState {
    Inactive,
    Starting,
    Healthy,
    Degraded,
    Backoff,
    CircuitOpen,
    Stopping,
    Unhealthy,
    UnsupportedPlatform,
}

#[allow(dead_code)] // Unsupported-platform projection is exercised on non-Unix builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuntimeReason {
    EnvironmentMissing,
    SecretMissing,
    InvalidEnvironment,
    RootUnavailable,
    SpawnFailed,
    StartupTimeout,
    ProtocolViolation,
    PingTimeout,
    UnexpectedExit,
    Shutdown,
    CleanupFailed,
    ExternalUnavailable,
    ConfigurationMissing,
    RateLimited,
    ChildUnknown,
    UnsupportedPlatform,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ServiceKey {
    package_id: String,
    service_id: String,
}

/// Read-only in-memory projection. It contains names and fixed codes only;
/// argv values, environment values, secret values, and child output have no
/// representable field.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct RuntimeStatus {
    package_id: String,
    package_version: String,
    package_digest: String,
    service_id: String,
    activation_revision: u64,
    activation_epoch: Uuid,
    replay_floor: Sequence,
    state: RuntimeState,
    pid: Option<u32>,
    started_at: Option<String>,
    observed_at: String,
    restart_count: u64,
    negotiated_subscriptions: Vec<LifecycleEventKind>,
    last_acknowledged_sequence: Option<Sequence>,
    lag_count: u64,
    stderr_bytes: u64,
    stderr_lines: u64,
    stderr_discarded_bytes: u64,
    stderr_truncated_lines: u64,
    stderr_redactions: u64,
    temp_cleanup_failures: u64,
    reason: Option<RuntimeReason>,
}

impl RuntimeStatus {
    #[cfg(any(test, not(feature = "registry-portability-check")))]
    pub(crate) fn package_id(&self) -> &str {
        &self.package_id
    }
}

#[derive(Clone, Default)]
pub(crate) struct RuntimeStatusCache {
    inner: Arc<RwLock<BTreeMap<ServiceKey, RuntimeStatus>>>,
}

impl RuntimeStatusCache {
    pub(crate) fn snapshot(&self) -> Vec<RuntimeStatus> {
        self.read().values().cloned().collect()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<ServiceKey, RuntimeStatus>> {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, BTreeMap<ServiceKey, RuntimeStatus>> {
        self.inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn insert_starting(
        &self,
        activation: &ServiceActivation,
        epoch: Uuid,
        replay_floor: Sequence,
        restart_count: u64,
    ) {
        let mut status = RuntimeStatus {
            package_id: activation.package_id.clone(),
            package_version: activation.package_version.clone(),
            package_digest: activation.package_digest.clone(),
            service_id: activation.service_id.clone(),
            activation_revision: activation.activation_revision,
            activation_epoch: epoch,
            replay_floor,
            state: RuntimeState::Starting,
            pid: None,
            started_at: None,
            observed_at: now_string(),
            restart_count,
            negotiated_subscriptions: Vec::new(),
            last_acknowledged_sequence: None,
            lag_count: 0,
            stderr_bytes: 0,
            stderr_lines: 0,
            stderr_discarded_bytes: 0,
            stderr_truncated_lines: 0,
            stderr_redactions: 0,
            temp_cleanup_failures: 0,
            reason: None,
        };
        let key = ServiceKey {
            package_id: activation.package_id.clone(),
            service_id: activation.service_id.clone(),
        };
        let mut statuses = self.write();
        if let Some(previous) = statuses
            .get(&key)
            .filter(|previous| previous.activation_epoch == epoch)
        {
            // Process-failure restarts retain the activation epoch and its
            // connection-independent progress projection. A scope/grant/digest
            // change mints a new epoch and must not carry an old ACK or lag
            // posture across that replay boundary.
            status.last_acknowledged_sequence = previous.last_acknowledged_sequence;
            status.lag_count = previous.lag_count;
            status.stderr_bytes = previous.stderr_bytes;
            status.stderr_lines = previous.stderr_lines;
            status.stderr_discarded_bytes = previous.stderr_discarded_bytes;
            status.stderr_truncated_lines = previous.stderr_truncated_lines;
            status.stderr_redactions = previous.stderr_redactions;
            status.temp_cleanup_failures = previous.temp_cleanup_failures;
        }
        statuses.insert(key, status);
    }

    fn key(activation: &ServiceActivation) -> ServiceKey {
        ServiceKey {
            package_id: activation.package_id.clone(),
            service_id: activation.service_id.clone(),
        }
    }

    fn clear_ack(&self, activation: &ServiceActivation) {
        if let Some(status) = self.write().get_mut(&Self::key(activation)) {
            status.last_acknowledged_sequence = None;
            status.observed_at = now_string();
        }
    }

    fn update_ack(&self, activation: &ServiceActivation, sequence: Sequence) {
        if let Some(status) = self.write().get_mut(&Self::key(activation)) {
            status.last_acknowledged_sequence = Some(sequence);
            status.observed_at = now_string();
        }
    }

    fn add_lag(&self, activation: &ServiceActivation, count: u64) {
        if let Some(status) = self.write().get_mut(&Self::key(activation)) {
            status.lag_count = status.lag_count.saturating_add(count);
            status.observed_at = now_string();
        }
    }

    fn retain_only(&self, desired: &HashSet<ServiceKey>) {
        self.write().retain(|key, _| desired.contains(key));
    }

    fn record_temp_cleanup_failure(&self, activation: &ServiceActivation) {
        if let Some(status) = self.write().get_mut(&Self::key(activation)) {
            status.temp_cleanup_failures = status.temp_cleanup_failures.saturating_add(1);
            status.observed_at = now_string();
        }
    }

    fn update_diagnostics(&self, activation: &ServiceActivation, diagnostics: &DiagnosticStats) {
        if let Some(status) = self.write().get_mut(&Self::key(activation)) {
            status.stderr_bytes = status.stderr_bytes.saturating_add(diagnostics.input_bytes);
            status.stderr_lines = status
                .stderr_lines
                .saturating_add(diagnostics.retained_lines);
            status.stderr_discarded_bytes = status
                .stderr_discarded_bytes
                .saturating_add(diagnostics.discarded_bytes);
            status.stderr_truncated_lines = status
                .stderr_truncated_lines
                .saturating_add(diagnostics.truncated_lines);
            status.stderr_redactions = status
                .stderr_redactions
                .saturating_add(diagnostics.redactions);
            status.observed_at = now_string();
        }
    }

    fn update(
        &self,
        activation: &ServiceActivation,
        state: RuntimeState,
        pid: Option<u32>,
        subscriptions: Option<&[LifecycleEventKind]>,
        reason: Option<RuntimeReason>,
    ) {
        if let Some(status) = self.write().get_mut(&Self::key(activation)) {
            status.state = state;
            status.pid = pid;
            if status.started_at.is_none() && pid.is_some() {
                status.started_at = Some(now_string());
            }
            if let Some(subscriptions) = subscriptions {
                status.negotiated_subscriptions = subscriptions.to_vec();
            }
            status.observed_at = now_string();
            status.reason = reason;
        }
    }
}

fn now_string() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// What makes a running service this one: a difference in any field restarts
/// it. The registry revision is not a field, so a change to another package
/// leaves the service alone.
#[derive(Clone, PartialEq, Eq)]
struct ServiceDescriptor {
    package_digest: String,
    /// Its own package's `PackageGeneration::number`.
    generation: u64,
    args: Vec<String>,
    events: Vec<LifecycleEventKind>,
    environment: Vec<String>,
    secret_bindings: Vec<SecretBinding>,
    restart_on_failure: bool,
    effective_global: bool,
    effective_projects: HashSet<Uuid>,
}

impl ServiceDescriptor {
    fn from_activation(activation: &ServiceActivation, generation: u64) -> Self {
        Self {
            package_digest: activation.package_digest.clone(),
            generation,
            args: activation.args.clone(),
            events: activation.events.clone(),
            environment: activation.environment.clone(),
            secret_bindings: activation.secret_bindings.clone(),
            restart_on_failure: activation.restart_on_failure,
            effective_global: activation.effective_global,
            effective_projects: activation.effective_projects.clone(),
        }
    }
}

#[derive(Default)]
struct RestartHistory {
    failures: VecDeque<tokio::time::Instant>,
    backoff_index: usize,
    restart_count: u64,
    circuit_open: bool,
    blocked_reason: Option<RuntimeReason>,
}

impl RestartHistory {
    /// Record that the service failed at `now` after it was healthy for this long.
    /// Returns the wait before its next start, or `None` when the circuit opens.
    fn failed(
        &mut self,
        now: tokio::time::Instant,
        healthy_for: Duration,
        reason: RuntimeReason,
    ) -> Option<Duration> {
        if healthy_for >= STABLE_RESET {
            self.failures.clear();
            self.backoff_index = 0;
        }
        self.failures
            .retain(|failure| now.duration_since(*failure) <= FAILURE_WINDOW);
        self.failures.push_back(now);
        let delay = BACKOFF[self.backoff_index.min(BACKOFF.len() - 1)];
        self.backoff_index = self.backoff_index.saturating_add(1);
        self.restart_count = self.restart_count.saturating_add(1);
        if self.failures.len() < CIRCUIT_FAILURES {
            return Some(delay);
        }
        self.circuit_open = true;
        self.blocked_reason = Some(reason);
        None
    }
}

struct ManagedService {
    descriptor: ServiceDescriptor,
    cancel: CancellationToken,
    stop_reason: Arc<std::sync::Mutex<ShutdownReason>>,
    /// Set when it is asked to stop: until when somebody waits for it.
    stop_by: Option<tokio::time::Instant>,
    history: Arc<std::sync::Mutex<RestartHistory>>,
    cleanup_proof: Arc<CleanupProof>,
    task: JoinHandle<()>,
}

struct RetainedCleanup {
    key: ServiceKey,
    authority: CleanupAuthority,
    cleanup_proof: Arc<CleanupProof>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum CleanupProgress {
    #[default]
    Unknown,
    Retained,
    Proven,
}

// Fresh for each managed task; retained cleanup carries this exact owner's
// proof. A service key alone cannot prove which generation was recovered.
//
// Its package counts as owned until `Proven`. A task that dies, or a cleanup
// that never succeeds, therefore keeps it owned until the daemon restarts.
struct CleanupProof {
    progress: std::sync::Mutex<CleanupProgress>,
    package_id: String,
    activity: ServiceActivityLedger,
}

impl CleanupProof {
    fn new(package_id: &str, activity: &ServiceActivityLedger) -> Arc<Self> {
        activity.acquire(package_id);
        Arc::new(Self {
            progress: std::sync::Mutex::default(),
            package_id: package_id.to_owned(),
            activity: activity.clone(),
        })
    }

    fn get(&self) -> CleanupProgress {
        *self
            .progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set(&self, progress: CleanupProgress) {
        *self
            .progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = progress;
        if progress == CleanupProgress::Proven {
            self.activity.release(&self.package_id);
        }
    }
}

struct PendingRestartHistory {
    package_digest: String,
    generation: u64,
    history: Arc<std::sync::Mutex<RestartHistory>>,
}

struct ReconcileRetry {
    delay: Duration,
    at: Option<tokio::time::Instant>,
}

impl Default for ReconcileRetry {
    fn default() -> Self {
        Self {
            delay: RECONCILE_RETRY_INITIAL,
            at: None,
        }
    }
}

impl ReconcileRetry {
    fn completed(&mut self, complete: bool) {
        if complete {
            self.delay = RECONCILE_RETRY_INITIAL;
            self.at = None;
        } else {
            self.at = Some(tokio::time::Instant::now() + self.delay);
            self.delay = (self.delay * 2).min(RECONCILE_RETRY_MAX);
        }
    }
}

async fn wait_reconcile_retry(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn admit_owner_key(owned: &mut BTreeSet<ServiceKey>, key: &ServiceKey) -> bool {
    if owned.contains(key) {
        return true;
    }
    if owned
        .len()
        .checked_add(1)
        .is_none_or(|count| count > MAX_OWNED_SERVICE_KEYS)
    {
        return false;
    }
    owned.insert(key.clone());
    true
}

fn requested_stop_reason(reason: &std::sync::Mutex<ShutdownReason>) -> ShutdownReason {
    *reason
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The first request counts, so nobody waits again for a service that did not
/// stop in time.
fn request_service_stop(managed: &mut ManagedService, reason: ShutdownReason) {
    if managed.stop_by.is_some() {
        return;
    }
    *managed
        .stop_reason
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = reason;
    managed.cancel.cancel();
    managed.stop_by = Some(tokio::time::Instant::now() + STOP_TIMEOUT);
}

/// One queued pass. Project and registry changes share the queue, and one task
/// runs every pass in order.
struct ReconcileCommand {
    /// `None` when only the registry changed: the last project snapshot stays.
    projects: Option<HashSet<Uuid>>,
    completed: oneshot::Sender<Result<ReconcileReport, ProjectSnapshotError>>,
}

/// What one pass read and did.
#[derive(Debug, PartialEq, Eq)]
struct ReconcileReport {
    /// The registry revision it read, also when nothing is enabled there.
    revision: u64,
    /// Packages with a service it stopped and proved gone.
    stopped_packages: BTreeSet<String>,
    /// Packages with a stop it could not prove or a start it had to withhold.
    incomplete_packages: BTreeSet<String>,
}

impl ReconcileReport {
    /// One answer for all packages.
    fn complete(&self) -> Result<(), ProjectSnapshotError> {
        if self.incomplete_packages.is_empty() {
            Ok(())
        } else {
            Err(ProjectSnapshotError::CleanupIncomplete)
        }
    }
}

/// How often a committed change ended a package's activation since the daemon
/// started, and why the last one did. A service started under an older number
/// is replaced, even when its registry entry looks the same again after
/// disable and enable.
#[derive(Clone, Copy, Default)]
struct PackageGeneration {
    number: u64,
    /// `number` after the last change that also ended the restart history.
    history: u64,
    reason: Option<ActivationReset>,
}

#[derive(Default)]
struct ActivityState {
    /// Services of each package whose cleanup is not proved.
    owners: BTreeMap<String, usize>,
    /// Passes that may still start a service from the registry they read.
    passes: usize,
}

/// Answers the registry writer; see `ServiceActivity`.
///
/// The writer asks while it holds the exclusive registry lock. A pass counts
/// before it reads the registry, so one that does not count yet will read what
/// this writer publishes. Every service that a pass starts has its owner here
/// before the pass ends. No pass and no owner therefore means that the package
/// stays stopped until the writer is done.
#[derive(Clone, Default)]
struct ServiceActivityLedger(Arc<std::sync::Mutex<ActivityState>>);

impl ServiceActivityLedger {
    fn snapshot(&self, package_id: &str) -> ActivitySnapshot {
        let state = self.lock();
        ActivitySnapshot {
            stopped: !state.owners.contains_key(package_id),
            reconciling: state.passes > 0,
        }
    }

    fn begin_pass(&self) -> ReconcilePass {
        self.lock().passes += 1;
        ReconcilePass(self.clone())
    }

    fn acquire(&self, package_id: &str) {
        *self.lock().owners.entry(package_id.to_owned()).or_default() += 1;
    }

    fn release(&self, package_id: &str) {
        let mut state = self.lock();
        if let Some(count) = state.owners.get_mut(package_id) {
            *count -= 1;
            if *count == 0 {
                state.owners.remove(package_id);
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ActivityState> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// One running pass, counted until it is dropped.
struct ReconcilePass(ServiceActivityLedger);

impl Drop for ReconcilePass {
    fn drop(&mut self) {
        self.0.lock().passes -= 1;
    }
}

/// Why a committed change ended a package's activation. Enabling a package is
/// not on the list: it starts an activation and ends none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActivationReset {
    /// The package was disabled or removed.
    Disabled,
    /// It was disabled in one scope and goes on in another. This alone keeps
    /// the restart history: it is no reason to try a failing service again.
    Narrowed,
    /// Its trust changed, or it was updated.
    Reconfigured,
}

/// What the supervisor did for one package after a committed registry change.
/// `owned` says that the package still has a process or a temp root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SupervisorReconcile {
    /// A pass read the committed revision or a newer one and finished its work
    /// on the package. `reaped`: it stopped a service of the package.
    Complete { reaped: bool },
    /// The pass ran, but could not prove that a service of the package is gone,
    /// or had no free owner slot to start one. The supervisor retries.
    CleanupIncomplete,
    /// No pass answered in time. The next one still brings the change in,
    /// unless the daemon is stopping.
    Pending { owned: bool },
    /// The registry could not be read, which the supervisor retries, or it is
    /// older than the committed revision.
    Blocked { owned: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectSnapshotError {
    SupervisorUnavailable,
    RegistryUnavailable,
    CleanupIncomplete,
}

/// One boot-local supervisor. Startup is fail-soft and asynchronous;
/// reconciliation is serialized, and shutdown explicitly joins every process
/// owner under a hard wall-clock bound.
pub(crate) struct ExtensionSupervisor {
    lifecycle: Arc<LifecycleDispatcher>,
    cancel: CancellationToken,
    status: RuntimeStatusCache,
    root_task: Mutex<Option<JoinHandle<()>>>,
    command_tx: mpsc::Sender<ReconcileCommand>,
    command_rx: Mutex<Option<mpsc::Receiver<ReconcileCommand>>>,
    retained_cleanup: Arc<Mutex<Vec<RetainedCleanup>>>,
    // A failed task without returned descriptors has no recoverable authority.
    // Its key stays blocked for this supervisor's lifetime, including later passes.
    failed_stops: Mutex<BTreeSet<ServiceKey>>,
    pending_histories: Mutex<BTreeMap<ServiceKey, PendingRestartHistory>>,
    activity: ServiceActivityLedger,
    generations: std::sync::Mutex<BTreeMap<String, PackageGeneration>>,
    reconciled_revision: std::sync::Mutex<Option<u64>>,
}

impl ExtensionSupervisor {
    pub(crate) fn new_with_lifecycle(lifecycle: Arc<LifecycleDispatcher>) -> Arc<Self> {
        let (command_tx, command_rx) = mpsc::channel(8);
        Arc::new(Self {
            lifecycle,
            cancel: CancellationToken::new(),
            status: RuntimeStatusCache::default(),
            root_task: Mutex::new(None),
            command_tx,
            command_rx: Mutex::new(Some(command_rx)),
            retained_cleanup: Arc::new(Mutex::new(Vec::new())),
            failed_stops: Mutex::new(BTreeSet::new()),
            pending_histories: Mutex::new(BTreeMap::new()),
            activity: ServiceActivityLedger::default(),
            generations: std::sync::Mutex::new(BTreeMap::new()),
            reconciled_revision: std::sync::Mutex::new(None),
        })
    }

    pub(crate) fn status_cache(&self) -> RuntimeStatusCache {
        self.status.clone()
    }

    /// The registry revision that the last pass with a report read. `None`
    /// before the first one.
    pub(crate) fn reconciled_revision(&self) -> Option<u64> {
        *self
            .reconciled_revision
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Bring the running services to a committed registry revision and answer
    /// for `package_id`. `reset` says that the change ended the package's
    /// current activation.
    pub(crate) async fn reconcile_registry(
        &self,
        committed_revision: u64,
        package_id: &str,
        reset: Option<ActivationReset>,
    ) -> SupervisorReconcile {
        // First, so that a full queue or a caller that gives up cannot lose it.
        if let Some(reason) = reset {
            self.record_reset(package_id, reason);
        }
        let result = self.request_pass(None).await;
        let owned = !self.activity.snapshot(package_id).stopped;
        match result {
            Ok(report) if report.revision < committed_revision => {
                tracing::warn!(
                    reason = "registry_revision_regressed",
                    "extension reconciliation blocked"
                );
                SupervisorReconcile::Blocked { owned }
            }
            Ok(report) if report.incomplete_packages.contains(package_id) => {
                SupervisorReconcile::CleanupIncomplete
            }
            Ok(report) => SupervisorReconcile::Complete {
                reaped: report.stopped_packages.contains(package_id),
            },
            Err(ProjectSnapshotError::RegistryUnavailable) => {
                SupervisorReconcile::Blocked { owned }
            }
            Err(_) => SupervisorReconcile::Pending { owned },
        }
    }

    fn record_reset(&self, package_id: &str, reason: ActivationReset) {
        let mut generations = self
            .generations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let generation = generations.entry(package_id.to_owned()).or_default();
        generation.number += 1;
        if reason != ActivationReset::Narrowed {
            generation.history = generation.number;
        }
        generation.reason = Some(reason);
    }

    pub(crate) async fn update_project_snapshot(
        &self,
        projects: HashSet<Uuid>,
    ) -> Result<(), ProjectSnapshotError> {
        self.request_pass(Some(projects)).await?.complete()
    }

    async fn request_pass(
        &self,
        projects: Option<HashSet<Uuid>>,
    ) -> Result<ReconcileReport, ProjectSnapshotError> {
        let request = async {
            let (completed, wait) = oneshot::channel();
            self.command_tx
                .send(ReconcileCommand {
                    projects,
                    completed,
                })
                .await
                .map_err(|_| ProjectSnapshotError::SupervisorUnavailable)?;
            wait.await
                .map_err(|_| ProjectSnapshotError::SupervisorUnavailable)?
        };
        tokio::time::timeout(RECONCILE_TIMEOUT, request)
            .await
            .map_err(|_| ProjectSnapshotError::SupervisorUnavailable)?
    }

    pub(crate) async fn start(
        self: &Arc<Self>,
        config_dir: PathBuf,
        registered_projects: HashSet<Uuid>,
    ) {
        self.lifecycle
            .update_registered_projects(registered_projects.clone());
        let Some(command_rx) = self.command_rx.lock().await.take() else {
            return;
        };
        let supervisor = Arc::clone(self);
        let task = tokio::spawn(async move {
            supervisor
                .run_reconciliation(config_dir, registered_projects, command_rx)
                .await;
        });
        *self.root_task.lock().await = Some(task);
    }

    /// Read what should run. A change holds the registry while it checks and
    /// saves packages, so a pass waits for it.
    async fn load_activations(
        &self,
        config_dir: &Path,
        projects: &HashSet<Uuid>,
    ) -> Result<(u64, Vec<ServiceActivation>), ProjectSnapshotError> {
        let load = async {
            loop {
                let (config_dir, projects) = (config_dir.to_path_buf(), projects.clone());
                let read = tokio::task::spawn_blocking(move || {
                    read_service_activation_generation(&config_dir, &projects)
                });
                match read.await {
                    Ok(Ok(loaded)) => return Ok(loaded),
                    Ok(Err(StateError::LockBusy)) => {}
                    Ok(Err(error)) => return Err(error.code()),
                    Err(_) => return Err("registry_reader_failed"),
                }
            }
        };
        let loaded = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(ProjectSnapshotError::SupervisorUnavailable),
            loaded = tokio::time::timeout(RECONCILE_TIMEOUT, load) => loaded,
        };
        loaded
            .unwrap_or(Err("registry_reader_timeout"))
            .map_err(|reason| {
                tracing::warn!(reason, "extension reconciliation blocked");
                ProjectSnapshotError::RegistryUnavailable
            })
    }

    /// Wait for every service that was asked to stop, each until its own limit.
    /// `true` says that it is proved gone. One that still runs after its limit
    /// stays in `services`: it keeps its owner, and no later pass waits for it.
    async fn join_stopping(
        &self,
        services: &mut BTreeMap<ServiceKey, ManagedService>,
    ) -> Vec<(ServiceKey, bool)> {
        let stopping: Vec<_> = services
            .iter()
            .filter_map(|(key, managed)| Some((key.clone(), managed.stop_by?)))
            .collect();
        let mut stops = Vec::with_capacity(stopping.len());
        for (key, stop_by) in stopping {
            let Some(managed) = services.get_mut(&key) else {
                continue;
            };
            match tokio::time::timeout_at(stop_by, &mut managed.task).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    tracing::warn!(
                        reason = "service_task_failed",
                        "extension service task failed"
                    );
                }
                Err(_) => {
                    tracing::warn!(
                        reason = "service_stop_timeout",
                        "extension service did not stop in time"
                    );
                    stops.push((key, false));
                    continue;
                }
            }
            // Only this owner's proof counts. A retry may already have finished
            // the cleanup that its task left behind, and a retained row with the
            // same key can belong to another one.
            let progress = managed.cleanup_proof.get();
            if progress == CleanupProgress::Unknown {
                self.failed_stops.lock().await.insert(key.clone());
            }
            services.remove(&key);
            stops.push((key, progress == CleanupProgress::Proven));
        }
        stops
    }

    /// While this is held no pass can end. Every pass needs the lock after it
    /// has asked the obsolete services to stop.
    #[cfg(test)]
    pub(crate) async fn hold_passes(&self) -> impl Drop + '_ {
        self.pending_histories.lock().await
    }

    #[cfg(test)]
    async fn retry_retained_cleanup(&self) -> Result<(), ProjectSnapshotError> {
        if self.retry_retained_cleanup_keys().await.is_empty() {
            Ok(())
        } else {
            Err(ProjectSnapshotError::CleanupIncomplete)
        }
    }

    async fn retry_retained_cleanup_keys(&self) -> BTreeSet<ServiceKey> {
        let retained = std::mem::take(&mut *self.retained_cleanup.lock().await);
        let mut failed = Vec::new();
        for mut retained in retained {
            if retained.authority.cleanup().await {
                retained.cleanup_proof.set(CleanupProgress::Proven);
            } else {
                failed.push(retained);
            }
        }
        let mut keys: BTreeSet<_> = failed.iter().map(|row| row.key.clone()).collect();
        self.retained_cleanup.lock().await.extend(failed);
        keys.extend(self.failed_stops.lock().await.iter().cloned());
        keys
    }

    fn spawn_managed(
        &self,
        activation: ServiceActivation,
        history: Arc<std::sync::Mutex<RestartHistory>>,
        generation: u64,
    ) -> ManagedService {
        let descriptor = ServiceDescriptor::from_activation(&activation, generation);
        let key = RuntimeStatusCache::key(&activation);
        // A shutdown reaches it at once, also while a pass waits for something.
        let cancel = self.cancel.child_token();
        let task_cancel = cancel.clone();
        let stop_reason = Arc::new(std::sync::Mutex::new(ShutdownReason::DaemonStopping));
        let task_stop_reason = Arc::clone(&stop_reason);
        let lifecycle = Arc::clone(&self.lifecycle);
        let status = self.status.clone();
        let epoch = Uuid::new_v4();
        let replay_floor = lifecycle.current_sequence();
        let scope = activation_scope(&activation);
        let task_history = Arc::clone(&history);
        let cleanup_proof = CleanupProof::new(&key.package_id, &self.activity);
        let task_cleanup_proof = Arc::clone(&cleanup_proof);
        let retained_cleanup = Arc::clone(&self.retained_cleanup);
        let task = tokio::spawn(async move {
            let Some(mut authority) = run_service_with_epoch(
                activation,
                lifecycle,
                task_cancel,
                status,
                epoch,
                replay_floor,
                scope,
                task_stop_reason,
                task_history,
            )
            .await
            else {
                task_cleanup_proof.set(CleanupProgress::Proven);
                return;
            };

            // The task that owns the completed service immediately consumes
            // the one promised exceptional retry. A still-failed authority is
            // transferred into supervisor-owned retention before this task can
            // complete, so no JoinHandle can hide a surviving process group.
            if authority.cleanup().await {
                task_cleanup_proof.set(CleanupProgress::Proven);
            } else {
                let mut retained = retained_cleanup.lock().await;
                retained.push(RetainedCleanup {
                    key,
                    authority,
                    cleanup_proof: Arc::clone(&task_cleanup_proof),
                });
                task_cleanup_proof.set(CleanupProgress::Retained);
            }
        });
        ManagedService {
            descriptor,
            cancel,
            stop_reason,
            stop_by: None,
            history,
            cleanup_proof,
            task,
        }
    }

    async fn run_pass(
        &self,
        config_dir: &Path,
        projects: &HashSet<Uuid>,
        services: &mut BTreeMap<ServiceKey, ManagedService>,
    ) -> Result<ReconcileReport, ProjectSnapshotError> {
        // Incomplete cleanup blocks only that key's replacement; every other
        // obsolete owner still has to stop, even when this retry fails.
        let mut unproven = self.retry_retained_cleanup_keys().await;
        // Both come before the registry read: the pass must count by then (see
        // `ServiceActivityLedger`), and what it reads must contain the change
        // behind every reset it knows. A later reset is for a later pass.
        let _pass = self.activity.begin_pass();
        let generations = self
            .generations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let generation =
            |package_id: &str| generations.get(package_id).copied().unwrap_or_default();
        let (revision, activations) = self.load_activations(config_dir, projects).await?;
        let mut desired = BTreeMap::new();
        for activation in activations {
            let key = ServiceKey {
                package_id: activation.package_id.clone(),
                service_id: activation.service_id.clone(),
            };
            desired.insert(key, activation);
        }

        // Start every obsolete owner's bounded cleanup before joining one.
        let mut histories = Vec::new();
        for (key, managed) in services.iter_mut() {
            if managed.stop_by.is_some() {
                continue;
            }
            let generation = generation(&key.package_id);
            let activation = desired.get(key);
            if activation.is_some_and(|activation| {
                managed.descriptor
                    == ServiceDescriptor::from_activation(activation, generation.number)
            }) {
                continue;
            }
            let reset = managed.descriptor.generation != generation.number;
            let reason = if activation.is_none()
                || (reset && generation.reason == Some(ActivationReset::Disabled))
            {
                ShutdownReason::Disabled
            } else {
                ShutdownReason::Reconfigure
            };
            request_service_stop(managed, reason);
            histories.push((
                key.clone(),
                PendingRestartHistory {
                    package_digest: managed.descriptor.package_digest.clone(),
                    generation: managed.descriptor.generation,
                    history: Arc::clone(&managed.history),
                },
            ));
        }
        self.pending_histories.lock().await.extend(histories);
        let mut stopped_packages = BTreeSet::new();
        for (key, proven) in self.join_stopping(services).await {
            if proven {
                stopped_packages.insert(key.package_id);
            } else {
                unproven.insert(key);
            }
        }
        // Restart history survives a changed scope and a delayed cleanup, but
        // not a disabled service, a new digest or a reset that ends it.
        self.pending_histories.lock().await.retain(|key, pending| {
            pending.generation >= generation(&key.package_id).history
                && desired
                    .get(key)
                    .is_some_and(|activation| pending.package_digest == activation.package_digest)
        });

        let desired_keys = desired
            .keys()
            .chain(unproven.iter())
            .cloned()
            .collect::<HashSet<_>>();
        self.status.retain_only(&desired_keys);

        let mut owned: BTreeSet<_> = services.keys().chain(unproven.iter()).cloned().collect();
        let mut incomplete_packages: BTreeSet<_> =
            unproven.iter().map(|key| key.package_id.clone()).collect();
        for (key, activation) in desired {
            if services.contains_key(&key) || unproven.contains(&key) {
                continue;
            }
            if self.cancel.is_cancelled() {
                return Err(ProjectSnapshotError::SupervisorUnavailable);
            }
            if !admit_owner_key(&mut owned, &key) {
                incomplete_packages.insert(key.package_id);
                continue;
            }
            let history = self
                .pending_histories
                .lock()
                .await
                .remove(&key)
                .map(|pending| pending.history)
                .unwrap_or_default();
            // Minting the immutable epoch and floor happens in this exact
            // production spawn path before reconciliation acknowledges a
            // project-snapshot change.
            let generation = generation(&key.package_id).number;
            services.insert(key, self.spawn_managed(activation, history, generation));
        }
        *self
            .reconciled_revision
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(revision);
        Ok(ReconcileReport {
            revision,
            stopped_packages,
            incomplete_packages,
        })
    }

    async fn run_reconciliation(
        self: Arc<Self>,
        config_dir: PathBuf,
        mut projects: HashSet<Uuid>,
        mut command_rx: mpsc::Receiver<ReconcileCommand>,
    ) {
        let mut services = BTreeMap::new();
        let mut retry = ReconcileRetry::default();
        // The first pass and every retry answer nobody.
        let mut completed: Option<oneshot::Sender<_>> = None;
        loop {
            let result = self.run_pass(&config_dir, &projects, &mut services).await;
            retry.completed(
                result
                    .as_ref()
                    .is_ok_and(|report| report.complete().is_ok()),
            );
            if let Some(completed) = completed.take() {
                let _ = completed.send(result);
            }
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => break,
                () = wait_reconcile_retry(retry.at) => {}
                command = command_rx.recv() => {
                    let Some(command) = command else { break };
                    if let Some(changed) = command.projects {
                        projects = changed;
                    }
                    completed = Some(command.completed);
                }
            }
        }
        // Every service saw the cancellation at once, so the cleanups run side
        // by side.
        for managed in services.values_mut() {
            request_service_stop(managed, ShutdownReason::DaemonStopping);
        }
        self.join_stopping(&mut services).await;
    }

    pub(crate) async fn shutdown(&self) {
        self.cancel.cancel();
        let mut root_task = self.root_task.lock().await;
        if let Some(task) = root_task.as_mut() {
            match tokio::time::timeout(SUPERVISOR_SHUTDOWN_TIMEOUT, task).await {
                Ok(_) => *root_task = None,
                // Never abort the owner task: dropping its nested JoinHandles
                // would detach native processes. The daemon still has turns to
                // save and must not wait for it any longer.
                Err(_) => tracing::warn!(
                    reason = "supervisor_shutdown_timeout",
                    "extension supervisor shutdown exceeded its deadline; retaining cleanup ownership"
                ),
            }
        }
        drop(root_task);

        let retained = std::mem::take(&mut *self.retained_cleanup.lock().await);
        let mut retries = JoinSet::new();
        let mut keys = HashMap::new();
        for mut retained in retained {
            let key = retained.key.clone();
            let task = retries.spawn(async move {
                if retained.authority.cleanup().await {
                    retained.cleanup_proof.set(CleanupProgress::Proven);
                    None
                } else {
                    Some(retained)
                }
            });
            keys.insert(task.id(), key);
        }
        while let Some(result) = retries.join_next_with_id().await {
            match result {
                Ok((id, retained)) => {
                    keys.remove(&id);
                    if let Some(retained) = retained {
                        self.retained_cleanup.lock().await.push(retained);
                    }
                }
                Err(error) => {
                    if let Some(key) = keys.remove(&error.id()) {
                        self.failed_stops.lock().await.insert(key);
                    }
                }
            }
        }
        // Each authority performs one independently bounded group retry. Never
        // wrap this owner set in a timeout whose cancellation would drop and
        // detach the remaining native children.
    }
}

impl ServiceActivity for ExtensionSupervisor {
    fn snapshot(&self, package_id: &str) -> ActivitySnapshot {
        self.activity.snapshot(package_id)
    }
}

struct SensitiveValue(Vec<u8>);

impl std::fmt::Debug for SensitiveValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("<redacted>")
    }
}

impl SensitiveValue {
    fn as_os_str(&self) -> &OsStr {
        OsStr::from_bytes(&self.0)
    }

    fn duplicate_for_redaction(&self) -> Self {
        Self(self.0.clone())
    }
}

impl Drop for SensitiveValue {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvironmentError {
    MissingOrdinary,
    MissingSecret,
    InvalidName,
}

fn resolve_environment(
    activation: &ServiceActivation,
    mut source: impl FnMut(&OsStr) -> Option<OsString>,
) -> Result<Vec<(String, SensitiveValue)>, EnvironmentError> {
    let mut resolved =
        Vec::with_capacity(activation.environment.len() + activation.secret_bindings.len());
    for name in &activation.environment {
        if !valid_child_environment_name(name) || reserved_child_environment_name(name) {
            return Err(EnvironmentError::InvalidName);
        }
        let value = source(OsStr::new(name)).ok_or(EnvironmentError::MissingOrdinary)?;
        resolved.push((name.clone(), SensitiveValue(value.into_vec())));
    }
    for SecretBinding {
        target_env,
        reference,
    } in &activation.secret_bindings
    {
        if !valid_child_environment_name(target_env) || reserved_child_environment_name(target_env)
        {
            return Err(EnvironmentError::InvalidName);
        }
        let source_name = env_secret_source(reference).ok_or(EnvironmentError::InvalidName)?;
        let value = source(OsStr::new(source_name)).ok_or(EnvironmentError::MissingSecret)?;
        resolved.push((target_env.clone(), SensitiveValue(value.into_vec())));
    }
    Ok(resolved)
}

struct AssignedRoots {
    data: PathBuf,
    cache: PathBuf,
    temp: PathBuf,
    _data_handle: File,
    _cache_handle: File,
    temp_handle: File,
    service_temp_handle: File,
    connection_name: CString,
}

#[cfg(target_os = "linux")]
fn same_device_identity(opened: u64, named: libc::dev_t) -> bool {
    opened == named
}

#[cfg(target_os = "macos")]
fn same_device_identity(opened: u64, named: libc::dev_t) -> bool {
    opened == named as u64
}

fn assigned_roots(
    config_dir: &Path,
    package_id: &str,
    service_id: &str,
    connection_id: Uuid,
) -> io::Result<AssignedRoots> {
    let canonical_config = fs::canonicalize(config_dir)?;
    let config = File::open(&canonical_config)?;
    let extensions = open_existing_dir_at(&config, "extensions")?;
    let state = open_or_create_private_dir_at(&extensions, "state")?;
    let package = open_or_create_private_dir_at(&state, package_id)?;
    let data_handle = open_or_create_private_dir_at(&package, "data")?;
    let cache_handle = open_or_create_private_dir_at(&package, "cache")?;
    let tmp = open_or_create_private_dir_at(&package, "tmp")?;
    let service_temp_handle = open_or_create_private_dir_at(&tmp, service_id)?;
    let connection_name = CString::new(connection_id.to_string())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid connection id"))?;
    let temp_handle = open_or_create_private_dir_at_cstr(&service_temp_handle, &connection_name)?;

    let state_path = canonical_config.join("extensions/state");
    let data_path = state_path.join(package_id).join("data");
    let cache_path = state_path.join(package_id).join("cache");
    let temp_path = state_path
        .join(package_id)
        .join("tmp")
        .join(service_id)
        .join(connection_name.to_string_lossy().as_ref());
    for (path, handle) in [
        (&data_path, &data_handle),
        (&cache_path, &cache_handle),
        (&temp_path, &temp_handle),
    ] {
        let canonical = fs::canonicalize(path)?;
        if !canonical.starts_with(&state_path)
            || canonical != *path
            || !same_open_generation(handle, path)?
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unsafe assigned root",
            ));
        }
    }

    // Linux names inherited descriptors; macOS names the retained device/file
    // identities through volfs. Neither child path reopens the mutable registry
    // pathname after this validation, so replacement cannot redirect a root.
    Ok(AssignedRoots {
        data: assigned_directory_path(&data_handle)?,
        cache: assigned_directory_path(&cache_handle)?,
        temp: assigned_directory_path(&temp_handle)?,
        _data_handle: data_handle,
        _cache_handle: cache_handle,
        temp_handle,
        service_temp_handle,
        connection_name,
    })
}

fn open_or_create_private_dir_at_cstr(parent: &File, name: &CStr) -> io::Result<File> {
    // SAFETY: parent is a live directory descriptor and name is NUL-terminated.
    let result = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) };
    if result != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    let directory = open_dir_at_cstr(parent, name)?;
    validate_private_dir(directory)
}

fn assigned_directory_path(directory: &File) -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        Ok(PathBuf::from(format!(
            "/proc/self/fd/{}",
            directory.as_raw_fd()
        )))
    }
    #[cfg(target_os = "macos")]
    {
        macos_file_id_path(directory)
    }
}

fn same_open_generation(handle: &File, path: &Path) -> io::Result<bool> {
    let opened = handle.metadata()?;
    let named = fs::metadata(path)?;
    Ok(opened.dev() == named.dev() && opened.ino() == named.ino())
}

#[cfg(unix)]
fn open_existing_dir_at(parent: &File, name: &str) -> io::Result<File> {
    open_dir_at(parent, name).and_then(validate_private_or_registry_dir)
}

fn open_or_create_private_dir_at(parent: &File, name: &str) -> io::Result<File> {
    let name = CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid directory name"))?;
    open_or_create_private_dir_at_cstr(parent, &name)
}

#[cfg(unix)]
fn open_dir_at(parent: &File, name: &str) -> io::Result<File> {
    let name = std::ffi::CString::new(name)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid directory name"))?;
    open_dir_at_cstr(parent, &name)
}

#[cfg(unix)]
fn open_dir_at_cstr(parent: &File, name: &std::ffi::CStr) -> io::Result<File> {
    // SAFETY: parent is live, name is NUL-terminated, and successful ownership
    // transfers exactly once into File.
    let descriptor = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a fresh owned descriptor.
    Ok(unsafe { std::os::fd::FromRawFd::from_raw_fd(descriptor) })
}

#[cfg(unix)]
fn validate_private_or_registry_dir(directory: File) -> io::Result<File> {
    if !directory.metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a directory",
        ));
    }
    Ok(directory)
}

#[cfg(unix)]
fn validate_private_dir(directory: File) -> io::Result<File> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = directory.metadata()?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe assigned root",
        ));
    }
    Ok(directory)
}

struct DirectoryStream(*mut libc::DIR);

impl Drop for DirectoryStream {
    fn drop(&mut self) {
        // SAFETY: this guard exclusively owns the stream returned by fdopendir.
        unsafe { libc::closedir(self.0) };
    }
}

fn make_owner_writable(directory: &File) -> io::Result<()> {
    let mode = directory.metadata()?.mode() & 0o7777;
    if mode & 0o700 != 0o700 {
        // SAFETY: only the already-opened no-follow temp directory is changed.
        if unsafe { libc::fchmod(directory.as_raw_fd(), (mode | 0o700) as libc::mode_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn remove_directory_contents(directory: &File) -> io::Result<()> {
    make_owner_writable(directory)?;
    let duplicate = unsafe { libc::fcntl(directory.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if duplicate < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: duplicate is a fresh readable directory descriptor. fdopendir
    // takes ownership on success.
    let raw = unsafe { libc::fdopendir(duplicate) };
    if raw.is_null() {
        // SAFETY: fdopendir did not take ownership on failure.
        unsafe { libc::close(duplicate) };
        return Err(io::Error::last_os_error());
    }
    let stream = DirectoryStream(raw);
    // dup shares the captured descriptor's directory offset. A failed cleanup
    // must revisit every row on its next pass instead of resuming past it.
    // SAFETY: stream owns the live directory stream returned above.
    unsafe { libc::rewinddir(stream.0) };
    loop {
        // SAFETY: stream owns a valid DIR pointer for this loop.
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() {
            break;
        }
        // SAFETY: d_name is NUL-terminated for this readdir row and is copied
        // before the next call can reuse the storage.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_owned();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let mut metadata = std::mem::MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: directory and name are live; metadata is writable.
        if unsafe {
            libc::fstatat(
                directory.as_raw_fd(),
                name.as_ptr(),
                metadata.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ENOENT) {
                continue;
            }
            return Err(error);
        }
        // SAFETY: fstatat initialized metadata on success.
        let metadata = unsafe { metadata.assume_init() };
        if metadata.st_mode & libc::S_IFMT == libc::S_IFDIR {
            let child = open_dir_at_cstr(directory, &name)?;
            remove_directory_contents(&child)?;
            let opened = child.metadata()?;
            let mut named = std::mem::MaybeUninit::<libc::stat>::zeroed();
            // SAFETY: same validated descriptor-relative lookup as above.
            if unsafe {
                libc::fstatat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    named.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: fstatat initialized named on success.
            let named = unsafe { named.assume_init() };
            if !same_device_identity(opened.dev(), named.st_dev) || opened.ino() != named.st_ino {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "temp generation changed during cleanup",
                ));
            }
            // SAFETY: the verified name is relative to the retained parent.
            if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) }
                != 0
            {
                return Err(io::Error::last_os_error());
            }
        } else {
            // SAFETY: unlinkat removes only this non-directory row beneath the
            // retained temp descriptor and never follows a symlink.
            if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) } != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ENOENT) {
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

fn cleanup_temp_root(roots: &AssignedRoots) -> bool {
    if remove_directory_contents(&roots.temp_handle).is_err() {
        return false;
    }
    let opened = match roots.temp_handle.metadata() {
        Ok(metadata) => metadata,
        Err(_) => return false,
    };
    let mut named = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: the parent descriptor and connection name remain live.
    if unsafe {
        libc::fstatat(
            roots.service_temp_handle.as_raw_fd(),
            roots.connection_name.as_ptr(),
            named.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return false;
    }
    // SAFETY: fstatat initialized named on success.
    let named = unsafe { named.assume_init() };
    if !same_device_identity(opened.dev(), named.st_dev) || opened.ino() != named.st_ino {
        return false;
    }
    // SAFETY: the verified empty connection root is removed relative to its
    // retained parent descriptor.
    unsafe {
        libc::unlinkat(
            roots.service_temp_handle.as_raw_fd(),
            roots.connection_name.as_ptr(),
            libc::AT_REMOVEDIR,
        ) == 0
    }
}

fn cleanup_temp_root_accounted(
    roots: &AssignedRoots,
    status: &RuntimeStatusCache,
    activation: &ServiceActivation,
) -> bool {
    let cleaned = cleanup_temp_root(roots);
    if !cleaned {
        status.record_temp_cleanup_failure(activation);
    }
    cleaned
}

#[derive(Debug, Clone, Default)]
struct DiagnosticStats {
    input_bytes: u64,
    retained_lines: u64,
    discarded_bytes: u64,
    truncated_lines: u64,
    redactions: u64,
}

#[derive(Default)]
struct DiagnosticState {
    lines: VecDeque<Vec<u8>>,
    retained_bytes: usize,
    stats: DiagnosticStats,
}

type SharedDiagnostics = Arc<std::sync::Mutex<DiagnosticState>>;

#[derive(Debug)]
struct QueuedEvent {
    event: LifecycleEvent,
    encoded_bytes: usize,
}

#[derive(Debug)]
enum HostControl {
    Shutdown(Shutdown),
    Reset(Reset),
    Lag(Lag),
    Ping(Ping),
}

#[derive(Default)]
struct PendingControls {
    shutdown: Option<Shutdown>,
    reset: Option<Reset>,
    lag: Option<Lag>,
    ping: Option<Ping>,
}

#[derive(Default)]
struct ControlLane {
    pending: std::sync::Mutex<PendingControls>,
    notify: Notify,
    lag_total: AtomicU64,
}

impl ControlLane {
    fn lag(&self, first: Sequence, last: Sequence, count: u64, replay_available: bool) {
        self.lag_total.fetch_add(count, Ordering::Relaxed);
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if pending.shutdown.is_some() || pending.reset.is_some() {
            return;
        }
        match pending.lag.as_mut() {
            Some(lag) => {
                lag.first_lost = Sequence(lag.first_lost.0.min(first.0));
                lag.last_lost = Sequence(lag.last_lost.0.max(last.0));
                lag.lost_count = lag.lost_count.saturating_add(count);
                lag.replay_available |= replay_available;
            }
            None => {
                pending.lag = Some(Lag {
                    protocol: ProtocolName,
                    version: ProtocolV1,
                    frame: LagFrame,
                    first_lost: first,
                    last_lost: last,
                    lost_count: count,
                    replay_available,
                });
            }
        }
        drop(pending);
        self.notify.notify_one();
    }

    #[allow(dead_code)]
    fn reset(&self, reset: Reset) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if pending.shutdown.is_none() {
            pending.reset = Some(reset);
            pending.lag = None;
        }
        drop(pending);
        self.notify.notify_one();
    }

    fn ping(&self, nonce: Uuid) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if pending.shutdown.is_none() {
            pending.ping = Some(Ping {
                protocol: ProtocolName,
                version: ProtocolV1,
                frame: PingFrame,
                nonce,
            });
        }
        drop(pending);
        self.notify.notify_one();
    }

    fn shutdown(&self, reason: ShutdownReason) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.shutdown = Some(Shutdown {
            protocol: ProtocolName,
            version: ProtocolV1,
            frame: ShutdownFrame,
            reason,
        });
        pending.reset = None;
        pending.lag = None;
        pending.ping = None;
        drop(pending);
        self.notify.notify_one();
    }

    fn pop(&self) -> Option<HostControl> {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending
            .shutdown
            .take()
            .map(HostControl::Shutdown)
            .or_else(|| pending.reset.take().map(HostControl::Reset))
            .or_else(|| pending.lag.take().map(HostControl::Lag))
            .or_else(|| pending.ping.take().map(HostControl::Ping))
    }
}

fn pong_deadline_after_ping_write() -> tokio::time::Instant {
    tokio::time::Instant::now() + HEARTBEAT_TIMEOUT
}

fn activation_scope(activation: &ServiceActivation) -> ActivationScope {
    ActivationScope {
        global: activation.effective_global,
        projects: activation.effective_projects.clone(),
    }
}

fn eligible_events(
    attach: &LifecycleAttach,
    scope: &ActivationScope,
    subscriptions: &[LifecycleEventKind],
    replay_floor: Sequence,
) -> Vec<LifecycleEvent> {
    attach
        .retained
        .iter()
        .filter(|event| {
            scope.eligible(event)
                && subscriptions.contains(&event.kind)
                && (event.sequence.0 > replay_floor.0
                    || event.kind == LifecycleEventKind::DaemonStarted)
        })
        .cloned()
        .collect()
}

fn reset_frame(reason: ResetReason, eligible: &[LifecycleEvent]) -> Reset {
    Reset {
        protocol: ProtocolName,
        version: ProtocolV1,
        frame: ResetFrame,
        reason,
        oldest_available: eligible.first().map(|event| event.sequence),
        latest_available: eligible.last().map(|event| event.sequence),
    }
}

fn replay_plan(
    resume: Option<&ResumeCursor>,
    boot_id: Uuid,
    epoch: Uuid,
    replay_floor: Sequence,
    eligible: &[LifecycleEvent],
) -> (Option<Reset>, Vec<LifecycleEvent>) {
    let Some(resume) = resume else {
        return (None, eligible.to_vec());
    };
    let reason = if resume.daemon_boot_id != boot_id {
        Some(ResetReason::BootChanged)
    } else if resume.activation_epoch != epoch || resume.after_sequence.0 < replay_floor.0 {
        Some(ResetReason::ActivationChanged)
    } else if !eligible
        .iter()
        .any(|event| event.sequence == resume.after_sequence)
    {
        let oldest = eligible
            .first()
            .map_or(attach_floor(replay_floor), |event| event.sequence.0);
        Some(if resume.after_sequence.0 < oldest {
            ResetReason::RetentionExceeded
        } else {
            ResetReason::InvalidCursor
        })
    } else {
        None
    };
    match reason {
        Some(reason) => (Some(reset_frame(reason, eligible)), Vec::new()),
        None => (
            None,
            eligible
                .iter()
                .filter(|event| event.sequence.0 > resume.after_sequence.0)
                .cloned()
                .collect(),
        ),
    }
}

const fn attach_floor(floor: Sequence) -> u64 {
    floor.0.saturating_add(1)
}

#[derive(Default)]
struct AckLedger {
    pending: VecDeque<u64>,
    last_ack: Option<u64>,
}

impl AckLedger {
    fn record_sent(&mut self, sequence: Sequence) -> Result<(), ()> {
        if self.pending.len() >= ACK_WINDOW_MAX
            || self
                .pending
                .back()
                .is_some_and(|previous| *previous >= sequence.0)
        {
            return Err(());
        }
        self.pending.push_back(sequence.0);
        Ok(())
    }

    fn acknowledge(&mut self, sequence: Sequence) -> Result<(), ()> {
        if self.last_ack.is_some_and(|last| sequence.0 <= last)
            || !self.pending.contains(&sequence.0)
        {
            return Err(());
        }
        self.last_ack = Some(sequence.0);
        while self
            .pending
            .front()
            .is_some_and(|pending| *pending <= sequence.0)
        {
            self.pending.pop_front();
        }
        Ok(())
    }

    fn is_full(&self) -> bool {
        self.pending.len() >= ACK_WINDOW_MAX
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachError {
    Cancelled,
    Timeout,
    ProtocolViolation,
}

type ChildStatusProjection = (RuntimeState, Option<RuntimeReason>);

fn child_status_projection(child_status: &ServiceStatus) -> ChildStatusProjection {
    let state = match child_status.state {
        ServiceStatusState::Ready => RuntimeState::Healthy,
        ServiceStatusState::Degraded => RuntimeState::Degraded,
    };
    let reason = (state == RuntimeState::Degraded).then_some(match child_status.code {
        ServiceStatusCode::ExternalUnavailable => RuntimeReason::ExternalUnavailable,
        ServiceStatusCode::ConfigurationMissing => RuntimeReason::ConfigurationMissing,
        ServiceStatusCode::RateLimited => RuntimeReason::RateLimited,
        ServiceStatusCode::Unknown => RuntimeReason::ChildUnknown,
    });
    (state, reason)
}

fn validate_attach_child_frame(
    frame: ChildFrame,
    ledger: &mut AckLedger,
    child_status: &mut Option<ChildStatusProjection>,
    status: &RuntimeStatusCache,
    activation: &ServiceActivation,
) -> Result<(), AttachError> {
    match frame {
        ChildFrame::Ack(ack) => {
            ledger
                .acknowledge(ack.sequence)
                .map_err(|_| AttachError::ProtocolViolation)?;
            status.update_ack(activation, ack.sequence);
            Ok(())
        }
        // Status is legal immediately after ready. Keep only the newest closed
        // projection and publish it once replay/live attach is complete, so a
        // long replay neither lies about readiness nor loses degraded state.
        ChildFrame::Status(frame) => {
            *child_status = Some(child_status_projection(&frame));
            Ok(())
        }
        ChildFrame::Pong(_) | ChildFrame::ShutdownComplete(_) => {
            Err(AttachError::ProtocolViolation)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn wait_attach_child_frame<R: AsyncBufRead + Unpin>(
    stdout: &mut R,
    frame_buffer: &mut Vec<u8>,
    ledger: &mut AckLedger,
    child_status: &mut Option<ChildStatusProjection>,
    status: &RuntimeStatusCache,
    activation: &ServiceActivation,
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
) -> Result<(), AttachError> {
    tokio::select! {
        _ = cancel.cancelled() => Err(AttachError::Cancelled),
        _ = tokio::time::sleep_until(deadline) => Err(AttachError::Timeout),
        frame = read_frame_buffered::<ChildFrame, _>(stdout, frame_buffer) => {
            let frame = frame.map_err(|_| AttachError::ProtocolViolation)?;
            validate_attach_child_frame(frame, ledger, child_status, status, activation)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn write_attach_frame<W, R, T>(
    stdin: &mut W,
    stdout: &mut R,
    frame_buffer: &mut Vec<u8>,
    frame: &T,
    sent_sequence: Option<Sequence>,
    ledger: &mut AckLedger,
    child_status: &mut Option<ChildStatusProjection>,
    status: &RuntimeStatusCache,
    activation: &ServiceActivation,
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
) -> Result<(), AttachError>
where
    W: AsyncWrite + Unpin,
    R: AsyncBufRead + Unpin,
    T: Serialize,
{
    if sent_sequence.is_some() {
        while ledger.is_full() {
            wait_attach_child_frame(
                stdout,
                frame_buffer,
                ledger,
                child_status,
                status,
                activation,
                cancel,
                deadline,
            )
            .await?;
        }
    }
    let write = write_frame(stdin, frame);
    tokio::pin!(write);
    let mut deferred_ack = None;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return Err(AttachError::Cancelled),
            _ = tokio::time::sleep_until(deadline) => return Err(AttachError::Timeout),
            result = &mut write => {
                result.map_err(|_| AttachError::ProtocolViolation)?;
                if let Some(sequence) = sent_sequence {
                    // A sequence becomes authoritative only after the complete
                    // event frame write succeeds. A child ACK that raced that
                    // completion remains non-authoritative until this point.
                    ledger
                        .record_sent(sequence)
                        .map_err(|_| AttachError::ProtocolViolation)?;
                    if let Some(acknowledged) = deferred_ack {
                        ledger
                            .acknowledge(acknowledged)
                            .map_err(|_| AttachError::ProtocolViolation)?;
                        status.update_ack(activation, acknowledged);
                    }
                }
                return Ok(());
            },
            child = read_frame_buffered::<ChildFrame, _>(stdout, frame_buffer) => {
                let child = child.map_err(|_| AttachError::ProtocolViolation)?;
                match child {
                    ChildFrame::Ack(ack)
                        if sent_sequence == Some(ack.sequence)
                            && deferred_ack.is_none()
                            && ledger
                                .last_ack
                                .is_none_or(|last| ack.sequence.0 > last) =>
                    {
                        // The child may have read the pipe before Tokio polls a
                        // now-complete write. Buffer only the exact in-flight
                        // sequence, never publish it, and validate it through
                        // the sent ledger after successful write completion.
                        deferred_ack = Some(ack.sequence);
                    }
                    child => validate_attach_child_frame(
                        child,
                        ledger,
                        child_status,
                        status,
                        activation,
                    )?,
                }
            }
        }
    }
}

fn try_reserve_bytes(bytes: &AtomicUsize, amount: usize) -> bool {
    let mut current = bytes.load(Ordering::Acquire);
    loop {
        let Some(next) = current.checked_add(amount) else {
            return false;
        };
        if next > OUTBOUND_MAX_BYTES {
            return false;
        }
        match bytes.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn feed_live_events(
    dispatcher: Arc<LifecycleDispatcher>,
    mut live: broadcast::Receiver<LifecycleEvent>,
    boundary: Sequence,
    scope: ActivationScope,
    subscriptions: Vec<LifecycleEventKind>,
    tx: mpsc::Sender<QueuedEvent>,
    queued_bytes: Arc<AtomicUsize>,
    controls: Arc<ControlLane>,
    cancel: CancellationToken,
) {
    let mut last_seen = boundary.0;
    loop {
        let event = tokio::select! {
            _ = cancel.cancelled() => break,
            event = live.recv() => event,
        };
        match event {
            Ok(event) => {
                last_seen = event.sequence.0;
                if event.sequence.0 <= boundary.0
                    || !scope.eligible(&event)
                    || !subscriptions.contains(&event.kind)
                {
                    continue;
                }
                let Ok(encoded) = encode_frame(&event) else {
                    continue;
                };
                let encoded_bytes = encoded.len();
                if !try_reserve_bytes(&queued_bytes, encoded_bytes) {
                    let replay_available = dispatcher.replay_available(
                        &scope,
                        &subscriptions,
                        event.sequence,
                        event.sequence,
                    );
                    controls.lag(event.sequence, event.sequence, 1, replay_available);
                    continue;
                }
                match tx.try_send(QueuedEvent {
                    event,
                    encoded_bytes,
                }) {
                    Ok(()) => {}
                    Err(error) => {
                        queued_bytes.fetch_sub(encoded_bytes, Ordering::AcqRel);
                        let event = error.into_inner().event;
                        let replay_available = dispatcher.replay_available(
                            &scope,
                            &subscriptions,
                            event.sequence,
                            event.sequence,
                        );
                        controls.lag(event.sequence, event.sequence, 1, replay_available);
                    }
                }
            }
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                let first = Sequence(last_seen.saturating_add(1));
                let last = Sequence(last_seen.saturating_add(skipped));
                last_seen = last.0;
                let replay_available =
                    dispatcher.replay_available(&scope, &subscriptions, first, last);
                controls.lag(first, last, skipped, replay_available);
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

async fn write_control(
    writer: &mut (impl AsyncWrite + Unpin),
    control: &HostControl,
) -> Result<(), ()> {
    match control {
        HostControl::Shutdown(frame) => write_frame(writer, frame).await,
        HostControl::Reset(frame) => write_frame(writer, frame).await,
        HostControl::Lag(frame) => write_frame(writer, frame).await,
        HostControl::Ping(frame) => write_frame(writer, frame).await,
    }
}

fn redact_exact(mut input: Vec<u8>, values: &[SensitiveValue]) -> (Vec<u8>, u64) {
    let mut redactions = 0_u64;
    for value in values.iter().filter(|value| !value.0.is_empty()) {
        let mut cursor = 0;
        while cursor + value.0.len() <= input.len() {
            let Some(relative) = input[cursor..]
                .windows(value.0.len())
                .position(|window| window == value.0)
            else {
                break;
            };
            let start = cursor + relative;
            input.splice(start..start + value.0.len(), b"<redacted>".iter().copied());
            redactions = redactions.saturating_add(1);
            cursor = start + b"<redacted>".len();
        }
    }
    (input, redactions)
}

fn retain_diagnostic_line(state: &mut DiagnosticState, line: Vec<u8>, values: &[SensitiveValue]) {
    let (line, redactions) = redact_exact(line, values);
    state.stats.redactions = state.stats.redactions.saturating_add(redactions);
    let sanitized: Vec<u8> = String::from_utf8_lossy(&line)
        .bytes()
        .filter(|byte| !byte.is_ascii_control())
        .collect();
    while state.retained_bytes.saturating_add(sanitized.len()) > STDERR_RING_BYTES {
        let Some(evicted) = state.lines.pop_front() else {
            break;
        };
        state.retained_bytes = state.retained_bytes.saturating_sub(evicted.len());
        state.stats.discarded_bytes = state
            .stats
            .discarded_bytes
            .saturating_add(u64::try_from(evicted.len()).unwrap_or(u64::MAX));
    }
    if sanitized.len() > STDERR_RING_BYTES {
        state.stats.discarded_bytes = state
            .stats
            .discarded_bytes
            .saturating_add(u64::try_from(sanitized.len()).unwrap_or(u64::MAX));
        return;
    }
    state.retained_bytes = state.retained_bytes.saturating_add(sanitized.len());
    state.stats.retained_lines = state.stats.retained_lines.saturating_add(1);
    state.lines.push_back(sanitized);
}

async fn capture_stderr(
    mut stderr: ChildStderr,
    values: Vec<SensitiveValue>,
    shared: SharedDiagnostics,
) {
    let mut buffer = [0_u8; 4096];
    let mut line = Vec::with_capacity(STDERR_MAX_LINE);
    let mut dropping_line = false;
    let mut tokens_milli = u64::from(STDERR_BURST) * 1000;
    let mut replenished_at = tokio::time::Instant::now();
    loop {
        let read = match stderr.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => read,
            Err(_) => break,
        };
        {
            let mut state = shared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.stats.input_bytes = state
                .stats
                .input_bytes
                .saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
        }
        for byte in &buffer[..read] {
            if *byte == b'\n' {
                let now = tokio::time::Instant::now();
                let elapsed_ms = u64::try_from(now.duration_since(replenished_at).as_millis())
                    .unwrap_or(u64::MAX);
                tokens_milli = tokens_milli
                    .saturating_add(elapsed_ms.saturating_mul(u64::from(STDERR_RATE_PER_SECOND)))
                    .min(u64::from(STDERR_BURST) * 1000);
                replenished_at = now;
                let mut state = shared
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if dropping_line {
                    state.stats.truncated_lines = state.stats.truncated_lines.saturating_add(1);
                    dropping_line = false;
                    line.clear();
                } else if tokens_milli >= 1000 {
                    tokens_milli -= 1000;
                    retain_diagnostic_line(&mut state, std::mem::take(&mut line), &values);
                } else {
                    state.stats.discarded_bytes = state
                        .stats
                        .discarded_bytes
                        .saturating_add(u64::try_from(line.len()).unwrap_or(u64::MAX));
                    line.clear();
                }
            } else if dropping_line {
                let mut state = shared
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.stats.discarded_bytes = state.stats.discarded_bytes.saturating_add(1);
            } else if line.len() == STDERR_MAX_LINE {
                let mut state = shared
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.stats.discarded_bytes = state.stats.discarded_bytes.saturating_add(
                    u64::try_from(line.len())
                        .unwrap_or(u64::MAX)
                        .saturating_add(1),
                );
                dropping_line = true;
                line.clear();
            } else {
                line.push(*byte);
            }
        }
    }
    let mut state = shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if dropping_line {
        state.stats.truncated_lines = state.stats.truncated_lines.saturating_add(1);
    } else if !line.is_empty() {
        retain_diagnostic_line(&mut state, line, &values);
    }
}

async fn finish_diagnostics(
    mut task: JoinHandle<()>,
    diagnostics: &SharedDiagnostics,
) -> DiagnosticStats {
    if tokio::time::timeout(DIAGNOSTIC_JOIN_TIMEOUT, &mut task)
        .await
        .is_err()
    {
        task.abort();
        let _ = task.await;
    }
    diagnostics
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .stats
        .clone()
}

struct AttemptResult {
    reason: RuntimeReason,
    retained: Option<CleanupAuthority>,
    healthy_for: Duration,
}

#[cfg(test)]
async fn run_service_a2b(
    activation: ServiceActivation,
    lifecycle: Arc<LifecycleDispatcher>,
    cancel: CancellationToken,
    status: RuntimeStatusCache,
) -> Option<CleanupAuthority> {
    let epoch = Uuid::new_v4();
    let replay_floor = lifecycle.current_sequence();
    let scope = activation_scope(&activation);
    run_service_with_epoch(
        activation,
        lifecycle,
        cancel,
        status,
        epoch,
        replay_floor,
        scope,
        Arc::new(std::sync::Mutex::new(ShutdownReason::DaemonStopping)),
        Arc::new(std::sync::Mutex::new(RestartHistory::default())),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_service_with_epoch(
    activation: ServiceActivation,
    lifecycle: Arc<LifecycleDispatcher>,
    cancel: CancellationToken,
    status: RuntimeStatusCache,
    epoch: Uuid,
    replay_floor: Sequence,
    scope: ActivationScope,
    stop_reason: Arc<std::sync::Mutex<ShutdownReason>>,
    history: Arc<std::sync::Mutex<RestartHistory>>,
) -> Option<CleanupAuthority> {
    loop {
        let (restart_count, circuit_open, blocked_reason) = {
            let history = history
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                history.restart_count,
                history.circuit_open,
                history.blocked_reason,
            )
        };
        status.insert_starting(&activation, epoch, replay_floor, restart_count);
        if let Some(reason) = blocked_reason {
            status.update(
                &activation,
                if circuit_open {
                    RuntimeState::CircuitOpen
                } else {
                    RuntimeState::Unhealthy
                },
                None,
                None,
                Some(reason),
            );
            return None;
        }
        let attempt = run_service_once(
            &activation,
            Arc::clone(&lifecycle),
            epoch,
            replay_floor,
            scope.clone(),
            cancel.clone(),
            Arc::clone(&stop_reason),
            &status,
        )
        .await;
        if let Some(authority) = attempt.retained {
            return Some(authority);
        }
        if cancel.is_cancelled() || attempt.reason == RuntimeReason::Shutdown {
            return None;
        }
        if !activation.restart_on_failure {
            history
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .blocked_reason = Some(attempt.reason);
            status.update(
                &activation,
                RuntimeState::Unhealthy,
                None,
                None,
                Some(attempt.reason),
            );
            return None;
        }

        let delay = history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .failed(
                tokio::time::Instant::now(),
                attempt.healthy_for,
                attempt.reason,
            );
        let Some(delay) = delay else {
            status.update(
                &activation,
                RuntimeState::CircuitOpen,
                None,
                None,
                Some(attempt.reason),
            );
            return None;
        };
        status.update(
            &activation,
            RuntimeState::Backoff,
            None,
            None,
            Some(attempt.reason),
        );
        tokio::select! {
            _ = cancel.cancelled() => return None,
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_service_once(
    activation: &ServiceActivation,
    lifecycle: Arc<LifecycleDispatcher>,
    epoch: Uuid,
    replay_floor: Sequence,
    scope: ActivationScope,
    cancel: CancellationToken,
    stop_reason: Arc<std::sync::Mutex<ShutdownReason>>,
    status: &RuntimeStatusCache,
) -> AttemptResult {
    let immediate = |reason| AttemptResult {
        reason,
        retained: None,
        healthy_for: Duration::ZERO,
    };
    if !matches!(activation.startup_timeout.as_millis(), 100..=30_000) {
        status.update(
            activation,
            RuntimeState::Unhealthy,
            None,
            None,
            Some(RuntimeReason::ProtocolViolation),
        );
        return immediate(RuntimeReason::ProtocolViolation);
    }
    if cancel.is_cancelled() {
        status.update(
            activation,
            RuntimeState::Inactive,
            None,
            None,
            Some(RuntimeReason::Shutdown),
        );
        return immediate(RuntimeReason::Shutdown);
    }

    let connection_id = Uuid::new_v4();
    let roots = match assigned_roots(
        &activation.config_dir,
        &activation.package_id,
        &activation.service_id,
        connection_id,
    ) {
        Ok(roots) => roots,
        Err(_) => {
            status.update(
                activation,
                RuntimeState::Unhealthy,
                None,
                None,
                Some(RuntimeReason::RootUnavailable),
            );
            return immediate(RuntimeReason::RootUnavailable);
        }
    };
    let environment = match resolve_environment(activation, |name| std::env::var_os(name)) {
        Ok(environment) => environment,
        Err(error) => {
            let reason = match error {
                EnvironmentError::MissingOrdinary => RuntimeReason::EnvironmentMissing,
                EnvironmentError::MissingSecret => RuntimeReason::SecretMissing,
                EnvironmentError::InvalidName => RuntimeReason::InvalidEnvironment,
            };
            status.update(
                activation,
                RuntimeState::Unhealthy,
                None,
                None,
                Some(reason),
            );
            cleanup_temp_root_accounted(&roots, status, activation);
            return immediate(reason);
        }
    };
    let mut redaction_values: Vec<SensitiveValue> = environment
        .iter()
        .map(|(_, value)| value.duplicate_for_redaction())
        .collect();
    redaction_values.extend(
        [
            OsStr::new("/usr/bin:/bin"),
            activation.package_path.as_os_str(),
            roots.data.as_os_str(),
            roots.cache.as_os_str(),
            roots.temp.as_os_str(),
        ]
        .into_iter()
        .map(|value| SensitiveValue(value.as_bytes().to_vec())),
    );
    let mut child = match spawn_service(activation, &roots, &environment) {
        Ok(child) => child,
        Err(_) => {
            status.update(
                activation,
                RuntimeState::Unhealthy,
                None,
                None,
                Some(RuntimeReason::SpawnFailed),
            );
            cleanup_temp_root_accounted(&roots, status, activation);
            return immediate(RuntimeReason::SpawnFailed);
        }
    };
    drop(environment);
    let Some(pid) = child.id() else {
        status.update(
            activation,
            RuntimeState::Unhealthy,
            None,
            None,
            Some(RuntimeReason::SpawnFailed),
        );
        cleanup_temp_root_accounted(&roots, status, activation);
        return immediate(RuntimeReason::SpawnFailed);
    };
    let mut owner = ProcessGroupOwner::new(pid);
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let cleaned = terminate_process_group(&mut child, &mut owner).await;
        if cleaned {
            cleanup_temp_root_accounted(&roots, status, activation);
        }
        let reason = if cleaned {
            RuntimeReason::SpawnFailed
        } else {
            RuntimeReason::CleanupFailed
        };
        status.update(
            activation,
            RuntimeState::Unhealthy,
            None,
            None,
            Some(reason),
        );
        return AttemptResult {
            reason,
            retained: (!cleaned).then_some(CleanupAuthority {
                child,
                owner,
                roots: Some(roots),
            }),
            healthy_for: Duration::ZERO,
        };
    };
    let diagnostics = Arc::new(std::sync::Mutex::new(DiagnosticState::default()));
    let diagnostics_task = tokio::spawn(capture_stderr(
        stderr,
        redaction_values,
        Arc::clone(&diagnostics),
    ));
    let mut stdin = stdin;
    let mut stdout = BufReader::new(stdout);
    let mut frame_buffer = Vec::with_capacity(1024);

    let service_hello = {
        let handshake = tokio::time::timeout(
            activation.startup_timeout,
            perform_handshake_a2b(
                activation,
                lifecycle.daemon_boot_id(),
                connection_id,
                epoch,
                replay_floor,
                &mut stdin,
                &mut stdout,
            ),
        );
        tokio::pin!(handshake);
        tokio::select! {
            _ = cancel.cancelled() => None,
            result = &mut handshake => Some(result),
        }
    };
    let (shutdown_reason, runtime_reason, subscriptions, attach) = match service_hello {
        None => (
            requested_stop_reason(&stop_reason),
            RuntimeReason::Shutdown,
            None,
            None,
        ),
        Some(Err(_)) => (
            ShutdownReason::Unhealthy,
            RuntimeReason::StartupTimeout,
            None,
            None,
        ),
        Some(Ok(Err(_))) => (
            ShutdownReason::Unhealthy,
            RuntimeReason::ProtocolViolation,
            None,
            None,
        ),
        Some(Ok(Ok(service_hello))) => {
            let subscriptions = service_hello.subscriptions.clone();
            let attach = lifecycle.attach();
            let ready = Ready {
                protocol: ProtocolName,
                version: ProtocolV1,
                frame: ReadyFrame,
                subscriptions: subscriptions.clone(),
                replay: ReplayMode::BootLocal,
                activation_epoch: epoch,
                replay_floor,
            };
            let eligible = eligible_events(&attach, &scope, &subscriptions, replay_floor);
            let (reset, replay) = replay_plan(
                service_hello.resume.as_ref(),
                lifecycle.daemon_boot_id(),
                epoch,
                replay_floor,
                &eligible,
            );
            let attach_deadline = tokio::time::Instant::now() + activation.startup_timeout;
            let mut ledger = AckLedger::default();
            let mut child_status = None;
            let attach_result = async {
                write_attach_frame(
                    &mut stdin,
                    &mut stdout,
                    &mut frame_buffer,
                    &ready,
                    None,
                    &mut ledger,
                    &mut child_status,
                    status,
                    activation,
                    &cancel,
                    attach_deadline,
                )
                .await?;
                if let Some(reset) = reset.as_ref() {
                    status.clear_ack(activation);
                    ledger = AckLedger::default();
                    write_attach_frame(
                        &mut stdin,
                        &mut stdout,
                        &mut frame_buffer,
                        reset,
                        None,
                        &mut ledger,
                        &mut child_status,
                        status,
                        activation,
                        &cancel,
                        attach_deadline,
                    )
                    .await?;
                }
                for event in &replay {
                    write_attach_frame(
                        &mut stdin,
                        &mut stdout,
                        &mut frame_buffer,
                        event,
                        Some(event.sequence),
                        &mut ledger,
                        &mut child_status,
                        status,
                        activation,
                        &cancel,
                        attach_deadline,
                    )
                    .await?;
                }
                Ok::<(), AttachError>(())
            }
            .await;
            match attach_result {
                Ok(()) => (
                    ShutdownReason::Unhealthy,
                    RuntimeReason::ChildUnknown,
                    Some((subscriptions, ledger, child_status)),
                    Some(attach),
                ),
                Err(AttachError::Cancelled) => (
                    requested_stop_reason(&stop_reason),
                    RuntimeReason::Shutdown,
                    None,
                    None,
                ),
                Err(AttachError::Timeout | AttachError::ProtocolViolation) => (
                    ShutdownReason::Unhealthy,
                    RuntimeReason::ProtocolViolation,
                    None,
                    None,
                ),
            }
        }
    };

    let started_healthy = tokio::time::Instant::now();
    let mut shutdown_already_sent = false;
    let runtime_reason = if let (
        Some((subscriptions, mut ack_ledger, child_status)),
        Some(attach),
    ) = (subscriptions, attach)
    {
        status.update(
            activation,
            RuntimeState::Healthy,
            Some(pid),
            Some(&subscriptions),
            None,
        );
        if let Some((state, reason)) = child_status {
            status.update(activation, state, Some(pid), None, reason);
        }
        let controls = Arc::new(ControlLane::default());
        let queued_bytes = Arc::new(AtomicUsize::new(0));
        let (data_tx, mut data_rx) = mpsc::channel(OUTBOUND_MAX_MESSAGES);
        let feeder_cancel = CancellationToken::new();
        let feeder = tokio::spawn(feed_live_events(
            Arc::clone(&lifecycle),
            attach.live,
            attach.boundary,
            scope,
            subscriptions,
            data_tx,
            Arc::clone(&queued_bytes),
            Arc::clone(&controls),
            feeder_cancel.clone(),
        ));
        let mut pending_ping = None::<(Uuid, tokio::time::Instant)>;
        let mut ack_window_deadline = None::<tokio::time::Instant>;
        let mut next_ping = tokio::time::Instant::now() + HEARTBEAT_INTERVAL;
        let mut misses = 0_u8;
        let mut leader_poll = tokio::time::interval(LEADER_POLL_INTERVAL);
        leader_poll.tick().await;

        let reason = loop {
            if cancel.is_cancelled() {
                controls.shutdown(requested_stop_reason(&stop_reason));
            }
            if let Some(control) = controls.pop() {
                let is_shutdown = matches!(control, HostControl::Shutdown(_));
                let ping_nonce = match &control {
                    HostControl::Ping(ping) => Some(ping.nonce),
                    _ => None,
                };
                if write_control(&mut stdin, &control).await.is_err() {
                    break RuntimeReason::ProtocolViolation;
                }
                if let Some(nonce) = ping_nonce {
                    // The child receives the full contracted timeout. Queueing
                    // or a slow-but-successful pipe write consumes none of it.
                    pending_ping = Some((nonce, pong_deadline_after_ping_write()));
                }
                if is_shutdown {
                    shutdown_already_sent = true;
                    break RuntimeReason::Shutdown;
                }
                continue;
            }

            let health_deadline =
                pending_ping.map_or(next_ping, |(_, deadline)| deadline.min(next_ping));
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    controls.shutdown(requested_stop_reason(&stop_reason));
                }
                _ = controls.notify.notified() => {}
                _ = tokio::time::sleep_until(health_deadline) => {
                    let now = tokio::time::Instant::now();
                    if pending_ping.is_some_and(|(_, deadline)| now >= deadline) {
                        pending_ping = None;
                        misses = misses.saturating_add(1);
                        if misses >= HEARTBEAT_MAX_MISSES {
                            break RuntimeReason::PingTimeout;
                        }
                    }
                    if pending_ping.is_none() && now >= next_ping {
                        controls.ping(Uuid::new_v4());
                        next_ping = now + HEARTBEAT_INTERVAL;
                    }
                }
                _ = leader_poll.tick() => {
                    if owner.leader_exited() {
                        break RuntimeReason::UnexpectedExit;
                    }
                }
                _ = tokio::time::sleep_until(ack_window_deadline.unwrap_or(next_ping)), if ack_window_deadline.is_some() => {
                    // The window stayed full after giving a concurrently-readable
                    // legal ACK a bounded chance to drain it.
                    break RuntimeReason::ProtocolViolation;
                }
                frame = read_frame_buffered::<ChildFrame, _>(&mut stdout, &mut frame_buffer) => {
                    match frame {
                        Ok(ChildFrame::Status(child_status)) => {
                            let state = match child_status.state {
                                ServiceStatusState::Ready => RuntimeState::Healthy,
                                ServiceStatusState::Degraded => RuntimeState::Degraded,
                            };
                            let reason = (state == RuntimeState::Degraded).then_some(match child_status.code {
                                ServiceStatusCode::ExternalUnavailable => RuntimeReason::ExternalUnavailable,
                                ServiceStatusCode::ConfigurationMissing => RuntimeReason::ConfigurationMissing,
                                ServiceStatusCode::RateLimited => RuntimeReason::RateLimited,
                                ServiceStatusCode::Unknown => RuntimeReason::ChildUnknown,
                            });
                            status.update(activation, state, Some(pid), None, reason);
                        }
                        Ok(ChildFrame::Ack(ack)) => {
                            if ack_ledger.acknowledge(ack.sequence).is_err() {
                                break RuntimeReason::ProtocolViolation;
                            }
                            if !ack_ledger.is_full() {
                                ack_window_deadline = None;
                            }
                            status.update_ack(activation, ack.sequence);
                        }
                        Ok(ChildFrame::Pong(pong)) => {
                            if pending_ping.is_some_and(|(nonce, _)| nonce == pong.nonce) {
                                pending_ping = None;
                                misses = 0;
                            } else {
                                break RuntimeReason::ProtocolViolation;
                            }
                        }
                        Ok(ChildFrame::ShutdownComplete(_)) => break RuntimeReason::ProtocolViolation,
                        Err(error) => break post_ready_frame_failure_reason(error),
                    }
                }
                event = data_rx.recv(), if !ack_ledger.is_full() => {
                    let Some(event) = event else {
                        break RuntimeReason::UnexpectedExit;
                    };
                    queued_bytes.fetch_sub(event.encoded_bytes, Ordering::AcqRel);
                    if write_frame(&mut stdin, &event.event).await.is_err()
                        || ack_ledger.record_sent(event.event.sequence).is_err()
                    {
                        break RuntimeReason::ProtocolViolation;
                    }
                    if ack_ledger.is_full() {
                        // Stop polling queued events at the fixed window. Child
                        // frames remain prioritized, so an ACK already readable
                        // under the same burst drains before failure is decided.
                        ack_window_deadline = Some(
                            tokio::time::Instant::now() + ACK_WINDOW_DRAIN_TIMEOUT,
                        );
                    }
                }
            }
        };
        feeder_cancel.cancel();
        let _ = feeder.await;
        status.add_lag(activation, controls.lag_total.swap(0, Ordering::AcqRel));
        reason
    } else {
        runtime_reason
    };

    let effective_shutdown_reason = if runtime_reason == RuntimeReason::Shutdown {
        requested_stop_reason(&stop_reason)
    } else {
        shutdown_reason
    };
    let cleaned = finish_process(
        activation,
        status,
        &mut child,
        &mut owner,
        stdin,
        stdout,
        frame_buffer,
        &roots,
        effective_shutdown_reason,
        runtime_reason,
        shutdown_already_sent,
    )
    .await;
    let diagnostic_stats = finish_diagnostics(diagnostics_task, &diagnostics).await;
    status.update_diagnostics(activation, &diagnostic_stats);
    AttemptResult {
        reason: runtime_reason,
        retained: (!cleaned).then_some(CleanupAuthority {
            child,
            owner,
            roots: Some(roots),
        }),
        healthy_for: started_healthy.elapsed(),
    }
}

#[cfg(test)]
async fn run_service(
    activation: ServiceActivation,
    boot_id: Uuid,
    cancel: CancellationToken,
    status: RuntimeStatusCache,
) -> Option<CleanupAuthority> {
    let epoch = Uuid::new_v4();
    status.insert_starting(&activation, epoch, Sequence(0), 0);
    if !matches!(activation.startup_timeout.as_millis(), 100..=30_000) {
        status.update(
            &activation,
            RuntimeState::Unhealthy,
            None,
            None,
            Some(RuntimeReason::ProtocolViolation),
        );
        return None;
    }
    if cancel.is_cancelled() {
        status.update(
            &activation,
            RuntimeState::Inactive,
            None,
            None,
            Some(RuntimeReason::Shutdown),
        );
        return None;
    }

    let connection_id = Uuid::new_v4();
    let roots = match assigned_roots(
        &activation.config_dir,
        &activation.package_id,
        &activation.service_id,
        connection_id,
    ) {
        Ok(roots) => roots,
        Err(_) => {
            status.update(
                &activation,
                RuntimeState::Unhealthy,
                None,
                None,
                Some(RuntimeReason::RootUnavailable),
            );
            return None;
        }
    };
    let environment = match resolve_environment(&activation, |name| std::env::var_os(name)) {
        Ok(environment) => environment,
        Err(error) => {
            let reason = match error {
                EnvironmentError::MissingOrdinary => RuntimeReason::EnvironmentMissing,
                EnvironmentError::MissingSecret => RuntimeReason::SecretMissing,
                EnvironmentError::InvalidName => RuntimeReason::InvalidEnvironment,
            };
            status.update(
                &activation,
                RuntimeState::Unhealthy,
                None,
                None,
                Some(reason),
            );
            let _ = cleanup_temp_root(&roots);
            return None;
        }
    };

    let mut child = match spawn_service(&activation, &roots, &environment) {
        Ok(child) => child,
        Err(_) => {
            status.update(
                &activation,
                RuntimeState::Unhealthy,
                None,
                None,
                Some(RuntimeReason::SpawnFailed),
            );
            let _ = cleanup_temp_root(&roots);
            return None;
        }
    };
    drop(environment);
    let Some(pid) = child.id() else {
        status.update(
            &activation,
            RuntimeState::Unhealthy,
            None,
            None,
            Some(RuntimeReason::SpawnFailed),
        );
        let _ = cleanup_temp_root(&roots);
        return None;
    };
    let mut owner = ProcessGroupOwner::new(pid);
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let cleaned = terminate_process_group(&mut child, &mut owner).await;
        if cleaned {
            let _ = cleanup_temp_root(&roots);
        }
        status.update(
            &activation,
            RuntimeState::Unhealthy,
            None,
            None,
            Some(if cleaned {
                RuntimeReason::SpawnFailed
            } else {
                RuntimeReason::CleanupFailed
            }),
        );
        return (!cleaned).then_some(CleanupAuthority {
            child,
            owner,
            roots: Some(roots),
        });
    };
    let mut stdin = stdin;
    let mut stdout = BufReader::new(stdout);
    let mut frame_buffer = Vec::with_capacity(1024);

    let handshake = {
        let handshake = tokio::time::timeout(
            activation.startup_timeout,
            perform_handshake(
                &activation,
                boot_id,
                connection_id,
                epoch,
                &mut stdin,
                &mut stdout,
            ),
        );
        tokio::pin!(handshake);
        tokio::select! {
            result = &mut handshake => Some(result),
            _ = cancel.cancelled() => None,
        }
    };
    let Some(handshake) = handshake else {
        let cleaned = finish_process(
            &activation,
            &status,
            &mut child,
            &mut owner,
            stdin,
            stdout,
            frame_buffer,
            &roots,
            ShutdownReason::DaemonStopping,
            RuntimeReason::Shutdown,
            false,
        )
        .await;
        return (!cleaned).then_some(CleanupAuthority {
            child,
            owner,
            roots: Some(roots),
        });
    };
    let subscriptions = match handshake {
        Ok(Ok(subscriptions)) => subscriptions,
        Ok(Err(_)) => {
            status.update(
                &activation,
                RuntimeState::Unhealthy,
                Some(pid),
                None,
                Some(RuntimeReason::ProtocolViolation),
            );
            let cleaned = finish_process(
                &activation,
                &status,
                &mut child,
                &mut owner,
                stdin,
                stdout,
                frame_buffer,
                &roots,
                ShutdownReason::Unhealthy,
                RuntimeReason::ProtocolViolation,
                false,
            )
            .await;
            return (!cleaned).then_some(CleanupAuthority {
                child,
                owner,
                roots: Some(roots),
            });
        }
        Err(_) => {
            status.update(
                &activation,
                RuntimeState::Unhealthy,
                Some(pid),
                None,
                Some(RuntimeReason::StartupTimeout),
            );
            let cleaned = finish_process(
                &activation,
                &status,
                &mut child,
                &mut owner,
                stdin,
                stdout,
                frame_buffer,
                &roots,
                ShutdownReason::Unhealthy,
                RuntimeReason::StartupTimeout,
                false,
            )
            .await;
            return (!cleaned).then_some(CleanupAuthority {
                child,
                owner,
                roots: Some(roots),
            });
        }
    };
    status.update(
        &activation,
        RuntimeState::Healthy,
        Some(pid),
        Some(&subscriptions),
        None,
    );

    let mut leader_poll = tokio::time::interval(LEADER_POLL_INTERVAL);
    leader_poll.tick().await;
    let (shutdown_reason, runtime_reason) = loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                break (ShutdownReason::DaemonStopping, RuntimeReason::Shutdown);
            }
            _ = leader_poll.tick() => {
                if owner.leader_exited() {
                    break (ShutdownReason::Unhealthy, RuntimeReason::UnexpectedExit);
                }
            }
            frame = read_frame_buffered::<ChildFrame, _>(&mut stdout, &mut frame_buffer) => {
                match frame {
                    Ok(ChildFrame::Status(child_status)) => {
                        let state = match child_status.state {
                            ServiceStatusState::Ready => RuntimeState::Healthy,
                            ServiceStatusState::Degraded => RuntimeState::Degraded,
                        };
                        let reason = (state == RuntimeState::Degraded).then_some(
                            match child_status.code {
                                ServiceStatusCode::ExternalUnavailable => RuntimeReason::ExternalUnavailable,
                                ServiceStatusCode::ConfigurationMissing => RuntimeReason::ConfigurationMissing,
                                ServiceStatusCode::RateLimited => RuntimeReason::RateLimited,
                                ServiceStatusCode::Unknown => RuntimeReason::ChildUnknown,
                            },
                        );
                        status.update(&activation, state, Some(pid), None, reason);
                    }
                    Ok(ChildFrame::Ack(ack)) => {
                        let _invalid_sequence = ack.sequence;
                        break (ShutdownReason::Unhealthy, RuntimeReason::ProtocolViolation);
                    }
                    Ok(ChildFrame::Pong(pong)) => {
                        let _unexpected_nonce = pong.nonce;
                        break (ShutdownReason::Unhealthy, RuntimeReason::ProtocolViolation);
                    }
                    Ok(ChildFrame::ShutdownComplete(_)) => {
                        break (ShutdownReason::Unhealthy, RuntimeReason::ProtocolViolation);
                    }
                    Err(error) => {
                        break (
                            ShutdownReason::Unhealthy,
                            post_ready_frame_failure_reason(error),
                        );
                    }
                }
            }
        }
    };
    let cleaned = finish_process(
        &activation,
        &status,
        &mut child,
        &mut owner,
        stdin,
        stdout,
        frame_buffer,
        &roots,
        shutdown_reason,
        runtime_reason,
        false,
    )
    .await;
    (!cleaned).then_some(CleanupAuthority {
        child,
        owner,
        roots: Some(roots),
    })
}

fn spawn_service(
    activation: &ServiceActivation,
    roots: &AssignedRoots,
    environment: &[(String, SensitiveValue)],
) -> io::Result<Child> {
    #[cfg(target_os = "linux")]
    let executable_fd = activation.executable.as_raw_fd();
    #[cfg(target_os = "linux")]
    let package_fd = activation.package_directory.as_raw_fd();
    #[cfg(target_os = "linux")]
    let data_fd = roots._data_handle.as_raw_fd();
    #[cfg(target_os = "linux")]
    let cache_fd = roots._cache_handle.as_raw_fd();
    #[cfg(target_os = "linux")]
    let temp_fd = roots.temp_handle.as_raw_fd();
    #[cfg(target_os = "linux")]
    let executable = PathBuf::from(format!("/proc/self/fd/{executable_fd}"));
    #[cfg(target_os = "macos")]
    let executable = macos_file_id_path(&activation.executable)?;
    let mut command = Command::new(executable);
    command
        .args(&activation.args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("PWD", &activation.package_path)
        .env("HOME", &roots.data)
        .env("XDG_STATE_HOME", &roots.data)
        .env("XDG_CACHE_HOME", &roots.cache)
        .env("TMPDIR", &roots.temp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Stderr is diagnostics only and is consumed by the bounded structural
        // redactor; it is never interpreted as protocol or logged raw.
        .stderr(Stdio::piped());
    for (name, value) in environment {
        command.env(name, value.as_os_str());
    }
    // Volfs paths need no inherited descriptor, so nothing has to run between
    // fork and exec, and std starts the service with `posix_spawn`. After a fork
    // it would wait on a pipe that macOS cannot create close-on-exec in one step:
    // a service started at the same moment can inherit that pipe and hold this
    // start up for its whole life.
    #[cfg(target_os = "macos")]
    command
        .current_dir(macos_file_id_path(&activation.package_directory)?)
        .process_group(0);
    // SAFETY: every descriptor stays owned in the parent through spawn. The child
    // clears CLOEXEC only for descriptors named in the environment or executable
    // path, then changes cwd and process group. The package cwd descriptor stays
    // CLOEXEC.
    #[cfg(target_os = "linux")]
    unsafe {
        command.pre_exec(move || {
            for descriptor in [data_fd, cache_fd, temp_fd, executable_fd] {
                inherit_descriptor(descriptor)?;
            }
            if libc::fchdir(package_fd) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::setpgid(0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}

#[cfg(target_os = "macos")]
fn macos_file_id_path(file: &File) -> io::Result<PathBuf> {
    let metadata = file.metadata()?;
    // macOS volfs resolves this stable (device,file-id) tuple directly. The
    // retained descriptor prevents file-id reuse; replacement of the verified
    // store pathname cannot redirect this lookup, and unlink makes it fail
    // closed rather than selecting another generation.
    let path = PathBuf::from(format!("/.vol/{}/{}", metadata.dev(), metadata.ino()));
    let resolved = File::open(&path)?;
    let resolved_metadata = resolved.metadata()?;
    if metadata.dev() != resolved_metadata.dev() || metadata.ino() != resolved_metadata.ino() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "file-id execution primitive changed generation",
        ));
    }
    Ok(path)
}

#[cfg(target_os = "linux")]
unsafe fn inherit_descriptor(descriptor: libc::c_int) -> io::Result<()> {
    // SAFETY: called after fork in pre_exec with a live inherited descriptor.
    let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: only the descriptor-local CLOEXEC bit is cleared.
    if unsafe { libc::fcntl(descriptor, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ChildFrame {
    Ack(Ack),
    Pong(Pong),
    Status(ServiceStatus),
    ShutdownComplete(ShutdownComplete),
}

async fn perform_handshake_a2b<W, R>(
    activation: &ServiceActivation,
    boot_id: Uuid,
    connection_id: Uuid,
    epoch: Uuid,
    replay_floor: Sequence,
    stdin: &mut W,
    stdout: &mut R,
) -> Result<ServiceHello, ()>
where
    W: AsyncWrite + Unpin,
    R: AsyncBufRead + Unpin,
{
    let hello = HostHello {
        protocol: ProtocolName,
        version: ProtocolV1,
        frame: HostHelloFrame,
        connection_id,
        daemon_boot_id: boot_id,
        identity: ServiceIdentity {
            package_id: activation.package_id.clone(),
            package_version: activation.package_version.clone(),
            package_digest: activation.package_digest.clone(),
            service_id: activation.service_id.clone(),
            activation_revision: activation.activation_revision,
            activation_epoch: epoch,
            replay_floor,
        },
        limits: ServiceLimits {
            max_frame_bytes: 65_536,
            outbound_messages: u64::try_from(OUTBOUND_MAX_MESSAGES).unwrap_or(u64::MAX),
            outbound_bytes: u64::try_from(OUTBOUND_MAX_BYTES).unwrap_or(u64::MAX),
            heartbeat_interval_ms: u64::try_from(HEARTBEAT_INTERVAL.as_millis())
                .unwrap_or(u64::MAX),
            heartbeat_timeout_ms: u64::try_from(HEARTBEAT_TIMEOUT.as_millis()).unwrap_or(u64::MAX),
        },
    };
    write_frame(stdin, &hello).await?;
    let service_hello: ServiceHello = read_frame(stdout).await.map_err(|_| ())?;
    service_hello
        .validate_subscriptions(&activation.events)
        .map_err(|_| ())?;
    Ok(service_hello)
}

#[allow(dead_code)]
async fn perform_handshake<W, R>(
    activation: &ServiceActivation,
    boot_id: Uuid,
    connection_id: Uuid,
    epoch: Uuid,
    stdin: &mut W,
    stdout: &mut R,
) -> Result<Vec<LifecycleEventKind>, ()>
where
    W: AsyncWrite + Unpin,
    R: AsyncBufRead + Unpin,
{
    let hello = HostHello {
        protocol: ProtocolName,
        version: ProtocolV1,
        frame: HostHelloFrame,
        connection_id,
        daemon_boot_id: boot_id,
        identity: ServiceIdentity {
            package_id: activation.package_id.clone(),
            package_version: activation.package_version.clone(),
            package_digest: activation.package_digest.clone(),
            service_id: activation.service_id.clone(),
            activation_revision: activation.activation_revision,
            activation_epoch: epoch,
            replay_floor: Sequence(0),
        },
        limits: ServiceLimits {
            max_frame_bytes: 65_536,
            outbound_messages: 256,
            outbound_bytes: 1_048_576,
            heartbeat_interval_ms: 10_000,
            heartbeat_timeout_ms: 5_000,
        },
    };
    write_frame(stdin, &hello).await?;
    let service_hello: ServiceHello = read_frame(stdout).await.map_err(|_| ())?;
    if service_hello.resume.is_some()
        || service_hello
            .validate_subscriptions(&activation.events)
            .is_err()
    {
        return Err(());
    }
    let subscriptions = service_hello.subscriptions;
    let ready = Ready {
        protocol: ProtocolName,
        version: ProtocolV1,
        frame: ReadyFrame,
        subscriptions: subscriptions.clone(),
        replay: ReplayMode::BootLocal,
        activation_epoch: epoch,
        replay_floor: Sequence(0),
    };
    write_frame(stdin, &ready).await?;
    Ok(subscriptions)
}

async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &impl Serialize,
) -> Result<(), ()> {
    let encoded = encode_frame(frame).map_err(|_| ())?;
    tokio::time::timeout(WRITE_TIMEOUT, writer.write_all(&encoded))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameReadError {
    Eof,
    Io,
    ProtocolViolation,
}

fn post_ready_frame_failure_reason(error: FrameReadError) -> RuntimeReason {
    match error {
        FrameReadError::Eof | FrameReadError::Io => RuntimeReason::UnexpectedExit,
        FrameReadError::ProtocolViolation => RuntimeReason::ProtocolViolation,
    }
}

async fn read_frame<T: for<'de> Deserialize<'de>, R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<T, FrameReadError> {
    let mut encoded = Vec::with_capacity(1024);
    read_frame_buffered(reader, &mut encoded).await
}

/// Read one bounded newline-delimited child frame while retaining any consumed
/// prefix in caller-owned storage. The live loop repeatedly recreates this
/// future inside `select!`; keeping the prefix outside the future makes branch
/// cancellation lossless even when a child fragments one legal frame.
async fn read_frame_buffered<T: for<'de> Deserialize<'de>, R: AsyncBufRead + Unpin>(
    reader: &mut R,
    encoded: &mut Vec<u8>,
) -> Result<T, FrameReadError> {
    loop {
        let available = reader.fill_buf().await.map_err(|_| FrameReadError::Io)?;
        if available.is_empty() {
            return Err(if encoded.is_empty() {
                FrameReadError::Eof
            } else {
                FrameReadError::ProtocolViolation
            });
        }
        let count = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |index| index + 1);
        let next = encoded
            .len()
            .checked_add(count)
            .ok_or(FrameReadError::ProtocolViolation)?;
        if next > MAX_FRAME_BYTES {
            return Err(FrameReadError::ProtocolViolation);
        }
        encoded.extend_from_slice(&available[..count]);
        reader.consume(count);
        if encoded.last() == Some(&b'\n') {
            let decoded = decode_frame(encoded).map_err(|_| FrameReadError::ProtocolViolation);
            encoded.clear();
            return decoded;
        }
    }
}

#[allow(clippy::too_many_arguments)] // Explicitly owns child, PGID token, pipes, roots, and both fixed reasons.
async fn finish_process(
    activation: &ServiceActivation,
    status: &RuntimeStatusCache,
    child: &mut Child,
    owner: &mut ProcessGroupOwner,
    mut stdin: ChildStdin,
    mut stdout: BufReader<ChildStdout>,
    mut frame_buffer: Vec<u8>,
    roots: &AssignedRoots,
    reason: ShutdownReason,
    runtime_reason: RuntimeReason,
    shutdown_already_sent: bool,
) -> bool {
    let pid = child.id();
    status.update(
        activation,
        RuntimeState::Stopping,
        pid,
        None,
        Some(runtime_reason),
    );
    if !shutdown_already_sent {
        let shutdown = Shutdown {
            protocol: ProtocolName,
            version: ProtocolV1,
            frame: ShutdownFrame,
            reason,
        };
        let _ = write_frame(&mut stdin, &shutdown).await;
    }
    let response = async {
        loop {
            match read_frame_buffered::<ChildFrame, _>(&mut stdout, &mut frame_buffer)
                .await
                .map_err(|_| ())?
            {
                ChildFrame::ShutdownComplete(_) => return Ok::<(), ()>(()),
                ChildFrame::Status(_) => {}
                // A previously delivered event or ping can race the prioritized
                // shutdown write. Both frames are valid but irrelevant once
                // shutdown begins; continue waiting for shutdown_complete.
                ChildFrame::Ack(_) | ChildFrame::Pong(_) => {}
            }
        }
    };
    let _ = tokio::time::timeout(GRACEFUL_RESPONSE_TIMEOUT, response).await;
    drop(stdin);

    let group_cleaned = terminate_process_group(child, owner).await;
    let roots_cleaned = group_cleaned && cleanup_temp_root(roots);
    if group_cleaned && !roots_cleaned {
        status.record_temp_cleanup_failure(activation);
    }
    let fully_cleaned = group_cleaned && roots_cleaned;
    let terminal_reason = if !fully_cleaned && runtime_reason == RuntimeReason::Shutdown {
        RuntimeReason::CleanupFailed
    } else {
        // Cleanup must not destroy the operator-visible cause of a handshake,
        // startup, or protocol failure.
        runtime_reason
    };
    status.update(
        activation,
        if matches!(
            reason,
            ShutdownReason::Disabled | ShutdownReason::DaemonStopping | ShutdownReason::Reconfigure
        ) && fully_cleaned
        {
            RuntimeState::Inactive
        } else {
            RuntimeState::Unhealthy
        },
        if group_cleaned { None } else { pid },
        None,
        Some(terminal_reason),
    );
    fully_cleaned
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignalError {
    LostOwnership,
    Os,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetainedLeaderState {
    Running,
    Exited,
}

/// Narrow syscall/identity seam for deterministic generation-safety review.
/// Production uses retained-child `waitid(WNOWAIT)` before every group signal;
/// tests can model numeric reuse without asking the kernel PID allocator to wrap.
trait ProcessGroupSyscalls {
    fn retained_leader_state(
        &self,
        leader: libc::pid_t,
    ) -> Result<RetainedLeaderState, SignalError>;
    fn signal_group(&self, pgid: libc::pid_t, signal: libc::c_int) -> io::Result<()>;
    fn group_has_live_members(&self, pgid: libc::pid_t) -> io::Result<bool>;
}

struct OsProcessGroupSyscalls;

impl ProcessGroupSyscalls for OsProcessGroupSyscalls {
    fn retained_leader_state(
        &self,
        leader: libc::pid_t,
    ) -> Result<RetainedLeaderState, SignalError> {
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: info points to writable siginfo storage. WNOWAIT preserves the
        // child identity and zombie until group cleanup is proven complete.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                leader as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result != 0 {
            return if io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
                Err(SignalError::LostOwnership)
            } else {
                Err(SignalError::Os)
            };
        }
        // SAFETY: waitid initialized siginfo on success. A zero si_pid means the
        // retained child is still running; the exact leader pid means zombie.
        let exited = unsafe { info.assume_init().si_pid() == leader };
        Ok(if exited {
            RetainedLeaderState::Exited
        } else {
            RetainedLeaderState::Running
        })
    }

    fn signal_group(&self, pgid: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
        // SAFETY: caller proved the exact leader remains an unreaped child, so a
        // negative PGID cannot name a later unrelated generation.
        if unsafe { libc::kill(-pgid, signal) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn group_has_live_members(&self, pgid: libc::pid_t) -> io::Result<bool> {
        group_has_live_members(pgid)
    }
}

struct ProcessGroupOwner {
    leader: libc::pid_t,
    pgid: libc::pid_t,
    reaped: bool,
}

struct CleanupAuthority {
    child: Child,
    owner: ProcessGroupOwner,
    roots: Option<AssignedRoots>,
}

impl CleanupAuthority {
    async fn cleanup(&mut self) -> bool {
        if !self.owner.reaped && !terminate_process_group(&mut self.child, &mut self.owner).await {
            return false;
        }
        let roots_cleaned = self.roots.as_ref().is_none_or(cleanup_temp_root);
        if roots_cleaned {
            self.roots = None;
        }
        roots_cleaned
    }
}

impl ProcessGroupOwner {
    fn new(pid: u32) -> Self {
        let leader = libc::pid_t::try_from(pid).unwrap_or(libc::pid_t::MAX);
        Self {
            leader,
            pgid: leader,
            reaped: false,
        }
    }

    fn leader_owned_with(&self, syscalls: &impl ProcessGroupSyscalls) -> bool {
        !self.reaped && syscalls.retained_leader_state(self.leader).is_ok()
    }

    fn leader_owned(&self) -> bool {
        self.leader_owned_with(&OsProcessGroupSyscalls)
    }

    fn leader_exited(&self) -> bool {
        if self.reaped {
            return true;
        }
        !matches!(
            OsProcessGroupSyscalls.retained_leader_state(self.leader),
            Ok(RetainedLeaderState::Running)
        )
    }

    fn signal_with(
        &self,
        signal: libc::c_int,
        syscalls: &impl ProcessGroupSyscalls,
    ) -> Result<(), SignalError> {
        if self.reaped {
            return Err(SignalError::LostOwnership);
        }
        syscalls.retained_leader_state(self.leader)?;
        match syscalls.signal_group(self.pgid, signal) {
            Ok(()) => Ok(()),
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(()),
            Err(error) if error.raw_os_error() == Some(libc::EPERM) => {
                match syscalls.group_has_live_members(self.pgid) {
                    Ok(false) => Ok(()),
                    Ok(true) | Err(_) => Err(SignalError::Os),
                }
            }
            Err(_) => Err(SignalError::Os),
        }
    }
}

async fn terminate_process_group(child: &mut Child, owner: &mut ProcessGroupOwner) -> bool {
    terminate_process_group_with(child, owner, &OsProcessGroupSyscalls).await
}

async fn terminate_process_group_with(
    child: &mut Child,
    owner: &mut ProcessGroupOwner,
    syscalls: &impl ProcessGroupSyscalls,
) -> bool {
    let term_deadline = tokio::time::Instant::now() + GROUP_TERM_TIMEOUT;
    if !signal_until(owner, libc::SIGTERM, term_deadline, syscalls).await {
        return false;
    }
    if !wait_for_group_exit_until(owner.pgid, term_deadline, syscalls).await {
        let kill_deadline = tokio::time::Instant::now() + GROUP_KILL_TIMEOUT;
        if !signal_until(owner, libc::SIGKILL, kill_deadline, syscalls).await
            || !wait_for_group_exit_until(owner.pgid, kill_deadline, syscalls).await
        {
            return false;
        }
    }
    if !owner.leader_owned() || child.wait().await.is_err() {
        return false;
    }
    owner.reaped = true;
    true
}

async fn signal_until(
    owner: &ProcessGroupOwner,
    signal: libc::c_int,
    deadline: tokio::time::Instant,
    syscalls: &impl ProcessGroupSyscalls,
) -> bool {
    loop {
        match owner.signal_with(signal, syscalls) {
            Ok(()) => return true,
            Err(SignalError::LostOwnership) => return false,
            Err(SignalError::Os) => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_for_group_exit_until(
    pgid: libc::pid_t,
    deadline: tokio::time::Instant,
    syscalls: &impl ProcessGroupSyscalls,
) -> bool {
    loop {
        if let Ok(false) = syscalls.group_has_live_members(pgid) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[cfg(target_os = "linux")]
fn group_has_live_members(pgid: libc::pid_t) -> io::Result<bool> {
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(after_name) = stat.rsplit_once(") ").map(|(_, rest)| rest) else {
            continue;
        };
        let mut fields = after_name.split_whitespace();
        let Some(state) = fields.next() else { continue };
        let _ppid = fields.next();
        let Some(group) = fields
            .next()
            .and_then(|value| value.parse::<libc::pid_t>().ok())
        else {
            continue;
        };
        if group == pgid && state != "Z" {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(target_os = "macos")]
fn group_has_live_members(pgid: libc::pid_t) -> io::Result<bool> {
    const PROC_PGRP_ONLY: u32 = 2;
    let mut pids = vec![0_i32; 256];
    loop {
        let bytes = i32::try_from(pids.len() * std::mem::size_of::<i32>())
            .map_err(|_| io::Error::other("process list too large"))?;
        // SAFETY: pids is writable for exactly bytes bytes.
        let used = unsafe {
            libc::proc_listpids(PROC_PGRP_ONLY, pgid as u32, pids.as_mut_ptr().cast(), bytes)
        };
        if used < 0 {
            return Err(io::Error::last_os_error());
        }
        let count = usize::try_from(used).unwrap_or_default() / std::mem::size_of::<i32>();
        if count < pids.len() {
            pids.truncate(count);
            break;
        }
        pids.resize(pids.len().saturating_mul(2), 0);
        if pids.len() > 65_536 {
            return Err(io::Error::other("process group is unexpectedly large"));
        }
    }
    for pid in pids.into_iter().filter(|pid| *pid > 0) {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        // SAFETY: info is writable for the declared proc_bsdinfo size.
        let size = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).unwrap_or(i32::MAX),
            )
        };
        if usize::try_from(size).unwrap_or_default() != std::mem::size_of::<libc::proc_bsdinfo>() {
            continue;
        }
        // SAFETY: proc_pidinfo returned the full structure.
        let info = unsafe { info.assume_init() };
        if info.pbi_pgid == pgid as u32 && info.pbi_status != libc::SZOMB {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    mod acceptance;

    use super::*;
    use crate::extension_lifecycle::LifecycleSource;
    use crate::extension_registry::{
        read_service_activations,
        transaction::{EnablementScope, RegistryWriter},
    };
    use ocean_agent_sdk::extension_lifecycle::LifecycleEventKind;
    use std::os::unix::fs::PermissionsExt;

    fn executable_fixture(script: &str) -> (tempfile::TempDir, ServiceActivation) {
        let temp = tempfile::tempdir().unwrap();
        let package = temp.path().join("package");
        fs::create_dir(&package).unwrap();
        let entry = package.join("service");
        fs::write(&entry, script).unwrap();
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o700)).unwrap();
        let package_directory = File::open(&package).unwrap();
        let executable = File::open(&entry).unwrap();
        let config_dir = temp.path().join("config");
        (
            temp,
            ServiceActivation {
                package_id: "example.noop".to_owned(),
                package_version: "1.0.0".to_owned(),
                package_digest: format!("sha256:{}", "a".repeat(64)),
                service_id: "lifecycle".to_owned(),
                activation_revision: 7,
                config_dir,
                package_path: package,
                package_directory,
                executable,
                args: Vec::new(),
                events: vec![LifecycleEventKind::DaemonStarted],
                environment: Vec::new(),
                secret_bindings: Vec::new(),
                startup_timeout: Duration::from_secs(10),
                restart_on_failure: false,
                effective_global: true,
                effective_projects: HashSet::new(),
            },
        )
    }

    fn install_fixture_store(temp: &tempfile::TempDir, activation: &mut ServiceActivation) {
        let config = temp.path().join("config");
        fs::create_dir(&config).unwrap();
        activation.config_dir = config.clone();
        fs::create_dir(config.join("extensions")).unwrap();
        let store = config
            .join("extensions/store/example.noop")
            .join("a".repeat(64));
        fs::create_dir_all(store.parent().unwrap()).unwrap();
        fs::rename(&activation.package_path, &store).unwrap();
        activation.package_path = store;
    }

    async fn wait_for_runtime_state(
        status: &RuntimeStatusCache,
        wanted: RuntimeState,
    ) -> RuntimeStatus {
        for _ in 0..1_000 {
            if let Some(found) = status
                .snapshot()
                .into_iter()
                .find(|entry| entry.state == wanted)
            {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("runtime state {wanted:?} was not observed")
    }

    async fn wait_for_fixture_marker(marker: &Path) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while !marker.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("fixture marker was not created: {}", marker.display()));
    }

    async fn await_fixture_service(
        task: JoinHandle<Option<CleanupAuthority>>,
    ) -> Option<CleanupAuthority> {
        // A cleanup attempt may legitimately consume the 2s shutdown write,
        // 2s graceful response, 2s TERM, and 2s KILL bounds. Keep this
        // fixture-only watchdog above that contracted total plus loaded-host
        // scheduling margin; changing production deadlines would weaken proof.
        tokio::time::timeout(Duration::from_secs(15), task)
            .await
            .expect("fixture service exceeded bounded protocol/cleanup time")
            .expect("fixture service task panicked")
    }

    async fn wait_for_managed_completion(managed: &ManagedService) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while !managed.task.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("managed service did not complete within its cleanup bound");
    }

    fn replace_active_temp_generation(config_dir: &Path) -> (PathBuf, PathBuf) {
        let parent = config_dir.join("extensions/state/example.noop/tmp/lifecycle");
        let mut active = fs::read_dir(&parent)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(active.len(), 1, "expected one active connection root");
        let named = active.pop().unwrap();
        let retained = named.with_extension("retained");
        fs::rename(&named, &retained).unwrap();
        fs::create_dir(&named).unwrap();
        fs::write(named.join("replacement-generation"), b"untouched").unwrap();
        (named, retained)
    }

    fn restore_active_temp_generation(named: &Path, retained: &Path) {
        assert_eq!(
            fs::read(named.join("replacement-generation")).unwrap(),
            b"untouched"
        );
        fs::remove_dir_all(named).unwrap();
        fs::rename(retained, named).unwrap();
    }

    // A coherent hand-authored A2a registry, with actual digest-verified shell
    // services. A changes scope, B becomes obsolete, and C becomes effective;
    // no later-stage registry mutation code is used by these fixtures.
    struct RecoveryFixture {
        config: tempfile::TempDir,
        before: Uuid,
        after: Uuid,
    }

    impl RecoveryFixture {
        fn new() -> Self {
            Self::with_a_script(None)
        }

        fn with_a_script(a_script: Option<&str>) -> Self {
            let config = tempfile::tempdir().unwrap();
            let root = config.path().join("extensions");
            let before = Uuid::new_v4();
            let after = Uuid::new_v4();
            let mut installs = Vec::new();
            let mut grants = Vec::new();
            let mut enabled = Vec::new();
            let mut service_grants = Vec::new();
            let script = crate::extension_registry::test_fixture::SERVICE;
            for suffix in ["a", "b", "c"] {
                let id = format!("example.{suffix}");
                let id_root = root.join("store").join(&id);
                let staging = id_root.join("staging");
                fs::create_dir_all(&staging).unwrap();
                // These services get one start only, and a busy Mac can take
                // seconds to check a new script before it lets it run.
                fs::write(
                    staging.join("ocean-extension.toml"),
                    format!(
                        "schema_version = 1\nid = \"{id}\"\nname = \"Recovery Fixture\"\nversion = \"0.1.0\"\nmin_ocean_version = \"0.1.0\"\n\n[[services]]\nid = \"lifecycle\"\nentry = \"service\"\nevents = []\n[services.health]\nkind = \"process\"\nstartup_timeout_ms = 30000\n"
                    ),
                )
                .unwrap();
                fs::write(
                    staging.join("service"),
                    if suffix == "a" {
                        a_script.unwrap_or(script)
                    } else {
                        script
                    },
                )
                .unwrap();
                fs::set_permissions(staging.join("service"), fs::Permissions::from_mode(0o700))
                    .unwrap();
                let digest =
                    crate::extension_registry::test_snapshot_package_digest(&staging).unwrap();
                fs::rename(
                    &staging,
                    id_root.join(digest.strip_prefix("sha256:").unwrap()),
                )
                .unwrap();
                installs.push(serde_json::json!({
                    "id": id, "version": "0.1.0", "digest": digest,
                    "source": {"kind": "local-path", "locator": staging}
                }));
                grants.push(serde_json::json!({"id": id, "digest": digest, "capabilities": {}}));
                let projects = match suffix {
                    "a" => vec![before, after],
                    "b" => vec![before],
                    _ => vec![after],
                };
                enabled.push(serde_json::json!({
                    "id": id, "global": false,
                    "projects": projects.into_iter().map(|project_id|
                        serde_json::json!({"project_id": project_id, "enabled": true})
                    ).collect::<Vec<_>>()
                }));
                service_grants.push(serde_json::json!({
                    "id": id, "digest": digest, "service_id": "lifecycle",
                    "native_process_ack": true, "secret_bindings": []
                }));
            }
            fs::write(root.join(".state.lock"), b"").unwrap();
            for (file, field, rows) in [
                ("installs.json", "installs", installs),
                ("trust.json", "grants", grants),
                ("enabled.json", "extensions", enabled),
                ("service-grants.json", "service_grants", service_grants),
            ] {
                let mut document = serde_json::json!({"schema_version": 1, "state_revision": 7});
                document[field] = serde_json::Value::Array(rows);
                fs::write(root.join(file), serde_json::to_vec(&document).unwrap()).unwrap();
            }
            Self {
                config,
                before,
                after,
            }
        }

        fn key(suffix: &str) -> ServiceKey {
            ServiceKey {
                package_id: format!("example.{suffix}"),
                service_id: "lifecycle".to_owned(),
            }
        }

        fn data(&self, suffix: &str) -> PathBuf {
            self.config
                .path()
                .join("extensions/state")
                .join(format!("example.{suffix}"))
                .join("data")
        }

        fn starts(&self, suffix: &str) -> Vec<libc::pid_t> {
            match fs::read_to_string(self.data(suffix).join("starts")) {
                Ok(starts) => starts.lines().map(|pid| pid.parse().unwrap()).collect(),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
                Err(error) => panic!("cannot read synthetic start marker: {error}"),
            }
        }

        async fn wait_starts(&self, suffix: &str, count: usize) {
            tokio::time::timeout(Duration::from_secs(20), async {
                while self.starts(suffix).len() < count {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("synthetic service was not started");
            wait_for_fixture_marker(&self.data(suffix).join("ready")).await;
        }

        fn replace_temp(&self, suffix: &str) -> (PathBuf, PathBuf) {
            let parent = self
                .config
                .path()
                .join("extensions/state")
                .join(format!("example.{suffix}"))
                .join("tmp/lifecycle");
            let mut entries = fs::read_dir(parent)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>();
            assert_eq!(entries.len(), 1);
            let named = entries.pop().unwrap();
            let retained = named.with_extension("retained");
            fs::rename(&named, &retained).unwrap();
            fs::create_dir(&named).unwrap();
            fs::write(named.join("replacement-generation"), b"untouched").unwrap();
            (named, retained)
        }

        fn supervisor(&self) -> Arc<ExtensionSupervisor> {
            ExtensionSupervisor::new_with_lifecycle(LifecycleDispatcher::new(
                Uuid::new_v4(),
                HashSet::from([self.before]),
            ))
        }

        /// Save `revision` with exactly these packages switched off, under the
        /// lock a writer holds.
        fn commit(&self, revision: u64, disabled: &[&str]) {
            let root = self.config.path().join("extensions");
            let lock = File::open(root.join(".state.lock")).unwrap();
            fs2::FileExt::lock_exclusive(&lock).unwrap();
            for file in [
                "installs.json",
                "trust.json",
                "enabled.json",
                "service-grants.json",
            ] {
                let mut document: serde_json::Value =
                    serde_json::from_slice(&fs::read(root.join(file)).unwrap()).unwrap();
                document["state_revision"] = serde_json::json!(revision);
                if file == "enabled.json" {
                    for row in document["extensions"].as_array_mut().unwrap() {
                        let enabled = !disabled.contains(&row["id"].as_str().unwrap());
                        for project in row["projects"].as_array_mut().unwrap() {
                            project["enabled"] = serde_json::json!(enabled);
                        }
                    }
                }
                fs::write(root.join(file), serde_json::to_vec(&document).unwrap()).unwrap();
            }
        }

        /// Why this package's service was first asked to stop.
        fn first_stop_reason(&self, suffix: &str) -> String {
            let stops = fs::read_to_string(self.data(suffix).join("stops")).unwrap();
            let frame: serde_json::Value =
                serde_json::from_str(stops.lines().next().unwrap()).unwrap();
            frame["reason"].as_str().unwrap().to_owned()
        }
    }

    impl ExtensionSupervisor {
        /// One pass, with the one answer a project change gets.
        async fn reconcile(
            &self,
            config_dir: &Path,
            projects: &HashSet<Uuid>,
            services: &mut BTreeMap<ServiceKey, ManagedService>,
        ) -> Result<(), ProjectSnapshotError> {
            self.run_pass(config_dir, projects, services)
                .await?
                .complete()
        }

        /// Stop one service as a pass does.
        async fn stop_managed(
            &self,
            mut managed: ManagedService,
            reason: ShutdownReason,
        ) -> Result<(), ProjectSnapshotError> {
            request_service_stop(&mut managed, reason);
            let mut services = BTreeMap::from([(RecoveryFixture::key("a"), managed)]);
            let stops = self.join_stopping(&mut services).await;
            assert!(services.is_empty(), "the service outlived its limit");
            if stops[0].1 {
                Ok(())
            } else {
                Err(ProjectSnapshotError::CleanupIncomplete)
            }
        }
    }

    fn package_status(supervisor: &ExtensionSupervisor, package_id: &str) -> RuntimeStatus {
        supervisor
            .status_cache()
            .snapshot()
            .into_iter()
            .find(|status| status.package_id == package_id)
            .expect("the package has a cached service")
    }

    async fn wait_until(what: &str, done: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(60), async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never happened: {what}"));
    }

    async fn stop_recovery_services(
        supervisor: &ExtensionSupervisor,
        mut services: BTreeMap<ServiceKey, ManagedService>,
    ) {
        for managed in services.values_mut() {
            request_service_stop(managed, ShutdownReason::DaemonStopping);
        }
        let stops = supervisor.join_stopping(&mut services).await;
        assert!(stops.iter().all(|(_, proven)| *proven), "{stops:?}");
        assert!(services.is_empty(), "a service outlived its limit");
        assert_eq!(supervisor.retry_retained_cleanup().await, Ok(()));
    }

    #[tokio::test]
    async fn supervision_recovery_stops_all_obsolete_services_and_recovers_only_proven_keys() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let mut services = BTreeMap::new();
        supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.before]),
                &mut services,
            )
            .await
            .unwrap();
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        let old_a = fixture.starts("a")[0];
        let old_b = fixture.starts("b")[0];
        let history = Arc::clone(&services[&RecoveryFixture::key("a")].history);
        let (named, retained) = fixture.replace_temp("a");
        let result = supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.after]),
                &mut services,
            )
            .await;
        fixture.wait_starts("c", 1).await;
        let old_groups_gone =
            !group_has_live_members(old_a).unwrap() && !group_has_live_members(old_b).unwrap();
        let surviving_keys: Vec<_> = services.keys().cloned().collect();
        let retained_keys: Vec<_> = supervisor
            .retained_cleanup
            .lock()
            .await
            .iter()
            .map(|row| row.key.clone())
            .collect();
        let repeated = supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.after]),
                &mut services,
            )
            .await;
        let withheld_starts = fixture.starts("a").len();
        restore_active_temp_generation(&named, &retained);
        let recovered = supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.after]),
                &mut services,
            )
            .await;
        fixture.wait_starts("a", 2).await;
        let same_history = Arc::ptr_eq(&history, &services[&RecoveryFixture::key("a")].history);
        let c_starts = fixture.starts("c").len();
        stop_recovery_services(&supervisor, services).await;

        assert_eq!(result, Err(ProjectSnapshotError::CleanupIncomplete));
        assert_eq!(repeated, Err(ProjectSnapshotError::CleanupIncomplete));
        assert!(
            old_groups_gone,
            "failure in A must not leave obsolete B alive"
        );
        assert_eq!(surviving_keys, [RecoveryFixture::key("c")]);
        assert_eq!(retained_keys, [RecoveryFixture::key("a")]);
        assert_eq!(withheld_starts, 1);
        assert_eq!(recovered, Ok(()));
        assert!(
            same_history,
            "delayed same-digest replacement retains restart history"
        );
        assert_eq!(c_starts, 1);
        assert!(!named.exists());
    }

    #[tokio::test]
    async fn supervision_recovery_preserves_open_circuit_across_delayed_scope_change() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let mut services = BTreeMap::new();
        supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.before]),
                &mut services,
            )
            .await
            .unwrap();
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        let history = Arc::clone(&services[&RecoveryFixture::key("a")].history);
        {
            let mut history = history.lock().unwrap();
            history.circuit_open = true;
            history.restart_count = 4;
            history.backoff_index = 3;
            history.failures.push_back(tokio::time::Instant::now());
            history.blocked_reason = Some(RuntimeReason::UnexpectedExit);
        }
        let (named, retained) = fixture.replace_temp("a");
        let incomplete = supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.after]),
                &mut services,
            )
            .await;
        restore_active_temp_generation(&named, &retained);
        let recovered = supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.after]),
                &mut services,
            )
            .await;
        wait_for_runtime_state(&supervisor.status, RuntimeState::CircuitOpen).await;
        let same_history = Arc::ptr_eq(&history, &services[&RecoveryFixture::key("a")].history);
        let a_starts = fixture.starts("a").len();
        stop_recovery_services(&supervisor, services).await;
        assert_eq!(incomplete, Err(ProjectSnapshotError::CleanupIncomplete));
        assert_eq!(recovered, Ok(()));
        assert!(same_history);
        assert_eq!(
            a_starts, 1,
            "scope recovery cannot reset an open circuit and respawn"
        );
        let history = history.lock().unwrap();
        assert!(history.circuit_open);
        assert_eq!(history.restart_count, 4);
        assert_eq!(history.backoff_index, 3);
        assert_eq!(history.failures.len(), 1);
    }

    #[tokio::test]
    async fn supervision_recovery_reports_incomplete_ack_then_retries_without_another_command() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        supervisor
            .start(
                fixture.config.path().to_owned(),
                HashSet::from([fixture.before]),
            )
            .await;
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        let old_b = fixture.starts("b")[0];
        let (named, retained) = fixture.replace_temp("a");
        let ack = supervisor
            .update_project_snapshot(HashSet::from([fixture.after]))
            .await;
        fixture.wait_starts("c", 1).await;
        let b_gone = !group_has_live_members(old_b).unwrap();
        let withheld = fixture.starts("a").len();
        restore_active_temp_generation(&named, &retained);
        // No second command: the retained authority and the project snapshot
        // must survive the failed ACK and drive scheduled recovery.
        fixture.wait_starts("a", 2).await;
        supervisor.shutdown().await;
        assert_eq!(ack, Err(ProjectSnapshotError::CleanupIncomplete));
        assert!(b_gone);
        assert_eq!(withheld, 1);
        assert_eq!(fixture.starts("c").len(), 1);
        assert!(supervisor.retained_cleanup.lock().await.is_empty());
        for suffix in ["a", "b", "c"] {
            for pid in fixture.starts(suffix) {
                assert!(!group_has_live_members(pid).unwrap());
            }
        }
    }

    #[tokio::test]
    async fn supervision_recovery_finished_owner_proof_survives_cleanup_before_stale_join() {
        let script = r#"#!/bin/sh
printf '%s\n' $$ >> "$HOME/starts"
if [ ! -e "$HOME/allow-ready" ]; then
 printf entered > "$HOME/startup-entered"
 sleep 30
 exit 0
fi
IFS= read -r hello || exit 10
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":[],"resume":null}'
IFS= read -r ready || exit 11
printf ready > "$HOME/ready"
while IFS= read -r frame; do
 case "$frame" in
  *'"frame":"ping"'*) nonce=${frame#*\"nonce\":\"}; nonce=${nonce%%\"*}; printf '{"protocol":"ocean.extension.service","version":1,"frame":"pong","nonce":"%s"}\n' "$nonce" ;;
  *'"frame":"shutdown"'*) printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'; exit 0 ;;
 esac
done
"#;
        let fixture = RecoveryFixture::with_a_script(Some(script));
        let supervisor = fixture.supervisor();
        let mut activation =
            read_service_activations(fixture.config.path(), &HashSet::from([fixture.before]))
                .unwrap()
                .into_iter()
                .find(|activation| activation.package_id == "example.a")
                .unwrap();
        activation.startup_timeout = Duration::from_secs(10);
        let history = Arc::new(std::sync::Mutex::new(RestartHistory {
            restart_count: 3,
            backoff_index: 2,
            failures: VecDeque::from([tokio::time::Instant::now()]),
            ..RestartHistory::default()
        }));
        let key = RecoveryFixture::key("a");
        let managed = supervisor.spawn_managed(activation, Arc::clone(&history), 0);
        let proof = Arc::clone(&managed.cleanup_proof);
        let mut services = BTreeMap::from([(key.clone(), managed)]);
        wait_for_fixture_marker(&fixture.data("a").join("startup-entered")).await;
        let old_pid = fixture.starts("a")[0];
        let (named, retained) = fixture.replace_temp("a");
        wait_for_managed_completion(&services[&key]).await;
        let owner_finished = services[&key].task.is_finished();
        let returned_exact_authority = {
            let retained = supervisor.retained_cleanup.lock().await;
            retained.len() == 1
                && retained[0].key == key
                && Arc::ptr_eq(&retained[0].cleanup_proof, &proof)
        };
        let still_retained = proof.get() == CleanupProgress::Retained;
        let old_group_gone = !group_has_live_members(old_pid).unwrap();

        // Restore the captured temp generation BEFORE reconciliation. Its
        // first step consumes this authority successfully; only afterwards
        // does the stale scope join the already-finished task.
        restore_active_temp_generation(&named, &retained);
        fs::write(fixture.data("a").join("allow-ready"), b"ready now").unwrap();
        let ack = supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.after]),
                &mut services,
            )
            .await;
        fixture.wait_starts("a", 2).await;
        fixture.wait_starts("c", 1).await;
        let recovered_exact_proof = proof.get() == CleanupProgress::Proven;
        let no_tombstone = supervisor.failed_stops.lock().await.is_empty();
        let no_retained = supervisor.retained_cleanup.lock().await.is_empty();
        let replacement = &services[&key];
        let same_history = Arc::ptr_eq(&replacement.history, &history);
        let new_owner_proof = !Arc::ptr_eq(&replacement.cleanup_proof, &proof);
        let new_scope = replacement.descriptor.effective_projects == HashSet::from([fixture.after]);
        stop_recovery_services(&supervisor, services).await;

        assert!(owner_finished && returned_exact_authority && still_retained);
        assert!(old_group_gone);
        assert_eq!(ack, Ok(()));
        assert!(recovered_exact_proof && no_tombstone && no_retained);
        assert!(same_history && new_owner_proof && new_scope);
        let history = history.lock().unwrap();
        assert_eq!(history.restart_count, 3);
        assert_eq!(history.backoff_index, 2);
        assert_eq!(history.failures.len(), 1);
        assert!(!history.circuit_open);
        assert!(!named.exists());
        for pid in fixture.starts("a") {
            assert!(!group_has_live_members(pid).unwrap());
        }
    }

    #[tokio::test]
    async fn supervision_recovery_authority_less_failure_stays_blocked_across_passes() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let activation =
            read_service_activations(fixture.config.path(), &HashSet::from([fixture.before]))
                .unwrap()
                .into_iter()
                .find(|activation| activation.package_id == "example.a")
                .unwrap();
        let key = RecoveryFixture::key("a");
        let mut services = BTreeMap::from([(
            key.clone(),
            ManagedService {
                descriptor: ServiceDescriptor::from_activation(&activation, 0),
                cancel: CancellationToken::new(),
                stop_reason: Arc::new(std::sync::Mutex::new(ShutdownReason::DaemonStopping)),
                stop_by: None,
                history: Arc::default(),
                cleanup_proof: CleanupProof::new(&key.package_id, &supervisor.activity),
                task: tokio::spawn(async {}),
            },
        )]);
        let first = supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.after]),
                &mut services,
            )
            .await;
        fixture.wait_starts("c", 1).await;
        let second = supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.after]),
                &mut services,
            )
            .await;
        let third = supervisor
            .reconcile(fixture.config.path(), &HashSet::new(), &mut services)
            .await;
        let fourth = supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.after]),
                &mut services,
            )
            .await;
        fixture.wait_starts("c", 2).await;
        for (_, managed) in services {
            supervisor
                .stop_managed(managed, ShutdownReason::DaemonStopping)
                .await
                .unwrap();
        }
        assert_eq!(
            [first, second, third, fourth],
            [Err(ProjectSnapshotError::CleanupIncomplete); 4]
        );
        assert_eq!(*supervisor.failed_stops.lock().await, BTreeSet::from([key]));
        assert!(supervisor.retained_cleanup.lock().await.is_empty());
        assert!(
            fixture.starts("a").is_empty(),
            "absence/reappearance cannot invent cleanup proof"
        );
    }

    #[tokio::test]
    async fn supervision_recovery_capacity_still_cleans_and_frees_retained_keys() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let activation =
            read_service_activations(fixture.config.path(), &HashSet::from([fixture.before]))
                .unwrap()
                .into_iter()
                .find(|activation| activation.package_id == "example.a")
                .unwrap();
        let managed = supervisor.spawn_managed(activation, Arc::default(), 0);
        fixture.wait_starts("a", 1).await;
        let (named, retained) = fixture.replace_temp("a");
        let stop = supervisor
            .stop_managed(managed, ShutdownReason::Disabled)
            .await;
        let unknown: BTreeSet<_> = (0..MAX_OWNED_SERVICE_KEYS - 1)
            .map(|index| ServiceKey {
                package_id: format!("example.blocked{index}"),
                service_id: "lifecycle".to_owned(),
            })
            .collect();
        *supervisor.failed_stops.lock().await = unknown.clone();
        // B is absent in this snapshot. Use only C, so successful A cleanup
        // frees its old key rather than immediately admitting A again.
        let enabled_path = fixture.config.path().join("extensions/enabled.json");
        let mut enabled: serde_json::Value =
            serde_json::from_slice(&fs::read(&enabled_path).unwrap()).unwrap();
        enabled["extensions"][0]["projects"] = serde_json::json!([]);
        fs::write(enabled_path, serde_json::to_vec(&enabled).unwrap()).unwrap();
        let mut services = BTreeMap::new();
        let blocked = supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.after]),
                &mut services,
            )
            .await;
        let c_withheld = fixture.starts("c").is_empty();
        let retained_at_capacity = supervisor.retained_cleanup.lock().await.len();
        restore_active_temp_generation(&named, &retained);
        let recovered = supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.after]),
                &mut services,
            )
            .await;
        fixture.wait_starts("c", 1).await;
        for (_, managed) in services {
            supervisor
                .stop_managed(managed, ShutdownReason::DaemonStopping)
                .await
                .unwrap();
        }
        assert_eq!(stop, Err(ProjectSnapshotError::CleanupIncomplete));
        assert_eq!(blocked, Err(ProjectSnapshotError::CleanupIncomplete));
        assert!(c_withheld);
        assert_eq!(retained_at_capacity, 1);
        assert_eq!(
            recovered,
            Err(ProjectSnapshotError::CleanupIncomplete),
            "unknown owners still prevent complete ACK"
        );
        assert_eq!(*supervisor.failed_stops.lock().await, unknown);
        assert!(supervisor.retained_cleanup.lock().await.is_empty());
        assert!(!named.exists(), "capacity must not prevent exact cleanup");
    }

    #[test]
    fn supervision_recovery_capacity_counts_the_union_and_accepts_an_existing_key() {
        let managed = RecoveryFixture::key("a");
        let retained = RecoveryFixture::key("b");
        let mut owned: BTreeSet<_> = (0..MAX_OWNED_SERVICE_KEYS - 2)
            .map(|index| ServiceKey {
                package_id: format!("example.blocked{index}"),
                service_id: "lifecycle".to_owned(),
            })
            .chain([
                managed.clone(),
                retained.clone(),
                managed.clone(),
                retained.clone(),
            ])
            .collect();
        assert_eq!(owned.len(), MAX_OWNED_SERVICE_KEYS);
        assert!(admit_owner_key(&mut owned, &managed));
        assert!(!admit_owner_key(&mut owned, &RecoveryFixture::key("c")));
        assert_eq!(owned.len(), MAX_OWNED_SERVICE_KEYS);
        owned.remove(&retained);
        assert!(admit_owner_key(&mut owned, &RecoveryFixture::key("c")));
        assert_eq!(owned.len(), MAX_OWNED_SERVICE_KEYS);
    }

    #[tokio::test]
    async fn supervision_recovery_final_cleanup_retries_every_authority_and_retains_failures() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let activations =
            read_service_activations(fixture.config.path(), &HashSet::from([fixture.before]))
                .unwrap();
        let mut services: BTreeMap<_, _> = activations
            .into_iter()
            .map(|activation| {
                let key = RuntimeStatusCache::key(&activation);
                (key, supervisor.spawn_managed(activation, Arc::default(), 0))
            })
            .collect();
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        let (named_a, retained_a) = fixture.replace_temp("a");
        let (named_b, retained_b) = fixture.replace_temp("b");
        for managed in services.values_mut() {
            request_service_stop(managed, ShutdownReason::DaemonStopping);
        }
        let stops = supervisor.join_stopping(&mut services).await;
        restore_active_temp_generation(&named_b, &retained_b);
        let retry = supervisor.retry_retained_cleanup().await;
        let remaining: Vec<_> = supervisor
            .retained_cleanup
            .lock()
            .await
            .iter()
            .map(|row| row.key.clone())
            .collect();
        // A is still unproven at shutdown. Final cleanup cannot discard its
        // captured descriptors just because there will be no more timer pass.
        supervisor.shutdown().await;
        let after_shutdown: Vec<_> = supervisor
            .retained_cleanup
            .lock()
            .await
            .iter()
            .map(|row| row.key.clone())
            .collect();
        restore_active_temp_generation(&named_a, &retained_a);
        let recovered = supervisor.retry_retained_cleanup().await;
        assert_eq!(
            stops,
            ["a", "b"].map(|suffix| (RecoveryFixture::key(suffix), false))
        );
        assert_eq!(retry, Err(ProjectSnapshotError::CleanupIncomplete));
        assert_eq!(remaining, [RecoveryFixture::key("a")]);
        assert_eq!(after_shutdown, [RecoveryFixture::key("a")]);
        assert_eq!(recovered, Ok(()));
        assert!(!named_a.exists());
        assert!(!named_b.exists());
        for suffix in ["a", "b"] {
            for pid in fixture.starts(suffix) {
                assert!(!group_has_live_members(pid).unwrap());
            }
        }
    }

    #[tokio::test]
    async fn supervision_recovery_startup_reader_failure_recovers_without_a_command() {
        let fixture = RecoveryFixture::new();
        let installs = fixture.config.path().join("extensions/installs.json");
        let good = fs::read(&installs).unwrap();
        fs::write(&installs, b"broken synthetic registry").unwrap();
        let supervisor = fixture.supervisor();
        supervisor
            .start(
                fixture.config.path().to_owned(),
                HashSet::from([fixture.before]),
            )
            .await;
        let failure = supervisor
            .update_project_snapshot(HashSet::from([fixture.before]))
            .await;
        let no_early_starts = fixture.starts("a").is_empty() && fixture.starts("b").is_empty();
        fs::write(installs, good).unwrap();
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        supervisor.shutdown().await;
        assert_eq!(failure, Err(ProjectSnapshotError::RegistryUnavailable));
        assert!(no_early_starts);
        assert!(fixture.starts("c").is_empty());
        for suffix in ["a", "b"] {
            for pid in fixture.starts(suffix) {
                assert!(!group_has_live_members(pid).unwrap());
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn supervision_recovery_retry_is_capped_resets_after_success_and_is_cancellable() {
        let mut retry = ReconcileRetry::default();
        for delay in [
            500, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000,
        ] {
            let now = tokio::time::Instant::now();
            retry.completed(false);
            assert_eq!(retry.at.unwrap() - now, Duration::from_millis(delay));
            tokio::time::advance(Duration::from_millis(delay)).await;
            wait_reconcile_retry(retry.at).await;
        }
        retry.completed(true);
        assert!(retry.at.is_none());
        retry.completed(false);
        assert_eq!(
            retry.at.unwrap() - tokio::time::Instant::now(),
            Duration::from_millis(500)
        );
        let cancel = CancellationToken::new();
        cancel.cancel();
        tokio::select! {
            biased;
            () = cancel.cancelled() => {},
            () = wait_reconcile_retry(retry.at) => panic!("cancelled retry must not wait for its timer"),
        }
    }

    #[tokio::test]
    async fn supervision_recovery_shutdown_interrupts_a_pending_startup_retry() {
        let fixture = RecoveryFixture::new();
        fs::write(
            fixture.config.path().join("extensions/installs.json"),
            b"broken registry",
        )
        .unwrap();
        let supervisor = fixture.supervisor();
        supervisor
            .start(
                fixture.config.path().to_owned(),
                HashSet::from([fixture.before]),
            )
            .await;
        let failure = supervisor
            .update_project_snapshot(HashSet::from([fixture.before]))
            .await;
        tokio::time::timeout(Duration::from_secs(2), supervisor.shutdown())
            .await
            .expect("shutdown must interrupt backoff rather than wait for the next pass");
        assert_eq!(failure, Err(ProjectSnapshotError::RegistryUnavailable));
        assert!(fixture.starts("a").is_empty());
        assert!(fixture.starts("b").is_empty());
    }

    #[test]
    fn activity_ledger_counts_owners_and_in_flight_reconciliation_passes() {
        let ledger = ServiceActivityLedger::default();
        let facts = |package_id: &str| {
            let ActivitySnapshot {
                stopped,
                reconciling,
            } = ledger.snapshot(package_id);
            (stopped, reconciling)
        };
        assert_eq!(facts("example.a"), (true, false));
        let first = CleanupProof::new("example.a", &ledger);
        let second = CleanupProof::new("example.a", &ledger);
        assert_eq!(facts("example.a"), (false, false));
        assert_eq!(facts("example.b"), (true, false));

        let pass = ledger.begin_pass();
        assert_eq!(facts("example.a"), (false, true));
        assert_eq!(facts("example.b"), (true, true));
        drop(pass);
        assert_eq!(facts("example.b"), (true, false));

        first.set(CleanupProgress::Retained);
        first.set(CleanupProgress::Proven);
        assert_eq!(facts("example.a"), (false, false));
        second.set(CleanupProgress::Proven);
        assert_eq!(facts("example.a"), (true, false));

        // An owner that is gone without a proof still counts.
        drop(CleanupProof::new("example.b", &ledger));
        assert_eq!(facts("example.b"), (false, false));
    }

    #[test]
    fn activation_descriptor_ignores_the_global_revision_but_not_the_package_generation() {
        let (_temp, mut activation) = executable_fixture("#!/bin/sh\nexit 0\n");
        let before = ServiceDescriptor::from_activation(&activation, 3);
        activation.activation_revision += 5;
        assert!(before == ServiceDescriptor::from_activation(&activation, 3));
        assert!(before != ServiceDescriptor::from_activation(&activation, 4));
        activation.args.push("--changed".to_owned());
        assert!(before != ServiceDescriptor::from_activation(&activation, 3));
        activation.args.pop();
        activation.effective_projects.insert(Uuid::new_v4());
        assert!(before != ServiceDescriptor::from_activation(&activation, 3));
    }

    #[tokio::test]
    async fn a_pass_owns_every_service_it_started_when_it_ends() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let mut services = BTreeMap::new();
        supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.before]),
                &mut services,
            )
            .await
            .unwrap();
        // Read before the new service tasks had a chance to run.
        let started = ["example.a", "example.b", "example.c"].map(|id| supervisor.snapshot(id));
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        stop_recovery_services(&supervisor, services).await;
        let between_passes = |stopped| ActivitySnapshot {
            stopped,
            reconciling: false,
        };
        assert_eq!(started, [false, false, true].map(between_passes));
        assert_eq!(
            ["example.a", "example.b"].map(|id| supervisor.snapshot(id)),
            [true, true].map(between_passes)
        );
    }

    #[tokio::test]
    async fn the_writer_removes_a_package_only_after_the_pass_that_stopped_it() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let projects = HashSet::from([fixture.before]);
        supervisor
            .start(fixture.config.path().to_owned(), projects.clone())
            .await;
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        let writer = RegistryWriter::new(fixture.config.path().to_owned());
        let remove = || {
            writer
                .remove("example.b", 8, false, supervisor.as_ref())
                .map(|outcome| outcome.state_revision)
                .map_err(|error| error.code)
        };
        writer
            .disable(
                "example.b",
                7,
                EnablementScope::Project(fixture.before),
                &projects,
            )
            .unwrap();
        let running = remove();

        // B can end while the pass cannot.
        let held = supervisor.hold_passes().await;
        let reconcile = tokio::spawn({
            let supervisor = Arc::clone(&supervisor);
            async move {
                supervisor
                    .reconcile_registry(8, "example.b", Some(ActivationReset::Disabled))
                    .await
            }
        });
        wait_until("the service of B is gone", || {
            supervisor.snapshot("example.b").stopped
        })
        .await;
        let reconciling = remove();
        drop(held);
        let reconciled = reconcile.await.unwrap();
        let removed = remove();
        let after = supervisor
            .reconcile_registry(9, "example.b", Some(ActivationReset::Disabled))
            .await;
        let reached = supervisor.reconciled_revision();
        let a = package_status(&supervisor, "example.a");
        supervisor.shutdown().await;

        assert_eq!(running, Err("extension_active"));
        assert_eq!(reconciling, Err("reconciliation_in_progress"));
        assert_eq!(reconciled, SupervisorReconcile::Complete { reaped: true });
        assert_eq!(removed, Ok(9));
        assert_eq!(after, SupervisorReconcile::Complete { reaped: false });
        assert_eq!(reached, Some(9));
        // A runs on, and its row keeps the revision its process was given.
        assert_eq!(fixture.starts("a").len(), 1);
        assert_eq!(a.activation_revision, 7);
    }

    #[tokio::test]
    async fn a_registry_change_keeps_the_last_project_snapshot_and_restarts_nothing() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        supervisor
            .start(
                fixture.config.path().to_owned(),
                HashSet::from([fixture.before]),
            )
            .await;
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        supervisor
            .update_project_snapshot(HashSet::from([fixture.after]))
            .await
            .unwrap();
        fixture.wait_starts("a", 2).await;
        fixture.wait_starts("c", 1).await;
        let epochs = || {
            ["example.a", "example.c"].map(|id| package_status(&supervisor, id).activation_epoch)
        };
        let before = epochs();
        fixture.commit(8, &[]);
        let unchanged = supervisor.reconcile_registry(8, "example.c", None).await;
        let after = epochs();
        let b = supervisor.snapshot("example.b");
        supervisor.shutdown().await;
        assert_eq!(unchanged, SupervisorReconcile::Complete { reaped: false });
        assert_eq!(before, after);
        assert!(b.stopped);
        assert_eq!(
            ["a", "b", "c"].map(|id| fixture.starts(id).len()),
            [2, 1, 1]
        );
    }

    #[tokio::test]
    async fn a_change_that_no_pass_read_is_blocked_or_pending() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        supervisor
            .start(
                fixture.config.path().to_owned(),
                HashSet::from([fixture.before]),
            )
            .await;
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        // The registry on disk is older than the change it is asked about.
        let older = supervisor.reconcile_registry(8, "example.a", None).await;
        let reached = supervisor.reconciled_revision();
        supervisor.shutdown().await;
        let stopped = supervisor.reconcile_registry(7, "example.a", None).await;
        assert_eq!(older, SupervisorReconcile::Blocked { owned: true });
        assert_eq!(reached, Some(7));
        assert_eq!(stopped, SupervisorReconcile::Pending { owned: false });
    }

    #[tokio::test]
    async fn a_pass_with_every_service_disabled_still_reports_its_revision() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let projects = HashSet::from([fixture.before]);
        let mut services = BTreeMap::new();
        let before = supervisor.reconciled_revision();
        supervisor
            .run_pass(fixture.config.path(), &projects, &mut services)
            .await
            .unwrap();
        let enabled = supervisor.reconciled_revision();
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;

        fixture.commit(8, &["example.a", "example.b", "example.c"]);
        let disabled = supervisor
            .run_pass(fixture.config.path(), &projects, &mut services)
            .await;
        assert_eq!((before, enabled), (None, Some(7)));
        assert_eq!(
            disabled,
            Ok(ReconcileReport {
                revision: 8,
                stopped_packages: BTreeSet::from(["example.a".to_owned(), "example.b".to_owned()]),
                incomplete_packages: BTreeSet::new(),
            })
        );
        assert_eq!(supervisor.reconciled_revision(), Some(8));
        assert!(services.is_empty());

        // A pass without a report does not count.
        fs::write(
            fixture.config.path().join("extensions/installs.json"),
            b"broken synthetic registry",
        )
        .unwrap();
        assert_eq!(
            supervisor
                .run_pass(fixture.config.path(), &projects, &mut services)
                .await,
            Err(ProjectSnapshotError::RegistryUnavailable)
        );
        assert_eq!(supervisor.reconciled_revision(), Some(8));
    }

    #[tokio::test]
    async fn disable_then_enable_before_a_pass_mints_a_new_epoch() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        supervisor
            .start(
                fixture.config.path().to_owned(),
                HashSet::from([fixture.before]),
            )
            .await;
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        let old = ["example.a", "example.b"].map(|id| package_status(&supervisor, id));

        // Revision 8 disabled A and 9 enabled it again before any pass ran.
        fixture.commit(9, &[]);
        let disabled = supervisor
            .reconcile_registry(8, "example.a", Some(ActivationReset::Disabled))
            .await;
        let enabled = supervisor.reconcile_registry(9, "example.a", None).await;
        fixture.wait_starts("a", 2).await;
        let new = ["example.a", "example.b"].map(|id| package_status(&supervisor, id));
        let old_group_gone = !group_has_live_members(fixture.starts("a")[0]).unwrap();
        supervisor.shutdown().await;

        assert_eq!(disabled, SupervisorReconcile::Complete { reaped: true });
        assert_eq!(enabled, SupervisorReconcile::Complete { reaped: false });
        assert_ne!(new[0].activation_epoch, old[0].activation_epoch);
        assert_eq!(new[0].activation_revision, 9);
        assert!(old_group_gone);
        assert_eq!(fixture.first_stop_reason("a"), "disabled");
        assert_eq!(fixture.starts("b").len(), 1);
        assert_eq!(new[1].activation_epoch, old[1].activation_epoch);
    }

    #[tokio::test]
    async fn disable_then_enable_before_a_pass_clears_restart_history() {
        // Without a restart policy the first failure blocks the service.
        let script = r#"#!/bin/sh
printf '%s\n' $$ >> "$HOME/starts"
if [ ! -e "$HOME/failed-once" ]; then : > "$HOME/failed-once"; exit 1; fi
IFS= read -r hello || exit 10
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":[],"resume":null}'
IFS= read -r ready || exit 11
printf ready > "$HOME/ready"
while IFS= read -r frame; do
 case "$frame" in
  *'"frame":"shutdown"'*) printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'; exit 0 ;;
 esac
done
"#;
        let fixture = RecoveryFixture::with_a_script(Some(script));
        let supervisor = fixture.supervisor();
        supervisor
            .start(
                fixture.config.path().to_owned(),
                HashSet::from([fixture.before]),
            )
            .await;
        wait_for_runtime_state(&supervisor.status, RuntimeState::Unhealthy).await;

        // A change to another package leaves A blocked.
        fixture.commit(8, &["example.b"]);
        let other = supervisor
            .reconcile_registry(8, "example.b", Some(ActivationReset::Disabled))
            .await;
        let blocked = package_status(&supervisor, "example.a").state;
        let starts = fixture.starts("a").len();
        // Revision 9 disabled A and 10 enabled it again before any pass ran.
        fixture.commit(10, &["example.b"]);
        let disabled = supervisor
            .reconcile_registry(9, "example.a", Some(ActivationReset::Disabled))
            .await;
        fixture.wait_starts("a", 2).await;
        supervisor.shutdown().await;
        assert_eq!(other, SupervisorReconcile::Complete { reaped: true });
        assert_eq!((blocked, starts), (RuntimeState::Unhealthy, 1));
        assert_eq!(disabled, SupervisorReconcile::Complete { reaped: true });
    }

    #[tokio::test]
    async fn a_reset_drops_the_history_that_a_delayed_cleanup_kept() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let after = HashSet::from([fixture.after]);
        let mut services = BTreeMap::new();
        supervisor
            .reconcile(
                fixture.config.path(),
                &HashSet::from([fixture.before]),
                &mut services,
            )
            .await
            .unwrap();
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        {
            let mut history = services[&RecoveryFixture::key("a")].history.lock().unwrap();
            history.circuit_open = true;
            history.blocked_reason = Some(RuntimeReason::UnexpectedExit);
        }
        let (named, retained) = fixture.replace_temp("a");
        let incomplete = supervisor
            .reconcile(fixture.config.path(), &after, &mut services)
            .await;
        let kept: Vec<_> = supervisor
            .pending_histories
            .lock()
            .await
            .keys()
            .cloned()
            .collect();
        supervisor.record_reset("example.a", ActivationReset::Reconfigured);
        restore_active_temp_generation(&named, &retained);
        let recovered = supervisor
            .reconcile(fixture.config.path(), &after, &mut services)
            .await;
        // An open circuit would never start it again.
        fixture.wait_starts("a", 2).await;
        stop_recovery_services(&supervisor, services).await;
        assert_eq!(incomplete, Err(ProjectSnapshotError::CleanupIncomplete));
        assert_eq!(kept, [RecoveryFixture::key("a")]);
        assert_eq!(recovered, Ok(()));
    }

    #[tokio::test]
    async fn a_disable_in_one_scope_starts_a_new_activation_but_retries_no_open_circuit() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let projects = HashSet::from([fixture.before]);
        let mut services = BTreeMap::new();
        supervisor
            .reconcile(fixture.config.path(), &projects, &mut services)
            .await
            .unwrap();
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        let old = package_status(&supervisor, "example.a").activation_epoch;
        {
            let mut history = services[&RecoveryFixture::key("a")].history.lock().unwrap();
            history.circuit_open = true;
            history.blocked_reason = Some(RuntimeReason::UnexpectedExit);
        }
        // One scope was disabled and enabled again before any pass ran, so the
        // registry reads as before.
        supervisor.record_reset("example.a", ActivationReset::Narrowed);
        let report = supervisor
            .run_pass(fixture.config.path(), &projects, &mut services)
            .await
            .unwrap();
        wait_for_runtime_state(&supervisor.status, RuntimeState::CircuitOpen).await;
        let new = package_status(&supervisor, "example.a").activation_epoch;
        // A full disable is a reason to try it again.
        supervisor.record_reset("example.a", ActivationReset::Disabled);
        supervisor
            .run_pass(fixture.config.path(), &projects, &mut services)
            .await
            .unwrap();
        fixture.wait_starts("a", 2).await;
        stop_recovery_services(&supervisor, services).await;
        assert_eq!(
            report.stopped_packages,
            BTreeSet::from(["example.a".to_owned()])
        );
        assert_ne!(new, old);
        assert_eq!(fixture.first_stop_reason("a"), "reconfigure");
    }

    #[tokio::test]
    async fn a_reset_survives_a_command_that_never_reached_the_queue() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let projects = HashSet::from([fixture.before]);
        let mut services = BTreeMap::new();
        supervisor
            .reconcile(fixture.config.path(), &projects, &mut services)
            .await
            .unwrap();
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        // Nothing drains the queue of a supervisor that was not started.
        while supervisor
            .command_tx
            .try_send(ReconcileCommand {
                projects: None,
                completed: oneshot::channel().0,
            })
            .is_ok()
        {}
        let gave_up = tokio::time::timeout(
            Duration::from_millis(50),
            supervisor.reconcile_registry(7, "example.a", Some(ActivationReset::Reconfigured)),
        )
        .await
        .is_err();
        let report = supervisor
            .run_pass(fixture.config.path(), &projects, &mut services)
            .await
            .unwrap();
        fixture.wait_starts("a", 2).await;
        stop_recovery_services(&supervisor, services).await;
        assert!(gave_up);
        assert_eq!(
            report.stopped_packages,
            BTreeSet::from(["example.a".to_owned()])
        );
        assert_eq!(fixture.first_stop_reason("a"), "reconfigure");
    }

    #[tokio::test]
    async fn a_reset_during_the_registry_read_is_left_to_the_next_pass() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let projects = HashSet::from([fixture.before]);
        let mut services = BTreeMap::new();
        supervisor
            .reconcile(fixture.config.path(), &projects, &mut services)
            .await
            .unwrap();
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        // What the waiting pass reads may be older than the change behind the
        // reset, so it must not act on that reset.
        let lock = File::open(fixture.config.path().join("extensions/.state.lock")).unwrap();
        fs2::FileExt::lock_exclusive(&lock).unwrap();
        let (during, ()) = tokio::join!(
            biased;
            supervisor.run_pass(fixture.config.path(), &projects, &mut services),
            async {
                supervisor.record_reset("example.a", ActivationReset::Disabled);
                drop(lock);
            }
        );
        let next = supervisor
            .run_pass(fixture.config.path(), &projects, &mut services)
            .await
            .unwrap();
        fixture.wait_starts("a", 2).await;
        stop_recovery_services(&supervisor, services).await;
        assert!(during.unwrap().stopped_packages.is_empty());
        assert_eq!(
            next.stopped_packages,
            BTreeSet::from(["example.a".to_owned()])
        );
    }

    #[tokio::test]
    async fn one_retained_cleanup_failure_does_not_block_other_packages() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        supervisor
            .start(
                fixture.config.path().to_owned(),
                HashSet::from([fixture.before]),
            )
            .await;
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        let (named, retained) = fixture.replace_temp("a");

        fixture.commit(8, &["example.a"]);
        let a = supervisor
            .reconcile_registry(8, "example.a", Some(ActivationReset::Disabled))
            .await;
        let a_gone = !group_has_live_members(fixture.starts("a")[0]).unwrap();
        fixture.commit(9, &["example.a", "example.b"]);
        let b = supervisor
            .reconcile_registry(9, "example.b", Some(ActivationReset::Disabled))
            .await;
        let b_gone = !group_has_live_members(fixture.starts("b")[0]).unwrap();
        let stopped = ["example.a", "example.b"].map(|id| supervisor.snapshot(id).stopped);

        // The supervisor's own retry finishes A.
        restore_active_temp_generation(&named, &retained);
        wait_until("the retained cleanup of A is proved", || {
            supervisor.snapshot("example.a").stopped
        })
        .await;
        let removed = !named.exists();
        supervisor.shutdown().await;
        assert_eq!(a, SupervisorReconcile::CleanupIncomplete);
        assert_eq!(b, SupervisorReconcile::Complete { reaped: true });
        assert!(a_gone && b_gone);
        assert_eq!(stopped, [false, true]);
        assert!(removed);
    }

    #[tokio::test]
    async fn a_dead_or_unproved_stop_never_releases_ownership() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let projects = HashSet::from([fixture.before]);
        let mut services = BTreeMap::new();
        supervisor
            .reconcile(fixture.config.path(), &projects, &mut services)
            .await
            .unwrap();
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        // The task that owns A dies and hands nothing back, as after a panic.
        // B stops, but its temp root cannot be proved gone.
        services[&RecoveryFixture::key("a")].task.abort();
        let (named, retained) = fixture.replace_temp("b");
        fixture.commit(8, &["example.a", "example.b"]);
        let both = BTreeSet::from(["example.a".to_owned(), "example.b".to_owned()]);
        let stopped = || ["example.a", "example.b"].map(|id| supervisor.snapshot(id).stopped);
        for _ in 0..2 {
            let report = supervisor
                .run_pass(fixture.config.path(), &projects, &mut services)
                .await
                .unwrap();
            assert!(report.stopped_packages.is_empty());
            assert_eq!(report.incomplete_packages, both);
            assert_eq!(stopped(), [false, false]);
        }
        assert!(services.is_empty());

        supervisor.shutdown().await;
        assert_eq!(stopped(), [false, false]);
        restore_active_temp_generation(&named, &retained);
        // The retry at shutdown proves B. Nothing can ever prove A.
        supervisor.shutdown().await;
        assert_eq!(stopped(), [false, true]);
        let orphan = fixture.starts("a")[0];
        wait_until("the service of A ended with its input", || {
            !group_has_live_members(orphan).unwrap()
        })
        .await;
    }

    /// A start that never returns keeps its thread and never sees that it has to
    /// stop. The test makes one by holding the history that every start reads.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_that_never_returns_holds_up_neither_other_changes_nor_the_shutdown() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        let projects = HashSet::from([fixture.before]);
        let a = read_service_activations(fixture.config.path(), &projects)
            .unwrap()
            .into_iter()
            .find(|activation| activation.package_id == "example.a")
            .unwrap();
        let history = Arc::new(std::sync::Mutex::new(RestartHistory::default()));
        supervisor.pending_histories.lock().await.insert(
            RecoveryFixture::key("a"),
            PendingRestartHistory {
                package_digest: a.package_digest,
                generation: 0,
                history: Arc::clone(&history),
            },
        );
        let (release, released) = std::sync::mpsc::channel::<()>();
        std::thread::spawn({
            let history = Arc::clone(&history);
            move || {
                let _held = history.lock().unwrap();
                let _ = released.recv();
            }
        });
        wait_until("the history is held", || history.try_lock().is_err()).await;
        supervisor
            .start(fixture.config.path().to_owned(), projects)
            .await;
        fixture.wait_starts("b", 1).await;

        fixture.commit(8, &["example.a"]);
        let a = supervisor
            .reconcile_registry(8, "example.a", Some(ActivationReset::Disabled))
            .await;
        // A is enabled again while its first start still hangs.
        fixture.commit(9, &["example.b"]);
        let begun = tokio::time::Instant::now();
        let b = supervisor
            .reconcile_registry(9, "example.b", Some(ActivationReset::Disabled))
            .await;
        let b_gone = !group_has_live_members(fixture.starts("b")[0]).unwrap();
        let a_again = supervisor.reconcile_registry(9, "example.a", None).await;
        let ended = tokio::time::timeout(Duration::from_secs(60), supervisor.shutdown())
            .await
            .is_ok();
        let waited = begun.elapsed();
        let owned = !supervisor.snapshot("example.a").stopped;
        drop(release);
        wait_until("the start returns", || {
            supervisor.snapshot("example.a").stopped
        })
        .await;

        assert_eq!(a, SupervisorReconcile::CleanupIncomplete);
        assert_eq!(b, SupervisorReconcile::Complete { reaped: true });
        assert!(b_gone);
        assert_eq!(a_again, a, "a second A was started next to the first");
        assert!(ended, "the shutdown waits for ever");
        assert!(waited < STOP_TIMEOUT, "waited for A again: {waited:?}");
        assert!(owned);
        assert!(fixture.starts("a").is_empty());
    }

    #[tokio::test]
    async fn a_shutdown_reaches_every_service_while_a_pass_waits() {
        let fixture = RecoveryFixture::new();
        let supervisor = fixture.supervisor();
        supervisor
            .start(
                fixture.config.path().to_owned(),
                HashSet::from([fixture.before]),
            )
            .await;
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        fixture.commit(8, &["example.b"]);
        let held = supervisor.hold_passes().await;
        let change = tokio::spawn({
            let supervisor = Arc::clone(&supervisor);
            async move {
                supervisor
                    .reconcile_registry(8, "example.b", Some(ActivationReset::Disabled))
                    .await
            }
        });
        wait_until("the change stops B", || {
            supervisor.snapshot("example.b").stopped
        })
        .await;
        let shutdown = tokio::spawn({
            let supervisor = Arc::clone(&supervisor);
            async move { supervisor.shutdown().await }
        });
        wait_until("the shutdown stops A", || {
            supervisor.snapshot("example.a").stopped
        })
        .await;
        let waiting = !change.is_finished();
        drop(held);
        shutdown.await.unwrap();
        assert!(waiting);
        assert_eq!(
            change.await.unwrap(),
            SupervisorReconcile::Complete { reaped: true }
        );
        assert_eq!(fixture.first_stop_reason("a"), "daemon_stopping");
    }

    /// The clock is simulated, so the limit passes as soon as nothing else runs.
    #[tokio::test(start_paused = true)]
    async fn a_shutdown_gives_up_on_a_supervisor_that_never_ends_and_keeps_it() {
        let supervisor = RecoveryFixture::new().supervisor();
        let root_task = tokio::spawn(std::future::pending());
        *supervisor.root_task.lock().await = Some(root_task);
        tokio::time::timeout(SUPERVISOR_SHUTDOWN_TIMEOUT * 2, supervisor.shutdown())
            .await
            .expect("the shutdown waits for ever");
        let root_task = supervisor.root_task.lock().await;
        assert!(!root_task.as_ref().unwrap().is_finished());
    }

    #[tokio::test]
    async fn a_pass_waits_for_a_registry_that_a_change_holds() {
        let fixture = RecoveryFixture::new();
        let lock = File::open(fixture.config.path().join("extensions/.state.lock")).unwrap();
        fs2::FileExt::try_lock_exclusive(&lock).unwrap();
        let supervisor = fixture.supervisor();
        supervisor
            .start(
                fixture.config.path().to_owned(),
                HashSet::from([fixture.before]),
            )
            .await;
        // The writer that holds the lock sees that a pass is waiting for it.
        wait_until("a pass counts before it reads", || {
            supervisor.snapshot("example.a").reconciling
        })
        .await;
        let change = tokio::spawn({
            let supervisor = Arc::clone(&supervisor);
            async move { supervisor.reconcile_registry(7, "example.a", None).await }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        let waiting = !change.is_finished();
        let unread = supervisor.reconciled_revision();
        drop(lock);
        let change = change.await.unwrap();
        let read = supervisor.reconciled_revision();
        fixture.wait_starts("a", 1).await;
        fixture.wait_starts("b", 1).await;
        supervisor.shutdown().await;
        assert!(waiting, "gave up on a registry that was only busy");
        assert_eq!(unread, None);
        assert_eq!(change, SupervisorReconcile::Complete { reaped: false });
        assert_eq!(read, Some(7));
    }

    #[tokio::test]
    async fn a_shutdown_does_not_wait_for_a_held_registry() {
        let fixture = RecoveryFixture::new();
        let lock = File::open(fixture.config.path().join("extensions/.state.lock")).unwrap();
        fs2::FileExt::try_lock_exclusive(&lock).unwrap();
        let supervisor = fixture.supervisor();
        supervisor
            .start(
                fixture.config.path().to_owned(),
                HashSet::from([fixture.before]),
            )
            .await;
        wait_until("a pass waits for the registry", || {
            supervisor.snapshot("example.a").reconciling
        })
        .await;
        let begun = tokio::time::Instant::now();
        supervisor.shutdown().await;
        assert!(begun.elapsed() < RECONCILE_TIMEOUT / 3);
        assert!(!supervisor.snapshot("example.a").reconciling);
        assert!(fixture.starts("a").is_empty());
    }

    #[test]
    fn supervision_recovery_temp_cleanup_handles_read_only_trees_without_touching_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        fs::create_dir_all(config.join("extensions")).unwrap();
        let connection = Uuid::new_v4();
        let roots = assigned_roots(&config, "example.noop", "lifecycle", connection).unwrap();
        let named = config
            .join("extensions/state/example.noop/tmp/lifecycle")
            .join(connection.to_string());
        let nested = roots.temp.join("go/pkg/mod/example");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("cached"), b"module cache").unwrap();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("sentinel"), b"untouched").unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o555)).unwrap();
        std::os::unix::fs::symlink(&outside, roots.temp.join("link")).unwrap();
        fs::set_permissions(nested.join("cached"), fs::Permissions::from_mode(0o444)).unwrap();
        for directory in [
            &nested,
            &roots.temp.join("go/pkg/mod"),
            &roots.temp.join("go/pkg"),
            &roots.temp.join("go"),
            &roots.temp,
        ] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o555)).unwrap();
        }
        let cleaned = cleanup_temp_root(&roots);
        let outside_mode = fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
        let sentinel = fs::read(outside.join("sentinel")).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(cleaned);
        assert!(!named.exists());
        assert_eq!(outside_mode, 0o555);
        assert_eq!(sentinel, b"untouched");
        assert!(roots.data.exists());
        assert!(roots.cache.exists());
    }

    #[test]
    fn supervision_recovery_temp_retry_rewinds_the_captured_directory_stream() {
        let temp = tempfile::tempdir().unwrap();
        let directory = File::open(temp.path()).unwrap();
        fs::write(temp.path().join("first"), b"first pass").unwrap();
        remove_directory_contents(&directory).unwrap();
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
        fs::write(temp.path().join("later"), b"next pass").unwrap();
        remove_directory_contents(&directory).unwrap();
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn prioritized_control_lane_coalesces_without_an_unbounded_control_queue() {
        let controls = ControlLane::default();
        controls.ping(Uuid::new_v4());
        controls.lag(Sequence(10), Sequence(12), 3, true);
        controls.lag(Sequence(8), Sequence(20), 5, false);
        controls.reset(reset_frame(ResetReason::InvalidCursor, &[]));
        assert!(matches!(controls.pop(), Some(HostControl::Reset(_))));
        assert!(matches!(controls.pop(), Some(HostControl::Ping(_))));
        assert!(controls.pop().is_none());

        controls.ping(Uuid::new_v4());
        controls.lag(Sequence(21), Sequence(21), 1, true);
        controls.shutdown(ShutdownReason::DaemonStopping);
        assert!(matches!(controls.pop(), Some(HostControl::Shutdown(_))));
        assert!(controls.pop().is_none());
        assert_eq!(controls.lag_total.load(Ordering::Relaxed), 9);
    }

    #[test]
    fn replay_floor_cursor_requires_an_actual_retained_epoch_eligible_event() {
        let boot = Uuid::new_v4();
        let epoch = Uuid::new_v4();
        let floor = Sequence(41);
        let (reset, replay) = replay_plan(
            Some(&ResumeCursor {
                daemon_boot_id: boot,
                activation_epoch: epoch,
                after_sequence: floor,
            }),
            boot,
            epoch,
            floor,
            &[],
        );
        assert!(matches!(
            reset.map(|frame| frame.reason),
            Some(ResetReason::RetentionExceeded | ResetReason::InvalidCursor)
        ));
        assert!(replay.is_empty());
    }

    #[test]
    fn ack_ledger_is_strictly_bounded_and_releases_only_delivered_order() {
        let mut ledger = AckLedger::default();
        for sequence in 1..=ACK_WINDOW_MAX {
            ledger.record_sent(Sequence(sequence as u64)).unwrap();
        }
        assert!(ledger.is_full());
        assert!(ledger
            .record_sent(Sequence(ACK_WINDOW_MAX as u64 + 1))
            .is_err());
        assert!(ledger.acknowledge(Sequence(17)).is_ok());
        assert!(!ledger.is_full());
        assert!(ledger.acknowledge(Sequence(17)).is_err());
        assert!(ledger.acknowledge(Sequence(999_999)).is_err());
    }

    #[tokio::test]
    async fn racing_attach_ack_is_not_authoritative_until_event_write_succeeds() {
        use std::{
            future::Future,
            pin::Pin,
            sync::atomic::AtomicBool,
            task::{Context, Poll},
        };

        struct GatedWriter {
            release: oneshot::Receiver<()>,
            write_polled: Arc<AtomicBool>,
        }

        impl AsyncWrite for GatedWriter {
            fn poll_write(
                mut self: Pin<&mut Self>,
                context: &mut Context<'_>,
                bytes: &[u8],
            ) -> Poll<io::Result<usize>> {
                self.write_polled.store(true, Ordering::Release);
                match Pin::new(&mut self.release).poll(context) {
                    Poll::Ready(_) => Poll::Ready(Ok(bytes.len())),
                    Poll::Pending => Poll::Pending,
                }
            }

            fn poll_flush(
                self: Pin<&mut Self>,
                _context: &mut Context<'_>,
            ) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }

            fn poll_shutdown(
                self: Pin<&mut Self>,
                _context: &mut Context<'_>,
            ) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }

        let (_temp, activation) = executable_fixture("#!/bin/sh\nexit 0\n");
        let status = RuntimeStatusCache::default();
        status.insert_starting(&activation, Uuid::new_v4(), Sequence(0), 0);
        let (release, released) = oneshot::channel();
        let write_polled = Arc::new(AtomicBool::new(false));
        let (mut child, host) = tokio::io::duplex(MAX_FRAME_BYTES);
        let writer_polled = Arc::clone(&write_polled);
        let host_status = status.clone();
        let task = tokio::spawn(async move {
            let mut writer = GatedWriter {
                release: released,
                write_polled: writer_polled,
            };
            let mut stdout = BufReader::new(host);
            let mut frame_buffer = Vec::new();
            let mut ledger = AckLedger::default();
            let mut child_status = None;
            let event = serde_json::json!({"frame": "event"});
            let result = write_attach_frame(
                &mut writer,
                &mut stdout,
                &mut frame_buffer,
                &event,
                Some(Sequence(1)),
                &mut ledger,
                &mut child_status,
                &host_status,
                &activation,
                &CancellationToken::new(),
                tokio::time::Instant::now() + Duration::from_secs(5),
            )
            .await;
            (result, ledger)
        });

        while !write_polled.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
        let ack = Ack {
            protocol: ProtocolName,
            version: ProtocolV1,
            frame: ocean_agent_sdk::extension_lifecycle::AckFrame,
            sequence: Sequence(1),
        };
        child.write_all(&encode_frame(&ack).unwrap()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert_eq!(status.snapshot()[0].last_acknowledged_sequence, None);
        assert!(!task.is_finished());

        release.send(()).unwrap();
        let (result, ledger) = task.await.unwrap();
        assert_eq!(result, Ok(()));
        assert_eq!(ledger.last_ack, Some(1));
        assert_eq!(
            status.snapshot()[0].last_acknowledged_sequence,
            Some(Sequence(1))
        );
    }

    #[tokio::test]
    async fn real_child_guessed_ack_before_reading_replay_is_validated_only_after_send() {
        let script = r#"#!/bin/sh
IFS= read -r hello || exit 10
printf waiting > "$HOME/host-hello-read"
while [ ! -f "$HOME/release-hello" ]; do sleep 0.01; done
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":["session_started"],"resume":null}'
IFS= read -r ready || exit 11
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"ack","sequence":"1"}'
printf guessed > "$HOME/guessed-ack-sent"
sleep 1
IFS= read -r event || exit 12
IFS= read -r shutdown || exit 13
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'
"#;
        let (temp, mut activation) = executable_fixture(script);
        install_fixture_store(&temp, &mut activation);
        activation.events = vec![LifecycleEventKind::SessionStarted];
        let data = activation
            .config_dir
            .join("extensions/state/example.noop/data");
        let marker = data.join("guessed-ack-sent");
        let lifecycle = LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new());
        let cancel = CancellationToken::new();
        let status = RuntimeStatusCache::default();
        let task = tokio::spawn(run_service_a2b(
            activation,
            Arc::clone(&lifecycle),
            cancel.clone(),
            status.clone(),
        ));

        wait_for_fixture_marker(&data.join("host-hello-read")).await;
        lifecycle.publish(LifecycleSource::ExplicitSessionCreated {
            succeeded: true,
            scope: lifecycle.source_scope(None, Some(Uuid::new_v4()), None, None, None),
            stamp: super::super::extension_lifecycle::event_stamp(),
            title: "discarded".into(),
            cwd: "/discarded".into(),
        });
        fs::write(data.join("release-hello"), b"release").unwrap();
        wait_for_fixture_marker(&marker).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while status.snapshot()[0].last_acknowledged_sequence != Some(Sequence(1)) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("guessed ACK was not validated after the replay event was sent");
        assert_eq!(status.snapshot()[0].state, RuntimeState::Healthy);
        cancel.cancel();
        assert!(await_fixture_service(task).await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn pong_deadline_starts_only_after_a_slow_successful_ping_write() {
        let (mut writer, mut reader) = tokio::io::duplex(1);
        let ping = HostControl::Ping(Ping {
            protocol: ProtocolName,
            version: ProtocolV1,
            frame: PingFrame,
            nonce: Uuid::new_v4(),
        });
        let started = tokio::time::Instant::now();
        let drain = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let mut bytes = Vec::new();
            loop {
                let mut byte = [0_u8; 1];
                if reader.read_exact(&mut byte).await.is_err() || byte[0] == b'\n' {
                    break;
                }
                bytes.push(byte[0]);
            }
            bytes
        });
        write_control(&mut writer, &ping).await.unwrap();
        let deadline = pong_deadline_after_ping_write();
        assert!(deadline.duration_since(started) >= Duration::from_secs(6));
        drop(writer);
        let _ = drain.await.unwrap();
    }

    #[test]
    fn activation_epoch_replay_rejects_widening_old_boot_and_ineligible_cursors() {
        let boot = Uuid::new_v4();
        let project_a = Uuid::new_v4();
        let project_b = Uuid::new_v4();
        let dispatcher = LifecycleDispatcher::new(boot, HashSet::from([project_a, project_b]));
        dispatcher.publish(LifecycleSource::DaemonStarted {
            daemon_version: "0.1.0".to_owned(),
            stamp: super::super::extension_lifecycle::event_stamp(),
        });
        let floor = dispatcher.current_sequence();
        for (project, session) in [(project_a, Uuid::new_v4()), (project_b, Uuid::new_v4())] {
            dispatcher.publish(LifecycleSource::ExplicitSessionCreated {
                succeeded: true,
                scope: dispatcher.source_scope(Some(project), Some(session), None, None, None),
                stamp: super::super::extension_lifecycle::event_stamp(),
                title: "forbidden-title".to_owned(),
                cwd: "/forbidden/path".to_owned(),
            });
        }
        let attach = dispatcher.attach();
        let scope_a = ActivationScope {
            global: false,
            projects: HashSet::from([project_a]),
        };
        let subscriptions = vec![
            LifecycleEventKind::DaemonStarted,
            LifecycleEventKind::SessionStarted,
        ];
        let eligible = eligible_events(&attach, &scope_a, &subscriptions, floor);
        assert_eq!(
            eligible
                .iter()
                .filter(|event| event.kind == LifecycleEventKind::SessionStarted)
                .count(),
            1
        );
        let epoch = Uuid::new_v4();
        let (reset, replay) = replay_plan(
            Some(&ResumeCursor {
                daemon_boot_id: boot,
                activation_epoch: epoch,
                after_sequence: floor,
            }),
            boot,
            epoch,
            floor,
            &eligible,
        );
        assert!(reset.is_none());
        assert_eq!(replay.len(), 1);

        let (reset, replay) = replay_plan(
            Some(&ResumeCursor {
                daemon_boot_id: Uuid::new_v4(),
                activation_epoch: epoch,
                after_sequence: floor,
            }),
            boot,
            epoch,
            floor,
            &eligible,
        );
        assert!(matches!(
            reset.map(|frame| frame.reason),
            Some(ResetReason::BootChanged)
        ));
        assert!(replay.is_empty());

        // Widening creates a floor at the current sequence. The older project-B
        // event is therefore ineligible even though the new scope contains B.
        let widened_floor = dispatcher.current_sequence();
        let widened = eligible_events(
            &dispatcher.attach(),
            &ActivationScope {
                global: false,
                projects: HashSet::from([project_a, project_b]),
            },
            &subscriptions,
            widened_floor,
        );
        assert!(widened
            .iter()
            .all(|event| event.kind == LifecycleEventKind::DaemonStarted));
    }

    #[tokio::test]
    async fn maximum_replay_concurrently_drains_an_ack_for_every_event() {
        let script = r#"#!/bin/sh
IFS= read -r hello || exit 10
printf ready > "$HOME/host-hello-read"
while [ ! -f "$HOME/release-hello" ]; do sleep 0.01; done
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":["session_started"],"resume":null}'
IFS= read -r ready || exit 11
while IFS= read -r frame; do
 case "$frame" in
  *'"frame":"event"'*) seq=${frame#*\"sequence\":\"}; seq=${seq%%\"*}; printf '{"protocol":"ocean.extension.service","version":1,"frame":"ack","sequence":"%s"}\n' "$seq" ;;
  *'"frame":"ping"'*) nonce=${frame#*\"nonce\":\"}; nonce=${nonce%%\"*}; printf '{"protocol":"ocean.extension.service","version":1,"frame":"pong","nonce":"%s"}\n' "$nonce" ;;
  *'"frame":"shutdown"'*) printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'; exit 0 ;;
 esac
done
"#;
        let (temp, mut activation) = executable_fixture(script);
        install_fixture_store(&temp, &mut activation);
        activation.events = vec![LifecycleEventKind::SessionStarted];
        activation.startup_timeout = Duration::from_secs(30);
        let marker = activation
            .config_dir
            .join("extensions/state/example.noop/data/host-hello-read");
        let release = activation
            .config_dir
            .join("extensions/state/example.noop/data/release-hello");
        let lifecycle = LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new());
        let cancel = CancellationToken::new();
        let status = RuntimeStatusCache::default();
        let task = tokio::spawn(run_service_a2b(
            activation,
            Arc::clone(&lifecycle),
            cancel.clone(),
            status.clone(),
        ));
        tokio::time::timeout(Duration::from_secs(20), async {
            while !marker.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("child did not enter delayed hello");
        for _ in 0..super::super::extension_lifecycle::BOOT_RING_MAX_EVENTS {
            lifecycle.publish(LifecycleSource::ExplicitSessionCreated {
                succeeded: true,
                scope: lifecycle.source_scope(None, Some(Uuid::new_v4()), None, None, None),
                stamp: super::super::extension_lifecycle::event_stamp(),
                title: "discarded".into(),
                cwd: "/discarded".into(),
            });
        }
        let expected = lifecycle.current_sequence();
        std::fs::write(release, b"release").unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if status.snapshot().first().is_some_and(|row| {
                    row.state == RuntimeState::Healthy
                        && row.last_acknowledged_sequence == Some(expected)
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("maximum replay did not drain ACK-every-event traffic");
        cancel.cancel();
        assert!(task.await.expect("service task").is_none());
    }

    #[tokio::test]
    async fn live_full_window_drains_a_fragmented_ready_ack_before_polling_more_events() {
        let script = r#"#!/bin/sh
IFS= read -r hello || exit 10
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":["session_started"],"resume":null}'
IFS= read -r ready || exit 11
count=0
while IFS= read -r frame; do
 case "$frame" in
  *'"frame":"event"'*)
   seq=${frame#*\"sequence\":\"}; seq=${seq%%\"*}
   count=$((count + 1))
   if [ "$count" -eq __WINDOW__ ]; then
    printf '{"protocol":"ocean.extension.service","version":1,"frame":"ack","sequence":"%s"' "$seq"
    sleep 0.1
    printf '}\n'
   elif [ "$count" -gt __WINDOW__ ]; then
    printf '{"protocol":"ocean.extension.service","version":1,"frame":"ack","sequence":"%s"}\n' "$seq"
   fi ;;
  *'"frame":"ping"'*) nonce=${frame#*\"nonce\":\"}; nonce=${nonce%%\"*}; printf '{"protocol":"ocean.extension.service","version":1,"frame":"pong","nonce":"%s"}\n' "$nonce" ;;
  *'"frame":"shutdown"'*) printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'; exit 0 ;;
 esac
done
"#
        .replace("__WINDOW__", &ACK_WINDOW_MAX.to_string());
        let (temp, mut activation) = executable_fixture(&script);
        install_fixture_store(&temp, &mut activation);
        activation.events = vec![LifecycleEventKind::SessionStarted];
        let lifecycle = LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new());
        let cancel = CancellationToken::new();
        let status = RuntimeStatusCache::default();
        let task = tokio::spawn(run_service_a2b(
            activation,
            Arc::clone(&lifecycle),
            cancel.clone(),
            status.clone(),
        ));
        wait_for_runtime_state(&status, RuntimeState::Healthy).await;

        for _ in 0..=ACK_WINDOW_MAX {
            lifecycle.publish(LifecycleSource::ExplicitSessionCreated {
                succeeded: true,
                scope: lifecycle.source_scope(None, Some(Uuid::new_v4()), None, None, None),
                stamp: super::super::extension_lifecycle::event_stamp(),
                title: "discarded".into(),
                cwd: "/discarded".into(),
            });
            // Keep the bounded feeder below its independent lag threshold while
            // the child intentionally withholds only transport ACKs.
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let expected = lifecycle.current_sequence();
        let drained = tokio::time::timeout(Duration::from_secs(20), async {
            while status.snapshot()[0].last_acknowledged_sequence != Some(expected) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            drained.is_ok(),
            "fragmented ACK at the live window was not drained: {:?}",
            status.snapshot()
        );

        cancel.cancel();
        assert!(task.await.expect("service task").is_none());
    }

    #[tokio::test]
    async fn sustained_replay_without_acks_fails_at_the_bounded_ack_window() {
        let script = r#"#!/bin/sh
IFS= read -r hello || exit 10
printf ready > "$HOME/host-hello-read"
while [ ! -f "$HOME/release-hello" ]; do sleep 0.01; done
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":["session_started"],"resume":null}'
IFS= read -r ready || exit 11
while IFS= read -r frame; do
 case "$frame" in
  *'"frame":"shutdown"'*) printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'; exit 0 ;;
 esac
done
"#;
        let (temp, mut activation) = executable_fixture(script);
        install_fixture_store(&temp, &mut activation);
        activation.events = vec![LifecycleEventKind::SessionStarted];
        activation.startup_timeout = Duration::from_secs(15);
        let marker = activation
            .config_dir
            .join("extensions/state/example.noop/data/host-hello-read");
        let release = activation
            .config_dir
            .join("extensions/state/example.noop/data/release-hello");
        let lifecycle = LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new());
        let status = RuntimeStatusCache::default();
        let task = tokio::spawn(run_service_a2b(
            activation,
            Arc::clone(&lifecycle),
            CancellationToken::new(),
            status.clone(),
        ));
        tokio::time::timeout(Duration::from_secs(20), async {
            while !marker.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("child did not enter delayed hello");
        for _ in 0..ACK_WINDOW_MAX + 32 {
            lifecycle.publish(LifecycleSource::ExplicitSessionCreated {
                succeeded: true,
                scope: lifecycle.source_scope(None, Some(Uuid::new_v4()), None, None, None),
                stamp: super::super::extension_lifecycle::event_stamp(),
                title: "discarded".into(),
                cwd: "/discarded".into(),
            });
        }
        std::fs::write(release, b"release").unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(25), task)
            .await
            .expect("bounded ACK policy did not terminate")
            .expect("service task")
            .is_none());
        assert_eq!(
            status.snapshot()[0].reason,
            Some(RuntimeReason::ProtocolViolation)
        );
    }

    #[tokio::test]
    async fn live_a2b_process_replays_acks_redacts_stderr_and_cleans_on_cancel() {
        const SENTINEL: &str = "stage-a2b-secret-sentinel";
        #[allow(clippy::useless_format)]
        let script = format!(
            "#!/bin/sh\nIFS= read -r hello\nprintf '%s\\n' '{{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"service_hello\",\"subscriptions\":[\"daemon_started\"],\"resume\":null}}'\nIFS= read -r ready\nprintf '%s\\n' \"$A2B_SENTINEL\" >&2\nwhile IFS= read -r frame; do\n case \"$frame\" in\n  *'\"frame\":\"event\"'*) seq=$(printf '%s' \"$frame\" | sed -n 's/.*\"sequence\":\"\\([^\"]*\\)\".*/\\1/p'); printf '{{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"ack\",\"sequence\":\"%s\"}}\\n' \"$seq\" ;;\n  *'\"frame\":\"ping\"'*) nonce=$(printf '%s' \"$frame\" | sed -n 's/.*\"nonce\":\"\\([^\"]*\\)\".*/\\1/p'); printf '{{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"pong\",\"nonce\":\"%s\"}}\\n' \"$nonce\" ;;\n  *'\"frame\":\"shutdown\"'*) printf '%s\\n' '{{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"shutdown_complete\"}}'; exit 0 ;;\n esac\ndone\n",
        );
        let (temp, mut activation) = executable_fixture(&script);
        install_fixture_store(&temp, &mut activation);
        activation.environment = vec!["A2B_SENTINEL".to_owned()];
        let previous = std::env::var_os("A2B_SENTINEL");
        std::env::set_var("A2B_SENTINEL", SENTINEL);

        let boot = Uuid::new_v4();
        let lifecycle = LifecycleDispatcher::new(boot, HashSet::new());
        lifecycle.publish(LifecycleSource::DaemonStarted {
            daemon_version: "0.1.0".to_owned(),
            stamp: super::super::extension_lifecycle::event_stamp(),
        });
        let cancel = CancellationToken::new();
        let status = RuntimeStatusCache::default();
        let task = tokio::spawn(run_service_a2b(
            activation,
            Arc::clone(&lifecycle),
            cancel.clone(),
            status.clone(),
        ));
        let healthy = wait_for_runtime_state(&status, RuntimeState::Healthy).await;
        assert!(healthy.pid.is_some());
        for _ in 0..100 {
            if status.snapshot()[0].last_acknowledged_sequence == Some(Sequence(1)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            status.snapshot()[0].last_acknowledged_sequence,
            Some(Sequence(1))
        );
        cancel.cancel();
        assert!(tokio::time::timeout(Duration::from_secs(8), task)
            .await
            .expect("service cleanup timeout")
            .expect("service task")
            .is_none());
        let final_status = status.snapshot().pop().expect("status");
        assert_eq!(final_status.state, RuntimeState::Inactive);
        assert!(final_status.stderr_redactions >= 1);
        assert!(!serde_json::to_string(&final_status)
            .unwrap()
            .contains(SENTINEL));
        match previous {
            Some(value) => std::env::set_var("A2B_SENTINEL", value),
            None => std::env::remove_var("A2B_SENTINEL"),
        }
    }

    #[tokio::test]
    async fn three_missed_pongs_trigger_ping_timeout_and_full_cleanup() {
        let script = "#!/bin/sh\nsleep 300 </dev/null >/dev/null 2>&1 &\nprintf '%s' $! > \"$HOME/helper\"\nIFS= read -r hello\nprintf '%s\\n' '{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"service_hello\",\"subscriptions\":[],\"resume\":null}'\nIFS= read -r ready\nwhile IFS= read -r frame; do\n case \"$frame\" in\n  *'\"frame\":\"shutdown\"'*) printf '%s\\n' '{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"shutdown_complete\"}'; exit 0 ;;\n esac\ndone\n";
        let (temp, mut activation) = executable_fixture(script);
        install_fixture_store(&temp, &mut activation);
        activation.events.clear();
        let helper = activation
            .config_dir
            .join("extensions/state/example.noop/data/helper");
        let lifecycle = LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new());
        let status = RuntimeStatusCache::default();
        let task = tokio::spawn(run_service_a2b(
            activation,
            lifecycle,
            CancellationToken::new(),
            status.clone(),
        ));
        let healthy = wait_for_runtime_state(&status, RuntimeState::Healthy).await;
        assert_eq!(healthy.state, RuntimeState::Healthy);
        let leader = healthy.pid.unwrap() as libc::pid_t;
        let helper: libc::pid_t = fs::read_to_string(helper).unwrap().parse().unwrap();
        // SAFETY: this only reads.
        assert_eq!(unsafe { libc::getpgid(helper) }, leader);
        // Freeze time only after the real child has completed startup. Pausing
        // from test entry lets Tokio auto-advance the startup deadline while an
        // OS process is merely waiting for scheduler time under workspace load.
        tokio::time::pause();
        for delta in [10_u64, 5, 5, 5, 5, 5] {
            tokio::time::advance(Duration::from_secs(delta)).await;
            tokio::task::yield_now().await;
        }
        // The child is a real OS process while Tokio's clock is paused. Keep
        // advancing bounded cleanup timers and yielding real scheduler time so
        // the shell can consume shutdown and close its pipes; a paused Tokio
        // timeout alone can otherwise remain pending on external process I/O.
        for _ in 0..500 {
            if task.is_finished() {
                break;
            }
            tokio::time::advance(Duration::from_millis(100)).await;
            std::thread::sleep(Duration::from_millis(1));
            tokio::task::yield_now().await;
        }
        assert!(task.is_finished(), "health cleanup did not finish");
        assert!(task.await.expect("service task").is_none());
        let final_status = status.snapshot().pop().expect("status");
        assert_eq!(final_status.reason, Some(RuntimeReason::PingTimeout));
        assert_eq!(final_status.pid, None);
        assert!(!group_has_live_members(leader).unwrap());
    }

    #[tokio::test]
    async fn stderr_binary_newline_free_and_rate_flood_stay_bounded_and_redacted() {
        const SENTINEL: &str = "stderr-secret-sentinel";
        let script = "#!/bin/sh\nIFS= read -r hello\nprintf '%s\\n' '{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"service_hello\",\"subscriptions\":[],\"resume\":null}'\nIFS= read -r ready\nhead -c 10000 /dev/zero >&2\ni=0; while [ $i -lt 100 ]; do printf '%s\\n' \"$STDERR_SENTINEL\" >&2; i=$((i+1)); done\nprintf done > \"$HOME/stderr-done\"\nwhile IFS= read -r frame; do\n case \"$frame\" in\n  *'\"frame\":\"ping\"'*) nonce=$(printf '%s' \"$frame\" | sed -n 's/.*\"nonce\":\"\\([^\"]*\\)\".*/\\1/p'); printf '{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"pong\",\"nonce\":\"%s\"}\\n' \"$nonce\" ;;\n  *'\"frame\":\"shutdown\"'*) printf '%s\\n' '{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"shutdown_complete\"}'; exit 0 ;;\n esac\ndone\n";
        let (temp, mut activation) = executable_fixture(script);
        install_fixture_store(&temp, &mut activation);
        activation.events.clear();
        activation.environment = vec!["STDERR_SENTINEL".to_owned()];
        let stderr_done = activation
            .config_dir
            .join("extensions/state/example.noop/data/stderr-done");
        let previous = std::env::var_os("STDERR_SENTINEL");
        std::env::set_var("STDERR_SENTINEL", SENTINEL);
        let lifecycle = LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new());
        let cancel = CancellationToken::new();
        let status = RuntimeStatusCache::default();
        let task = tokio::spawn(run_service_a2b(
            activation,
            lifecycle,
            cancel.clone(),
            status.clone(),
        ));
        let _ = wait_for_runtime_state(&status, RuntimeState::Healthy).await;
        tokio::time::timeout(Duration::from_secs(15), async {
            while !stderr_done.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("stderr fixture did not finish under load");
        cancel.cancel();
        assert!(task.await.expect("service task").is_none());
        let final_status = status.snapshot().pop().expect("status");
        assert!(final_status.stderr_bytes >= 10_000);
        assert!(final_status.stderr_truncated_lines >= 1);
        assert!(final_status.stderr_discarded_bytes > 0);
        assert!(final_status.stderr_lines <= u64::from(STDERR_BURST));
        assert!(final_status.stderr_redactions > 0);
        assert!(!serde_json::to_string(&final_status)
            .expect("status json")
            .contains(SENTINEL));
        match previous {
            Some(value) => std::env::set_var("STDERR_SENTINEL", value),
            None => std::env::remove_var("STDERR_SENTINEL"),
        }
    }

    #[tokio::test]
    async fn slow_reader_hits_bounded_data_queue_and_records_coalesced_lag() {
        let script = "#!/bin/sh\nIFS= read -r hello\nprintf '%s\\n' '{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"service_hello\",\"subscriptions\":[\"session_started\"],\"resume\":null}'\nIFS= read -r ready\nsleep 10\n";
        let (temp, mut activation) = executable_fixture(script);
        install_fixture_store(&temp, &mut activation);
        activation.events = vec![LifecycleEventKind::SessionStarted];
        let lifecycle = LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new());
        let status = RuntimeStatusCache::default();
        let task = tokio::spawn(run_service_a2b(
            activation,
            Arc::clone(&lifecycle),
            CancellationToken::new(),
            status.clone(),
        ));
        let _ = wait_for_runtime_state(&status, RuntimeState::Healthy).await;
        for _ in 0..1_000 {
            lifecycle.publish(LifecycleSource::ExplicitSessionCreated {
                succeeded: true,
                scope: lifecycle.source_scope(None, Some(Uuid::new_v4()), None, None, None),
                stamp: super::super::extension_lifecycle::event_stamp(),
                title: "never serialized".to_owned(),
                cwd: "/never/serialized".to_owned(),
            });
        }
        assert!(tokio::time::timeout(Duration::from_secs(8), task)
            .await
            .expect("blocked writer did not fail within its deadline")
            .expect("service task")
            .is_none());
        let final_status = status.snapshot().pop().expect("status");
        assert!(final_status.lag_count > 0);
        assert_eq!(final_status.reason, Some(RuntimeReason::ProtocolViolation));
    }

    #[test]
    fn restart_backoff_schedule_and_circuit_threshold_match_the_ratified_policy() {
        assert_eq!(
            BACKOFF,
            [
                Duration::from_millis(250),
                Duration::from_millis(500),
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(8),
                Duration::from_secs(16),
                Duration::from_secs(30),
            ]
        );
        assert_eq!(FAILURE_WINDOW, Duration::from_secs(60));
        assert_eq!(CIRCUIT_FAILURES, 5);
        assert_eq!(STABLE_RESET, Duration::from_secs(5 * 60));
    }

    #[tokio::test]
    async fn on_failure_crash_loop_opens_circuit_after_exact_threshold() {
        let script = "#!/bin/sh\nIFS= read -r hello\nprintf '%s\\n' '{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"service_hello\",\"subscriptions\":[],\"resume\":null}'\nIFS= read -r ready\nexit 17\n";
        let (temp, mut activation) = executable_fixture(script);
        install_fixture_store(&temp, &mut activation);
        activation.events.clear();
        activation.restart_on_failure = true;
        let lifecycle = LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new());
        let status = RuntimeStatusCache::default();
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            run_service_a2b(
                activation,
                lifecycle,
                CancellationToken::new(),
                status.clone(),
            ),
        )
        .await
        .expect("circuit did not open");
        assert!(result.is_none());
        let circuit = wait_for_runtime_state(&status, RuntimeState::CircuitOpen).await;
        assert_eq!(circuit.restart_count, 4);
        assert_eq!(circuit.reason, Some(RuntimeReason::UnexpectedExit));
    }

    #[tokio::test]
    async fn scope_only_epoch_change_preserves_open_circuit_and_does_not_respawn() {
        let (temp, mut activation) =
            executable_fixture("#!/bin/sh\nprintf spawned > \"$HOME/should-not-exist\"\n");
        install_fixture_store(&temp, &mut activation);
        activation.restart_on_failure = true;
        activation.effective_global = false;
        activation.effective_projects = HashSet::from([Uuid::new_v4()]);
        let marker = activation
            .config_dir
            .join("extensions/state/example.noop/data/should-not-exist");
        let history = Arc::new(std::sync::Mutex::new(RestartHistory {
            circuit_open: true,
            blocked_reason: Some(RuntimeReason::UnexpectedExit),
            ..RestartHistory::default()
        }));
        let lifecycle = LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new());
        let status = RuntimeStatusCache::default();
        let result = run_service_with_epoch(
            activation,
            lifecycle,
            CancellationToken::new(),
            status.clone(),
            Uuid::new_v4(),
            Sequence(99),
            ActivationScope {
                global: false,
                projects: HashSet::from([Uuid::new_v4()]),
            },
            Arc::new(std::sync::Mutex::new(ShutdownReason::Reconfigure)),
            history,
        )
        .await;
        assert!(result.is_none());
        assert!(!marker.exists());
        assert_eq!(status.snapshot()[0].state, RuntimeState::CircuitOpen);
    }

    #[test]
    fn environment_resolution_is_explicit_and_secret_values_are_debug_redacted() {
        let (_temp, mut activation) = executable_fixture("#!/bin/sh\nexit 0\n");
        activation.environment = vec!["PUBLIC_NAME".to_owned()];
        activation.secret_bindings = vec![SecretBinding {
            target_env: "SECRET_TARGET".to_owned(),
            reference: "env:SECRET_SOURCE".to_owned(),
        }];
        let values = resolve_environment(&activation, |name| match name.to_str() {
            Some("PUBLIC_NAME") => Some(OsString::from("ordinary-sentinel")),
            Some("SECRET_SOURCE") => Some(OsString::from("secret-sentinel")),
            _ => None,
        })
        .unwrap();
        assert_eq!(values.len(), 2);
        assert_eq!(format!("{:?}", values[1].1), "<redacted>");
        assert_eq!(values[1].0, "SECRET_TARGET");
        assert!(!format!("{:?}", values[1].1).contains("secret-sentinel"));
    }

    #[test]
    fn missing_reserved_and_unsupported_bindings_fail_before_spawn() {
        let (_temp, mut activation) = executable_fixture("#!/bin/sh\nexit 0\n");
        activation.environment = vec!["MISSING".to_owned()];
        assert_eq!(
            resolve_environment(&activation, |_| None).unwrap_err(),
            EnvironmentError::MissingOrdinary
        );
        activation.environment.clear();
        activation.secret_bindings = vec![SecretBinding {
            target_env: "PATH".to_owned(),
            reference: "env:SOURCE".to_owned(),
        }];
        assert_eq!(
            resolve_environment(&activation, |_| Some(OsString::from("x"))).unwrap_err(),
            EnvironmentError::InvalidName
        );
        activation.secret_bindings[0] = SecretBinding {
            target_env: "TARGET".to_owned(),
            reference: "vault:item".to_owned(),
        };
        assert_eq!(
            resolve_environment(&activation, |_| Some(OsString::from("x"))).unwrap_err(),
            EnvironmentError::InvalidName
        );
    }

    #[test]
    fn runtime_status_retains_ack_only_for_process_restart_in_the_same_epoch() {
        let (_temp, activation) = executable_fixture("#!/bin/sh\nexit 0\n");
        let cache = RuntimeStatusCache::default();
        let first_epoch = Uuid::new_v4();
        cache.insert_starting(&activation, first_epoch, Sequence(7), 0);
        cache.update_ack(&activation, Sequence(11));
        cache.add_lag(&activation, 3);

        cache.insert_starting(&activation, first_epoch, Sequence(7), 1);
        let same_epoch = cache.snapshot().pop().expect("same epoch status");
        assert_eq!(same_epoch.last_acknowledged_sequence, Some(Sequence(11)));
        assert_eq!(same_epoch.lag_count, 3);

        cache.insert_starting(&activation, Uuid::new_v4(), Sequence(20), 0);
        let new_epoch = cache.snapshot().pop().expect("new epoch status");
        assert_eq!(new_epoch.last_acknowledged_sequence, None);
        assert_eq!(new_epoch.lag_count, 0);
        assert_eq!(new_epoch.replay_floor, Sequence(20));
    }

    #[test]
    fn runtime_status_cache_prunes_removed_service_keys() {
        let (_temp_a, activation_a) = executable_fixture("#!/bin/sh\nexit 0\n");
        let (_temp_b, mut activation_b) = executable_fixture("#!/bin/sh\nexit 0\n");
        activation_b.package_id = "example.other".into();
        let cache = RuntimeStatusCache::default();
        cache.insert_starting(&activation_a, Uuid::new_v4(), Sequence(0), 0);
        cache.insert_starting(&activation_b, Uuid::new_v4(), Sequence(0), 0);
        cache.retain_only(&HashSet::from([RuntimeStatusCache::key(&activation_a)]));
        let rows = cache.snapshot();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].package_id, activation_a.package_id);
    }

    #[test]
    fn runtime_status_has_no_argv_environment_secret_or_diagnostic_text_fields() {
        let (_temp, activation) = executable_fixture("#!/bin/sh\nexit 0\n");
        let cache = RuntimeStatusCache::default();
        cache.insert_starting(&activation, Uuid::nil(), Sequence(0), 0);
        cache.record_temp_cleanup_failure(&activation);
        let encoded = serde_json::to_string(&cache.snapshot()).unwrap();
        for forbidden in ["args", "environment", "secret-sentinel", "diagnostic_text"] {
            assert!(!encoded.contains(forbidden));
        }
        assert!(encoded.contains("stderr_bytes"));
        assert!(encoded.contains("\"temp_cleanup_failures\":1"));
        assert_eq!(cache.snapshot()[0].state, RuntimeState::Starting);
    }

    #[tokio::test]
    async fn transport_rejects_oversize_duplicate_unknown_and_resume_frames() {
        async fn decode_service_hello(bytes: Vec<u8>) -> Result<ServiceHello, FrameReadError> {
            let capacity = bytes.len().saturating_add(1);
            let (mut writer, reader) = tokio::io::duplex(capacity);
            let write = tokio::spawn(async move { writer.write_all(&bytes).await.unwrap() });
            let result = read_frame(&mut BufReader::new(reader)).await;
            write.await.unwrap();
            result
        }

        let oversized = vec![b'x'; MAX_FRAME_BYTES + 1];
        assert_eq!(
            decode_service_hello(oversized).await,
            Err(FrameReadError::ProtocolViolation)
        );
        assert_eq!(
            decode_service_hello(
                b"{\"protocol\":\"ocean.extension.service\",\"version\":1,\"version\":1,\"frame\":\"service_hello\",\"subscriptions\":[],\"resume\":null}\n"
                    .to_vec()
            )
            .await,
            Err(FrameReadError::ProtocolViolation)
        );
        assert_eq!(
            decode_service_hello(
                b"{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"service_hello\",\"subscriptions\":[],\"resume\":null,\"identity\":\"override\"}\n"
                    .to_vec()
            )
            .await,
            Err(FrameReadError::ProtocolViolation)
        );

        let (_temp, activation) = executable_fixture("#!/bin/sh\nexit 0\n");
        let resume = format!(
            "{{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"service_hello\",\"subscriptions\":[],\"resume\":{{\"daemon_boot_id\":\"{}\",\"activation_epoch\":\"{}\",\"after_sequence\":\"0\"}}}}\n",
            Uuid::new_v4(),
            Uuid::new_v4()
        );
        let (host_stream, child_stream) = tokio::io::duplex(MAX_FRAME_BYTES);
        let (host_read, host_write) = tokio::io::split(host_stream);
        let (child_read, mut child_write) = tokio::io::split(child_stream);
        let child = tokio::spawn(async move {
            let mut child_read = BufReader::new(child_read);
            let _: HostHello = read_frame(&mut child_read).await.unwrap();
            child_write.write_all(resume.as_bytes()).await.unwrap();
        });
        let mut host_read = BufReader::new(host_read);
        let mut host_write = host_write;
        assert!(perform_handshake(
            &activation,
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            &mut host_write,
            &mut host_read,
        )
        .await
        .is_err());
        child.await.unwrap();
    }

    #[tokio::test]
    async fn frame_read_failures_separate_exit_io_and_protocol_causes() {
        use std::{
            pin::Pin,
            task::{Context, Poll},
        };
        use tokio::io::{AsyncRead, ReadBuf};

        struct FailingReader;

        impl AsyncRead for FailingReader {
            fn poll_read(
                self: Pin<&mut Self>,
                _context: &mut Context<'_>,
                _buffer: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                Poll::Ready(Err(io::Error::other("injected read failure")))
            }
        }

        let mut eof = BufReader::new(tokio::io::empty());
        assert!(matches!(
            read_frame::<ChildFrame, _>(&mut eof).await,
            Err(FrameReadError::Eof)
        ));

        let mut io_failure = BufReader::new(FailingReader);
        assert!(matches!(
            read_frame::<ChildFrame, _>(&mut io_failure).await,
            Err(FrameReadError::Io)
        ));

        for bytes in [
            b"{truncated".as_slice(),
            b"{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"unknown\"}\n"
                .as_slice(),
        ] {
            let mut invalid = BufReader::new(bytes);
            assert!(matches!(
                read_frame::<ChildFrame, _>(&mut invalid).await,
                Err(FrameReadError::ProtocolViolation)
            ));
        }

        assert_eq!(
            post_ready_frame_failure_reason(FrameReadError::Eof),
            RuntimeReason::UnexpectedExit
        );
        assert_eq!(
            post_ready_frame_failure_reason(FrameReadError::Io),
            RuntimeReason::UnexpectedExit
        );
        assert_eq!(
            post_ready_frame_failure_reason(FrameReadError::ProtocolViolation),
            RuntimeReason::ProtocolViolation
        );
    }

    #[tokio::test]
    async fn strict_hello_ready_transport_and_minimal_environment_succeed() {
        let script = r#"#!/bin/sh
IFS= read -r hello || exit 10
case "$hello" in *'"frame":"host_hello"'*'"package_id":"example.noop"'*) ;; *) exit 11;; esac
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":["daemon_started"],"resume":null}'
IFS= read -r ready || exit 12
case "$ready" in *'"frame":"ready"'*) ;; *) exit 13;; esac
env | LC_ALL=C sort > "$HOME/environment"
IFS= read -r shutdown || exit 14
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'
"#;
        let (temp, mut activation) = executable_fixture(script);
        let config = temp.path().join("config");
        fs::create_dir(&config).unwrap();
        activation.config_dir = config.clone();
        fs::create_dir(config.join("extensions")).unwrap();
        let package_path = activation.package_path.clone();
        // assigned_roots derives config from the canonical store-shaped path.
        let store = config
            .join("extensions/store/example.noop")
            .join("a".repeat(64));
        fs::create_dir_all(store.parent().unwrap()).unwrap();
        fs::rename(&package_path, &store).unwrap();
        activation.package_path = store;
        let cancel = CancellationToken::new();
        let status = RuntimeStatusCache::default();
        let task = tokio::spawn(run_service(
            activation,
            Uuid::new_v4(),
            cancel.clone(),
            status.clone(),
        ));
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if status
                    .snapshot()
                    .first()
                    .is_some_and(|row| row.state == RuntimeState::Healthy)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        cancel.cancel();
        assert!(tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .unwrap()
            .unwrap()
            .is_none());
        let environment =
            fs::read_to_string(config.join("extensions/state/example.noop/data/environment"))
                .unwrap();
        let mut names: HashSet<&str> = environment
            .lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name))
            .collect();
        // POSIX shells synthesize these after exec; neither is inherited from
        // the daemon. All other names are the exact host baseline.
        names.remove("SHLVL");
        names.remove("_");
        assert_eq!(
            names,
            HashSet::from([
                "HOME",
                "PATH",
                "PWD",
                "TMPDIR",
                "XDG_CACHE_HOME",
                "XDG_STATE_HOME"
            ])
        );
        assert!(!config
            .join("extensions/state/example.noop/tmp/lifecycle")
            .read_dir()
            .unwrap()
            .any(|_| true));
    }

    #[tokio::test]
    async fn verified_executable_generation_survives_concurrent_path_replacement() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let (temp, activation) =
            executable_fixture("#!/bin/sh\nprintf '%s\\n' trusted >> \"$OUTPUT\"\n");
        let config = temp.path().join("config");
        fs::create_dir_all(config.join("extensions")).unwrap();
        let roots = assigned_roots(
            &config,
            &activation.package_id,
            &activation.service_id,
            Uuid::new_v4(),
        )
        .unwrap();
        let output = temp.path().join("executed");
        let environment = vec![(
            "OUTPUT".to_owned(),
            SensitiveValue(output.as_os_str().as_bytes().to_vec()),
        )];
        let entry = activation.package_path.join("service");
        let retained = activation.package_path.join("verified-generation");
        fs::hard_link(&entry, &retained).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let replacer_stop = Arc::clone(&stop);
        let replacer = std::thread::spawn(move || {
            let mut generation = 0_u64;
            while !replacer_stop.load(Ordering::Acquire) {
                let candidate = entry.with_extension(format!("candidate-{generation}"));
                fs::write(
                    &candidate,
                    "#!/bin/sh\nprintf '%s\\n' malicious >> \"$OUTPUT\"\n",
                )
                .unwrap();
                fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700)).unwrap();
                fs::rename(&candidate, &entry).unwrap();
                generation = generation.wrapping_add(1);
            }
        });

        for _ in 0..32 {
            let mut child = spawn_service(&activation, &roots, &environment).unwrap();
            assert!(child.wait().await.unwrap().success());
        }
        stop.store(true, Ordering::Release);
        replacer.join().unwrap();
        let lines = fs::read_to_string(output).unwrap();
        assert_eq!(lines.lines().count(), 32);
        assert!(lines.lines().all(|line| line == "trusted"));
        assert!(retained.exists());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn unlinked_verified_executable_fails_closed_without_selecting_replacement() {
        let (temp, activation) = executable_fixture("#!/bin/sh\nprintf trusted > \"$OUTPUT\"\n");
        let config = temp.path().join("config");
        fs::create_dir_all(config.join("extensions")).unwrap();
        let roots = assigned_roots(
            &config,
            &activation.package_id,
            &activation.service_id,
            Uuid::new_v4(),
        )
        .unwrap();
        let output = temp.path().join("executed");
        let environment = vec![(
            "OUTPUT".to_owned(),
            SensitiveValue(output.as_os_str().as_bytes().to_vec()),
        )];
        let entry = activation.package_path.join("service");
        fs::remove_file(&entry).unwrap();
        fs::write(&entry, "#!/bin/sh\nprintf replacement > \"$OUTPUT\"\n").unwrap();
        fs::set_permissions(&entry, fs::Permissions::from_mode(0o700)).unwrap();

        assert!(spawn_service(&activation, &roots, &environment).is_err());
        assert!(!output.exists());
    }

    #[tokio::test]
    async fn a_service_starts_in_its_package_folder_and_its_own_process_group() {
        let (temp, activation) =
            executable_fixture("#!/bin/sh\npwd -P > \"$HOME/folder\"\nread -r _\n");
        let config = temp.path().join("config");
        fs::create_dir_all(config.join("extensions")).unwrap();
        let roots = assigned_roots(
            &config,
            &activation.package_id,
            &activation.service_id,
            Uuid::new_v4(),
        )
        .unwrap();
        let mut child = spawn_service(&activation, &roots, &[]).unwrap();
        let pid = child.id().unwrap() as libc::pid_t;
        // SAFETY: this only reads, and the child runs until its input ends.
        let group = unsafe { libc::getpgid(pid) };
        drop(child.stdin.take());
        child.wait().await.unwrap();
        assert_eq!(group, pid);
        let folder = config.join("extensions/state/example.noop/data/folder");
        assert_eq!(
            Path::new(fs::read_to_string(folder).unwrap().trim_end()),
            fs::canonicalize(&activation.package_path).unwrap()
        );
    }

    /// After a fork the start waits for a pipe that a service started at the same
    /// moment can hold open for its whole life.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_service_is_started_without_a_fork() {
        use std::cell::Cell;

        thread_local!(static FORKS: Cell<usize> = const { Cell::new(0) });
        extern "C" fn count_fork() {
            FORKS.set(FORKS.get() + 1);
        }
        // SAFETY: before each fork, the handler only counts on the thread that
        // forks.
        let registered = unsafe { libc::pthread_atfork(Some(count_fork), None, None) };
        assert_eq!(registered, 0);
        let (temp, activation) = executable_fixture("#!/bin/sh\nexit 0\n");
        let config = temp.path().join("config");
        fs::create_dir_all(config.join("extensions")).unwrap();
        let roots = assigned_roots(
            &config,
            &activation.package_id,
            &activation.service_id,
            Uuid::new_v4(),
        )
        .unwrap();
        let mut child = spawn_service(&activation, &roots, &[]).unwrap();
        assert!(child.wait().await.unwrap().success());
        assert_eq!(FORKS.get(), 0);
    }

    #[tokio::test]
    async fn assigned_root_descriptors_survive_leaf_and_state_replacement_through_spawn() {
        let (temp, mut activation) = executable_fixture(
            r#"#!/bin/sh
printf data > "$HOME/data-proof"
printf cache > "$XDG_CACHE_HOME/cache-proof"
printf temp > "$TMPDIR/temp-proof"
"#,
        );
        install_fixture_store(&temp, &mut activation);
        let roots = assigned_roots(
            &activation.config_dir,
            &activation.package_id,
            &activation.service_id,
            Uuid::new_v4(),
        )
        .unwrap();
        let state = activation.config_dir.join("extensions/state");
        let retained_state = activation.config_dir.join("extensions/state-retained");
        fs::rename(&state, &retained_state).unwrap();
        let replacement = state.join("example.noop");
        fs::create_dir_all(replacement.join("data")).unwrap();
        fs::create_dir_all(replacement.join("cache")).unwrap();
        fs::create_dir_all(replacement.join("tmp/lifecycle/replacement")).unwrap();

        let mut child = spawn_service(&activation, &roots, &[]).unwrap();
        assert!(child.wait().await.unwrap().success());
        assert_eq!(
            fs::read_to_string(retained_state.join("example.noop/data/data-proof")).unwrap(),
            "data"
        );
        assert_eq!(
            fs::read_to_string(retained_state.join("example.noop/cache/cache-proof")).unwrap(),
            "cache"
        );
        let retained_temp = retained_state.join("example.noop/tmp/lifecycle");
        let proof = fs::read_dir(&retained_temp)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path().join("temp-proof"))
            .find(|path| path.exists())
            .unwrap();
        assert_eq!(fs::read_to_string(proof).unwrap(), "temp");
        assert!(!replacement.join("data/data-proof").exists());
        assert!(!replacement.join("cache/cache-proof").exists());
    }

    #[test]
    fn temp_cleanup_is_descriptor_relative_and_refuses_a_replacement_generation() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        fs::create_dir_all(config.join("extensions")).unwrap();
        let connection = Uuid::new_v4();
        let roots = assigned_roots(&config, "example.noop", "lifecycle", connection).unwrap();
        let named = config
            .join("extensions/state/example.noop/tmp/lifecycle")
            .join(connection.to_string());
        fs::write(roots.temp.join("owned"), "owned").unwrap();
        let retained = named.with_extension("retained");
        fs::rename(&named, &retained).unwrap();
        fs::create_dir(&named).unwrap();
        fs::write(named.join("replacement"), "replacement").unwrap();

        assert!(!cleanup_temp_root(&roots));
        assert!(!retained.join("owned").exists());
        assert_eq!(
            fs::read_to_string(named.join("replacement")).unwrap(),
            "replacement"
        );
    }

    #[tokio::test]
    async fn blocked_stdin_fails_at_the_two_second_connection_deadline() {
        let (mut writer, _reader) = tokio::io::duplex(1);
        let frame = serde_json::json!({"payload": "x".repeat(1024)});
        let started = tokio::time::Instant::now();
        assert!(write_frame(&mut writer, &frame).await.is_err());
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(1_900));
        assert!(elapsed < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn supervisor_immediately_retries_and_retains_exceptional_startup_cleanup() {
        let script = r#"#!/bin/sh
printf '%s' $$ > "$HOME/leader.pid"
printf started > "$HOME/startup-entered"
sleep 30
"#;
        let (temp, mut activation) = executable_fixture(script);
        install_fixture_store(&temp, &mut activation);
        activation.events.clear();
        activation.startup_timeout = Duration::from_secs(10);
        let config = activation.config_dir.clone();
        let data = config.join("extensions/state/example.noop/data");
        let supervisor = ExtensionSupervisor::new_with_lifecycle(LifecycleDispatcher::new(
            Uuid::new_v4(),
            HashSet::new(),
        ));
        let managed = supervisor.spawn_managed(
            activation,
            Arc::new(std::sync::Mutex::new(RestartHistory::default())),
            0,
        );

        wait_for_fixture_marker(&data.join("startup-entered")).await;
        let (named, retained) = replace_active_temp_generation(&config);
        wait_for_managed_completion(&managed).await;

        // The completed service task itself performed the bounded exceptional
        // retry and transferred the still-failed descriptor authority to the
        // supervisor. No later reconfigure/shutdown poll was needed.
        assert_eq!(supervisor.retained_cleanup.lock().await.len(), 1);
        assert_eq!(
            supervisor
                .stop_managed(managed, ShutdownReason::Reconfigure)
                .await,
            Err(ProjectSnapshotError::CleanupIncomplete)
        );
        let leader: libc::pid_t = fs::read_to_string(data.join("leader.pid"))
            .unwrap()
            .parse()
            .unwrap();
        assert!(!group_has_live_members(leader).unwrap());
        assert_eq!(
            supervisor.status.snapshot()[0].reason,
            Some(RuntimeReason::StartupTimeout)
        );

        restore_active_temp_generation(&named, &retained);
        assert_eq!(supervisor.retry_retained_cleanup().await, Ok(()));
        assert!(supervisor.retained_cleanup.lock().await.is_empty());
        assert!(!named.exists());
    }

    #[tokio::test]
    async fn supervisor_production_path_cleans_protocol_circuit_and_shutdown() {
        let protocol_script = r#"#!/bin/sh
IFS= read -r hello || exit 10
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":[],"resume":null}'
IFS= read -r ready || exit 11
printf '%s\n' '{malformed'
IFS= read -r shutdown || exit 12
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'
"#;
        let (protocol_temp, mut protocol) = executable_fixture(protocol_script);
        install_fixture_store(&protocol_temp, &mut protocol);
        protocol.events.clear();
        let protocol_supervisor = ExtensionSupervisor::new_with_lifecycle(
            LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new()),
        );
        let protocol_managed = protocol_supervisor.spawn_managed(
            protocol,
            Arc::new(std::sync::Mutex::new(RestartHistory::default())),
            0,
        );
        wait_for_managed_completion(&protocol_managed).await;
        assert_eq!(
            protocol_supervisor
                .stop_managed(protocol_managed, ShutdownReason::Reconfigure)
                .await,
            Ok(())
        );
        let protocol_status = protocol_supervisor.status.snapshot();
        assert_eq!(
            protocol_status[0].reason,
            Some(RuntimeReason::ProtocolViolation)
        );
        assert_eq!(protocol_status[0].pid, None);

        let circuit_script = r#"#!/bin/sh
IFS= read -r hello || exit 10
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":[],"resume":null}'
IFS= read -r ready || exit 11
exit 17
"#;
        let (circuit_temp, mut circuit) = executable_fixture(circuit_script);
        install_fixture_store(&circuit_temp, &mut circuit);
        circuit.events.clear();
        circuit.restart_on_failure = true;
        let circuit_supervisor = ExtensionSupervisor::new_with_lifecycle(LifecycleDispatcher::new(
            Uuid::new_v4(),
            HashSet::new(),
        ));
        let circuit_managed = circuit_supervisor.spawn_managed(
            circuit,
            Arc::new(std::sync::Mutex::new(RestartHistory::default())),
            0,
        );
        wait_for_managed_completion(&circuit_managed).await;
        assert_eq!(
            circuit_supervisor
                .stop_managed(circuit_managed, ShutdownReason::Reconfigure)
                .await,
            Ok(())
        );
        let circuit_status = circuit_supervisor.status.snapshot();
        assert_eq!(circuit_status[0].state, RuntimeState::CircuitOpen);
        assert_eq!(circuit_status[0].restart_count, 4);
        assert_eq!(circuit_status[0].pid, None);

        let shutdown_script = r#"#!/bin/sh
IFS= read -r hello || exit 10
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":[],"resume":null}'
IFS= read -r ready || exit 11
while IFS= read -r frame; do
 case "$frame" in
  *'"frame":"ping"'*) nonce=${frame#*\"nonce\":\"}; nonce=${nonce%%\"*}; printf '{"protocol":"ocean.extension.service","version":1,"frame":"pong","nonce":"%s"}\n' "$nonce" ;;
  *'"frame":"shutdown"'*'"reason":"daemon_stopping"'*) printf stopped > "$HOME/shutdown-received"; printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'; exit 0 ;;
 esac
done
"#;
        let (shutdown_temp, mut shutdown) = executable_fixture(shutdown_script);
        install_fixture_store(&shutdown_temp, &mut shutdown);
        shutdown.events.clear();
        let shutdown_marker = shutdown
            .config_dir
            .join("extensions/state/example.noop/data/shutdown-received");
        let shutdown_supervisor = ExtensionSupervisor::new_with_lifecycle(
            LifecycleDispatcher::new(Uuid::new_v4(), HashSet::new()),
        );
        let shutdown_managed = shutdown_supervisor.spawn_managed(
            shutdown,
            Arc::new(std::sync::Mutex::new(RestartHistory::default())),
            0,
        );
        let _ = wait_for_runtime_state(&shutdown_supervisor.status, RuntimeState::Healthy).await;
        assert_eq!(
            shutdown_supervisor
                .stop_managed(shutdown_managed, ShutdownReason::DaemonStopping)
                .await,
            Ok(())
        );
        assert!(shutdown_marker.exists());
        let shutdown_status = shutdown_supervisor.status.snapshot();
        assert_eq!(shutdown_status[0].state, RuntimeState::Inactive);
        assert_eq!(shutdown_status[0].pid, None);
    }

    #[tokio::test]
    async fn supervisor_health_failure_cleans_through_managed_owner() {
        let script = r#"#!/bin/sh
IFS= read -r hello || exit 10
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":[],"resume":null}'
IFS= read -r ready || exit 11
while IFS= read -r frame; do
 case "$frame" in
  *'"frame":"shutdown"'*) printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'; exit 0 ;;
 esac
done
"#;
        let (temp, mut activation) = executable_fixture(script);
        install_fixture_store(&temp, &mut activation);
        activation.events.clear();
        let supervisor = ExtensionSupervisor::new_with_lifecycle(LifecycleDispatcher::new(
            Uuid::new_v4(),
            HashSet::new(),
        ));
        let managed = supervisor.spawn_managed(
            activation,
            Arc::new(std::sync::Mutex::new(RestartHistory::default())),
            0,
        );
        let _ = wait_for_runtime_state(&supervisor.status, RuntimeState::Healthy).await;

        tokio::time::pause();
        for delta in [10_u64, 5, 5, 5, 5, 5] {
            tokio::time::advance(Duration::from_secs(delta)).await;
            tokio::task::yield_now().await;
        }
        for _ in 0..500 {
            if managed.task.is_finished() {
                break;
            }
            tokio::time::advance(Duration::from_millis(100)).await;
            std::thread::sleep(Duration::from_millis(1));
            tokio::task::yield_now().await;
        }
        assert!(managed.task.is_finished());
        assert_eq!(
            supervisor
                .stop_managed(managed, ShutdownReason::Reconfigure)
                .await,
            Ok(())
        );
        let status = supervisor.status.snapshot();
        assert_eq!(status[0].reason, Some(RuntimeReason::PingTimeout));
        assert_eq!(status[0].pid, None);
    }

    #[tokio::test]
    async fn startup_timeout_cleans_process_group_and_preserves_reason() {
        let (temp, mut activation) =
            executable_fixture("#!/bin/sh\nprintf '%s' $$ > \"$HOME/leader.pid\"\nsleep 30\n");
        install_fixture_store(&temp, &mut activation);
        activation.events.clear();
        activation.startup_timeout = Duration::from_secs(10);
        let config = activation.config_dir.clone();
        let status = RuntimeStatusCache::default();
        let retained = tokio::time::timeout(
            Duration::from_secs(20),
            run_service(
                activation,
                Uuid::new_v4(),
                CancellationToken::new(),
                status.clone(),
            ),
        )
        .await
        .unwrap();
        assert!(retained.is_none());
        let leader: libc::pid_t =
            fs::read_to_string(config.join("extensions/state/example.noop/data/leader.pid"))
                .unwrap()
                .parse()
                .unwrap();
        // SAFETY: signal 0 performs an existence check only.
        assert_ne!(unsafe { libc::kill(leader, 0) }, 0);
        let row = &status.snapshot()[0];
        assert_eq!(row.state, RuntimeState::Unhealthy);
        assert_eq!(row.reason, Some(RuntimeReason::StartupTimeout));
        assert!(!config
            .join("extensions/state/example.noop/tmp/lifecycle")
            .read_dir()
            .unwrap()
            .any(|_| true));
    }

    #[tokio::test]
    async fn spawned_secret_target_is_exact_and_sentinel_never_reaches_status_surfaces() {
        struct EnvGuard(String);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                // SAFETY: this unique test-only name is not read by another test.
                unsafe { std::env::remove_var(&self.0) };
            }
        }

        let source = format!(
            "A2A_SECRET_SOURCE_{}",
            Uuid::new_v4().simple().to_string().to_uppercase()
        );
        let sentinel = format!("secret-sentinel-{}", Uuid::new_v4());
        // SAFETY: the source name is unique to this test and is removed by the guard.
        unsafe { std::env::set_var(&source, &sentinel) };
        let _guard = EnvGuard(source.clone());
        let script = format!(
            r#"#!/bin/sh
IFS= read -r hello || exit 10
printf '%s\n' '{{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":[],"resume":null}}'
IFS= read -r ready || exit 11
[ "$SECRET_TARGET" = "{sentinel}" ] || exit 12
[ -z "${{{source}+present}}" ] || exit 13
printf ok > "$HOME/secret-proof"
printf '%s\n' "$SECRET_TARGET" >&2
IFS= read -r shutdown || exit 14
printf '%s\n' '{{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}}'
"#
        );
        let (temp, mut activation) = executable_fixture(&script);
        install_fixture_store(&temp, &mut activation);
        activation.events.clear();
        activation.secret_bindings = vec![SecretBinding {
            target_env: "SECRET_TARGET".to_owned(),
            reference: format!("env:{source}"),
        }];
        let config = activation.config_dir.clone();
        let cancel = CancellationToken::new();
        let status = RuntimeStatusCache::default();
        let task = tokio::spawn(run_service(
            activation,
            Uuid::new_v4(),
            cancel.clone(),
            status.clone(),
        ));
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if status.snapshot().first().is_some_and(|row| {
                    matches!(row.state, RuntimeState::Healthy | RuntimeState::Unhealthy)
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            status.snapshot()[0].state,
            RuntimeState::Healthy,
            "status: {:?}",
            status.snapshot()
        );
        cancel.cancel();
        assert!(task.await.unwrap().is_none());
        assert_eq!(
            fs::read_to_string(config.join("extensions/state/example.noop/data/secret-proof"))
                .unwrap(),
            "ok"
        );
        let projected = serde_json::to_string(&status.snapshot()).unwrap();
        assert!(!projected.contains(&sentinel));
        assert!(!projected.contains(&source));
        assert_eq!(status.snapshot()[0].reason, Some(RuntimeReason::Shutdown));
    }

    #[tokio::test]
    async fn ack_without_a_delivered_event_is_a_protocol_violation() {
        let script = r#"#!/bin/sh
IFS= read -r hello || exit 10
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":[],"resume":null}'
IFS= read -r ready || exit 11
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"ack","sequence":"1"}'
printf ready > "$HOME/invalid-ack-sent"
IFS= read -r shutdown || exit 12
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'
"#;
        let (temp, mut activation) = executable_fixture(script);
        install_fixture_store(&temp, &mut activation);
        activation.events.clear();
        let marker = activation
            .config_dir
            .join("extensions/state/example.noop/data/invalid-ack-sent");
        let status = RuntimeStatusCache::default();
        let task = tokio::spawn(run_service(
            activation,
            Uuid::new_v4(),
            CancellationToken::new(),
            status.clone(),
        ));

        // Synchronize on the invalid frame reaching the host pipe so startup
        // scheduling is not charged to the cleanup watchdog.
        wait_for_fixture_marker(&marker).await;
        let retained = await_fixture_service(task).await;
        assert!(retained.is_none());
        assert_eq!(status.snapshot()[0].state, RuntimeState::Unhealthy);
        assert_eq!(
            status.snapshot()[0].reason,
            Some(RuntimeReason::ProtocolViolation)
        );
    }

    #[tokio::test]
    async fn malformed_post_ready_frame_is_a_protocol_violation() {
        let script = r#"#!/bin/sh
IFS= read -r hello || exit 10
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":[],"resume":null}'
IFS= read -r ready || exit 11
printf '%s\n' '{malformed'
IFS= read -r shutdown || exit 12
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"shutdown_complete"}'
"#;
        let (temp, mut activation) = executable_fixture(script);
        install_fixture_store(&temp, &mut activation);
        activation.events.clear();
        let status = RuntimeStatusCache::default();
        let retained = tokio::time::timeout(
            Duration::from_secs(5),
            run_service(
                activation,
                Uuid::new_v4(),
                CancellationToken::new(),
                status.clone(),
            ),
        )
        .await
        .unwrap();
        assert!(retained.is_none());
        assert_eq!(status.snapshot()[0].state, RuntimeState::Unhealthy);
        assert_eq!(
            status.snapshot()[0].reason,
            Some(RuntimeReason::ProtocolViolation)
        );
    }

    #[tokio::test]
    async fn post_ready_clean_eof_racing_leader_poll_is_always_unexpected_exit() {
        let script = r#"#!/bin/sh
IFS= read -r hello || exit 10
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":[],"resume":null}'
IFS= read -r ready || exit 11
exit 0
"#;

        // Repeat under the same multi-threaded process load used by the
        // workspace gate so EOF and the leader poll may race without relying on
        // a narrow cleanup wall clock.
        for _ in 0..16 {
            let (temp, mut activation) = executable_fixture(script);
            install_fixture_store(&temp, &mut activation);
            activation.events.clear();
            let status = RuntimeStatusCache::default();
            let retained = tokio::time::timeout(
                Duration::from_secs(15),
                run_service(
                    activation,
                    Uuid::new_v4(),
                    CancellationToken::new(),
                    status.clone(),
                ),
            )
            .await
            .unwrap();
            assert!(retained.is_none());
            assert_eq!(status.snapshot()[0].state, RuntimeState::Unhealthy);
            assert_eq!(
                status.snapshot()[0].reason,
                Some(RuntimeReason::UnexpectedExit)
            );
        }
    }

    #[tokio::test]
    async fn abrupt_leader_exit_cleans_surviving_grandchild_before_reap() {
        let script = r#"#!/bin/sh
IFS= read -r hello || exit 10
printf '%s\n' '{"protocol":"ocean.extension.service","version":1,"frame":"service_hello","subscriptions":[],"resume":null}'
IFS= read -r ready || exit 11
(
  printf ready > "$HOME/grandchild-ready"
  exec sleep 30
) &
printf '%s' "$!" > "$HOME/grandchild.pid"
while [ ! -f "$HOME/grandchild-ready" ]; do sleep 0.01; done
printf '%s' "$$" > "$HOME/leader.pid"
printf ready > "$HOME/leader-ready"
while [ ! -f "$HOME/release-leader" ]; do sleep 0.01; done
exit 0
"#;
        let (temp, mut activation) = executable_fixture(script);
        install_fixture_store(&temp, &mut activation);
        activation.events.clear();
        let data = activation
            .config_dir
            .join("extensions/state/example.noop/data");
        let status = RuntimeStatusCache::default();
        let task = tokio::spawn(run_service(
            activation,
            Uuid::new_v4(),
            CancellationToken::new(),
            status,
        ));

        // The child-originated marker proves the descendant is running before
        // the test releases the leader to exit; this removes the fork/exit race
        // without changing the inherited-pipe cleanup case under test.
        wait_for_fixture_marker(&data.join("leader-ready")).await;
        let leader: libc::pid_t = fs::read_to_string(data.join("leader.pid"))
            .unwrap()
            .parse()
            .unwrap();
        let grandchild: libc::pid_t = fs::read_to_string(data.join("grandchild.pid"))
            .unwrap()
            .parse()
            .unwrap();
        // SAFETY: signal 0 performs an existence check only.
        assert_eq!(unsafe { libc::kill(grandchild, 0) }, 0);
        assert!(group_has_live_members(leader).unwrap());
        fs::write(data.join("release-leader"), b"release").unwrap();

        let retained = await_fixture_service(task).await;
        assert!(retained.is_none());
        assert!(
            !group_has_live_members(leader).unwrap(),
            "surviving grandchild remained live after group cleanup"
        );
    }

    #[tokio::test]
    async fn exceptional_signal_error_preserves_authority_for_bounded_retry() {
        use std::cell::Cell;

        struct FailingSignalSyscalls {
            signal_calls: Cell<usize>,
        }

        impl ProcessGroupSyscalls for FailingSignalSyscalls {
            fn retained_leader_state(
                &self,
                leader: libc::pid_t,
            ) -> Result<RetainedLeaderState, SignalError> {
                OsProcessGroupSyscalls.retained_leader_state(leader)
            }

            fn signal_group(&self, _pgid: libc::pid_t, _signal: libc::c_int) -> io::Result<()> {
                self.signal_calls.set(self.signal_calls.get() + 1);
                Err(io::Error::from_raw_os_error(libc::EPERM))
            }

            fn group_has_live_members(&self, _pgid: libc::pid_t) -> io::Result<bool> {
                Err(io::Error::from_raw_os_error(libc::EIO))
            }
        }

        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("sleep 30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: the child changes only its process group before exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        let owner = ProcessGroupOwner::new(child.id().unwrap());
        let mut authority = CleanupAuthority {
            child,
            owner,
            roots: None,
        };
        let syscalls = FailingSignalSyscalls {
            signal_calls: Cell::new(0),
        };
        let started = tokio::time::Instant::now();
        assert!(
            !terminate_process_group_with(&mut authority.child, &mut authority.owner, &syscalls,)
                .await
        );
        assert!(started.elapsed() >= GROUP_TERM_TIMEOUT);
        assert!(started.elapsed() < GROUP_TERM_TIMEOUT + Duration::from_secs(1));
        assert!(syscalls.signal_calls.get() > 1);
        assert!(authority.owner.leader_owned());
        assert!(authority.child.try_wait().unwrap().is_none());

        // Model a surviving descendant that inherited stderr: diagnostics must
        // be aborted/bounded before retained process authority is retried.
        let diagnostics = Arc::new(std::sync::Mutex::new(DiagnosticState::default()));
        let diagnostics_task = tokio::spawn(std::future::pending::<()>());
        let diagnostics_started = tokio::time::Instant::now();
        let _ = finish_diagnostics(diagnostics_task, &diagnostics).await;
        assert!(diagnostics_started.elapsed() < Duration::from_secs(1));

        assert!(authority.cleanup().await);
    }

    #[tokio::test]
    async fn reaped_real_leader_and_simulated_reused_pgid_issue_no_signal_syscall() {
        use std::cell::Cell;

        struct ReusedPgidSyscalls {
            pgid: libc::pid_t,
            signal_calls: Cell<usize>,
        }

        impl ProcessGroupSyscalls for ReusedPgidSyscalls {
            fn retained_leader_state(
                &self,
                leader: libc::pid_t,
            ) -> Result<RetainedLeaderState, SignalError> {
                assert_eq!(leader, self.pgid);
                // Consult the real kernel identity: the fixture leader was
                // reaped, so the numeric slot no longer names our child.
                OsProcessGroupSyscalls.retained_leader_state(leader)
            }

            fn signal_group(&self, pgid: libc::pid_t, _signal: libc::c_int) -> io::Result<()> {
                assert_eq!(pgid, self.pgid);
                self.signal_calls.set(self.signal_calls.get() + 1);
                Ok(())
            }

            fn group_has_live_members(&self, pgid: libc::pid_t) -> io::Result<bool> {
                assert_eq!(pgid, self.pgid);
                // Deterministically model the same numeric PGID now belonging
                // to an unrelated generation; forcing kernel PID wrap is not a
                // reliable or safe test fixture.
                Ok(true)
            }
        }

        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("exit 0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: the child changes only its process group before exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut leader = command.spawn().unwrap();
        let pid = leader.id().unwrap();
        let owner = ProcessGroupOwner::new(pid);
        leader.wait().await.unwrap();

        let syscalls = ReusedPgidSyscalls {
            pgid: owner.pgid,
            signal_calls: Cell::new(0),
        };
        assert_eq!(
            owner.signal_with(libc::SIGKILL, &syscalls),
            Err(SignalError::LostOwnership)
        );
        assert_eq!(syscalls.signal_calls.get(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn assigned_roots_reject_symlink_replacement() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("extensions")).unwrap();
        let attacker = temp.path().join("attacker");
        fs::create_dir(&attacker).unwrap();
        symlink(&attacker, temp.path().join("extensions/state")).unwrap();
        assert!(assigned_roots(temp.path(), "example.noop", "lifecycle", Uuid::new_v4()).is_err());
    }
}
