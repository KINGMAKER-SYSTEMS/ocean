//! Sole authority for the daemon-owned extension registry. This file only reads
//! it; `transaction` writes it and `mutation` is the routes that ask for that.
//!
//! The accepted Phase 1 install/trust/enable schemas remain unchanged. Stage A2a
//! adds the strict `service-grants.json` companion, with the one ratified upgrade
//! exception: unmarked absence means an empty grant set for a coherent A0
//! three-file snapshot. Read-only A3a preparation recognizes the existing
//! publication marker and refuses a marked snapshot without its companion.
//! State and package traversal remain descriptor-relative under one shared lock;
//! this module is also the only source of supervised activation records consumed
//! by `extension_service`.

#![cfg_attr(
    all(feature = "registry-portability-check", not(test)),
    allow(dead_code)
)]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
#[cfg(unix)]
use std::ffi::{CStr, CString};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::{
    ffi::OsStrExt as _,
    io::{AsRawHandle, FromRawHandle},
};
use std::path::{Component, Path as FsPath, PathBuf};
#[cfg(any(test, not(feature = "registry-portability-check")))]
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

#[cfg(any(test, not(feature = "registry-portability-check")))]
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use ocean_agent_sdk::extension_lifecycle::LifecycleEventKind;
use ocean_extension::{
    validate_extension_id, ExtensionManifestError, ExternalKind, MetadataServiceResource,
    OceanExtensionMetadata, RawOceanExtensionManifest, RestartPolicy, SecretReference,
    ServiceHealthKind,
};
use semver::Version;
use serde::{Deserialize, Serialize};
#[cfg(any(test, not(feature = "registry-portability-check")))]
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
#[cfg(any(test, not(feature = "registry-portability-check")))]
use tokio::sync::Semaphore;
use uuid::Uuid;

#[cfg(any(test, not(feature = "registry-portability-check")))]
use super::{extension_service::RuntimeStatus, AppState};

/// The routes that change the registry.
#[cfg(any(test, not(feature = "registry-portability-check")))]
pub(crate) mod mutation;
/// The only writer. It shares this reader's schema and descriptor rules.
#[cfg(unix)]
pub(crate) mod transaction;

#[cfg(all(test, unix))]
mod startup_tests;
#[cfg(all(test, unix))]
pub(crate) mod test_fixture;

const STATE_SCHEMA_VERSION: u32 = 1;
const PUBLICATION_MARKER: &str = "stage-a-publication.json";
const STATE_FILE_LIMIT: u64 = 1024 * 1024;
const MANIFEST_FILE_LIMIT: u64 = 1024 * 1024;
const MAX_STATE_ENTRIES: usize = 1024;
const MAX_SERVICE_GRANTS: usize = 1024;
const MAX_SECRET_BINDINGS: usize = 256;
const MAX_CAPABILITY_ITEMS: usize = 256;
const MAX_STRING_BYTES: usize = 4096;
const MAX_PACKAGE_ENTRIES: usize = 10_000;
const MAX_PACKAGE_DEPTH: usize = 64;
const MAX_PACKAGE_BYTES: u64 = 256 * 1024 * 1024;
const LOCK_WAIT: Duration = Duration::from_millis(250);
#[cfg(any(test, not(feature = "registry-portability-check")))]
const INSPECTION_CONCURRENCY: usize = 4;
const TREE_DIGEST_DOMAIN: &[u8] = b"ocean-extension-tree-v1\0";
const FILE_DIGEST_DOMAIN: &[u8] = b"ocean-extension-file-v1\0";

#[cfg(any(test, not(feature = "registry-portability-check")))]
static INSPECTION_LIMITER: OnceLock<Arc<Semaphore>> = OnceLock::new();

#[cfg(any(test, not(feature = "registry-portability-check")))]
fn inspection_limiter() -> Arc<Semaphore> {
    INSPECTION_LIMITER
        .get_or_init(|| Arc::new(Semaphore::new(INSPECTION_CONCURRENCY)))
        .clone()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallsFile {
    schema_version: u32,
    state_revision: u64,
    installs: Vec<InstalledArtifact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustFile {
    schema_version: u32,
    state_revision: u64,
    grants: Vec<ArtifactTrustGrant>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnabledFile {
    schema_version: u32,
    state_revision: u64,
    extensions: Vec<ExtensionEnablement>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceGrantsFile {
    schema_version: u32,
    state_revision: u64,
    service_grants: Vec<ServiceGrant>,
}

/// First-publication marker; only the internal transaction writer creates it
/// with complete Stage A state. Shared reads never write it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicationMarker {
    schema_version: u32,
    first_state_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ServiceGrant {
    id: String,
    digest: String,
    service_id: String,
    native_process_ack: bool,
    secret_bindings: Vec<SecretBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SecretBinding {
    pub(crate) target_env: String,
    pub(crate) reference: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstalledArtifact {
    id: String,
    version: String,
    digest: String,
    source: InstallSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallSource {
    kind: InstallSourceKind,
    locator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum InstallSourceKind {
    LocalPath,
    Git,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct CapabilitySet {
    #[serde(default)]
    network: Vec<String>,
    #[serde(default)]
    filesystem: Vec<String>,
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    secrets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtifactTrustGrant {
    id: String,
    digest: String,
    #[serde(default)]
    capabilities: CapabilitySet,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtensionEnablement {
    id: String,
    global: bool,
    #[serde(default)]
    projects: Vec<ProjectEnablement>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectEnablement {
    project_id: Uuid,
    enabled: bool,
}

#[derive(Debug, Clone)]
struct StateSnapshot {
    revision: u64,
    installs: Vec<InstalledArtifact>,
    grants: Vec<ArtifactTrustGrant>,
    enablement: Vec<ExtensionEnablement>,
    service_grants: Vec<ServiceGrant>,
}

/// One immutable, descriptor-anchored native service activation.
///
/// File descriptors keep the exact verified package and executable generation
/// alive after the shared registry lock is released. Secret values are never
/// part of this record.
pub(crate) struct ServiceActivation {
    pub(crate) package_id: String,
    pub(crate) package_version: String,
    pub(crate) package_digest: String,
    pub(crate) service_id: String,
    pub(crate) activation_revision: u64,
    pub(crate) config_dir: PathBuf,
    pub(crate) package_path: PathBuf,
    pub(crate) package_directory: File,
    pub(crate) executable: File,
    pub(crate) args: Vec<String>,
    pub(crate) events: Vec<LifecycleEventKind>,
    pub(crate) environment: Vec<String>,
    pub(crate) secret_bindings: Vec<SecretBinding>,
    pub(crate) startup_timeout: Duration,
    pub(crate) restart_on_failure: bool,
    pub(crate) effective_global: bool,
    pub(crate) effective_projects: HashSet<Uuid>,
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "linux"))))]
#[derive(Debug, Clone)]
pub(crate) struct UnsupportedServiceActivation {
    pub(crate) package_id: String,
    pub(crate) package_version: String,
    pub(crate) package_digest: String,
    pub(crate) service_id: String,
    pub(crate) activation_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ValidatedServiceAuthority {
    package_id: String,
    package_digest: String,
    service_id: String,
}

struct LockedState {
    root: Option<File>,
    snapshot: StateSnapshot,
    // Derived only by the descriptor-safe artifact/service/capability/binding
    // validator below. Supported and unsupported supervisors consume this same
    // authority; neither may recreate effective grants from raw state rows.
    service_authority: Vec<ValidatedServiceAuthority>,
    // Dropping the file releases the shared advisory lock. It stays live while
    // the artifact is traversed so a compliant Phase 3 writer cannot publish a
    // mixed state/payload generation.
    _lock: Option<File>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum DiagnosticSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize)]
struct ExtensionDiagnostic {
    severity: DiagnosticSeverity,
    code: &'static str,
    message: &'static str,
}

impl ExtensionDiagnostic {
    const fn info(code: &'static str, message: &'static str) -> Self {
        Self {
            severity: DiagnosticSeverity::Info,
            code,
            message,
        }
    }

    const fn warning(code: &'static str, message: &'static str) -> Self {
        Self {
            severity: DiagnosticSeverity::Warning,
            code,
            message,
        }
    }

    const fn error(code: &'static str, message: &'static str) -> Self {
        Self {
            severity: DiagnosticSeverity::Error,
            code,
            message,
        }
    }
}

#[derive(Debug, Clone, Serialize, Default)]
struct ExtensionResources {
    plugins: Vec<IdPathResource>,
    services: Vec<ServiceResourceProjection>,
    agents: Vec<IdPathResource>,
    skills: Vec<IdPathResource>,
    profiles: Vec<ProfileResourceProjection>,
    external: Vec<ExternalResourceProjection>,
}

#[derive(Debug, Clone, Serialize)]
struct IdPathResource {
    id: String,
    path: String,
}

#[derive(Debug, Clone, Serialize)]
struct ServiceResourceProjection {
    id: String,
    entry: String,
    args_count: usize,
    events: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    restart: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    health: Option<ServiceHealthProjection>,
    capabilities: CapabilitySet,
}

#[derive(Debug, Clone, Serialize)]
struct ServiceHealthProjection {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    startup_timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
struct ProfileResourceProjection {
    surface: String,
    path: String,
}

#[derive(Debug, Clone, Serialize)]
struct ExternalResourceProjection {
    kind: String,
    manifest: String,
}

#[derive(Debug, Clone, Serialize)]
struct StaticHealthProjection {
    probe_run: bool,
    last_observed: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct ProjectScopeProjection {
    id: Uuid,
    name: String,
    enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
struct ExtensionInspection {
    id: String,
    state_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<Uuid>,
    installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_ocean_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<InstallSource>,
    artifact_verified: bool,
    manifest_valid: bool,
    compatible: bool,
    trusted: bool,
    global_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_override: Option<bool>,
    /// Each registered project with a setting of its own.
    projects: Vec<ProjectScopeProjection>,
    enabled: bool,
    effective: bool,
    requested_capabilities: CapabilitySet,
    granted_capabilities: CapabilitySet,
    resources: ExtensionResources,
    health: StaticHealthProjection,
    diagnostics: Vec<ExtensionDiagnostic>,
}

#[cfg(any(test, not(feature = "registry-portability-check")))]
#[derive(Debug, Clone, Serialize)]
struct DoctorChecks {
    coherent_state: bool,
    artifact_digest: bool,
    manifest: bool,
    trust_binding: bool,
    enablement: bool,
    package_code_executed: bool,
}

#[cfg(any(test, not(feature = "registry-portability-check")))]
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct ExtensionStateQuery {
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StateError {
    MissingComponent(&'static str),
    InvalidComponent(&'static str),
    LockBusy,
    Read(&'static str),
    Oversized(&'static str),
    Parse(&'static str),
    UnsupportedSchema(&'static str),
    RevisionMismatch,
    InvalidRecord(&'static str),
}

impl StateError {
    pub(crate) const fn code(&self) -> &'static str {
        match self {
            Self::MissingComponent(_) => "extension_state_incomplete",
            Self::InvalidComponent(_) => "extension_state_unsafe_path",
            Self::LockBusy => "extension_state_busy",
            Self::Read(_) => "extension_state_unreadable",
            Self::Oversized(_) => "extension_state_oversized",
            Self::Parse(_) => "extension_state_malformed",
            Self::UnsupportedSchema(_) => "extension_state_schema_unsupported",
            Self::RevisionMismatch => "extension_state_revision_mismatch",
            Self::InvalidRecord(_) => "extension_state_invalid_record",
        }
    }
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingComponent(file) => write!(f, "missing extension state component {file}"),
            Self::InvalidComponent(file) => write!(f, "unsafe extension state component {file}"),
            Self::LockBusy => f.write_str("extension state lock is busy"),
            Self::Read(file) => write!(f, "could not read extension state component {file}"),
            Self::Oversized(file) => write!(f, "extension state component {file} is oversized"),
            Self::Parse(file) => write!(f, "could not parse extension state component {file}"),
            Self::UnsupportedSchema(file) => {
                write!(f, "unsupported extension state schema in {file}")
            }
            Self::RevisionMismatch => f.write_str("extension state revisions do not match"),
            Self::InvalidRecord(kind) => write!(f, "invalid extension state {kind} record"),
        }
    }
}

impl std::error::Error for StateError {}

fn empty_state() -> LockedState {
    LockedState {
        root: None,
        snapshot: StateSnapshot {
            revision: 0,
            installs: Vec::new(),
            grants: Vec::new(),
            enablement: Vec::new(),
            service_grants: Vec::new(),
        },
        service_authority: Vec::new(),
        _lock: None,
    }
}

fn read_locked_state(config_dir: &FsPath) -> Result<LockedState, StateError> {
    let Some(root) = open_extensions_root(config_dir)? else {
        return Ok(empty_state());
    };
    let lock = open_regular_file_at(&root, OsStr::new(".state.lock"), ".state.lock")?;
    acquire_shared_lock(&lock)?;

    let (snapshot, service_authority) = read_coherent_generation(&root)?;
    Ok(LockedState {
        root: Some(root),
        snapshot,
        service_authority,
        _lock: Some(lock),
    })
}

/// One schema/validation authority for shared readers and exclusive writers.
/// The caller holds `.state.lock` throughout state and artifact validation.
fn read_coherent_generation(
    root: &File,
) -> Result<(StateSnapshot, Vec<ValidatedServiceAuthority>), StateError> {
    let installs: InstallsFile = read_state_json_at(root, "installs.json")?;
    let trust: TrustFile = read_state_json_at(root, "trust.json")?;
    let enabled: EnabledFile = read_state_json_at(root, "enabled.json")?;
    let service_grants = read_optional_service_grants(root)?;
    let marker = read_optional_publication_marker(root)?;

    for (file, schema) in [
        ("installs.json", installs.schema_version),
        ("trust.json", trust.schema_version),
        ("enabled.json", enabled.schema_version),
    ] {
        if schema != STATE_SCHEMA_VERSION {
            return Err(StateError::UnsupportedSchema(file));
        }
    }
    if service_grants
        .as_ref()
        .is_some_and(|grants| grants.schema_version != STATE_SCHEMA_VERSION)
    {
        return Err(StateError::UnsupportedSchema("service-grants.json"));
    }
    if installs.state_revision == 0
        || installs.state_revision != trust.state_revision
        || installs.state_revision != enabled.state_revision
        || service_grants
            .as_ref()
            .is_some_and(|grants| grants.state_revision != installs.state_revision)
    {
        return Err(StateError::RevisionMismatch);
    }
    if let Some(marker) = &marker {
        if marker.schema_version != STATE_SCHEMA_VERSION {
            return Err(StateError::UnsupportedSchema(PUBLICATION_MARKER));
        }
        if marker.first_state_revision == 0 || marker.first_state_revision > installs.state_revision
        {
            return Err(StateError::InvalidRecord("publication-marker"));
        }
    }
    if service_grants.is_none() && marker.is_some() {
        return Err(StateError::MissingComponent("service-grants.json"));
    }

    let mut snapshot = StateSnapshot {
        revision: installs.state_revision,
        installs: installs.installs,
        grants: trust.grants,
        enablement: enabled.extensions,
        // Only an unmarked snapshot may use the empty A0 upgrade form.
        // Only the internal journaled writer publishes the marker.
        service_grants: service_grants
            .map(|grants| grants.service_grants)
            .unwrap_or_default(),
    };
    validate_snapshot(&mut snapshot)?;
    let service_authority = validate_service_grants_against_artifacts(root, &snapshot)?;

    Ok((snapshot, service_authority))
}

fn open_extensions_root(config_dir: &FsPath) -> Result<Option<File>, StateError> {
    let canonical_config = match fs::canonicalize(config_dir) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(StateError::Read("config directory")),
    };
    let config = open_config_directory(&canonical_config)?;
    if !config
        .metadata()
        .map_err(|_| StateError::Read("config directory"))?
        .is_dir()
    {
        return Err(StateError::InvalidComponent("config directory"));
    }
    match open_dir_at(&config, OsStr::new("extensions"), "extensions/") {
        Ok(root) => Ok(Some(root)),
        Err(StateError::MissingComponent(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(not(windows))]
fn open_config_directory(path: &FsPath) -> Result<File, StateError> {
    File::open(path).map_err(|_| StateError::Read("config directory"))
}

#[cfg(windows)]
fn open_config_directory(path: &FsPath) -> Result<File, StateError> {
    use std::os::windows::fs::MetadataExt as _;
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, OPEN_EXISTING,
        },
    };

    let mut path = path.as_os_str().encode_wide().collect::<Vec<_>>();
    path.push(0);
    // SAFETY: path is NUL-terminated and the returned handle is transferred
    // exactly once to File after validation.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            FILE_GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(StateError::Read("config directory"));
    }
    // SAFETY: CreateFileW returned a fresh owned handle.
    let file = unsafe { File::from_raw_handle(handle) };
    let metadata = file
        .metadata()
        .map_err(|_| StateError::Read("config directory"))?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(StateError::InvalidComponent("config directory"));
    }
    Ok(file)
}

fn acquire_shared_lock(file: &File) -> Result<(), StateError> {
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        match fs2::FileExt::try_lock_shared(file) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(StateError::LockBusy);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return Err(StateError::Read(".state.lock")),
        }
    }
}

fn read_state_json_at<T: for<'de> Deserialize<'de>>(
    root: &File,
    name: &'static str,
) -> Result<T, StateError> {
    let mut file = open_regular_file_at(root, OsStr::new(name), name)?;
    let bytes = read_capped(&mut file, STATE_FILE_LIMIT, name)?;
    serde_json::from_slice(&bytes).map_err(|_| StateError::Parse(name))
}

fn read_optional_service_grants(root: &File) -> Result<Option<ServiceGrantsFile>, StateError> {
    match read_state_json_at(root, "service-grants.json") {
        Ok(grants) => Ok(Some(grants)),
        Err(StateError::MissingComponent("service-grants.json")) => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_optional_publication_marker(root: &File) -> Result<Option<PublicationMarker>, StateError> {
    match read_state_json_at(root, PUBLICATION_MARKER) {
        Ok(marker) => Ok(Some(marker)),
        Err(StateError::MissingComponent(PUBLICATION_MARKER)) => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_capped(file: &mut File, limit: u64, label: &'static str) -> Result<Vec<u8>, StateError> {
    let size = file.metadata().map_err(|_| StateError::Read(label))?.len();
    if size > limit {
        return Err(StateError::Oversized(label));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.by_ref()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| StateError::Read(label))?;
    if bytes.len() as u64 > limit {
        return Err(StateError::Oversized(label));
    }
    Ok(bytes)
}

#[cfg(unix)]
fn open_dir_at(parent: &File, name: &OsStr, label: &'static str) -> Result<File, StateError> {
    open_at(
        parent,
        name,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK,
        label,
    )
}

#[cfg(unix)]
fn open_file_at(parent: &File, name: &OsStr, label: &'static str) -> Result<File, StateError> {
    let c_name = CString::new(name.as_bytes()).map_err(|_| StateError::InvalidComponent(label))?;
    let mut status = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: parent is a live descriptor, name is NUL-terminated, and status
    // is writable. Do not follow a symlink during the type precheck.
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            c_name.as_ptr(),
            status.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ENOENT) => Err(StateError::MissingComponent(label)),
            Some(libc::ENOTDIR) | Some(libc::ELOOP) => Err(StateError::InvalidComponent(label)),
            _ => Err(StateError::Read(label)),
        };
    }
    // SAFETY: fstatat initialized status on success.
    let status = unsafe { status.assume_init() };
    let kind = status.st_mode & libc::S_IFMT;
    if kind != libc::S_IFREG && kind != libc::S_IFDIR {
        return Err(StateError::InvalidComponent(label));
    }
    #[allow(clippy::unnecessary_cast)]
    let identity = (status.st_dev as u64, status.st_ino as u64);
    open_file_matching_identity_at(parent, name, label, identity)
}

#[cfg(unix)]
fn open_file_matching_identity_at(
    parent: &File,
    name: &OsStr,
    label: &'static str,
    identity: (u64, u64),
) -> Result<File, StateError> {
    use std::os::unix::fs::MetadataExt;

    // The precheck/open pair is not atomic. Refuse a substituted identity before
    // returning any content; O_NOCTTY also prevents controlling-terminal attach.
    let file = open_at(
        parent,
        name,
        libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY,
        label,
    )?;
    let opened = file.metadata().map_err(|_| StateError::Read(label))?;
    if (opened.dev(), opened.ino()) != identity {
        return Err(StateError::Read(label));
    }
    Ok(file)
}

fn open_regular_file_at(
    parent: &File,
    name: &OsStr,
    label: &'static str,
) -> Result<File, StateError> {
    let file = open_file_at(parent, name, label)?;
    if !file
        .metadata()
        .map_err(|_| StateError::Read(label))?
        .is_file()
    {
        return Err(StateError::InvalidComponent(label));
    }
    Ok(file)
}

#[cfg(unix)]
fn open_at(
    parent: &File,
    name: &OsStr,
    flags: libc::c_int,
    label: &'static str,
) -> Result<File, StateError> {
    let name = CString::new(name.as_bytes()).map_err(|_| StateError::InvalidComponent(label))?;
    // SAFETY: `parent` is a live directory descriptor, `name` is NUL-terminated,
    // and a successful descriptor is transferred exactly once into `File`.
    let descriptor = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOENT) => Err(StateError::MissingComponent(label)),
            Some(libc::ELOOP) | Some(libc::ENOTDIR) => Err(StateError::InvalidComponent(label)),
            _ => Err(StateError::Read(label)),
        };
    }
    // SAFETY: successful `openat` returned a fresh owned descriptor.
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

#[cfg(windows)]
fn open_dir_at(parent: &File, name: &OsStr, label: &'static str) -> Result<File, StateError> {
    windows_open_at(parent, name, label, true)
}

#[cfg(windows)]
fn open_file_at(parent: &File, name: &OsStr, label: &'static str) -> Result<File, StateError> {
    windows_open_at(parent, name, label, false)
}

#[cfg(windows)]
fn windows_open_at(
    parent: &File,
    name: &OsStr,
    label: &'static str,
    directory: bool,
) -> Result<File, StateError> {
    use windows_sys::{
        Wdk::{
            Foundation::OBJECT_ATTRIBUTES,
            Storage::FileSystem::{
                NtCreateFile, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
                FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
            },
        },
        Win32::{
            Foundation::{
                HANDLE, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, STATUS_NOT_A_DIRECTORY,
                STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND,
                STATUS_REPARSE_POINT_ENCOUNTERED, UNICODE_STRING,
            },
            Storage::FileSystem::{
                FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
                FILE_SHARE_WRITE,
            },
            System::IO::IO_STATUS_BLOCK,
        },
    };

    let name_units = name.encode_wide().collect::<Vec<_>>();
    if name_units.is_empty()
        || name_units
            .iter()
            .any(|unit| *unit == 0 || *unit == u16::from(b'/') || *unit == u16::from(b'\\'))
        || name == OsStr::new(".")
        || name == OsStr::new("..")
    {
        return Err(StateError::InvalidComponent(label));
    }
    let byte_length = name_units
        .len()
        .checked_mul(std::mem::size_of::<u16>())
        .and_then(|length| u16::try_from(length).ok())
        .ok_or(StateError::InvalidComponent(label))?;
    let name = UNICODE_STRING {
        Length: byte_length,
        MaximumLength: byte_length,
        Buffer: name_units.as_ptr().cast_mut(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: u32::try_from(std::mem::size_of::<OBJECT_ATTRIBUTES>())
            .map_err(|_| StateError::Read(label))?,
        RootDirectory: parent.as_raw_handle() as HANDLE,
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut handle: HANDLE = std::ptr::null_mut();
    let mut io_status = IO_STATUS_BLOCK::default();
    let kind = if directory {
        FILE_DIRECTORY_FILE
    } else {
        FILE_NON_DIRECTORY_FILE
    };
    // SAFETY: every pointer names initialized storage for the duration of the
    // synchronous call. RootDirectory is the live parent File handle, and the
    // returned handle transfers exactly once into File on success.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            FILE_GENERIC_READ,
            &attributes,
            &mut io_status,
            std::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            kind | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null(),
            0,
        )
    };
    if status < 0 {
        return match status {
            STATUS_OBJECT_NAME_NOT_FOUND | STATUS_OBJECT_PATH_NOT_FOUND => {
                Err(StateError::MissingComponent(label))
            }
            STATUS_REPARSE_POINT_ENCOUNTERED | STATUS_NOT_A_DIRECTORY => {
                Err(StateError::InvalidComponent(label))
            }
            _ => Err(StateError::Read(label)),
        };
    }
    if handle.is_null() {
        return Err(StateError::Read(label));
    }
    // SAFETY: NtCreateFile returned a fresh owned handle.
    Ok(unsafe { File::from_raw_handle(handle) })
}

#[cfg(not(any(unix, windows)))]
fn open_dir_at(_parent: &File, _name: &OsStr, label: &'static str) -> Result<File, StateError> {
    Err(StateError::InvalidComponent(label))
}

#[cfg(not(any(unix, windows)))]
fn open_file_at(_parent: &File, _name: &OsStr, label: &'static str) -> Result<File, StateError> {
    Err(StateError::InvalidComponent(label))
}

#[cfg(unix)]
struct DirectoryStream(*mut libc::DIR);

#[cfg(unix)]
impl Drop for DirectoryStream {
    fn drop(&mut self) {
        // SAFETY: this guard exclusively owns the stream returned by fdopendir.
        unsafe {
            libc::closedir(self.0);
        }
    }
}

#[cfg(target_os = "macos")]
unsafe fn errno_location() -> *mut libc::c_int {
    // SAFETY: libc exposes the calling thread's errno slot.
    unsafe { libc::__error() }
}

#[cfg(target_os = "linux")]
unsafe fn errno_location() -> *mut libc::c_int {
    // SAFETY: libc exposes the calling thread's errno slot.
    unsafe { libc::__errno_location() }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
unsafe fn errno_location() -> *mut libc::c_int {
    std::ptr::null_mut()
}

#[cfg(unix)]
fn directory_names(directory: &File, remaining: usize) -> Result<Vec<String>, StateError> {
    // F_DUPFD_CLOEXEC gives fdopendir its own descriptor; closedir must not close
    // the caller's anchored directory handle.
    let duplicate = unsafe { libc::fcntl(directory.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if duplicate < 0 {
        return Err(StateError::Read("extension payload"));
    }
    // SAFETY: `duplicate` is a fresh readable directory descriptor. fdopendir
    // takes ownership on success.
    let raw = unsafe { libc::fdopendir(duplicate) };
    if raw.is_null() {
        // SAFETY: fdopendir did not take ownership on failure.
        unsafe { libc::close(duplicate) };
        return Err(StateError::Read("extension payload"));
    }
    let stream = DirectoryStream(raw);
    let mut names = Vec::new();
    loop {
        let errno = unsafe { errno_location() };
        if !errno.is_null() {
            unsafe { *errno = 0 };
        }
        // SAFETY: `stream` owns a valid DIR pointer for this loop.
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() {
            if !errno.is_null() && unsafe { *errno } != 0 {
                return Err(StateError::Read("extension payload"));
            }
            break;
        }
        // SAFETY: d_name is NUL-terminated for the lifetime of this readdir row.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let bytes = name.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        let name = std::str::from_utf8(bytes)
            .map_err(|_| StateError::InvalidComponent("extension payload"))?;
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(StateError::InvalidComponent("extension payload"));
        }
        names.push(name.to_string());
        if names.len() > remaining {
            return Err(StateError::Oversized("extension payload"));
        }
    }
    names.sort();
    Ok(names)
}

#[cfg(windows)]
fn directory_names(directory: &File, remaining: usize) -> Result<Vec<String>, StateError> {
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::{
        Wdk::Storage::FileSystem::{
            FileIdFullDirectoryInformation, NtQueryDirectoryFile, FILE_ID_FULL_DIR_INFORMATION,
        },
        Win32::{
            Foundation::{STATUS_NO_MORE_FILES, STATUS_SUCCESS},
            Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
            System::IO::IO_STATUS_BLOCK,
        },
    };

    let mut buffer = vec![0_u8; 64 * 1024];
    let mut names = Vec::new();
    let mut restart = true;
    loop {
        let mut io_status = IO_STATUS_BLOCK::default();
        // SAFETY: directory is a live directory handle, buffer is writable for
        // its declared length, and the information class matches the parser.
        let status = unsafe {
            NtQueryDirectoryFile(
                directory.as_raw_handle(),
                std::ptr::null_mut(),
                None,
                std::ptr::null(),
                &mut io_status,
                buffer.as_mut_ptr().cast(),
                u32::try_from(buffer.len()).map_err(|_| StateError::Read("extension payload"))?,
                FileIdFullDirectoryInformation,
                false,
                std::ptr::null(),
                restart,
            )
        };
        restart = false;
        if status == STATUS_NO_MORE_FILES {
            break;
        }
        if status != STATUS_SUCCESS {
            return Err(StateError::Read("extension payload"));
        }

        let mut offset = 0usize;
        loop {
            if offset + std::mem::size_of::<FILE_ID_FULL_DIR_INFORMATION>() > buffer.len() {
                return Err(StateError::Read("extension payload"));
            }
            // SAFETY: the bounds above cover this byte-packed, potentially
            // unaligned directory record.
            let info = unsafe {
                std::ptr::read_unaligned(
                    buffer[offset..]
                        .as_ptr()
                        .cast::<FILE_ID_FULL_DIR_INFORMATION>(),
                )
            };
            let name_offset = offset + std::mem::offset_of!(FILE_ID_FULL_DIR_INFORMATION, FileName);
            let name_length = usize::try_from(info.FileNameLength)
                .map_err(|_| StateError::Read("extension payload"))?;
            if name_length % 2 != 0 || name_offset + name_length > buffer.len() {
                return Err(StateError::Read("extension payload"));
            }
            let units = buffer[name_offset..name_offset + name_length]
                .chunks_exact(2)
                .map(|chunk| u16::from_ne_bytes([chunk[0], chunk[1]]))
                .collect::<Vec<_>>();
            let name = std::ffi::OsString::from_wide(&units);
            if name != OsStr::new(".") && name != OsStr::new("..") {
                if info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(StateError::InvalidComponent("extension payload"));
                }
                let name = name
                    .into_string()
                    .map_err(|_| StateError::InvalidComponent("extension payload"))?;
                if name.is_empty() || name.chars().any(char::is_control) {
                    return Err(StateError::InvalidComponent("extension payload"));
                }
                names.push(name);
                if names.len() > remaining {
                    return Err(StateError::Oversized("extension payload"));
                }
            }
            if info.NextEntryOffset == 0 {
                break;
            }
            offset = offset
                .checked_add(
                    usize::try_from(info.NextEntryOffset)
                        .map_err(|_| StateError::Read("extension payload"))?,
                )
                .ok_or(StateError::Read("extension payload"))?;
        }
    }
    names.sort();
    Ok(names)
}

#[cfg(not(any(unix, windows)))]
fn directory_names(_directory: &File, _remaining: usize) -> Result<Vec<String>, StateError> {
    Err(StateError::InvalidComponent("extension payload"))
}

fn validate_snapshot(snapshot: &mut StateSnapshot) -> Result<(), StateError> {
    if snapshot.installs.len() > MAX_STATE_ENTRIES
        || snapshot.grants.len() > MAX_STATE_ENTRIES
        || snapshot.enablement.len() > MAX_STATE_ENTRIES
    {
        return Err(StateError::InvalidRecord("entry-count"));
    }

    let mut install_ids = HashSet::new();
    for install in &snapshot.installs {
        validate_extension_id(&install.id).map_err(|_| StateError::InvalidRecord("install"))?;
        if !install_ids.insert(install.id.clone())
            || Version::parse(&install.version).is_err()
            || digest_hex(&install.digest).is_none()
        {
            return Err(StateError::InvalidRecord("install"));
        }
        validate_source(&install.source)?;
    }

    let mut trust_identities = HashSet::new();
    for grant in &snapshot.grants {
        validate_extension_id(&grant.id).map_err(|_| StateError::InvalidRecord("trust"))?;
        if digest_hex(&grant.digest).is_none()
            || !trust_identities.insert((grant.id.clone(), grant.digest.clone()))
        {
            return Err(StateError::InvalidRecord("trust"));
        }
        validate_capability_set(&grant.capabilities)?;
    }

    let mut enabled_ids = HashSet::new();
    for entry in &mut snapshot.enablement {
        validate_extension_id(&entry.id).map_err(|_| StateError::InvalidRecord("enablement"))?;
        if !enabled_ids.insert(entry.id.clone()) || entry.projects.len() > MAX_STATE_ENTRIES {
            return Err(StateError::InvalidRecord("enablement"));
        }
        let mut project_ids = HashSet::new();
        for project in &entry.projects {
            if !project_ids.insert(project.project_id) {
                return Err(StateError::InvalidRecord("project-override"));
            }
        }
        entry.projects.sort_by_key(|entry| entry.project_id);
    }

    snapshot
        .installs
        .sort_by(|left, right| left.id.cmp(&right.id));
    snapshot
        .grants
        .sort_by(|left, right| (&left.id, &left.digest).cmp(&(&right.id, &right.digest)));
    snapshot
        .enablement
        .sort_by(|left, right| left.id.cmp(&right.id));

    if snapshot.service_grants.len() > MAX_SERVICE_GRANTS {
        return Err(StateError::InvalidRecord("service-grant-count"));
    }
    let mut previous: Option<(&str, &str, &str)> = None;
    for grant in &snapshot.service_grants {
        validate_extension_id(&grant.id).map_err(|_| StateError::InvalidRecord("service-grant"))?;
        validate_resource_id(&grant.service_id)?;
        if digest_hex(&grant.digest).is_none() || !grant.native_process_ack {
            return Err(StateError::InvalidRecord("service-grant"));
        }
        let identity = (
            grant.id.as_str(),
            grant.digest.as_str(),
            grant.service_id.as_str(),
        );
        if previous.is_some_and(|prior| prior >= identity) {
            return Err(StateError::InvalidRecord("service-grant-order"));
        }
        previous = Some(identity);
        validate_secret_bindings(&grant.secret_bindings)?;
    }
    Ok(())
}

fn validate_resource_id(value: &str) -> Result<(), StateError> {
    let mut bytes = value.bytes();
    let valid = bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        });
    if valid {
        Ok(())
    } else {
        Err(StateError::InvalidRecord("service-grant"))
    }
}

fn validate_secret_bindings(bindings: &[SecretBinding]) -> Result<(), StateError> {
    if bindings.len() > MAX_SECRET_BINDINGS {
        return Err(StateError::InvalidRecord("secret-binding-count"));
    }
    let mut previous: Option<(&str, &str)> = None;
    let mut targets = HashSet::new();
    let mut references = HashSet::new();
    for binding in bindings {
        let identity = (binding.target_env.as_str(), binding.reference.as_str());
        if previous.is_some_and(|prior| prior >= identity)
            || !targets.insert(binding.target_env.as_str())
            || !references.insert(binding.reference.as_str())
            || !valid_child_environment_name(&binding.target_env)
            || reserved_child_environment_name(&binding.target_env)
            || env_secret_source(&binding.reference).is_none()
        {
            return Err(StateError::InvalidRecord("secret-binding"));
        }
        previous = Some(identity);
    }
    Ok(())
}

pub(crate) fn valid_child_environment_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && matches!(bytes[0], b'A'..=b'Z' | b'_')
        && bytes[1..]
            .iter()
            .all(|byte| matches!(byte, b'A'..=b'Z' | b'0'..=b'9' | b'_'))
}

pub(crate) fn reserved_child_environment_name(value: &str) -> bool {
    matches!(
        value,
        "PATH" | "PWD" | "HOME" | "XDG_STATE_HOME" | "XDG_CACHE_HOME" | "TMPDIR"
    ) || value.starts_with("OCEAN_EXTENSION_")
}

pub(crate) fn env_secret_source(reference: &str) -> Option<&str> {
    let key = reference.strip_prefix("env:")?;
    valid_child_environment_name(key).then_some(key)
}

struct ValidatedArtifactMetadata {
    metadata: OceanExtensionMetadata,
    host_compatible: bool,
    package_authorized: bool,
}

fn validate_service_grants_against_artifacts(
    root: &File,
    snapshot: &StateSnapshot,
) -> Result<Vec<ValidatedServiceAuthority>, StateError> {
    let mut metadata_by_artifact = HashMap::new();
    let mut service_authority = Vec::with_capacity(snapshot.service_grants.len());
    let host_version =
        Version::parse(env!("CARGO_PKG_VERSION")).expect("daemon package version is valid SemVer");
    for grant in &snapshot.service_grants {
        let install = snapshot
            .installs
            .iter()
            .find(|install| install.id == grant.id && install.digest == grant.digest)
            .ok_or(StateError::InvalidRecord("service-grant-install"))?;
        let trust = snapshot
            .grants
            .iter()
            .find(|trust| trust.id == grant.id && trust.digest == grant.digest)
            .ok_or(StateError::InvalidRecord("service-grant-trust"))?;
        let key = (grant.id.clone(), grant.digest.clone());
        if !metadata_by_artifact.contains_key(&key) {
            let package = open_package(root, install)?;
            let package = snapshot_package(&package)?;
            if package.digest != install.digest {
                return Err(StateError::InvalidRecord("artifact-digest"));
            }
            let raw = RawOceanExtensionManifest::parse(&package.manifest)
                .map_err(|_| StateError::InvalidRecord("manifest"))?;
            let host_compatible = match raw.clone().validate_metadata(&host_version) {
                Ok(_) => true,
                Err(ExtensionManifestError::IncompatibleHost { .. }) => false,
                Err(_) => return Err(StateError::InvalidRecord("manifest")),
            };
            let metadata = raw
                .validate_metadata(&Version::new(u64::MAX, u64::MAX, u64::MAX))
                .map_err(|_| StateError::InvalidRecord("manifest"))?;
            if metadata.id != install.id
                || metadata.version.to_string() != install.version
                || !metadata_paths_exist(&metadata, &package.entries)
            {
                return Err(StateError::InvalidRecord("manifest-identity"));
            }
            let requested = requested_capabilities(&metadata);
            let package_authorized = grants_are_subset(&trust.capabilities, &requested)
                && metadata.services.iter().all(|service| {
                    service.capabilities.network.is_empty()
                        && service.capabilities.filesystem.is_empty()
                });
            metadata_by_artifact.insert(
                key.clone(),
                ValidatedArtifactMetadata {
                    metadata,
                    host_compatible,
                    package_authorized,
                },
            );
        }
        let artifact = metadata_by_artifact
            .get(&key)
            .ok_or(StateError::InvalidRecord("manifest"))?;
        let service = artifact
            .metadata
            .services
            .iter()
            .find(|service| service.id == grant.service_id)
            .ok_or(StateError::InvalidRecord("service-grant-service"))?;
        validate_binding_authority(grant, trust, service)?;
        if artifact.host_compatible
            && artifact.package_authorized
            && service_is_fully_authorized(service, trust, grant)
        {
            service_authority.push(ValidatedServiceAuthority {
                package_id: grant.id.clone(),
                package_digest: grant.digest.clone(),
                service_id: grant.service_id.clone(),
            });
        }
    }
    Ok(service_authority)
}

fn validate_binding_authority(
    grant: &ServiceGrant,
    trust: &ArtifactTrustGrant,
    service: &MetadataServiceResource,
) -> Result<(), StateError> {
    let requested_env: HashSet<&str> = service
        .capabilities
        .env
        .iter()
        .map(String::as_str)
        .collect();
    let requested_secrets: HashSet<String> = service
        .capabilities
        .secrets
        .iter()
        .map(ToString::to_string)
        .collect();
    let trusted_env: HashSet<&str> = trust.capabilities.env.iter().map(String::as_str).collect();
    let trusted_secrets: HashSet<&str> = trust
        .capabilities
        .secrets
        .iter()
        .map(String::as_str)
        .collect();
    for binding in &grant.secret_bindings {
        if !requested_env.contains(binding.target_env.as_str())
            || !requested_secrets.contains(&binding.reference)
            || !trusted_env.contains(binding.target_env.as_str())
            || !trusted_secrets.contains(binding.reference.as_str())
        {
            return Err(StateError::InvalidRecord("secret-binding-authority"));
        }
    }
    Ok(())
}

fn validate_source(source: &InstallSource) -> Result<(), StateError> {
    validate_bounded_string(&source.locator)?;
    if let Some(revision) = &source.revision {
        validate_bounded_string(revision)?;
    }
    match source.kind {
        InstallSourceKind::LocalPath => {
            let path = FsPath::new(&source.locator);
            let normalized = path.components().collect::<PathBuf>();
            if source.revision.is_some()
                || !path.is_absolute()
                || normalized.as_os_str() != path.as_os_str()
                || path.components().any(|component| {
                    !matches!(component, Component::RootDir | Component::Normal(_))
                })
            {
                return Err(StateError::InvalidRecord("source"));
            }
        }
        InstallSourceKind::Git => {
            let revision = source
                .revision
                .as_deref()
                .ok_or(StateError::InvalidRecord("source"))?;
            if !matches!(revision.len(), 40 | 64)
                || !revision
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                || !valid_git_locator(&source.locator)
            {
                return Err(StateError::InvalidRecord("source"));
            }
        }
    }
    Ok(())
}

fn valid_git_locator(locator: &str) -> bool {
    if locator.contains(['?', '#']) || locator.chars().any(char::is_whitespace) {
        return false;
    }
    if let Some(rest) = locator.strip_prefix("https://") {
        let Some((authority, path)) = rest.split_once('/') else {
            return false;
        };
        return !authority.is_empty() && !authority.contains('@') && !path.is_empty();
    }
    if let Some(rest) = locator.strip_prefix("ssh://git@") {
        let Some((authority, path)) = rest.split_once('/') else {
            return false;
        };
        return !authority.is_empty() && !authority.contains('@') && !path.is_empty();
    }
    if let Some(rest) = locator.strip_prefix("git@") {
        if rest.contains('@') {
            return false;
        }
        let Some((authority, path)) = rest.split_once(':') else {
            return false;
        };
        return !authority.is_empty() && !path.is_empty();
    }
    false
}

fn validate_capability_set(capabilities: &CapabilitySet) -> Result<(), StateError> {
    for values in [
        &capabilities.network,
        &capabilities.filesystem,
        &capabilities.env,
        &capabilities.secrets,
    ] {
        if values.len() > MAX_CAPABILITY_ITEMS {
            return Err(StateError::InvalidRecord("capability-grant"));
        }
        let mut unique = HashSet::new();
        for value in values {
            validate_bounded_string(value)?;
            if !unique.insert(value) {
                return Err(StateError::InvalidRecord("capability-grant"));
            }
        }
    }
    for secret in &capabilities.secrets {
        secret
            .parse::<SecretReference>()
            .map_err(|_| StateError::InvalidRecord("capability-grant"))?;
    }
    Ok(())
}

fn validate_bounded_string(value: &str) -> Result<(), StateError> {
    if value.is_empty() || value.len() > MAX_STRING_BYTES || value.chars().any(char::is_control) {
        return Err(StateError::InvalidRecord("string"));
    }
    Ok(())
}

fn digest_hex(digest: &str) -> Option<&str> {
    let hex = digest.strip_prefix("sha256:")?;
    (hex.len() == 64
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then_some(hex)
}

fn open_package(root: &File, install: &InstalledArtifact) -> Result<File, StateError> {
    let hex = digest_hex(&install.digest).ok_or(StateError::InvalidRecord("install"))?;
    let store = open_dir_at(root, OsStr::new("store"), "extension store")?;
    let extension = open_dir_at(
        &store,
        OsStr::new(&install.id),
        "extension artifact identity",
    )?;
    open_dir_at(&extension, OsStr::new(hex), "extension artifact digest")
}

#[derive(Clone, Copy)]
enum PackageEntryKind {
    File,
    Directory,
}

struct PackageFileRecord {
    // Directory records use a trailing slash in the digest namespace so they
    // cannot collide with a regular file name. `lookup_path` remains slashless
    // for descriptor-relative revalidation.
    path: String,
    lookup_path: String,
    kind: PackageEntryKind,
    executable: bool,
    length: u64,
    content_digest: [u8; 32],
    fingerprint: fs::Metadata,
}

struct PackageSnapshot {
    digest: String,
    manifest: String,
    entries: BTreeSet<String>,
}

struct PackageWalk {
    records: Vec<PackageFileRecord>,
    entries: BTreeSet<String>,
    manifest: Option<Vec<u8>>,
    total_bytes: u64,
    total_entries: usize,
}

#[cfg(test)]
pub(crate) fn test_snapshot_package_digest(path: &FsPath) -> Result<String, StateError> {
    let package = File::open(path).map_err(|_| StateError::Read("extension payload"))?;
    snapshot_package(&package).map(|snapshot| snapshot.digest)
}

fn snapshot_package(package: &File) -> Result<PackageSnapshot, StateError> {
    let root_before = package
        .metadata()
        .map_err(|_| StateError::Read("extension payload"))?;
    let mut walk = PackageWalk {
        records: Vec::new(),
        entries: BTreeSet::new(),
        manifest: None,
        total_bytes: 0,
        total_entries: 0,
    };
    walk_package_dir(package, "", 0, &mut walk)?;
    revalidate_package(package, &walk.records)?;
    let root_after = package
        .metadata()
        .map_err(|_| StateError::Read("extension payload"))?;
    if metadata_changed(&root_before, &root_after) {
        return Err(StateError::Read("extension payload"));
    }
    walk.records
        .sort_by(|left, right| left.path.cmp(&right.path));

    let mut tree = Sha256::new();
    tree.update(TREE_DIGEST_DOMAIN);
    for record in walk.records {
        let path = record.path.as_bytes();
        tree.update((path.len() as u64).to_be_bytes());
        tree.update(path);
        tree.update([u8::from(record.executable)]);
        tree.update(record.length.to_be_bytes());
        tree.update(record.content_digest);
    }
    let digest = format!("sha256:{}", lowercase_hex(&tree.finalize()));
    let manifest = walk
        .manifest
        .ok_or(StateError::MissingComponent("ocean-extension.toml"))?;
    let manifest =
        String::from_utf8(manifest).map_err(|_| StateError::Parse("ocean-extension.toml"))?;
    Ok(PackageSnapshot {
        digest,
        manifest,
        entries: walk.entries,
    })
}

fn walk_package_dir(
    directory: &File,
    prefix: &str,
    depth: usize,
    walk: &mut PackageWalk,
) -> Result<(), StateError> {
    if depth > MAX_PACKAGE_DEPTH {
        return Err(StateError::Oversized("extension payload"));
    }
    let remaining = MAX_PACKAGE_ENTRIES.saturating_sub(walk.total_entries);
    for name in directory_names(directory, remaining)? {
        walk.total_entries += 1;
        let relative = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let mut entry = open_file_at(directory, OsStr::new(&name), "extension payload")?;
        let before = entry
            .metadata()
            .map_err(|_| StateError::Read("extension payload"))?;
        walk.entries.insert(relative.clone());
        if before.is_dir() {
            walk_package_dir(&entry, &relative, depth + 1, walk)?;
            let after = entry
                .metadata()
                .map_err(|_| StateError::Read("extension payload"))?;
            if metadata_changed(&before, &after) {
                return Err(StateError::Read("extension payload"));
            }
            walk.records.push(PackageFileRecord {
                path: format!("{relative}/"),
                lookup_path: relative,
                kind: PackageEntryKind::Directory,
                executable: metadata_executable(&before),
                length: 0,
                content_digest: directory_content_digest(),
                fingerprint: before,
            });
            continue;
        }
        if !before.is_file() {
            return Err(StateError::InvalidComponent("extension payload"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if before.nlink() != 1 {
                return Err(StateError::InvalidComponent("extension payload"));
            }
        }
        let length = before.len();
        walk.total_bytes = walk
            .total_bytes
            .checked_add(length)
            .ok_or(StateError::Oversized("extension payload"))?;
        if walk.total_bytes > MAX_PACKAGE_BYTES {
            return Err(StateError::Oversized("extension payload"));
        }
        let executable = metadata_executable(&before);

        let capture_manifest = relative == "ocean-extension.toml";
        if capture_manifest && length > MANIFEST_FILE_LIMIT {
            return Err(StateError::Oversized("ocean-extension.toml"));
        }
        let mut content = capture_manifest.then(|| Vec::with_capacity(length as usize));
        let mut file_digest = Sha256::new();
        file_digest.update(FILE_DIGEST_DOMAIN);
        let mut observed = 0u64;
        // Heap buffer: this frame recurses to MAX_PACKAGE_DEPTH, and a 64 KiB
        // stack array per level overflows a 2 MiB blocking-thread stack.
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let count = entry
                .read(&mut buffer)
                .map_err(|_| StateError::Read("extension payload"))?;
            if count == 0 {
                break;
            }
            observed += count as u64;
            if observed > length {
                return Err(StateError::Read("extension payload"));
            }
            file_digest.update(&buffer[..count]);
            if let Some(content) = &mut content {
                content.extend_from_slice(&buffer[..count]);
            }
        }
        if observed != length {
            return Err(StateError::Read("extension payload"));
        }
        let after = entry
            .metadata()
            .map_err(|_| StateError::Read("extension payload"))?;
        if metadata_changed(&before, &after) {
            return Err(StateError::Read("extension payload"));
        }
        if capture_manifest && walk.manifest.replace(content.unwrap_or_default()).is_some() {
            return Err(StateError::InvalidRecord("manifest"));
        }
        walk.records.push(PackageFileRecord {
            path: relative.clone(),
            lookup_path: relative,
            kind: PackageEntryKind::File,
            executable,
            length,
            content_digest: file_digest.finalize().into(),
            fingerprint: before,
        });
    }
    Ok(())
}

fn revalidate_package(package: &File, records: &[PackageFileRecord]) -> Result<(), StateError> {
    for record in records {
        let mut entry = open_relative_entry(package, &record.lookup_path)?;
        let before = entry
            .metadata()
            .map_err(|_| StateError::Read("extension payload"))?;
        let kind_matches = match record.kind {
            PackageEntryKind::File => before.is_file(),
            PackageEntryKind::Directory => before.is_dir(),
        };
        if !kind_matches || metadata_changed(&record.fingerprint, &before) {
            return Err(StateError::Read("extension payload"));
        }
        if matches!(record.kind, PackageEntryKind::File) {
            let mut digest = Sha256::new();
            digest.update(FILE_DIGEST_DOMAIN);
            let mut observed = 0u64;
            let mut buffer = [0u8; 64 * 1024];
            loop {
                let count = entry
                    .read(&mut buffer)
                    .map_err(|_| StateError::Read("extension payload"))?;
                if count == 0 {
                    break;
                }
                observed += count as u64;
                if observed > record.length {
                    return Err(StateError::Read("extension payload"));
                }
                digest.update(&buffer[..count]);
            }
            if observed != record.length
                || <[u8; 32]>::from(digest.finalize()) != record.content_digest
            {
                return Err(StateError::Read("extension payload"));
            }
            let after = entry
                .metadata()
                .map_err(|_| StateError::Read("extension payload"))?;
            if metadata_changed(&before, &after) {
                return Err(StateError::Read("extension payload"));
            }
        }
    }
    Ok(())
}

fn open_relative_entry(package: &File, relative: &str) -> Result<File, StateError> {
    let mut components = relative.split('/').peekable();
    let mut directory = package
        .try_clone()
        .map_err(|_| StateError::Read("extension payload"))?;
    while let Some(component) = components.next() {
        if component.is_empty() {
            return Err(StateError::InvalidComponent("extension payload"));
        }
        if components.peek().is_some() {
            directory = open_dir_at(&directory, OsStr::new(component), "extension payload")?;
        } else {
            return open_file_at(&directory, OsStr::new(component), "extension payload");
        }
    }
    Err(StateError::InvalidComponent("extension payload"))
}

fn directory_content_digest() -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(FILE_DIGEST_DOMAIN);
    digest.update(b"directory");
    digest.finalize().into()
}

#[cfg(unix)]
fn metadata_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn metadata_executable(_metadata: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn metadata_changed(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    before.dev() != after.dev()
        || before.ino() != after.ino()
        || before.nlink() != after.nlink()
        || before.len() != after.len()
        || before.mode() != after.mode()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
}

#[cfg(not(unix))]
fn metadata_changed(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    before.len() != after.len() || before.permissions().readonly() != after.permissions().readonly()
}

fn lowercase_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        write!(&mut hex, "{byte:02x}").expect("write to String");
    }
    hex
}

fn normalized_resource_path(raw: &str) -> Option<String> {
    let mut components = Vec::new();
    for component in FsPath::new(raw).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(value) => components.push(value.to_str()?.to_string()),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(components.join("/"))
}

fn inventory_contains(entries: &BTreeSet<String>, raw: &str) -> bool {
    normalized_resource_path(raw).is_some_and(|path| path.is_empty() || entries.contains(&path))
}

fn metadata_paths_exist(metadata: &OceanExtensionMetadata, entries: &BTreeSet<String>) -> bool {
    metadata
        .plugins
        .iter()
        .chain(&metadata.agents)
        .chain(&metadata.skills)
        .all(|resource| inventory_contains(entries, &resource.path))
        && metadata
            .services
            .iter()
            .all(|resource| inventory_contains(entries, &resource.entry))
        && metadata
            .profiles
            .iter()
            .all(|resource| inventory_contains(entries, &resource.path))
        && metadata
            .external
            .iter()
            .all(|resource| inventory_contains(entries, &resource.manifest))
}

fn requested_capabilities(metadata: &OceanExtensionMetadata) -> CapabilitySet {
    let mut network = BTreeSet::new();
    let mut filesystem = BTreeSet::new();
    let mut env = BTreeSet::new();
    let mut secrets = BTreeSet::new();
    for service in &metadata.services {
        network.extend(service.capabilities.network.iter().cloned());
        filesystem.extend(service.capabilities.filesystem.iter().cloned());
        env.extend(service.capabilities.env.iter().cloned());
        secrets.extend(service.capabilities.secrets.iter().map(ToString::to_string));
    }
    CapabilitySet {
        network: network.into_iter().collect(),
        filesystem: filesystem.into_iter().collect(),
        env: env.into_iter().collect(),
        secrets: secrets.into_iter().collect(),
    }
}

fn project_resources(metadata: &OceanExtensionMetadata) -> ExtensionResources {
    ExtensionResources {
        plugins: metadata
            .plugins
            .iter()
            .map(|resource| IdPathResource {
                id: resource.id.clone(),
                path: resource.path.clone(),
            })
            .collect(),
        services: metadata
            .services
            .iter()
            .map(|service| ServiceResourceProjection {
                id: service.id.clone(),
                entry: service.entry.clone(),
                args_count: service.args.len(),
                events: service.events.clone(),
                restart: service.restart.map(|policy| match policy {
                    RestartPolicy::OnFailure => "on-failure".to_string(),
                }),
                health: service
                    .health
                    .as_ref()
                    .map(|health| ServiceHealthProjection {
                        kind: match health.kind {
                            ServiceHealthKind::Process => "process".to_string(),
                        },
                        startup_timeout_ms: health.startup_timeout_ms,
                    }),
                capabilities: CapabilitySet {
                    network: service.capabilities.network.clone(),
                    filesystem: service.capabilities.filesystem.clone(),
                    env: service.capabilities.env.clone(),
                    secrets: service
                        .capabilities
                        .secrets
                        .iter()
                        .map(ToString::to_string)
                        .collect(),
                },
            })
            .collect(),
        agents: metadata
            .agents
            .iter()
            .map(|resource| IdPathResource {
                id: resource.id.clone(),
                path: resource.path.clone(),
            })
            .collect(),
        skills: metadata
            .skills
            .iter()
            .map(|resource| IdPathResource {
                id: resource.id.clone(),
                path: resource.path.clone(),
            })
            .collect(),
        profiles: metadata
            .profiles
            .iter()
            .map(|resource| ProfileResourceProjection {
                surface: resource.surface.clone(),
                path: resource.path.clone(),
            })
            .collect(),
        external: metadata
            .external
            .iter()
            .map(|resource| ExternalResourceProjection {
                kind: match resource.kind {
                    ExternalKind::Herdr => "herdr".to_string(),
                },
                manifest: resource.manifest.clone(),
            })
            .collect(),
    }
}

fn grants_are_subset(granted: &CapabilitySet, requested: &CapabilitySet) -> bool {
    fn subset(granted: &[String], requested: &[String]) -> bool {
        let requested: HashSet<&str> = requested.iter().map(String::as_str).collect();
        granted.iter().all(|item| requested.contains(item.as_str()))
    }
    subset(&granted.network, &requested.network)
        && subset(&granted.filesystem, &requested.filesystem)
        && subset(&granted.env, &requested.env)
        && subset(&granted.secrets, &requested.secrets)
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "linux"))))]
fn derive_unsupported_service_activations(
    state: &LockedState,
    registered_projects: &HashSet<Uuid>,
) -> Vec<UnsupportedServiceActivation> {
    state
        .service_authority
        .iter()
        .filter_map(|authority| {
            let install = state.snapshot.installs.iter().find(|install| {
                install.id == authority.package_id && install.digest == authority.package_digest
            })?;
            let enablement = state
                .snapshot
                .enablement
                .iter()
                .find(|entry| entry.id == authority.package_id)?;
            if !enablement.global
                && !enablement.projects.iter().any(|project| {
                    project.enabled && registered_projects.contains(&project.project_id)
                })
            {
                return None;
            }
            Some(UnsupportedServiceActivation {
                package_id: install.id.clone(),
                package_version: install.version.clone(),
                package_digest: install.digest.clone(),
                service_id: authority.service_id.clone(),
                activation_revision: state.snapshot.revision,
            })
        })
        .collect()
}

#[cfg(any(test, not(any(target_os = "macos", target_os = "linux"))))]
pub(crate) fn read_unsupported_service_activations(
    config_dir: &FsPath,
    registered_projects: &HashSet<Uuid>,
) -> Result<Vec<UnsupportedServiceActivation>, StateError> {
    let state = read_locked_state(config_dir)?;
    Ok(derive_unsupported_service_activations(
        &state,
        registered_projects,
    ))
}

#[cfg(test)]
pub(crate) fn read_service_activations(
    config_dir: &FsPath,
    registered_projects: &HashSet<Uuid>,
) -> Result<Vec<ServiceActivation>, StateError> {
    read_service_activation_generation(config_dir, registered_projects)
        .map(|(_, activations)| activations)
}

/// Read one coherent generation and derive only exact-grant, currently effective
/// native service activations. No package code or secret value is touched.
/// The generation's revision comes with them, also when none is effective.
pub(crate) fn read_service_activation_generation(
    config_dir: &FsPath,
    registered_projects: &HashSet<Uuid>,
) -> Result<(u64, Vec<ServiceActivation>), StateError> {
    let state = read_locked_state(config_dir)?;
    let revision = state.snapshot.revision;

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = registered_projects;
        return Ok((revision, Vec::new()));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let Some(root) = state.root.as_ref() else {
            return Ok((revision, Vec::new()));
        };
        let canonical_config =
            fs::canonicalize(config_dir).map_err(|_| StateError::Read("config directory"))?;
        let host_version = Version::parse(env!("CARGO_PKG_VERSION"))
            .expect("daemon package version is valid SemVer");
        let mut activations = Vec::new();

        for install in &state.snapshot.installs {
            let Some(enablement) = state
                .snapshot
                .enablement
                .iter()
                .find(|entry| entry.id == install.id)
            else {
                continue;
            };
            let effective_projects: HashSet<Uuid> = registered_projects
                .iter()
                .copied()
                .filter(|project_id| {
                    enablement
                        .projects
                        .iter()
                        .find(|project| project.project_id == *project_id)
                        .map_or(enablement.global, |project| project.enabled)
                })
                .collect();
            if !enablement.global && effective_projects.is_empty() {
                continue;
            }
            let Some(trust) = state
                .snapshot
                .grants
                .iter()
                .find(|grant| grant.id == install.id && grant.digest == install.digest)
            else {
                continue;
            };
            let package_directory = open_package(root, install)?;
            let package = snapshot_package(&package_directory)?;
            if package.digest != install.digest {
                return Err(StateError::InvalidRecord("artifact-digest"));
            }
            let raw = RawOceanExtensionManifest::parse(&package.manifest)
                .map_err(|_| StateError::InvalidRecord("manifest"))?;
            let metadata = match raw.validate_metadata(&host_version) {
                Ok(metadata) => metadata,
                Err(ExtensionManifestError::IncompatibleHost { .. }) => continue,
                Err(_) => return Err(StateError::InvalidRecord("manifest")),
            };
            if metadata.id != install.id
                || metadata.version.to_string() != install.version
                || !metadata_paths_exist(&metadata, &package.entries)
            {
                return Err(StateError::InvalidRecord("manifest-identity"));
            }
            let requested = requested_capabilities(&metadata);
            if !grants_are_subset(&trust.capabilities, &requested)
                || metadata.services.iter().any(|service| {
                    !service.capabilities.network.is_empty()
                        || !service.capabilities.filesystem.is_empty()
                })
            {
                // Declaration policy is package-wide and is not represented as
                // containment. One broad service blocks every native service in
                // the package from A2a activation.
                continue;
            }

            let hex = digest_hex(&install.digest).ok_or(StateError::InvalidRecord("install"))?;
            let package_path = canonical_config
                .join("extensions/store")
                .join(&install.id)
                .join(hex);
            verify_open_directory_path(&package_directory, &package_path)?;

            for service in &metadata.services {
                let Some(authority) = state.service_authority.iter().find(|authority| {
                    authority.package_id == install.id
                        && authority.package_digest == install.digest
                        && authority.service_id == service.id
                }) else {
                    continue;
                };
                let Some(service_grant) = state.snapshot.service_grants.iter().find(|grant| {
                    grant.id == authority.package_id
                        && grant.digest == authority.package_digest
                        && grant.service_id == authority.service_id
                }) else {
                    return Err(StateError::InvalidRecord("service-grant-authority"));
                };
                let executable = open_relative_entry(&package_directory, &service.entry)?;
                validate_service_executable(&executable)?;
                let executable_path = package_path.join(
                    normalized_resource_path(&service.entry)
                        .ok_or(StateError::InvalidRecord("service-entry"))?,
                );
                verify_open_file_path(&executable, &executable_path)?;
                let events = service
                    .events
                    .iter()
                    .map(|event| lifecycle_event_kind(event))
                    .collect::<Result<Vec<_>, _>>()?;
                let bound_targets: HashSet<&str> = service_grant
                    .secret_bindings
                    .iter()
                    .map(|binding| binding.target_env.as_str())
                    .collect();
                let environment = service
                    .capabilities
                    .env
                    .iter()
                    .filter(|name| !bound_targets.contains(name.as_str()))
                    .cloned()
                    .collect();
                let package_directory = package_directory
                    .try_clone()
                    .map_err(|_| StateError::Read("extension payload"))?;
                let startup_timeout = Duration::from_millis(
                    service
                        .health
                        .as_ref()
                        .and_then(|health| health.startup_timeout_ms)
                        .unwrap_or(5_000),
                );
                activations.push(ServiceActivation {
                    package_id: install.id.clone(),
                    package_version: install.version.clone(),
                    package_digest: install.digest.clone(),
                    service_id: service.id.clone(),
                    activation_revision: revision,
                    config_dir: canonical_config.clone(),
                    package_path: package_path.clone(),
                    package_directory,
                    executable,
                    args: service.args.clone(),
                    events,
                    environment,
                    secret_bindings: service_grant.secret_bindings.clone(),
                    startup_timeout,
                    restart_on_failure: matches!(service.restart, Some(RestartPolicy::OnFailure)),
                    effective_global: enablement.global,
                    effective_projects: effective_projects.clone(),
                });
            }
        }
        Ok((revision, activations))
    }
}

fn service_is_fully_authorized(
    service: &MetadataServiceResource,
    trust: &ArtifactTrustGrant,
    grant: &ServiceGrant,
) -> bool {
    if !grant.native_process_ack
        || !service.capabilities.network.is_empty()
        || !service.capabilities.filesystem.is_empty()
        || service.capabilities.env.iter().any(|name| {
            !valid_child_environment_name(name) || reserved_child_environment_name(name)
        })
    {
        return false;
    }
    let requested_env: HashSet<&str> = service
        .capabilities
        .env
        .iter()
        .map(String::as_str)
        .collect();
    if requested_env.len() != service.capabilities.env.len() {
        return false;
    }
    let trusted_env: HashSet<&str> = trust.capabilities.env.iter().map(String::as_str).collect();
    let trusted_secrets: HashSet<&str> = trust
        .capabilities
        .secrets
        .iter()
        .map(String::as_str)
        .collect();
    if service
        .capabilities
        .env
        .iter()
        .any(|name| !trusted_env.contains(name.as_str()))
    {
        return false;
    }
    let requested_secrets: HashSet<String> = service
        .capabilities
        .secrets
        .iter()
        .map(ToString::to_string)
        .collect();
    let bound_secrets: HashSet<&str> = grant
        .secret_bindings
        .iter()
        .map(|binding| binding.reference.as_str())
        .collect();
    requested_secrets.len() == service.capabilities.secrets.len()
        && requested_secrets.len() == bound_secrets.len()
        && requested_secrets
            .iter()
            .all(|reference| trusted_secrets.contains(reference.as_str()))
        && requested_secrets
            .iter()
            .all(|reference| bound_secrets.contains(reference.as_str()))
}

#[cfg(unix)]
fn verify_open_directory_path(directory: &File, path: &FsPath) -> Result<(), StateError> {
    use std::os::unix::fs::MetadataExt;

    let opened = directory
        .metadata()
        .map_err(|_| StateError::Read("extension payload"))?;
    let named = fs::metadata(path).map_err(|_| StateError::Read("extension payload"))?;
    if !named.is_dir() || opened.dev() != named.dev() || opened.ino() != named.ino() {
        return Err(StateError::InvalidComponent("extension payload"));
    }
    Ok(())
}

#[cfg(unix)]
fn verify_open_file_path(file: &File, path: &FsPath) -> Result<(), StateError> {
    use std::os::unix::fs::MetadataExt;

    let opened = file
        .metadata()
        .map_err(|_| StateError::Read("service executable"))?;
    let named = fs::metadata(path).map_err(|_| StateError::Read("service executable"))?;
    if !named.is_file() || opened.dev() != named.dev() || opened.ino() != named.ino() {
        return Err(StateError::InvalidComponent("service executable"));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_service_executable(executable: &File) -> Result<(), StateError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let metadata = executable
        .metadata()
        .map_err(|_| StateError::Read("service executable"))?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.permissions().mode() & 0o111 == 0 {
        return Err(StateError::InvalidComponent("service executable"));
    }
    Ok(())
}

fn lifecycle_event_kind(value: &str) -> Result<LifecycleEventKind, StateError> {
    match value {
        "daemon_started" => Ok(LifecycleEventKind::DaemonStarted),
        "session_started" => Ok(LifecycleEventKind::SessionStarted),
        "turn_started" => Ok(LifecycleEventKind::TurnStarted),
        "permission_requested" => Ok(LifecycleEventKind::PermissionRequested),
        "permission_resolved" => Ok(LifecycleEventKind::PermissionResolved),
        "tool_started" => Ok(LifecycleEventKind::ToolStarted),
        "tool_finished" => Ok(LifecycleEventKind::ToolFinished),
        "turn_finished" => Ok(LifecycleEventKind::TurnFinished),
        "session_stopped" => Ok(LifecycleEventKind::SessionStopped),
        "daemon_stopping" => Ok(LifecycleEventKind::DaemonStopping),
        _ => Err(StateError::InvalidRecord("service-event")),
    }
}

fn inspect_extension(
    state: &LockedState,
    id: &str,
    project_id: Option<Uuid>,
    registered_projects: &HashMap<Uuid, String>,
    host_version: &Version,
) -> Option<ExtensionInspection> {
    let install = state
        .snapshot
        .installs
        .iter()
        .find(|install| install.id == id);
    let enabled_entry = state
        .snapshot
        .enablement
        .iter()
        .find(|entry| entry.id == id);
    let has_any_state = install.is_some()
        || enabled_entry.is_some()
        || state.snapshot.grants.iter().any(|grant| grant.id == id);
    if !has_any_state {
        return None;
    }

    let mut diagnostics = Vec::new();
    let mut artifact_verified = false;
    let mut manifest_valid = false;
    let mut compatible = false;
    let mut name = None;
    let mut min_ocean_version = None;
    let mut requested = CapabilitySet::default();
    let mut resources = ExtensionResources::default();

    if let (Some(root), Some(install)) = (&state.root, install) {
        let artifact_result = open_package(root, install)
            .and_then(|package| snapshot_package(&package))
            .and_then(|package| {
                if package.digest != install.digest {
                    return Err(StateError::InvalidRecord("artifact-digest"));
                }
                artifact_verified = true;
                let raw = RawOceanExtensionManifest::parse(&package.manifest)
                    .map_err(|_| StateError::Parse("ocean-extension.toml"))?;
                let (metadata, host_compatible) = match raw.clone().validate_metadata(host_version)
                {
                    Ok(metadata) => (metadata, true),
                    Err(ExtensionManifestError::IncompatibleHost { .. }) => {
                        let metadata = raw
                            .validate_metadata(&Version::new(u64::MAX, u64::MAX, u64::MAX))
                            .map_err(|_| StateError::InvalidRecord("manifest"))?;
                        (metadata, false)
                    }
                    Err(_) => return Err(StateError::InvalidRecord("manifest")),
                };
                if metadata.id != install.id || metadata.version.to_string() != install.version {
                    return Err(StateError::InvalidRecord("manifest-identity"));
                }
                if !metadata_paths_exist(&metadata, &package.entries) {
                    return Err(StateError::InvalidRecord("manifest-inventory"));
                }
                name = Some(metadata.name.clone());
                min_ocean_version = Some(metadata.min_ocean_version.to_string());
                requested = requested_capabilities(&metadata);
                resources = project_resources(&metadata);
                compatible = host_compatible;
                manifest_valid = true;
                if !host_compatible {
                    diagnostics.push(ExtensionDiagnostic::error(
                        "host_incompatible",
                        "extension requires a newer Ocean version",
                    ));
                }
                Ok(())
            });
        if let Err(error) = artifact_result {
            let (code, message) = match error {
                StateError::InvalidRecord("artifact-digest") => (
                    "artifact_digest_mismatch",
                    "stored package bytes do not match the installed artifact digest",
                ),
                StateError::InvalidRecord("manifest-identity") => (
                    "manifest_identity_mismatch",
                    "stored package manifest identity does not match the install record",
                ),
                StateError::InvalidRecord("manifest-inventory") => (
                    "manifest_resource_missing",
                    "stored package manifest declares a resource absent from the anchored artifact",
                ),
                StateError::Parse("ocean-extension.toml")
                | StateError::InvalidRecord("manifest") => (
                    "manifest_invalid",
                    "stored package manifest is structurally invalid",
                ),
                _ => (
                    "artifact_unavailable",
                    "stored package payload is missing, unsafe, unreadable, or over inspection limits",
                ),
            };
            diagnostics.push(ExtensionDiagnostic::error(code, message));
        }
    } else {
        diagnostics.push(ExtensionDiagnostic::error(
            "not_installed",
            "extension has trust or enablement state but no installed artifact",
        ));
    }

    let matching_grant = install.and_then(|install| {
        state
            .snapshot
            .grants
            .iter()
            .find(|grant| grant.id == id && grant.digest == install.digest)
    });
    let granted = matching_grant
        .map(|grant| grant.capabilities.clone())
        .unwrap_or_default();
    let grants_valid = matching_grant.is_some() && grants_are_subset(&granted, &requested);
    if matching_grant.is_some() && !grants_valid {
        diagnostics.push(ExtensionDiagnostic::error(
            "grant_widens_manifest",
            "operator capability grants exceed the package manifest request",
        ));
    } else if install.is_some() && matching_grant.is_none() {
        diagnostics.push(ExtensionDiagnostic::info(
            "artifact_untrusted",
            "installed artifact has no operator trust grant for its exact digest",
        ));
    }
    if let Some(install) = install {
        if state
            .snapshot
            .grants
            .iter()
            .any(|grant| grant.id == id && grant.digest != install.digest)
        {
            diagnostics.push(ExtensionDiagnostic::warning(
                "stale_trust_grant",
                "a trust grant exists for a different artifact digest",
            ));
        }
    }

    let global_enabled = enabled_entry.is_some_and(|entry| entry.global);
    let project_override = project_id.and_then(|wanted| {
        enabled_entry.and_then(|entry| {
            entry
                .projects
                .iter()
                .find(|override_| override_.project_id == wanted)
                .map(|override_| override_.enabled)
        })
    });
    let overrides = enabled_entry.map_or(&[][..], |entry| &entry.projects);
    let projects: Vec<_> = overrides
        .iter()
        .filter_map(|override_| {
            Some(ProjectScopeProjection {
                id: override_.project_id,
                name: registered_projects.get(&override_.project_id)?.clone(),
                enabled: override_.enabled,
            })
        })
        .collect();
    if projects.len() < overrides.len() {
        diagnostics.push(ExtensionDiagnostic::warning(
            "stale_project_override",
            "enablement contains an override for an unregistered project and it was ignored",
        ));
    }
    let enabled = project_override.unwrap_or(global_enabled);
    let trusted = artifact_verified && manifest_valid && compatible && grants_valid;
    let effective = install.is_some() && trusted && enabled;

    Some(ExtensionInspection {
        id: id.to_string(),
        state_revision: state.snapshot.revision,
        project_id,
        installed: install.is_some(),
        name,
        version: install.map(|install| install.version.clone()),
        min_ocean_version,
        digest: install.map(|install| install.digest.clone()),
        source: install.map(|install| install.source.clone()),
        artifact_verified,
        manifest_valid,
        compatible,
        trusted,
        global_enabled,
        project_override,
        projects,
        enabled,
        effective,
        requested_capabilities: requested,
        granted_capabilities: granted,
        resources,
        health: StaticHealthProjection {
            probe_run: false,
            last_observed: None,
        },
        diagnostics,
    })
}

#[cfg(any(test, not(feature = "registry-portability-check")))]
#[derive(Debug)]
enum LoadError {
    BadExtensionId,
    BadProjectId,
    ProjectNotFound,
    ProjectRegistry,
    Capacity,
    State(StateError),
    Join,
}

/// Validate the optional `project_id` against the registered projects.
#[cfg(any(test, not(feature = "registry-portability-check")))]
fn resolve_project_query(
    state: &AppState,
    query: &ExtensionStateQuery,
) -> Result<(Option<Uuid>, HashMap<Uuid, String>), LoadError> {
    let project_id = query
        .project_id
        .as_deref()
        .map(Uuid::parse_str)
        .transpose()
        .map_err(|_| LoadError::BadProjectId)?;
    let projects = state
        .runtime
        .list_projects()
        .map_err(|_| LoadError::ProjectRegistry)?;
    let registered: HashMap<Uuid, String> = projects
        .into_iter()
        .map(|project| (project.id, project.name))
        .collect();
    if project_id.is_some_and(|id| !registered.contains_key(&id)) {
        return Err(LoadError::ProjectNotFound);
    }
    Ok((project_id, registered))
}

/// The supervisor's cached statuses. Memory only: this starts, probes and
/// opens nothing.
#[cfg(any(test, not(feature = "registry-portability-check")))]
fn cached_statuses(state: &AppState) -> Vec<RuntimeStatus> {
    state
        .extension_supervisor
        .as_ref()
        .map(|supervisor| supervisor.status_cache().snapshot())
        .unwrap_or_default()
}

#[cfg(any(test, not(feature = "registry-portability-check")))]
fn package_statuses<'a>(statuses: &'a [RuntimeStatus], id: &str) -> Vec<&'a RuntimeStatus> {
    statuses
        .iter()
        .filter(|status| status.package_id() == id)
        .collect()
}

#[cfg(any(test, not(feature = "registry-portability-check")))]
async fn load_inspection(
    state: &AppState,
    id: String,
    query: ExtensionStateQuery,
) -> Result<Option<ExtensionInspection>, LoadError> {
    validate_extension_id(&id).map_err(|_| LoadError::BadExtensionId)?;
    let (project_id, registered) = resolve_project_query(state, &query)?;
    let permit = inspection_limiter()
        .try_acquire_owned()
        .map_err(|_| LoadError::Capacity)?;
    let config_dir = state.runtime.config_dir().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let locked = read_locked_state(&config_dir).map_err(LoadError::State)?;
        let host_version = Version::parse(env!("CARGO_PKG_VERSION"))
            .expect("daemon package version is valid SemVer");
        Ok(inspect_extension(
            &locked,
            &id,
            project_id,
            &registered,
            &host_version,
        ))
    })
    .await
    .map_err(|_| LoadError::Join)?
}

/// Every extension id with any registry state, all read from one coherent
/// generation, with that generation's revision.
#[cfg(any(test, not(feature = "registry-portability-check")))]
async fn load_listing(
    state: &AppState,
    query: ExtensionStateQuery,
) -> Result<(u64, Vec<ExtensionInspection>), LoadError> {
    let (project_id, registered) = resolve_project_query(state, &query)?;
    let permit = inspection_limiter()
        .try_acquire_owned()
        .map_err(|_| LoadError::Capacity)?;
    let config_dir = state.runtime.config_dir().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let locked = read_locked_state(&config_dir).map_err(LoadError::State)?;
        let host_version = Version::parse(env!("CARGO_PKG_VERSION"))
            .expect("daemon package version is valid SemVer");
        let snapshot = &locked.snapshot;
        let ids: BTreeSet<&str> = snapshot
            .installs
            .iter()
            .map(|install| install.id.as_str())
            .chain(snapshot.grants.iter().map(|grant| grant.id.as_str()))
            .chain(snapshot.enablement.iter().map(|entry| entry.id.as_str()))
            .collect();
        let inspections = ids
            .into_iter()
            .filter_map(|id| inspect_extension(&locked, id, project_id, &registered, &host_version))
            .collect();
        Ok((snapshot.revision, inspections))
    })
    .await
    .map_err(|_| LoadError::Join)?
}

#[cfg(any(test, not(feature = "registry-portability-check")))]
fn load_error_response(error: LoadError, doctor: bool) -> (StatusCode, Json<Value>) {
    match error {
        LoadError::BadExtensionId => (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "invalid_extension_id"})),
        ),
        LoadError::BadProjectId => (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "invalid_project_id"})),
        ),
        LoadError::ProjectNotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({"ok": false, "error": "project_not_found"})),
        ),
        LoadError::ProjectRegistry => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error": "project_registry_unavailable"})),
        ),
        LoadError::Capacity => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"ok": false, "error": "extension_inspection_capacity"})),
        ),
        LoadError::State(error) if doctor => (
            StatusCode::OK,
            Json(json!({
                "ok": false,
                "extension": Value::Null,
                "checks": {
                    "coherent_state": false,
                    "artifact_digest": false,
                    "manifest": false,
                    "trust_binding": false,
                    "enablement": false,
                    "package_code_executed": false
                },
                "diagnostics": [{
                    "severity": "error",
                    "code": error.code(),
                    "message": "daemon-owned extension state is unavailable or incoherent"
                }]
            })),
        ),
        LoadError::State(_) | LoadError::Join => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error": "extension_state_unavailable"})),
        ),
    }
}

/// List every extension with registry state. Executes and probes nothing.
/// Unlike inspect and doctor, a registry held by a writer is a retryable 503.
#[cfg(any(test, not(feature = "registry-portability-check")))]
pub(super) async fn list(
    State(state): State<AppState>,
    Query(query): Query<ExtensionStateQuery>,
) -> (StatusCode, Json<Value>) {
    match load_listing(&state, query).await {
        Ok((state_revision, inspections)) => {
            let statuses = cached_statuses(&state);
            let extensions: Vec<Value> = inspections
                .into_iter()
                .map(|inspection| {
                    let runtime = package_statuses(&statuses, &inspection.id);
                    json!({"extension": inspection, "runtime": runtime})
                })
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "state_revision": state_revision,
                    "extensions": extensions
                })),
            )
        }
        Err(LoadError::State(error @ StateError::LockBusy)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok": false, "error": error.code(), "retryable": true})),
        ),
        Err(error) => load_error_response(error, false),
    }
}

/// Read one extension's cached runtime status. It reads no package, starts
/// nothing and probes nothing; an id with no cached service is an empty list.
#[cfg(any(test, not(feature = "registry-portability-check")))]
pub(super) async fn status(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    if validate_extension_id(&id).is_err() {
        return load_error_response(LoadError::BadExtensionId, false);
    }
    let statuses = cached_statuses(&state);
    let services = package_statuses(&statuses, &id);
    (
        StatusCode::OK,
        Json(json!({"ok": true, "id": id, "probe_run": false, "services": services})),
    )
}

/// Read one extension's separately persisted install/trust/enablement state.
#[cfg(any(test, not(feature = "registry-portability-check")))]
pub(super) async fn inspect(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<ExtensionStateQuery>,
) -> (StatusCode, Json<Value>) {
    match load_inspection(&state, id, query).await {
        Ok(Some(inspection)) => {
            let statuses = cached_statuses(&state);
            let runtime = package_statuses(&statuses, &inspection.id);
            (
                StatusCode::OK,
                Json(json!({"ok": true, "extension": inspection, "runtime": runtime})),
            )
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({"ok": false, "error": "extension_not_found"})),
        ),
        Err(error) => load_error_response(error, false),
    }
}

/// Run static package/state diagnostics. No plugin, service, hook, Git, shell,
/// provider, health probe, or package executable is invoked.
#[cfg(any(test, not(feature = "registry-portability-check")))]
pub(super) async fn doctor(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<ExtensionStateQuery>,
) -> (StatusCode, Json<Value>) {
    match load_inspection(&state, id, query).await {
        Ok(Some(inspection)) => {
            let statuses = cached_statuses(&state);
            let runtime = package_statuses(&statuses, &inspection.id);
            let healthy = !inspection
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error);
            let checks = DoctorChecks {
                coherent_state: true,
                artifact_digest: inspection.artifact_verified,
                manifest: inspection.manifest_valid,
                trust_binding: inspection.trusted,
                enablement: inspection.enabled,
                package_code_executed: false,
            };
            let diagnostics = inspection.diagnostics.clone();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": healthy,
                    "extension": inspection,
                    "checks": checks,
                    "diagnostics": diagnostics,
                    "runtime": runtime
                })),
            )
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({"ok": false, "error": "extension_not_found"})),
        ),
        Err(error) => load_error_response(error, true),
    }
}

/// Finish or undo a registry change that a dead process left halfway, before
/// anything reads the registry. Fail-soft for the daemon: a failure is logged
/// by its fixed code and a mixed generation stays unreadable, so no extension
/// starts from it.
#[cfg(any(test, not(feature = "registry-portability-check")))]
pub(crate) async fn recover_at_startup(config_dir: PathBuf) {
    #[cfg(unix)]
    {
        let recovery = tokio::task::spawn_blocking(move || {
            if !transaction::recovery_needed(&config_dir) {
                return Ok(transaction::RecoveryReport::default());
            }
            transaction::RegistryWriter::new(config_dir).recover()
        })
        .await;
        match recovery {
            Ok(Ok(report)) => {
                if report != transaction::RecoveryReport::default() {
                    tracing::info!(
                        rolled_back = report.rolled_back,
                        rolled_forward = report.rolled_forward,
                        cleanup_pending = report.cleanup_pending,
                        orphans_removed = report.orphans_removed,
                        "extension registry startup recovery completed"
                    );
                }
            }
            Ok(Err(error)) => tracing::warn!(
                reason = error.code,
                "extension registry startup recovery failed"
            ),
            Err(_) => tracing::warn!(
                reason = "registry_recovery_join_failed",
                "extension registry startup recovery failed"
            ),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = config_dir;
    }
}

// The daemon binary is still type-checked when Cargo enables every feature.
// These inert handlers exist only in the source-inclusion mode; that mode is
// not a runnable daemon configuration and the isolated harness never mounts a
// router.
#[cfg(all(feature = "registry-portability-check", not(test)))]
pub(super) async fn list() {}

#[cfg(all(feature = "registry-portability-check", not(test)))]
pub(super) async fn status() {}

#[cfg(all(feature = "registry-portability-check", not(test)))]
pub(super) async fn inspect() {}

#[cfg(all(feature = "registry-portability-check", not(test)))]
pub(super) async fn doctor() {}

#[cfg(all(feature = "registry-portability-check", not(test)))]
pub(crate) async fn recover_at_startup(_config_dir: PathBuf) {}

#[cfg(all(feature = "registry-portability-check", not(test)))]
pub(crate) mod mutation {
    pub(crate) async fn install() {}
    pub(crate) async fn trust() {}
    pub(crate) async fn enable() {}
    pub(crate) async fn disable() {}
    pub(crate) async fn update() {}
    pub(crate) async fn remove() {}
}

#[cfg(test)]
mod tests {
    mod acceptance;

    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    const ID: &str = "example.phase-one";
    const VERSION: &str = "0.1.0";

    #[test]
    fn child_environment_name_validation() {
        for name in ["API_KEY", "_X", "A1", &"A".repeat(128)] {
            assert!(valid_child_environment_name(name), "{name}");
        }
        for name in ["", "1A", "api_key", "A-B", &"A".repeat(129)] {
            assert!(!valid_child_environment_name(name), "{name}");
        }
    }

    #[test]
    fn reserved_child_environment_names() {
        for name in [
            "PATH",
            "PWD",
            "HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
            "TMPDIR",
            "OCEAN_EXTENSION_FOO",
        ] {
            assert!(reserved_child_environment_name(name), "{name}");
        }
        assert!(!reserved_child_environment_name("API_KEY"));
    }

    #[test]
    fn env_secret_source_parsing() {
        assert_eq!(env_secret_source("env:API_KEY"), Some("API_KEY"));
        assert_eq!(env_secret_source("env:bad-name"), None);
        assert_eq!(env_secret_source("API_KEY"), None);
    }

    #[test]
    fn git_locator_validation() {
        for locator in [
            "https://github.com/o/r",
            "ssh://git@github.com/o/r",
            "git@github.com:o/r",
        ] {
            assert!(valid_git_locator(locator), "{locator}");
        }
        for locator in [
            "https://u@github.com/o/r",
            "https://github.com",
            "https://github.com/o/r?x",
            "https://github.com/o/r#frag",
            "https://github.com/o /r",
            "git@a@b:o/r",
            "git@github.com",
            "http://github.com/o/r",
            "file:///tmp/r",
        ] {
            assert!(!valid_git_locator(locator), "{locator}");
        }
    }

    struct Fixture {
        config: tempfile::TempDir,
        digest: String,
        marker: PathBuf,
    }

    fn write_json(path: &FsPath, value: &Value) {
        fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    }

    fn package_manifest() -> &'static str {
        r#"schema_version = 1
id = "example.phase-one"
name = "Phase One"
version = "0.1.0"
min_ocean_version = "0.1.0"

[[plugins]]
id = "reader"
path = "plugins/reader"

[[services]]
id = "bridge"
entry = "services/bridge"
events = ["turn_started"]
restart = "on-failure"
[services.health]
kind = "process"
startup_timeout_ms = 5000
[services.capabilities]
network = ["api.example.com"]
env = ["EXAMPLE_ENV"]
"#
    }

    fn create_package(staging: &FsPath, marker: &FsPath) {
        fs::create_dir_all(staging.join("plugins/reader")).unwrap();
        fs::create_dir_all(staging.join("services")).unwrap();
        fs::write(staging.join("ocean-extension.toml"), package_manifest()).unwrap();
        fs::write(
            staging.join("services/bridge"),
            format!("#!/bin/sh\nprintf ran > '{}'\n", marker.display()),
        )
        .unwrap();
        fs::write(
            staging.join("run-me"),
            format!("#!/bin/sh\nprintf ran > '{}'\n", marker.display()),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for executable in ["run-me", "services/bridge"] {
                let path = staging.join(executable);
                let mut permissions = fs::metadata(&path).unwrap().permissions();
                permissions.set_mode(0o755);
                fs::set_permissions(path, permissions).unwrap();
            }
        }
    }

    /// Scratch directory for fixtures that may bind a Unix socket under it.
    ///
    /// macOS caps AF_UNIX addresses at 104 bytes including the NUL terminator,
    /// and these tests bind paths under the scratch root. Deep TMPDIR values
    /// (CI sandboxes, nested worktrees) can push those paths past the cap, so
    /// fall back to a short base directory when needed; the budget leaves room
    /// for canonicalization growth within the 103-byte limit.
    #[cfg(unix)]
    fn fixture_tempdir() -> tempfile::TempDir {
        const MAX_SCRATCH_PATH_LEN: usize = 64;
        let tmp = tempfile::TempDir::new().unwrap();
        if tmp.path().as_os_str().len() <= MAX_SCRATCH_PATH_LEN {
            return tmp;
        }
        drop(tmp);
        for base in ["/tmp", "/var/tmp"] {
            match tempfile::TempDir::new_in(base) {
                Ok(short) => return short,
                Err(_) => continue,
            }
        }
        tempfile::TempDir::new().unwrap()
    }

    #[cfg(not(unix))]
    fn fixture_tempdir() -> tempfile::TempDir {
        tempfile::TempDir::new().unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn fixture_scratch_root_leaves_room_for_socket_addresses() {
        let tmp = fixture_tempdir();
        let root = std::fs::canonicalize(tmp.path())
            .unwrap()
            .join("extensions");
        assert!(
            root.join(PUBLICATION_MARKER).as_os_str().len() <= 103,
            "scratch root too long for sun_path: {}",
            root.display()
        );
    }

    fn fixture(trusted: bool, enabled: bool) -> Fixture {
        let config = fixture_tempdir();
        let root = config.path().join("extensions");
        let id_root = root.join("store").join(ID);
        let staging = id_root.join("staging");
        let marker = config.path().join("PACKAGE_CODE_RAN");
        create_package(&staging, &marker);
        let staging_file = File::open(&staging).unwrap();
        let digest = snapshot_package(&staging_file).unwrap().digest;
        let hex = digest_hex(&digest).unwrap();
        fs::rename(&staging, id_root.join(hex)).unwrap();
        fs::write(root.join(".state.lock"), "").unwrap();
        let revision = 7;
        write_json(
            &root.join("installs.json"),
            &json!({
                "schema_version": 1,
                "state_revision": revision,
                "installs": [{
                    "id": ID,
                    "version": VERSION,
                    "digest": digest,
                    "source": {"kind": "local-path", "locator": "/tmp/example"}
                }]
            }),
        );
        write_json(
            &root.join("trust.json"),
            &json!({
                "schema_version": 1,
                "state_revision": revision,
                "grants": if trusted { json!([{
                    "id": ID,
                    "digest": digest,
                    "capabilities": {
                        "network": ["api.example.com"],
                        "env": ["EXAMPLE_ENV"]
                    }
                }]) } else { json!([]) }
            }),
        );
        write_json(
            &root.join("enabled.json"),
            &json!({
                "schema_version": 1,
                "state_revision": revision,
                "extensions": [{"id": ID, "global": enabled, "projects": []}]
            }),
        );
        Fixture {
            config,
            digest,
            marker,
        }
    }

    fn inspect_fixture(fixture: &Fixture) -> ExtensionInspection {
        let state = read_locked_state(fixture.config.path()).unwrap();
        inspect_extension(
            &state,
            ID,
            None,
            &HashMap::new(),
            &Version::parse("0.1.0").unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn absent_extensions_directory_is_empty_and_read_only() {
        let config = tempfile::tempdir().unwrap();
        let state = read_locked_state(config.path()).unwrap();
        assert_eq!(state.snapshot.revision, 0);
        assert!(state.snapshot.installs.is_empty());
        assert!(!config.path().join("extensions").exists());
    }

    fn service_grants_value(fixture: &Fixture, ack: bool) -> Value {
        json!({
            "schema_version": 1,
            "state_revision": 7,
            "service_grants": [{
                "id": ID,
                "digest": fixture.digest,
                "service_id": "bridge",
                "native_process_ack": ack,
                "secret_bindings": []
            }]
        })
    }

    #[test]
    fn hand_authored_service_grant_fixtures_cover_valid_invalid_and_bounds() {
        let valid: ServiceGrantsFile = serde_json::from_str(include_str!(
            "../tests/fixtures/extension-registry/valid-service-grants.json"
        ))
        .unwrap();
        assert_eq!(valid.schema_version, 1);
        assert_eq!(valid.service_grants.len(), 1);
        assert!(valid.service_grants[0].native_process_ack);
        assert!(validate_secret_bindings(&valid.service_grants[0].secret_bindings).is_ok());

        let invalid: ServiceGrantsFile = serde_json::from_str(include_str!(
            "../tests/fixtures/extension-registry/invalid-service-grants.json"
        ))
        .unwrap();
        assert!(!invalid.service_grants[0].native_process_ack);

        let duplicate_binding = vec![
            SecretBinding {
                target_env: "TOKEN_A".to_owned(),
                reference: "env:SOURCE_A".to_owned(),
            },
            SecretBinding {
                target_env: "TOKEN_A".to_owned(),
                reference: "env:SOURCE_B".to_owned(),
            },
        ];
        assert_eq!(
            validate_secret_bindings(&duplicate_binding),
            Err(StateError::InvalidRecord("secret-binding"))
        );
        for (target, reference) in [
            ("PATH", "env:SOURCE"),
            ("lowercase", "env:SOURCE"),
            ("TARGET", "vault:SOURCE"),
            ("TARGET", "env:lowercase"),
        ] {
            assert!(validate_secret_bindings(&[SecretBinding {
                target_env: target.to_owned(),
                reference: reference.to_owned(),
            }])
            .is_err());
        }
        let too_many = (0..=MAX_SECRET_BINDINGS)
            .map(|index| SecretBinding {
                target_env: format!("TARGET_{index:03}"),
                reference: format!("env:SOURCE_{index:03}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            validate_secret_bindings(&too_many),
            Err(StateError::InvalidRecord("secret-binding-count"))
        );
    }

    #[test]
    fn a0_absence_four_file_mixed_generation_and_downgrade_are_exact() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");

        let a0 = read_locked_state(fixture.config.path()).unwrap();
        assert!(a0.snapshot.service_grants.is_empty());
        assert!(!root.join("service-grants.json").exists());

        write_json(
            &root.join("service-grants.json"),
            &service_grants_value(&fixture, true),
        );
        let upgraded = read_locked_state(fixture.config.path()).unwrap();
        assert_eq!(upgraded.snapshot.service_grants.len(), 1);
        // This fixture declares native network authority, so the coherent
        // reader validates its row but derives no A2a activation authority.
        assert!(upgraded.service_authority.is_empty());

        fs::write(
            root.join("service-grants.json"),
            include_str!(
                "../tests/fixtures/extension-registry/mixed-generation-service-grants.json"
            ),
        )
        .unwrap();
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::RevisionMismatch)
        );

        fs::write(
            root.join("service-grants.json"),
            include_str!("../tests/fixtures/extension-registry/downgrade-service-grants.json"),
        )
        .unwrap();
        // Simulate the accepted A0 reader: it reads the unchanged strict three
        // files and ignores the additive companion entirely.
        let installs: InstallsFile =
            read_state_json_at(upgraded.root.as_ref().unwrap(), "installs.json").unwrap();
        let trust: TrustFile =
            read_state_json_at(upgraded.root.as_ref().unwrap(), "trust.json").unwrap();
        let enabled: EnabledFile =
            read_state_json_at(upgraded.root.as_ref().unwrap(), "enabled.json").unwrap();
        assert_eq!(
            (
                installs.state_revision,
                trust.state_revision,
                enabled.state_revision
            ),
            (7, 7, 7)
        );
        assert_eq!(
            read_locked_state(fixture.config.path())
                .unwrap()
                .snapshot
                .revision,
            7
        );
    }

    #[test]
    fn publication_marker_valid_revisions_preserve_state_inspection_and_bytes() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        write_json(
            &root.join("service-grants.json"),
            &service_grants_value(&fixture, true),
        );
        for first_revision in [1, 6, 7] {
            write_json(
                &root.join(PUBLICATION_MARKER),
                &json!({"schema_version": 1, "first_state_revision": first_revision}),
            );
            let names = [
                ".state.lock",
                "installs.json",
                "trust.json",
                "enabled.json",
                "service-grants.json",
                PUBLICATION_MARKER,
            ];
            let before = names.map(|name| fs::read(root.join(name)).unwrap());
            let state = read_locked_state(fixture.config.path()).unwrap();
            assert_eq!(state.snapshot.revision, 7);
            assert_eq!(state.snapshot.service_grants.len(), 1);
            assert_eq!(state.snapshot.service_grants[0].digest, fixture.digest);
            let inspection = inspect_fixture(&fixture);
            assert_eq!(inspection.digest.as_ref(), Some(&fixture.digest));
            assert!(inspection.artifact_verified && inspection.effective);
            assert!(!inspection.health.probe_run);
            // This artifact requests native network access: the marker grants
            // no authority to bypass the unchanged unsupported-service rule.
            assert!(state.service_authority.is_empty());
            assert!(
                read_service_activations(fixture.config.path(), &HashSet::new())
                    .unwrap()
                    .is_empty()
            );
            assert!(
                read_unsupported_service_activations(fixture.config.path(), &HashSet::new())
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(names.map(|name| fs::read(root.join(name)).unwrap()), before);
            assert!(!root.join("state").exists());
            assert!(!fixture.marker.exists());
        }
    }

    #[test]
    fn publication_marker_requires_companion_but_unmarked_a0_remains_read_only() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        let names = [".state.lock", "installs.json", "trust.json", "enabled.json"];
        let before = names.map(|name| fs::read(root.join(name)).unwrap());
        let a0 = read_locked_state(fixture.config.path()).unwrap();
        assert_eq!(a0.snapshot.revision, 7);
        assert!(a0.snapshot.service_grants.is_empty());
        assert!(a0.service_authority.is_empty());
        assert!(!root.join(PUBLICATION_MARKER).exists());
        assert!(!root.join("service-grants.json").exists());
        assert_eq!(names.map(|name| fs::read(root.join(name)).unwrap()), before);
        drop(a0);

        write_json(
            &root.join(PUBLICATION_MARKER),
            &json!({"schema_version": 1, "first_state_revision": 7}),
        );
        let marker_bytes = fs::read(root.join(PUBLICATION_MARKER)).unwrap();
        let error = read_locked_state(fixture.config.path()).err().unwrap();
        assert_eq!(error, StateError::MissingComponent("service-grants.json"));
        assert_eq!(error.code(), "extension_state_incomplete");
        assert_eq!(names.map(|name| fs::read(root.join(name)).unwrap()), before);
        assert_eq!(
            fs::read(root.join(PUBLICATION_MARKER)).unwrap(),
            marker_bytes
        );
        assert!(!root.join("service-grants.json").exists());
        assert!(!fixture.marker.exists());

        // Publication can legitimately commit an empty companion; it is the
        // missing file, not an empty grant array, that is incomplete.
        write_json(
            &root.join("service-grants.json"),
            &json!({"schema_version": 1, "state_revision": 7, "service_grants": []}),
        );
        let published = read_locked_state(fixture.config.path()).unwrap();
        assert_eq!(published.snapshot.revision, 7);
        assert!(published.snapshot.service_grants.is_empty());
        assert!(published.service_authority.is_empty());
        assert_eq!(
            fs::read(root.join(PUBLICATION_MARKER)).unwrap(),
            marker_bytes
        );
        assert!(!fixture.marker.exists());
    }

    #[test]
    fn publication_marker_schema_and_revision_refusals_are_exact() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        // Missing companion must not hide an invalid marker behind A0 absence
        // or replace its existing typed schema/record refusal with incomplete.
        for (value, expected) in [
            (
                json!({"schema_version": 0, "first_state_revision": 1}),
                StateError::UnsupportedSchema(PUBLICATION_MARKER),
            ),
            (
                json!({"schema_version": 2, "first_state_revision": 1}),
                StateError::UnsupportedSchema(PUBLICATION_MARKER),
            ),
            (
                json!({"schema_version": 1, "first_state_revision": 0}),
                StateError::InvalidRecord("publication-marker"),
            ),
            (
                json!({"schema_version": 1, "first_state_revision": 8}),
                StateError::InvalidRecord("publication-marker"),
            ),
            (
                json!({"schema_version": 1, "first_state_revision": u64::MAX}),
                StateError::InvalidRecord("publication-marker"),
            ),
        ] {
            write_json(&root.join(PUBLICATION_MARKER), &value);
            assert_eq!(
                read_locked_state(fixture.config.path()).err(),
                Some(expected)
            );
            assert_eq!(
                fs::read(root.join(PUBLICATION_MARKER)).unwrap(),
                serde_json::to_vec_pretty(&value).unwrap()
            );
        }
        assert!(!root.join("service-grants.json").exists());
        assert!(!fixture.marker.exists());
    }

    #[test]
    fn publication_marker_malformed_unknown_duplicate_and_wrong_types_are_refused() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        for bytes in [
            b"{".as_slice(),
            br#"{"schema_version":1,"first_state_revision":1,"unknown":"PRIVATE_SENTINEL"}"#,
            br#"{"schema_version":1,"schema_version":1,"first_state_revision":1}"#,
            br#"{"schema_version":1,"first_state_revision":1,"first_state_revision":1}"#,
            br#"{"schema_version":1}"#,
            br#"{"schema_version":"1","first_state_revision":1}"#,
            br#"{"schema_version":1,"first_state_revision":-1}"#,
            br#"{"schema_version":1,"first_state_revision":1.5}"#,
            br#"{"schema_version":1,"first_state_revision":"1"}"#,
            br#"{"schema_version":1,"first_state_revision":null}"#,
            b"\xff",
        ] {
            fs::write(root.join(PUBLICATION_MARKER), bytes).unwrap();
            let error = read_locked_state(fixture.config.path()).err().unwrap();
            assert_eq!(error, StateError::Parse(PUBLICATION_MARKER));
            assert_eq!(error.code(), "extension_state_malformed");
            assert_eq!(
                error.to_string(),
                "could not parse extension state component stage-a-publication.json"
            );
            assert_eq!(fs::read(root.join(PUBLICATION_MARKER)).unwrap(), bytes);
        }
        assert!(!root.join("service-grants.json").exists());
        assert!(!fixture.marker.exists());
    }

    #[test]
    fn publication_marker_uses_existing_state_file_byte_bound() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        let oversized = vec![b' '; STATE_FILE_LIMIT as usize + 1];
        fs::write(root.join(PUBLICATION_MARKER), &oversized).unwrap();
        let error = read_locked_state(fixture.config.path()).err().unwrap();
        assert_eq!(error, StateError::Oversized(PUBLICATION_MARKER));
        assert_eq!(error.code(), "extension_state_oversized");
        assert_eq!(fs::read(root.join(PUBLICATION_MARKER)).unwrap(), oversized);
        assert!(!fixture.marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn publication_marker_unsafe_types_are_refused_without_following_or_blocking() {
        use std::os::unix::{fs::symlink, net::UnixListener};

        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        let path = root.join(PUBLICATION_MARKER);
        let outside = fixture.config.path().join("outside-marker");
        let valid = br#"{"schema_version":1,"first_state_revision":1}"#;
        fs::write(&outside, valid).unwrap();
        symlink(&outside, &path).unwrap();
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::InvalidComponent(PUBLICATION_MARKER))
        );
        assert_eq!(fs::read(&outside).unwrap(), valid);
        fs::remove_file(&path).unwrap();

        fs::create_dir(&path).unwrap();
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::InvalidComponent(PUBLICATION_MARKER))
        );
        fs::remove_dir(&path).unwrap();

        let fifo = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: the owned fixture path is NUL-terminated.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let started = Instant::now();
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::InvalidComponent(PUBLICATION_MARKER))
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        fs::remove_file(&path).unwrap();

        let _listener = UnixListener::bind(&path).unwrap();
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::InvalidComponent(PUBLICATION_MARKER))
        );
        assert_eq!(fs::read(&outside).unwrap(), valid);
        assert!(!fixture.marker.exists());
    }

    #[cfg(unix)]
    #[test]
    fn publication_marker_replacement_refuses_stale_identity_and_keeps_root_anchored() {
        use std::os::unix::fs::{symlink, MetadataExt};

        let fixture = fixture(true, true);
        let requested = fixture.config.path().join("extensions");
        let path = requested.join(PUBLICATION_MARKER);
        let valid = br#"{"schema_version":1,"first_state_revision":1}"#;
        fs::write(&path, valid).unwrap();
        let before = fs::metadata(&path).unwrap();
        let root = open_extensions_root(fixture.config.path())
            .unwrap()
            .unwrap();
        fs::rename(&path, requested.join("captured-marker")).unwrap();
        fs::write(&path, br#"{"schema_version":1,"first_state_revision":8}"#).unwrap();
        assert_eq!(
            open_file_matching_identity_at(
                &root,
                OsStr::new(PUBLICATION_MARKER),
                PUBLICATION_MARKER,
                (before.dev(), before.ino())
            )
            .err(),
            Some(StateError::Read(PUBLICATION_MARKER))
        );
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::InvalidRecord("publication-marker"))
        );
        assert_eq!(fs::read(requested.join("captured-marker")).unwrap(), valid);
        fs::remove_file(&path).unwrap();
        fs::rename(requested.join("captured-marker"), &path).unwrap();

        let moved = fixture.config.path().join("extensions-original");
        fs::rename(&requested, &moved).unwrap();
        let attacker = fixture.config.path().join("attacker");
        fs::create_dir(&attacker).unwrap();
        fs::write(attacker.join(PUBLICATION_MARKER), "PRIVATE_SENTINEL").unwrap();
        symlink(&attacker, &requested).unwrap();
        let marker = read_optional_publication_marker(&root).unwrap().unwrap();
        assert_eq!(marker.first_state_revision, 1);
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::InvalidComponent("extensions/"))
        );
        assert_eq!(
            fs::read(attacker.join(PUBLICATION_MARKER)).unwrap(),
            b"PRIVATE_SENTINEL"
        );
        assert_eq!(fs::read(moved.join(PUBLICATION_MARKER)).unwrap(), valid);
        assert!(!fixture.marker.exists());
    }

    #[test]
    fn native_acknowledgement_is_exact_and_absence_executes_nothing() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        assert!(
            read_service_activations(fixture.config.path(), &HashSet::new())
                .unwrap()
                .is_empty()
        );
        assert!(!fixture.marker.exists());

        write_json(
            &root.join("service-grants.json"),
            &service_grants_value(&fixture, false),
        );
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::InvalidRecord("service-grant"))
        );
        assert!(!fixture.marker.exists());
    }

    #[test]
    fn sole_reader_derives_exact_noop_activation_without_resolving_or_executing() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        let package = root
            .join("store")
            .join(ID)
            .join(digest_hex(&fixture.digest).unwrap());
        let manifest = fs::read_to_string(package.join("ocean-extension.toml"))
            .unwrap()
            .replace("network = [\"api.example.com\"]\n", "")
            + "secrets = [\"env:OCEAN_EXAMPLE_SECRET\"]\n";
        fs::write(package.join("ocean-extension.toml"), manifest).unwrap();
        let package_file = File::open(&package).unwrap();
        let digest = snapshot_package(&package_file).unwrap().digest;
        drop(package_file);
        let new_package = package.parent().unwrap().join(digest_hex(&digest).unwrap());
        fs::rename(&package, &new_package).unwrap();
        write_json(
            &root.join("installs.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "installs": [{
                    "id": ID,
                    "version": VERSION,
                    "digest": digest,
                    "source": {"kind": "local-path", "locator": "/tmp/example"}
                }]
            }),
        );
        write_json(
            &root.join("trust.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "grants": [{
                    "id": ID,
                    "digest": digest,
                    "capabilities": {
                        "env": ["EXAMPLE_ENV"],
                        "secrets": ["env:OCEAN_EXAMPLE_SECRET"]
                    }
                }]
            }),
        );
        write_json(
            &root.join("service-grants.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "service_grants": [{
                    "id": ID,
                    "digest": digest,
                    "service_id": "bridge",
                    "native_process_ack": true,
                    "secret_bindings": [{
                        "target_env": "EXAMPLE_ENV",
                        "reference": "env:OCEAN_EXAMPLE_SECRET"
                    }]
                }]
            }),
        );

        let mut activations =
            read_service_activations(fixture.config.path(), &HashSet::new()).unwrap();
        assert_eq!(activations.len(), 1);
        let activation = activations.pop().unwrap();
        assert_eq!(activation.package_id, ID);
        assert_eq!(activation.service_id, "bridge");
        assert!(activation.environment.is_empty());
        assert_eq!(activation.secret_bindings[0].target_env, "EXAMPLE_ENV");
        assert!(!fixture.marker.exists());
    }

    #[test]
    fn serialized_coherent_reader_accepts_1024_service_grants_and_rejects_1025() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        let package = root
            .join("store")
            .join(ID)
            .join(digest_hex(&fixture.digest).unwrap());
        let mut manifest = String::from(
            "schema_version = 1\nid = \"example.phase-one\"\nname = \"Boundary\"\nversion = \"0.1.0\"\nmin_ocean_version = \"0.1.0\"\n",
        );
        for index in 0..MAX_SERVICE_GRANTS {
            use std::fmt::Write as _;
            write!(
                manifest,
                "\n[[services]]\nid = \"service{index:04}\"\nentry = \"services/bridge\"\nevents = []\n"
            )
            .unwrap();
        }
        fs::write(package.join("ocean-extension.toml"), manifest).unwrap();
        let package_file = File::open(&package).unwrap();
        let digest = snapshot_package(&package_file).unwrap().digest;
        drop(package_file);
        fs::rename(
            &package,
            package.parent().unwrap().join(digest_hex(&digest).unwrap()),
        )
        .unwrap();
        write_json(
            &root.join("installs.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "installs": [{
                    "id": ID,
                    "version": VERSION,
                    "digest": digest,
                    "source": {"kind": "local-path", "locator": "/tmp/example"}
                }]
            }),
        );
        write_json(
            &root.join("trust.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "grants": [{"id": ID, "digest": digest, "capabilities": {}}]
            }),
        );
        let rows = (0..MAX_SERVICE_GRANTS)
            .map(|index| {
                json!({
                    "id": ID,
                    "digest": digest,
                    "service_id": format!("service{index:04}"),
                    "native_process_ack": true,
                    "secret_bindings": []
                })
            })
            .collect::<Vec<_>>();
        write_json(
            &root.join("service-grants.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "service_grants": rows.clone()
            }),
        );
        let boundary = read_locked_state(fixture.config.path()).unwrap();
        assert_eq!(boundary.snapshot.service_grants.len(), MAX_SERVICE_GRANTS);
        assert_eq!(boundary.service_authority.len(), MAX_SERVICE_GRANTS);
        drop(boundary);

        let mut oversized = rows;
        oversized.push(json!({
            "id": ID,
            "digest": digest,
            "service_id": "service1024",
            "native_process_ack": true,
            "secret_bindings": []
        }));
        write_json(
            &root.join("service-grants.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "service_grants": oversized
            }),
        );
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::InvalidRecord("service-grant-count"))
        );
    }

    #[test]
    fn service_grant_order_duplicates_unknown_fields_and_revision_fail_closed() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        let grant = service_grants_value(&fixture, true)["service_grants"][0].clone();
        write_json(
            &root.join("service-grants.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "service_grants": [grant.clone(), grant]
            }),
        );
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::InvalidRecord("service-grant-order"))
        );
        write_json(
            &root.join("service-grants.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "service_grants": [],
                "unexpected": true
            }),
        );
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::Parse("service-grants.json"))
        );
    }

    #[test]
    fn install_trust_and_enablement_are_independent_and_inspectable() {
        for (trusted, enabled, effective) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (true, true, true),
        ] {
            let fixture = fixture(trusted, enabled);
            let inspection = inspect_fixture(&fixture);
            assert!(inspection.installed);
            assert_eq!(inspection.trusted, trusted);
            assert_eq!(inspection.enabled, enabled);
            assert_eq!(inspection.effective, effective);
            assert!(inspection.artifact_verified);
            assert!(inspection.manifest_valid);
            assert_eq!(inspection.name.as_deref(), Some("Phase One"));
            assert_eq!(inspection.resources.plugins[0].id, "reader");
            assert_eq!(inspection.resources.services[0].id, "bridge");
            assert!(!inspection.health.probe_run);
            assert!(!fixture.marker.exists(), "inspection executed package code");
        }
    }

    #[test]
    fn changed_payload_digest_invalidates_artifact_and_trust() {
        let fixture = fixture(true, true);
        let package = fixture
            .config
            .path()
            .join("extensions/store")
            .join(ID)
            .join(digest_hex(&fixture.digest).unwrap());
        fs::write(package.join("payload-change"), "changed").unwrap();
        let inspection = inspect_fixture(&fixture);
        assert!(!inspection.artifact_verified);
        assert!(!inspection.trusted);
        assert!(!inspection.effective);
        assert!(inspection
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "artifact_digest_mismatch"));
    }

    #[test]
    fn missing_declared_resource_fails_anchored_manifest_inventory() {
        let fixture = fixture(true, true);
        let package = fixture
            .config
            .path()
            .join("extensions/store")
            .join(ID)
            .join(digest_hex(&fixture.digest).unwrap());
        fs::remove_file(package.join("services/bridge")).unwrap();
        let package_dir = File::open(&package).unwrap();
        let changed_digest = snapshot_package(&package_dir).unwrap().digest;
        let changed_hex = digest_hex(&changed_digest).unwrap();
        fs::rename(&package, package.parent().unwrap().join(changed_hex)).unwrap();
        let root = fixture.config.path().join("extensions");
        let install = json!({
            "id": ID,
            "version": VERSION,
            "digest": changed_digest,
            "source": {"kind": "local-path", "locator": "/tmp/example"}
        });
        write_json(
            &root.join("installs.json"),
            &json!({"schema_version": 1, "state_revision": 7, "installs": [install]}),
        );
        let inspection = inspect_fixture(&fixture);
        assert!(inspection.artifact_verified);
        assert!(!inspection.manifest_valid);
        assert!(inspection
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "manifest_resource_missing"));
    }

    #[test]
    fn structurally_valid_incompatible_manifest_stays_inspectable_but_inactive() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        let package = root
            .join("store")
            .join(ID)
            .join(digest_hex(&fixture.digest).unwrap());
        let manifest = fs::read_to_string(package.join("ocean-extension.toml"))
            .unwrap()
            .replace(
                "min_ocean_version = \"0.1.0\"",
                "min_ocean_version = \"9.0.0\"",
            );
        fs::write(package.join("ocean-extension.toml"), manifest).unwrap();
        let directory = File::open(&package).unwrap();
        let digest = snapshot_package(&directory).unwrap().digest;
        drop(directory);
        let new_path = package.parent().unwrap().join(digest_hex(&digest).unwrap());
        fs::rename(&package, new_path).unwrap();
        write_json(
            &root.join("installs.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "installs": [{
                    "id": ID,
                    "version": VERSION,
                    "digest": digest,
                    "source": {"kind": "local-path", "locator": "/tmp/example"}
                }]
            }),
        );
        write_json(
            &root.join("trust.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "grants": [{
                    "id": ID,
                    "digest": digest,
                    "capabilities": {
                        "network": ["api.example.com"],
                        "env": ["EXAMPLE_ENV"]
                    }
                }]
            }),
        );
        let inspection = inspect_fixture(&fixture);
        assert!(inspection.artifact_verified);
        assert!(inspection.manifest_valid);
        assert!(!inspection.compatible);
        assert_eq!(inspection.min_ocean_version.as_deref(), Some("9.0.0"));
        assert_eq!(inspection.resources.services[0].id, "bridge");
        assert!(!inspection.trusted);
        assert!(!inspection.effective);
        assert!(inspection
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "host_incompatible"));
    }

    #[test]
    fn overbroad_grant_never_widens_manifest_capabilities() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        write_json(
            &root.join("trust.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "grants": [{
                    "id": ID,
                    "digest": fixture.digest,
                    "capabilities": {"env": ["UNREQUESTED_SECRET"]}
                }]
            }),
        );
        let inspection = inspect_fixture(&fixture);
        assert!(!inspection.trusted);
        assert!(!inspection.effective);
        assert!(inspection
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "grant_widens_manifest"));
    }

    #[test]
    fn registered_project_override_selects_enablement_but_not_trust() {
        let fixture = fixture(false, false);
        let root = fixture.config.path().join("extensions");
        let project = Uuid::new_v4();
        write_json(
            &root.join("enabled.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "extensions": [{
                    "id": ID,
                    "global": false,
                    "projects": [{"project_id": project, "enabled": true}]
                }]
            }),
        );
        let state = read_locked_state(fixture.config.path()).unwrap();
        let inspection = inspect_extension(
            &state,
            ID,
            Some(project),
            &HashMap::from([(project, "Notes".into())]),
            &Version::parse("0.1.0").unwrap(),
        )
        .unwrap();
        assert_eq!(inspection.project_override, Some(true));
        let expected = ProjectScopeProjection {
            id: project,
            name: "Notes".into(),
            enabled: true,
        };
        assert_eq!(inspection.projects, [expected]);
        assert!(inspection.enabled);
        assert!(!inspection.trusted);
        assert!(!inspection.effective);
    }

    #[test]
    fn stale_project_override_is_diagnosed_and_ignored() {
        let fixture = fixture(true, false);
        let root = fixture.config.path().join("extensions");
        write_json(
            &root.join("enabled.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "extensions": [{
                    "id": ID,
                    "global": false,
                    "projects": [{"project_id": Uuid::new_v4(), "enabled": true}]
                }]
            }),
        );
        let inspection = inspect_fixture(&fixture);
        assert!(!inspection.enabled);
        assert_eq!(inspection.projects, []);
        assert!(inspection
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "stale_project_override"));
    }

    #[test]
    fn partial_malformed_and_revision_mismatched_state_fail_closed() {
        let config = tempfile::tempdir().unwrap();
        let root = config.path().join("extensions");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(".state.lock"), "").unwrap();
        fs::write(root.join("installs.json"), "{}").unwrap();
        assert_eq!(
            read_locked_state(config.path()).err(),
            Some(StateError::Parse("installs.json"))
        );

        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        write_json(
            &root.join("enabled.json"),
            &json!({"schema_version": 1, "state_revision": 8, "extensions": []}),
        );
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::RevisionMismatch)
        );
    }

    #[test]
    fn duplicate_state_identities_fail_closed() {
        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        let install = json!({
            "id": ID,
            "version": VERSION,
            "digest": fixture.digest,
            "source": {"kind": "local-path", "locator": "/tmp/example"}
        });
        write_json(
            &root.join("installs.json"),
            &json!({
                "schema_version": 1,
                "state_revision": 7,
                "installs": [install.clone(), install]
            }),
        );
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::InvalidRecord("install"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn local_source_locators_must_be_lexically_canonical_absolute_paths() {
        let valid = InstallSource {
            kind: InstallSourceKind::LocalPath,
            locator: "/tmp/example".into(),
            revision: None,
        };
        assert!(validate_source(&valid).is_ok());

        for locator in [
            "tmp/example",
            "/tmp/../example",
            "/tmp/./example",
            "/tmp//example",
            "/tmp/example/",
        ] {
            let source = InstallSource {
                kind: InstallSourceKind::LocalPath,
                locator: locator.into(),
                revision: None,
            };
            assert_eq!(
                validate_source(&source),
                Err(StateError::InvalidRecord("source")),
                "accepted noncanonical local source {locator}"
            );
        }
    }

    #[test]
    fn source_locators_cannot_reflect_credentials_or_floating_git_revisions() {
        let valid_revision = "a".repeat(40);
        for locator in [
            "https://github.com/example/repo",
            "ssh://git@github.com/example/repo",
            "git@github.com:example/repo",
        ] {
            let valid = InstallSource {
                kind: InstallSourceKind::Git,
                locator: locator.into(),
                revision: Some(valid_revision.clone()),
            };
            assert!(validate_source(&valid).is_ok(), "rejected {locator}");
        }
        for locator in [
            "https://token@github.com/example/repo",
            "https://github.com/example/repo?token=secret",
            "https://github.com/example/repo#secret",
            "oauth2:TOKEN@github.com:example/repo",
            "TOKEN=secret",
            "git@TOKEN@github.com:example/repo",
        ] {
            let source = InstallSource {
                kind: InstallSourceKind::Git,
                locator: locator.into(),
                revision: Some(valid_revision.clone()),
            };
            assert_eq!(
                validate_source(&source),
                Err(StateError::InvalidRecord("source"))
            );
        }
        let floating = InstallSource {
            kind: InstallSourceKind::Git,
            locator: "git@github.com:example/repo".into(),
            revision: Some("main".into()),
        };
        assert_eq!(
            validate_source(&floating),
            Err(StateError::InvalidRecord("source"))
        );
    }

    #[test]
    fn busy_state_lock_is_bounded() {
        let fixture = fixture(true, true);
        let lock_path = fixture.config.path().join("extensions/.state.lock");
        let lock = File::open(lock_path).unwrap();
        fs2::FileExt::lock_exclusive(&lock).unwrap();
        let started = Instant::now();
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::LockBusy)
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        fs2::FileExt::unlock(&lock).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_state_file_is_rejected() {
        use std::os::unix::fs::symlink;

        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        fs::remove_file(root.join("trust.json")).unwrap();
        symlink(root.join("installs.json"), root.join("trust.json")).unwrap();
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::InvalidComponent("trust.json"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn fifo_state_and_package_entries_fail_without_blocking() {
        use std::os::unix::ffi::OsStrExt;

        fn fifo(path: &FsPath) {
            let path = CString::new(path.as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        }

        let fixture = fixture(true, true);
        let root = fixture.config.path().join("extensions");
        fs::remove_file(root.join("trust.json")).unwrap();
        fifo(&root.join("trust.json"));
        let started = Instant::now();
        assert_eq!(
            read_locked_state(fixture.config.path()).err(),
            Some(StateError::InvalidComponent("trust.json"))
        );
        assert!(started.elapsed() < Duration::from_secs(1));

        let package = fixture
            .config
            .path()
            .join("extensions/store")
            .join(ID)
            .join(digest_hex(&fixture.digest).unwrap());
        fifo(&package.join("blocked-fifo"));
        let directory = File::open(package).unwrap();
        let started = Instant::now();
        assert!(snapshot_package(&directory).is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[cfg(unix)]
    #[test]
    fn registry_entry_precheck_accepts_regular_directory_and_preserves_refusals() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("data"), "accepted").unwrap();
        fs::create_dir(temp.path().join("directory")).unwrap();
        let parent = File::open(temp.path()).unwrap();
        let mut file = open_file_at(&parent, OsStr::new("data"), "fixture").unwrap();
        let mut bytes = String::new();
        file.read_to_string(&mut bytes).unwrap();
        assert_eq!(bytes, "accepted");
        assert!(open_file_at(&parent, OsStr::new("directory"), "fixture")
            .unwrap()
            .metadata()
            .unwrap()
            .is_dir());
        assert_eq!(
            open_regular_file_at(&parent, OsStr::new("directory"), "state-file").err(),
            Some(StateError::InvalidComponent("state-file"))
        );
        assert_eq!(
            open_file_at(&parent, OsStr::new("missing"), "fixture").err(),
            Some(StateError::MissingComponent("fixture"))
        );
        assert_eq!(
            open_file_at(&parent, OsStr::from_bytes(b"bad\0name"), "fixture").err(),
            Some(StateError::InvalidComponent("fixture"))
        );
        assert_eq!(
            open_file_at(&file, OsStr::new("child"), "fixture").err(),
            Some(StateError::InvalidComponent("fixture"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn registry_entry_precheck_refuses_symlink_fifo_and_socket() {
        use std::os::unix::{fs::symlink, net::UnixListener};

        let temp = fixture_tempdir();
        fs::write(temp.path().join("preserved"), "unchanged").unwrap();
        symlink("preserved", temp.path().join("link")).unwrap();
        let fifo = CString::new(temp.path().join("fifo").as_os_str().as_bytes()).unwrap();
        // SAFETY: the owned fixture path is NUL-terminated.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let _listener = UnixListener::bind(temp.path().join("socket")).unwrap();
        let parent = File::open(temp.path()).unwrap();
        for name in ["link", "fifo", "socket"] {
            assert_eq!(
                open_file_at(&parent, OsStr::new(name), "fixture").err(),
                Some(StateError::InvalidComponent("fixture")),
                "{name} must be refused by the type precheck"
            );
        }
        assert_eq!(
            fs::read(temp.path().join("preserved")).unwrap(),
            b"unchanged"
        );
    }

    #[cfg(unix)]
    #[test]
    fn registry_entry_identity_refuses_replacement_before_returning_content() {
        use std::os::unix::fs::MetadataExt;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("entry");
        fs::write(&path, "captured").unwrap();
        let before = fs::metadata(&path).unwrap();
        let parent = File::open(temp.path()).unwrap();
        fs::rename(&path, temp.path().join("captured-inode")).unwrap();
        fs::write(&path, "replacement").unwrap();
        assert_eq!(
            open_file_matching_identity_at(
                &parent,
                OsStr::new("entry"),
                "fixture",
                (before.dev(), before.ino()),
            )
            .err(),
            Some(StateError::Read("fixture"))
        );
        let after = fs::metadata(&path).unwrap();
        let mut accepted = open_file_matching_identity_at(
            &parent,
            OsStr::new("entry"),
            "fixture",
            (after.dev(), after.ino()),
        )
        .unwrap();
        let mut bytes = String::new();
        accepted.read_to_string(&mut bytes).unwrap();
        assert_eq!(bytes, "replacement");
        assert_eq!(
            fs::read(temp.path().join("captured-inode")).unwrap(),
            b"captured"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn registry_entry_precheck_refuses_character_device() {
        use std::os::unix::fs::FileTypeExt;

        assert!(fs::symlink_metadata("/dev/null")
            .unwrap()
            .file_type()
            .is_char_device());
        let parent = File::open("/dev").unwrap();
        assert_eq!(
            open_file_at(&parent, OsStr::new("null"), "fixture-device").err(),
            Some(StateError::InvalidComponent("fixture-device"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn directory_enumeration_stops_at_remaining_entry_budget() {
        let temp = tempfile::tempdir().unwrap();
        for index in 0..4 {
            fs::write(temp.path().join(format!("entry-{index}")), "x").unwrap();
        }
        let directory = File::open(temp.path()).unwrap();
        assert_eq!(
            directory_names(&directory, 3).err(),
            Some(StateError::Oversized("extension payload"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn anchored_state_root_survives_path_replacement_without_following_it() {
        use std::os::unix::fs::symlink;

        let fixture = fixture(true, true);
        let requested = fixture.config.path().join("extensions");
        let root = open_extensions_root(fixture.config.path())
            .unwrap()
            .unwrap();
        let moved = fixture.config.path().join("extensions-original");
        fs::rename(&requested, &moved).unwrap();
        let attacker = fixture.config.path().join("attacker");
        fs::create_dir(&attacker).unwrap();
        fs::write(attacker.join("installs.json"), "ATTACKER").unwrap();
        symlink(&attacker, &requested).unwrap();
        let installs: InstallsFile = read_state_json_at(&root, "installs.json").unwrap();
        assert_eq!(installs.installs[0].id, ID);
    }

    #[test]
    fn final_revalidation_detects_a_previously_hashed_file_mutation() {
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("marker");
        create_package(temp.path(), &marker);
        let package = File::open(temp.path()).unwrap();
        let mut walk = PackageWalk {
            records: Vec::new(),
            entries: BTreeSet::new(),
            manifest: None,
            total_bytes: 0,
            total_entries: 0,
        };
        walk_package_dir(&package, "", 0, &mut walk).unwrap();
        fs::write(temp.path().join("services/bridge"), "mutated after hash").unwrap();
        assert!(revalidate_package(&package, &walk.records).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn anchored_package_handle_survives_digest_path_replacement() {
        use std::os::unix::fs::symlink;

        let fixture = fixture(true, true);
        let state = read_locked_state(fixture.config.path()).unwrap();
        let install = &state.snapshot.installs[0];
        let package = open_package(state.root.as_ref().unwrap(), install).unwrap();
        let package_path = fixture
            .config
            .path()
            .join("extensions/store")
            .join(ID)
            .join(digest_hex(&fixture.digest).unwrap());
        let moved = package_path.with_extension("original");
        fs::rename(&package_path, &moved).unwrap();
        let attacker = fixture.config.path().join("attacker-package");
        fs::create_dir(&attacker).unwrap();
        fs::write(attacker.join("ocean-extension.toml"), "attacker").unwrap();
        symlink(&attacker, &package_path).unwrap();
        assert_eq!(snapshot_package(&package).unwrap().digest, fixture.digest);
    }

    #[cfg(unix)]
    #[test]
    fn recursive_package_depth_is_safe_on_small_stack() {
        use std::io::{Seek, SeekFrom};
        use std::process::{Command, Stdio};

        const CHILD_ROOT_ENV: &str = "OCEAN_TEST_REGISTRY_DEPTH_CHILD_ROOT";
        const COMPLETED: &str = "OCEAN_REGISTRY_DEPTH_BOUNDARY_COMPLETED";

        if let Some(root) = std::env::var_os(CHILD_ROOT_ENV) {
            let root = PathBuf::from(root);
            let package_path = root.join("package");
            let execution_marker = root.join("PACKAGE_CODE_RAN");
            fs::create_dir(&package_path).unwrap();
            create_package(&package_path, &execution_marker);
            let mut deepest = package_path.clone();
            let relative = vec!["d"; MAX_PACKAGE_DEPTH];
            for _ in 0..MAX_PACKAGE_DEPTH {
                deepest.push("d");
                fs::create_dir(&deepest).unwrap();
            }
            fs::write(deepest.join("payload"), b"deep payload").unwrap();

            // Fixture construction and cleanup stay outside the small stack.
            // A stack overflow aborts only this subprocess, not the test runner.
            let package = File::open(&package_path).unwrap();
            let accepted = std::thread::Builder::new()
                .stack_size(2 * 1024 * 1024)
                .spawn(move || snapshot_package(&package))
                .unwrap()
                .join()
                .unwrap()
                .unwrap();
            assert!(accepted
                .entries
                .contains(&format!("{}/payload", relative.join("/"))));
            assert_eq!(accepted.manifest, package_manifest());

            fs::create_dir(deepest.join("d")).unwrap();
            let package = File::open(&package_path).unwrap();
            let refused = std::thread::Builder::new()
                .stack_size(2 * 1024 * 1024)
                .spawn(move || snapshot_package(&package))
                .unwrap()
                .join()
                .unwrap();
            assert_eq!(
                refused.err(),
                Some(StateError::Oversized("extension payload"))
            );
            assert!(!execution_marker.exists());
            println!("{COMPLETED}");
            return;
        }

        let fixture_root = tempfile::tempdir().unwrap();
        let mut diagnostics_file = tempfile::tempfile().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "extension_registry::tests::recursive_package_depth_is_safe_on_small_stack",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD_ROOT_ENV, fixture_root.path())
            .current_dir(fixture_root.path())
            .stdout(Stdio::from(diagnostics_file.try_clone().unwrap()))
            .stderr(Stdio::from(diagnostics_file.try_clone().unwrap()))
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let (status, timed_out) = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break (status, false);
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                break (child.wait().unwrap(), true);
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        diagnostics_file.seek(SeekFrom::Start(0)).unwrap();
        let mut diagnostics = String::new();
        diagnostics_file
            .take(16 * 1024)
            .read_to_string(&mut diagnostics)
            .unwrap();
        assert!(!timed_out, "small-stack child timed out: {diagnostics}");
        assert!(
            status.success(),
            "small-stack child {status}: {diagnostics}"
        );
        assert!(
            diagnostics.contains(COMPLETED),
            "small-stack child did not exercise the depth boundary: {diagnostics}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn tree_digest_v1_matches_frozen_known_answer() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("assets")).unwrap();
        fs::write(temp.path().join("bin"), b"abc").unwrap();
        fs::write(temp.path().join("ocean-extension.toml"), b"x").unwrap();
        fs::set_permissions(
            temp.path().join("assets"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        fs::set_permissions(temp.path().join("bin"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(
            temp.path().join("ocean-extension.toml"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let directory = File::open(temp.path()).unwrap();
        assert_eq!(
            snapshot_package(&directory).unwrap().digest,
            "sha256:decdd28f2e885f4c79cf886e03512edcbb0a9f4148c8bfb1a693367d8dd1a94c"
        );
    }

    #[test]
    fn tree_digest_is_deterministic_and_covers_mode_path_bytes_and_empty_dirs() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a"), "one").unwrap();
        fs::write(temp.path().join("b"), "two").unwrap();
        fs::write(temp.path().join("ocean-extension.toml"), package_manifest()).unwrap();
        let dir = File::open(temp.path()).unwrap();
        let first = snapshot_package(&dir).unwrap().digest;
        let dir = File::open(temp.path()).unwrap();
        assert_eq!(first, snapshot_package(&dir).unwrap().digest);
        fs::write(temp.path().join("b"), "three").unwrap();
        let dir = File::open(temp.path()).unwrap();
        assert_ne!(first, snapshot_package(&dir).unwrap().digest);
        fs::rename(temp.path().join("b"), temp.path().join("c")).unwrap();
        let dir = File::open(temp.path()).unwrap();
        let renamed = snapshot_package(&dir).unwrap().digest;
        assert_ne!(first, renamed);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = temp.path().join("a");
            let dir = File::open(temp.path()).unwrap();
            let before_mode = snapshot_package(&dir).unwrap().digest;
            let mut permissions = fs::metadata(&path).unwrap().permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&path, permissions).unwrap();
            let dir = File::open(temp.path()).unwrap();
            assert_ne!(before_mode, snapshot_package(&dir).unwrap().digest);
        }
        // Empty directories are both entry-budgeted and part of artifact
        // identity because a manifest may declare one as a resource.
        let dir = File::open(temp.path()).unwrap();
        let before_empty_dirs = snapshot_package(&dir).unwrap().digest;
        for index in 0..100 {
            fs::create_dir(temp.path().join(format!("empty-{index}"))).unwrap();
        }
        let dir = File::open(temp.path()).unwrap();
        assert_ne!(before_empty_dirs, snapshot_package(&dir).unwrap().digest);
    }

    async fn route_json(app: axum::Router, uri: &str) -> (StatusCode, Value) {
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let response = app
            .oneshot(
                axum::http::Request::get(uri)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn inspect_and_doctor_http_envelopes_are_exercised_end_to_end() {
        use super::super::tests::{fake_convene_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
        use axum::routing::get;

        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
        let fixture = fixture(true, true);
        let app = axum::Router::new()
            .route("/v1/extensions/{id}/inspect", get(inspect))
            .route("/v1/extensions/{id}/doctor", get(doctor))
            .with_state(fake_convene_state(&fixture.config));

        let (status, body) =
            route_json(app.clone(), "/v1/extensions/example.phase-one/inspect").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], true);
        assert_eq!(body["extension"]["effective"], true);
        assert_eq!(body["extension"]["health"]["probe_run"], false);

        let (status, body) =
            route_json(app.clone(), "/v1/extensions/example.phase-one/doctor").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], true);
        assert_eq!(body["checks"]["package_code_executed"], false);

        let (status, body) = route_json(app.clone(), "/v1/extensions/not-valid/inspect").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_extension_id");

        let (status, body) = route_json(
            app.clone(),
            "/v1/extensions/example.phase-one/inspect?project_id=not-a-uuid",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_project_id");

        let (status, body) = route_json(
            app,
            &format!(
                "/v1/extensions/example.phase-one/inspect?project_id={}",
                Uuid::new_v4()
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "project_not_found");
    }

    /// Trusted, enabled packages with one runnable native service each. Every
    /// executable is a canary that writes `marker`. With `needs_secret` the
    /// service needs a variable that is never set, so a started supervisor
    /// caches a status for it without launching it.
    fn service_packages(ids: &[&str], needs_secret: bool) -> (tempfile::TempDir, PathBuf) {
        let config = fixture_tempdir();
        let root = config.path().join("extensions");
        let marker = config.path().join("PACKAGE_CODE_RAN");
        let (env, secrets, bindings) = if needs_secret {
            (
                vec!["EXAMPLE_ENV"],
                vec!["env:OCEAN_TEST_NEVER_SET_SECRET"],
                json!([{"target_env": "EXAMPLE_ENV", "reference": "env:OCEAN_TEST_NEVER_SET_SECRET"}]),
            )
        } else {
            (Vec::new(), Vec::new(), json!([]))
        };
        let (mut installs, mut grants, mut enabled, mut service_grants) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for id in ids {
            let id_root = root.join("store").join(id);
            let staging = id_root.join("staging");
            create_package(&staging, &marker);
            let manifest = package_manifest()
                .replace(ID, id)
                .replace("network = [\"api.example.com\"]\n", "")
                .replace("env = [\"EXAMPLE_ENV\"]", &format!("env = {env:?}"))
                + &format!("secrets = {secrets:?}\n");
            fs::write(staging.join("ocean-extension.toml"), manifest).unwrap();
            let digest = snapshot_package(&File::open(&staging).unwrap())
                .unwrap()
                .digest;
            fs::rename(&staging, id_root.join(digest_hex(&digest).unwrap())).unwrap();
            installs.push(json!({
                "id": id, "version": VERSION, "digest": digest,
                "source": {"kind": "local-path", "locator": "/tmp/example"}
            }));
            grants.push(json!({
                "id": id, "digest": digest,
                "capabilities": {"env": env, "secrets": secrets}
            }));
            enabled.push(json!({"id": id, "global": true, "projects": []}));
            service_grants.push(json!({
                "id": id, "digest": digest, "service_id": "bridge",
                "native_process_ack": true, "secret_bindings": bindings
            }));
        }
        fs::write(root.join(".state.lock"), "").unwrap();
        for (file, field, rows) in [
            ("installs.json", "installs", installs),
            ("trust.json", "grants", grants),
            ("enabled.json", "extensions", enabled),
            ("service-grants.json", "service_grants", service_grants),
        ] {
            let mut document = json!({"schema_version": 1, "state_revision": 7});
            document[field] = Value::Array(rows);
            write_json(&root.join(file), &document);
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert_eq!(
            read_service_activations(config.path(), &HashSet::new())
                .unwrap()
                .len(),
            ids.len(),
            "every service must be allowed to run"
        );
        (config, marker)
    }

    /// The daemon's own router, so these tests also cover the route mounting.
    fn daemon_router(state: AppState) -> axum::Router {
        crate::app_router(Default::default(), Default::default(), true).with_state(state)
    }

    #[tokio::test]
    async fn list_reports_every_package_from_one_revision() {
        use super::super::tests::{fake_convene_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};

        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
        let (config, marker) = service_packages(&["example.a", "example.b"], false);
        let app = daemon_router(fake_convene_state(&config));

        let (status, body) = route_json(app.clone(), "/v1/extensions").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], true);
        assert_eq!(body["state_revision"], 7);
        let listed = body["extensions"].as_array().unwrap();
        assert_eq!(listed.len(), 2);
        for (row, id) in listed.iter().zip(["example.a", "example.b"]) {
            let (_, inspected) =
                route_json(app.clone(), &format!("/v1/extensions/{id}/inspect")).await;
            assert_eq!(row["extension"], inspected["extension"]);
            assert_eq!(row["extension"]["id"], id);
            assert_eq!(row["extension"]["source"]["kind"], "local-path");
            assert_eq!(row["extension"]["trusted"], true);
            assert_eq!(row["extension"]["enabled"], true);
            assert!(row["extension"]["digest"].is_string());
            assert_eq!(row["runtime"], json!([]));
        }

        // The screens of the clients read it too.
        let read = ocean_core::extensions::read_extensions(200, &body.to_string()).unwrap();
        assert_eq!(read[0].title(), "Phase One");
        assert_eq!(read[0].enabled_in(), "everywhere");
        let view = read[0].view();
        assert_eq!(
            view.state,
            ocean_core::extensions::ExtensionState::NotRunning
        );
        assert_eq!(view.command, "ocean extension inspect example.a");

        let (status, body) = route_json(app.clone(), "/v1/extensions?project_id=nope").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_project_id");
        let uri = format!("/v1/extensions?project_id={}", Uuid::new_v4());
        let (status, body) = route_json(app, &uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "project_not_found");
        assert!(!marker.exists());

        let empty = tempfile::tempdir().unwrap();
        let (status, body) =
            route_json(daemon_router(fake_convene_state(&empty)), "/v1/extensions").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"ok": true, "state_revision": 0, "extensions": []})
        );
        assert!(!empty.path().join("extensions").exists());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_screens_have_words_for_every_reason() {
        use crate::extension_service::RuntimeReason::{self, *};
        use ocean_core::extensions::read_extensions;

        let told = |reason: Option<RuntimeReason>| {
            let row = json!({
                "extension": {
                    "id": ID, "installed": true, "artifact_verified": true,
                    "manifest_valid": true, "compatible": true, "trusted": true,
                    "global_enabled": true, "projects": [],
                    "resources": {"services": [{"id": "bridge"}]},
                },
                "runtime": [{"service_id": "bridge", "state": "unhealthy", "reason": reason}],
            });
            let body = json!({ "extensions": [row] }).to_string();
            read_extensions(200, &body).unwrap()[0].view().reason
        };
        let without_words = told(None);
        for reason in [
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
            UnsupportedPlatform,
        ] {
            assert_ne!(told(Some(reason)), without_words, "{reason:?}");
        }
    }

    #[tokio::test]
    async fn busy_registry_is_retryable_for_list_only() {
        use super::super::tests::{fake_convene_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};

        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
        let fixture = fixture(true, true);
        let app = daemon_router(fake_convene_state(&fixture.config));
        let lock = File::open(fixture.config.path().join("extensions/.state.lock")).unwrap();
        fs2::FileExt::try_lock_exclusive(&lock).unwrap();

        // Inspect and doctor keep the answers they had before the list route.
        let (status, body) =
            route_json(app.clone(), "/v1/extensions/example.phase-one/inspect").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            body,
            json!({"ok": false, "error": "extension_state_unavailable"})
        );
        let (status, body) =
            route_json(app.clone(), "/v1/extensions/example.phase-one/doctor").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({
                "ok": false,
                "extension": null,
                "checks": {
                    "coherent_state": false,
                    "artifact_digest": false,
                    "manifest": false,
                    "trust_binding": false,
                    "enablement": false,
                    "package_code_executed": false
                },
                "diagnostics": [{
                    "severity": "error",
                    "code": "extension_state_busy",
                    "message": "daemon-owned extension state is unavailable or incoherent"
                }]
            })
        );

        let (status, body) = route_json(app.clone(), "/v1/extensions").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body,
            json!({"ok": false, "error": "extension_state_busy", "retryable": true})
        );

        fs2::FileExt::unlock(&lock).unwrap();
        let (status, body) = route_json(app, "/v1/extensions").await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn status_without_a_cached_service_is_empty_and_starts_nothing() {
        use super::super::tests::{fake_convene_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};

        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
        // The package may run, and its supervisor exists but was never started.
        let (config, marker) = service_packages(&["example.a"], false);
        let mut state = fake_convene_state(&config);
        state.extension_supervisor = Some(
            crate::extension_service::ExtensionSupervisor::new_with_lifecycle(Arc::clone(
                &state.extension_lifecycle,
            )),
        );
        let app = daemon_router(state);

        for id in ["example.unknown", "example.a"] {
            let (status, body) =
                route_json(app.clone(), &format!("/v1/extensions/{id}/status")).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(
                body,
                json!({"ok": true, "id": id, "probe_run": false, "services": []})
            );
        }
        let (status, body) = route_json(app, "/v1/extensions/not-valid/status").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_extension_id");
        assert!(!marker.exists());
        assert!(!config.path().join("extensions/state").exists());
    }

    #[tokio::test]
    async fn runtime_status_never_includes_another_package() {
        use super::super::tests::{fake_convene_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};

        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _restore = TestEnvRestore::capture(&["OCEAN_CONFIG_DIR", "OCEAN_MODEL", "OCEAN_YOLO"]);
        let (config, marker) = service_packages(&["example.a", "example.b"], true);
        let mut state = fake_convene_state(&config);
        let supervisor = crate::extension_service::ExtensionSupervisor::new_with_lifecycle(
            Arc::clone(&state.extension_lifecycle),
        );
        supervisor
            .start(config.path().to_path_buf(), HashSet::new())
            .await;
        state.extension_supervisor = Some(Arc::clone(&supervisor));
        let settled = tokio::time::timeout(Duration::from_secs(20), async {
            while supervisor.status_cache().snapshot().len() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(settled.is_ok(), "both packages must reach the status cache");
        let app = daemon_router(state);

        let packages = |runtime: &Value| -> Vec<Value> {
            let rows = runtime.as_array().unwrap();
            rows.iter().map(|row| row["package_id"].clone()).collect()
        };

        let (_, listed) = route_json(app.clone(), "/v1/extensions").await;
        for (index, id) in ["example.a", "example.b"].into_iter().enumerate() {
            let (status, body) =
                route_json(app.clone(), &format!("/v1/extensions/{id}/status")).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(packages(&body["services"]), [id]);
            assert_eq!(packages(&listed["extensions"][index]["runtime"]), [id]);
            for action in ["inspect", "doctor"] {
                let (_, read) =
                    route_json(app.clone(), &format!("/v1/extensions/{id}/{action}")).await;
                assert_eq!(packages(&read["runtime"]), [id], "{action}");
            }
        }
        assert!(!marker.exists());
        supervisor.shutdown().await;
    }

    #[test]
    fn doctor_state_failure_is_structured_and_non_authorizing() {
        let (status, Json(body)) =
            load_error_response(LoadError::State(StateError::RevisionMismatch), true);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], false);
        assert_eq!(body["extension"], Value::Null);
        assert_eq!(
            body["diagnostics"][0]["code"],
            "extension_state_revision_mismatch"
        );
        assert_eq!(body["checks"]["package_code_executed"], false);
    }

    #[test]
    fn validate_resource_id_checks_charset_and_leading_character() {
        for valid in ["a", "0", "service-1", "db_primary_02", "9lives", "a-b_c-0"] {
            assert_eq!(validate_resource_id(valid), Ok(()), "{valid:?}");
        }
        for invalid in [
            "",
            "-leading-dash",
            "_leading_underscore",
            "Uppercase",
            "mixedCase",
            "with.dot",
            "with/slash",
            "with:colon",
            "with space",
            "with\nnewline",
            "café",
        ] {
            assert_eq!(
                validate_resource_id(invalid),
                Err(StateError::InvalidRecord("service-grant")),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn validate_bounded_string_checks_length_bounds_and_control_chars() {
        let exact_ascii = "a".repeat(MAX_STRING_BYTES);
        let over_ascii = "a".repeat(MAX_STRING_BYTES + 1);
        let exact_utf8 = "é".repeat(MAX_STRING_BYTES / 2);
        let over_utf8 = format!("{exact_utf8}a");

        for valid in [
            "a",
            "hello world",
            "café 🚀",
            exact_ascii.as_str(),
            exact_utf8.as_str(),
        ] {
            assert_eq!(
                validate_bounded_string(valid),
                Ok(()),
                "len={}",
                valid.len()
            );
        }
        for invalid in [
            "",
            over_ascii.as_str(),
            over_utf8.as_str(),
            "\0",
            "line1\nline2",
            "tab\there",
            "cr\r",
            "del\x7f",
            "nel\u{0085}",
        ] {
            assert_eq!(
                validate_bounded_string(invalid),
                Err(StateError::InvalidRecord("string")),
                "invalid input len={}",
                invalid.len()
            );
        }
    }
}
