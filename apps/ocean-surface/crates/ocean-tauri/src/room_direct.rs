//! Direct, typed mTLS Room bridge. The webview cannot choose a peer or identity.
use ocean_room_client::{Config, Operation, Target};
use parking_lot::Mutex;
use rustls::pki_types::{pem::PemObject, CertificateDer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};
use tauri::Emitter;

const MAX_CONFIG: u64 = 16 * 1024;
const MAX_STREAMS: usize = 4;
const MAX_STREAM_IDS: usize = 2048;

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    target: String,
    server_name: String,
    ca: PathBuf,
    cert: PathBuf,
    key: PathBuf,
    server_pin: String,
    room: String,
    member: String,
    user_id: u64,
}
struct NativeConfig {
    transport: Config,
    room: String,
    member: String,
    user_id: u64,
    source: FileConfig,
    client_pin: [u8; 32],
    authority_id: String,
}

#[derive(PartialEq, Eq)]
struct SelectedConfig {
    source: FileConfig,
    client_pin: [u8; 32],
}

#[cfg(unix)]
fn client_certificate_pin(path: &Path) -> Result<[u8; 32], &'static str> {
    use std::{
        fs::OpenOptions,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "configuration unavailable")?;
    let metadata = file.metadata().map_err(|_| "configuration unavailable")?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o022 != 0
        || metadata.nlink() != 1
        || metadata.len() > 64 * 1024
    {
        return Err("configuration unavailable");
    }
    let mut bytes = Vec::new();
    file.take(64 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "configuration unavailable")?;
    if bytes.len() > 64 * 1024 {
        return Err("configuration unavailable");
    }
    let leaf = CertificateDer::pem_slice_iter(&bytes)
        .next()
        .ok_or("invalid configuration")?
        .map_err(|_| "invalid configuration")?;
    Ok(Sha256::digest(leaf.as_ref()).into())
}
#[cfg(not(unix))]
fn client_certificate_pin(_: &Path) -> Result<[u8; 32], &'static str> {
    Err("configuration unavailable")
}

impl FileConfig {
    fn validate(self) -> Result<NativeConfig, &'static str> {
        let source = self.clone();
        let target = if let Some(path) = self.target.strip_prefix("unix:") {
            let path = PathBuf::from(path);
            if !path.is_absolute() {
                return Err("invalid configuration");
            }
            Target::Unix(path)
        } else {
            let address = self.target.parse().map_err(|_| "invalid configuration")?;
            if !ocean_room_client::valid_address(address) {
                return Err("invalid configuration");
            }
            Target::Tailnet(address)
        };
        if [&self.ca, &self.cert, &self.key]
            .iter()
            .any(|p| !p.is_absolute())
            || self.server_name.is_empty()
            || self.server_name.len() > 253
            || self.server_pin.len() != 64
            || !self.server_pin.bytes().all(|b| b.is_ascii_hexdigit())
            || self.room.is_empty()
            || self.room.len() > 512
            || self.room.trim() != self.room
            || self.member.trim().is_empty()
            || self.member.len() > 512
            || self.user_id == 0
        {
            return Err("invalid configuration");
        }
        let client_pin = client_certificate_pin(&self.cert)?;
        let mut hasher = Sha256::new();
        hasher.update(b"ocean-room-authority-v1\0");
        for value in [
            &self.target,
            &self.server_name,
            &self.server_pin,
            &self.room,
            &self.member,
        ] {
            hasher.update((value.len() as u64).to_be_bytes());
            hasher.update(value.as_bytes());
        }
        hasher.update(self.user_id.to_be_bytes());
        hasher.update(client_pin);
        let authority_id = format!("{:x}", hasher.finalize());
        Ok(NativeConfig {
            transport: Config {
                target,
                server_name: self.server_name,
                ca: self.ca,
                cert: self.cert,
                key: self.key,
                server_pin: self.server_pin,
                client_pin: Some(client_pin),
            },
            room: self.room,
            member: self.member,
            user_id: self.user_id,
            source,
            client_pin,
            authority_id,
        })
    }
}

// Each component is opened relative to the previously opened directory. No
// webview value can choose this path, and symlinks and writable parents fail.
#[cfg(unix)]
fn read_config_from_home(home: &Path) -> Result<Option<NativeConfig>, &'static str> {
    use std::{
        ffi::CString,
        fs::{File, OpenOptions},
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::fs::{MetadataExt, OpenOptionsExt},
        },
    };
    fn check_dir(file: &File) -> Result<(), &'static str> {
        let m = file.metadata().map_err(|_| "configuration unavailable")?;
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
            return Err("configuration unavailable");
        }
        Ok(())
    }
    fn open_at(parent: &File, name: &str, directory: bool) -> Result<Option<File>, &'static str> {
        let name = CString::new(name).map_err(|_| "configuration unavailable")?;
        let flags = libc::O_RDONLY
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | if directory { libc::O_DIRECTORY } else { 0 };
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound {
                return Ok(None);
            }
            return Err("configuration unavailable");
        }
        Ok(Some(unsafe { File::from_raw_fd(fd) }))
    }
    if !home.is_absolute() {
        return Err("configuration unavailable");
    }
    let root = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(home)
        .map_err(|_| "configuration unavailable")?;
    check_dir(&root)?;
    let Some(config) = open_at(&root, ".config", true)? else {
        return Ok(None);
    };
    check_dir(&config)?;
    let Some(ocean) = open_at(&config, "ocean", true)? else {
        return Ok(None);
    };
    check_dir(&ocean)?;
    let Some(file) = open_at(&ocean, "multiplayer-client.json", false)? else {
        return Ok(None);
    };
    let m = file.metadata().map_err(|_| "configuration unavailable")?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || m.nlink() != 1
        || m.len() > MAX_CONFIG
    {
        return Err("configuration unavailable");
    }
    let mut contents = Vec::new();
    file.take(MAX_CONFIG + 1)
        .read_to_end(&mut contents)
        .map_err(|_| "configuration unavailable")?;
    if contents.len() as u64 > MAX_CONFIG {
        return Err("configuration unavailable");
    }
    serde_json::from_slice::<FileConfig>(&contents)
        .map_err(|_| "invalid configuration")?
        .validate()
        .map(Some)
}
#[cfg(not(unix))]
fn read_config_from_home(_: &Path) -> Result<Option<NativeConfig>, &'static str> {
    Ok(None)
}

#[cfg(unix)]
async fn optional_config() -> Result<Option<NativeConfig>, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("configuration unavailable")?;
    tauri::async_runtime::spawn_blocking(move || read_config_from_home(&home))
        .await
        .map_err(|_| "configuration unavailable".to_string())?
        .map_err(str::to_string)
}

#[cfg(not(unix))]
async fn optional_config() -> Result<Option<NativeConfig>, String> {
    Ok(None)
}

async fn selected_config(
    selection: &Mutex<Option<SelectedConfig>>,
    select: bool,
) -> Result<Option<NativeConfig>, String> {
    let current = optional_config().await?;
    bind_selection(selection, select, current)
}

fn bind_selection(
    selection: &Mutex<Option<SelectedConfig>>,
    select: bool,
    current: Option<NativeConfig>,
) -> Result<Option<NativeConfig>, String> {
    let mut selected = selection.lock();
    match (&*selected, current) {
        (None, None) if select => Ok(None),
        (None, Some(config)) if select => {
            *selected = Some(SelectedConfig {
                source: config.source.clone(),
                client_pin: config.client_pin,
            });
            Ok(Some(config))
        }
        (Some(previous), Some(config))
            if previous.source == config.source && previous.client_pin == config.client_pin =>
        {
            Ok(Some(config))
        }
        _ => Err("configuration unavailable".to_string()),
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Request {
    Open {},
    Transcript {
        after_seq: Option<u64>,
    },
    Receipt {
        event_id: String,
    },
    Submit {
        event_id: String,
        body: String,
    },
    Cancel {
        event_id: String,
        body: String,
    },
    Work {
        event_id: String,
        job_id: String,
        repo: String,
        harness: String,
        body: String,
    },
}

#[derive(Serialize)]
pub(crate) struct DirectInfo {
    room: String,
    member: String,
    generation: u32,
    authority_id: String,
}

#[tauri::command]
pub(crate) async fn room_direct_info(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DirectState>,
) -> Result<Option<DirectInfo>, String> {
    crate::daemon_transport::require_main_window(window.label(), "room_direct_window_refused")?;
    let generation = state
        .streams
        .lock()
        .generation
        .ok_or("stream_unavailable")?;
    let Some(config) = selected_config(&state.selection, true).await? else {
        if state.streams.lock().generation != Some(generation) {
            return Err("stream_unavailable".into());
        }
        return Ok(None);
    };
    if state.streams.lock().generation != Some(generation) {
        return Err("stream_unavailable".into());
    }
    Ok(Some(DirectInfo {
        room: config.room,
        member: config.member,
        authority_id: config.authority_id,
        generation,
    }))
}
impl Request {
    fn operation(self, c: &NativeConfig) -> Operation {
        let room = c.room.clone();
        let member = c.member.clone();
        let user_id = c.user_id;
        match self {
            Self::Open {} => Operation::Open { room },
            Self::Transcript { after_seq } => Operation::Transcript { room, after_seq },
            Self::Receipt { event_id } => Operation::Receipt { room, event_id },
            Self::Submit { event_id, body } => Operation::Submit {
                room,
                event_id,
                member,
                user_id,
                body,
            },
            Self::Cancel { event_id, body } => Operation::Cancel {
                room,
                event_id,
                member,
                user_id,
                body,
            },
            Self::Work {
                event_id,
                job_id,
                repo,
                harness,
                body,
            } => Operation::Work {
                room,
                event_id,
                job_id,
                repo,
                harness,
                member,
                user_id,
                body,
            },
        }
    }
}

#[tauri::command]
pub(crate) async fn room_direct_request(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DirectState>,
    request: Request,
) -> Result<Vec<u8>, String> {
    crate::daemon_transport::require_main_window(window.label(), "room_direct_window_refused")?;
    let config = selected_config(&state.selection, false)
        .await?
        .ok_or("configuration unavailable")?;
    let mut response = ocean_room_client::send(&config.transport, request.operation(&config))
        .await
        .map_err(|_| "room_direct_outcome_unknown".to_string())?;
    let mut body = Vec::new();
    while let Some(chunk) = response
        .next_chunk()
        .await
        .map_err(|_| "room_direct_outcome_unknown".to_string())?
    {
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

struct Streams {
    active: HashMap<String, tokio::task::JoinHandle<()>>,
    used: HashSet<String>,
    generation: Option<u32>,
}
impl Default for Streams {
    fn default() -> Self {
        Self {
            active: HashMap::new(),
            used: HashSet::new(),
            generation: Some(0),
        }
    }
}
impl Streams {
    fn reserve(&mut self, id: &str, generation: u32) -> Result<(), String> {
        if self.generation != Some(generation)
            || self.used.len() >= MAX_STREAM_IDS
            || self.active.len() >= MAX_STREAMS
            || !self.used.insert(id.to_string())
        {
            return Err("stream_unavailable".into());
        }
        Ok(())
    }

    fn cancel(&mut self, id: &str) -> Result<Option<tokio::task::JoinHandle<()>>, String> {
        if !self.used.contains(id) && self.used.len() >= MAX_STREAM_IDS {
            return Err("stream_unavailable".into());
        }
        self.used.insert(id.to_string());
        Ok(self.active.remove(id))
    }

    fn retire_page(&mut self) -> Vec<tokio::task::JoinHandle<()>> {
        self.generation = self.generation.and_then(|value| value.checked_add(1));
        let tasks: Vec<_> = self.active.drain().map(|(_, task)| task).collect();
        for task in &tasks {
            task.abort();
        }
        tasks
    }
}
#[derive(Default)]
pub(crate) struct DirectState {
    streams: Arc<Mutex<Streams>>,
    selection: Arc<Mutex<Option<SelectedConfig>>>,
}
/// Retire the old page synchronously before its replacement can emit or start
/// a stream. The detached waiter drains the aborted tasks and their TLS sockets.
pub(crate) fn retire_page(state: &DirectState, label: &str) {
    if label != "main" {
        return;
    }
    let tasks = state.streams.lock().retire_page();
    tauri::async_runtime::spawn(async move {
        for task in tasks {
            let _ = task.await;
        }
    });
}
#[derive(Clone, Serialize)]
struct StreamEvent {
    stream_id: String,
    kind: &'static str,
    bytes: Vec<u8>,
}

#[tauri::command]
pub(crate) async fn room_direct_events_start(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DirectState>,
    stream_id: String,
    generation: u32,
    after_seq: Option<u64>,
) -> Result<(), String> {
    crate::daemon_transport::require_main_window(window.label(), "room_direct_window_refused")?;
    if uuid::Uuid::parse_str(&stream_id)
        .ok()
        .is_none_or(|u| u.to_string() != stream_id)
    {
        return Err("invalid_stream_id".into());
    }
    let mut streams = state.streams.lock();
    streams.reserve(&stream_id, generation)?;
    let (start_tx, start_rx) = tokio::sync::oneshot::channel();
    let registry = state.streams.clone();
    let selection = state.selection.clone();
    let id = stream_id.clone();
    let task = tokio::spawn(async move {
        if start_rx.await.is_err() {
            return;
        }
        let config = match selected_config(&selection, false).await {
            Ok(Some(config)) => config,
            _ => {
                emit_if_active(&window, &registry, &id, "error", Vec::new());
                registry.lock().active.remove(&id);
                return;
            }
        };
        let operation = Operation::Events {
            room: config.room.clone(),
            after_seq,
        };
        let mut response = match ocean_room_client::send(&config.transport, operation).await {
            Ok(r) => r,
            Err(_) => {
                emit_if_active(&window, &registry, &id, "error", Vec::new());
                registry.lock().active.remove(&id);
                return;
            }
        };
        if !emit_if_active(&window, &registry, &id, "open", Vec::new()) {
            registry.lock().active.remove(&id);
            return;
        }
        loop {
            match response.next_chunk().await {
                Ok(Some(chunk)) => {
                    if !emit_if_active(&window, &registry, &id, "data", chunk.to_vec()) {
                        break;
                    }
                }
                Ok(None) => {
                    emit_if_active(&window, &registry, &id, "end", Vec::new());
                    break;
                }
                Err(_) => {
                    emit_if_active(&window, &registry, &id, "error", Vec::new());
                    break;
                }
            }
        }
        registry.lock().active.remove(&id);
    });
    streams.active.insert(stream_id, task);
    let _ = start_tx.send(());
    Ok(())
}
fn emit_if_active(
    window: &tauri::WebviewWindow,
    state: &Arc<Mutex<Streams>>,
    id: &str,
    kind: &'static str,
    bytes: Vec<u8>,
) -> bool {
    emit_if_active_with(state, id, || {
        window
            .emit(
                "room-direct-events",
                StreamEvent {
                    stream_id: id.to_string(),
                    kind,
                    bytes,
                },
            )
            .is_ok()
    })
}
fn emit_if_active_with(state: &Arc<Mutex<Streams>>, id: &str, emit: impl FnOnce() -> bool) -> bool {
    let streams = state.lock();
    streams.active.contains_key(id) && emit()
}
#[tauri::command]
pub(crate) async fn room_direct_events_cancel(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DirectState>,
    stream_id: String,
) -> Result<(), String> {
    crate::daemon_transport::require_main_window(window.label(), "room_direct_window_refused")?;
    if uuid::Uuid::parse_str(&stream_id)
        .ok()
        .is_none_or(|u| u.to_string() != stream_id)
    {
        return Err("invalid_stream_id".into());
    }
    let task = {
        let mut streams = state.streams.lock();
        // A cancel that overtakes its start must fence that start as well.
        streams.cancel(&stream_id)?
    };
    if let Some(task) = task {
        task.abort();
        let _ = task.await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_request_rejects_unrecognized_and_identity_fields() {
        assert!(serde_json::from_str::<Request>(r#"{"kind":"open","room":"attacker"}"#).is_err());
        assert!(
            serde_json::from_str::<Request>(r#"{"kind":"url","url":"https://example.com"}"#)
                .is_err()
        );
    }
    #[test]
    fn cancelling_before_start_fences_the_stream_id() {
        let mut streams = Streams::default();
        assert!(streams.cancel("stream").unwrap().is_none());
        assert!(streams.reserve("stream", 0).is_err());
        assert!(streams.reserve("other", 0).is_ok());
        assert!(streams.reserve("other", 0).is_err());
    }
    #[tokio::test]
    async fn reload_aborts_drains_and_fences_old_page_and_cancelled_emissions() {
        struct DropNotice(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for DropNotice {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }
        let streams = Arc::new(Mutex::new(Streams::default()));
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (drop_tx, drop_rx) = tokio::sync::oneshot::channel();
        streams.lock().reserve("old", 0).unwrap();
        let task = tokio::spawn(async move {
            let _notice = DropNotice(Some(drop_tx));
            let _ = ready_tx.send(());
            std::future::pending::<()>().await;
        });
        streams.lock().active.insert("old".into(), task);
        ready_rx.await.unwrap();
        let mut emitted = 0;
        assert!(emit_if_active_with(&streams, "old", || {
            emitted += 1;
            true
        }));
        let tasks = streams.lock().retire_page();
        assert!(!emit_if_active_with(&streams, "old", || {
            emitted += 1;
            true
        }));
        for task in tasks {
            assert!(task.await.unwrap_err().is_cancelled());
        }
        assert!(drop_rx.await.is_ok());
        assert_eq!(emitted, 1);
        assert!(streams.lock().reserve("delayed-old", 0).is_err());
        assert!(streams.lock().reserve("new", 1).is_ok());
        let task = tokio::spawn(std::future::pending::<()>());
        streams.lock().active.insert("new".into(), task);
        assert!(!emit_if_active_with(&streams, "new", || false));
        let task = streams.lock().cancel("new").unwrap().unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(!emit_if_active_with(&streams, "new", || {
            emitted += 1;
            true
        }));
        assert_eq!(emitted, 1);
    }
    #[cfg(unix)]
    #[test]
    fn config_requires_owner_only_file_and_nofollow_components() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        assert!(read_config_from_home(dir.path()).unwrap().is_none());
        let config = dir.path().join(".config");
        let ocean = config.join("ocean");
        std::fs::create_dir(&config).unwrap();
        std::fs::create_dir(&ocean).unwrap();
        let file = ocean.join("multiplayer-client.json");
        let cert = dir.path().join("cert.pem");
        std::fs::write(
            &cert,
            "-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        let json = serde_json::json!({"target":"100.108.56.88:8444","server_name":"node.test","ca":"/ca","cert":cert,"key":"/key","server_pin":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","room":"r","member":"m","user_id":1});
        std::fs::write(&file, json.to_string()).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let selection = Mutex::new(None);
        assert!(
            bind_selection(&selection, true, read_config_from_home(dir.path()).unwrap())
                .unwrap()
                .is_some()
        );
        assert!(bind_selection(
            &selection,
            false,
            read_config_from_home(dir.path()).unwrap()
        )
        .unwrap()
        .is_some());
        assert!(bind_selection(&selection, true, None).is_err());
        std::fs::write(
            &cert,
            "-----BEGIN CERTIFICATE-----\nBAUG\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        assert!(
            bind_selection(&selection, true, read_config_from_home(dir.path()).unwrap()).is_err()
        );
        std::fs::write(
            &cert,
            "-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        let mut other = json.clone();
        other["room"] = serde_json::json!("other");
        std::fs::write(&file, other.to_string()).unwrap();
        assert!(
            bind_selection(&selection, true, read_config_from_home(dir.path()).unwrap()).is_err()
        );
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_config_from_home(dir.path()).is_err());
        std::fs::remove_file(&file).unwrap();
        symlink("/etc/passwd", &file).unwrap();
        assert!(read_config_from_home(dir.path()).is_err());
    }
}
