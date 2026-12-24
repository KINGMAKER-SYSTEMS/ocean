use super::query_flag_truthy;
use axum::{extract::Query, http::StatusCode, Json};
use serde_json::json;

/// Expand a leading `~` to `$HOME`. Returns the literal path unchanged when
/// `HOME` is unset or the path doesn't start with `~`.
pub(super) fn expand_tilde(path: &str) -> String {
    expand_tilde_in(path, std::env::var("HOME").ok().as_deref())
}

/// [`expand_tilde`] with the home directory supplied by the caller.
fn expand_tilde_in(path: &str, home: Option<&str>) -> String {
    if path.starts_with("~/") || path == "~" {
        if let Some(home) = home {
            if path == "~" {
                return home.to_string();
            }
            return format!("{}/{}", home, &path[2..]);
        }
    }
    path.to_string()
}

/// Folders under home whose whole contents are private.
const PRIVATE_FOLDERS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".config/gcloud",
    ".config/gh",
    ".config/anthropic",
    ".codex",
    ".claude",
    ".kube",
    ".docker",
    "Library/Keychains",
];

fn fold_case(name: &std::ffi::OsStr) -> String {
    // Upper then lower also folds characters such as `ſ` that a
    // case-insensitive filesystem treats as ASCII letters.
    name.to_string_lossy().to_uppercase().to_lowercase()
}

/// Resolve `path` one component at a time like `canonicalize`, but carry on
/// past components that are missing, including a dangling symlink's target.
/// `visit` sees every location passed through, symlinks before following them.
fn resolve_lossy(
    path: &std::path::Path,
    mut visit: impl FnMut(&std::path::Path),
) -> std::path::PathBuf {
    let owned = |p: &std::path::Path| -> Vec<std::ffi::OsString> {
        p.components().map(|c| c.as_os_str().to_owned()).collect()
    };
    let mut pending = std::collections::VecDeque::from(owned(path));
    let mut resolved = std::path::PathBuf::new();
    // Bounds symlink loops.
    let mut links_left = 40;
    while let Some(part) = pending.pop_front() {
        if part == ".." {
            resolved.pop();
        } else if part != "." {
            resolved.push(&part);
            visit(&resolved);
            if links_left == 0 {
                continue;
            }
            if let Ok(dest) = std::fs::read_link(&resolved) {
                links_left -= 1;
                resolved.pop();
                for part in owned(&dest).into_iter().rev() {
                    pending.push_front(part);
                }
            }
        }
    }
    resolved
}

/// True when `path` starts with every component of `folder`, ignoring case.
fn is_within(path: &std::path::Path, folder: &std::path::Path) -> bool {
    let mut parts = path.components();
    folder.components().all(|expected| {
        parts
            .next()
            .is_some_and(|part| fold_case(part.as_os_str()) == fold_case(expected.as_os_str()))
    })
}

/// [`PRIVATE_FOLDERS`] under one home plus the daemon's config and state
/// folders, as listed and as resolved, so a folder that is itself a symlink is
/// covered.
struct PrivateFolders {
    folders: Vec<std::path::PathBuf>,
    #[cfg(unix)]
    config: std::path::PathBuf,
    /// `(device, inode)` of every file in `config`, read on first need. `None`
    /// when part of the folder could not be read.
    #[cfg(unix)]
    config_files: std::cell::OnceCell<Option<std::collections::HashSet<(u64, u64)>>>,
}

impl PrivateFolders {
    fn under(
        home: Option<&str>,
        config: &std::path::Path,
        state: Option<&std::path::Path>,
    ) -> Self {
        let listed_and_resolved = |folder: &std::path::Path| {
            let listed = std::path::absolute(folder).unwrap_or_else(|_| folder.to_path_buf());
            let resolved = resolve_lossy(&listed, |_| {});
            [listed, resolved]
        };
        let [config, resolved_config] = listed_and_resolved(config);
        let mut folders = vec![config, resolved_config.clone()];
        folders.extend(state.into_iter().flat_map(listed_and_resolved));
        // An unusable home is reported by `resolve_under_home`.
        if let Some(home) = home.and_then(|h| std::fs::canonicalize(h).ok()) {
            let names = PRIVATE_FOLDERS.iter();
            folders.extend(names.flat_map(|name| listed_and_resolved(&home.join(name))));
        }
        Self {
            folders,
            #[cfg(unix)]
            config: resolved_config,
            #[cfg(unix)]
            config_files: Default::default(),
        }
    }

    /// True when `path` is another name for a file in the config folder. The
    /// folder is only walked for a file with more than one link, and such a
    /// file is refused if the walk fails.
    #[cfg(unix)]
    fn is_config_hard_link(&self, path: &std::path::Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        if !meta.is_file() || meta.nlink() < 2 {
            return false;
        }
        self.config_files
            .get_or_init(|| file_ids(&self.config).ok())
            .as_ref()
            .is_none_or(|ids| ids.contains(&(meta.dev(), meta.ino())))
    }

    #[cfg(not(unix))]
    fn is_config_hard_link(&self, _path: &std::path::Path) -> bool {
        false
    }

    /// True when `path`, present or not, resolves to a private folder or into
    /// one. Passing through the inside of one and back out (`..`, or a symlink)
    /// counts too, as the answer would otherwise reveal what exists there.
    fn refuses(&self, path: &std::path::Path) -> bool {
        let Ok(path) = std::path::absolute(path) else {
            return false;
        };
        let mut entered = false;
        let resolved = resolve_lossy(&path, |step| {
            entered |= self.folders.iter().any(|folder| {
                is_within(step, folder) && step.components().count() > folder.components().count()
            });
        });
        entered
            || self
                .folders
                .iter()
                .any(|folder| is_within(&resolved, folder))
    }
}

/// `(device, inode)` of every non-folder under `folder`, never following a
/// symlink. A missing entry is skipped.
#[cfg(unix)]
fn file_ids(folder: &std::path::Path) -> std::io::Result<std::collections::HashSet<(u64, u64)>> {
    use std::os::unix::fs::MetadataExt;
    let missing = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    let mut ids = std::collections::HashSet::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if missing(&e) => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            // `DirEntry::metadata` does not follow symlinks.
            match entry.metadata() {
                Ok(meta) if meta.is_dir() => pending.push(entry.path()),
                Ok(meta) => {
                    ids.insert((meta.dev(), meta.ino()));
                }
                Err(e) if missing(&e) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(ids)
}

/// True when the file name of `path` is one that conventionally holds
/// credentials, so the fs endpoints must neither serve nor list it. Matching is
/// case-insensitive.
fn is_private_path(path: &std::path::Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let name = fold_case(name);
    match name.as_str() {
        ".env.example" | ".env.sample" | ".env.template" => false,
        ".env" | ".netrc" | ".npmrc" | ".pypirc" | ".git-credentials" | "auth.json" => true,
        _ => {
            name.starts_with(".env.")
                || [".pem", ".key", ".p12", ".pfx"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
        }
    }
}

/// True when `child` is exactly `parent` or a direct descendant
/// (`parent/something`), guarding against sibling-prefix attacks like
/// `/home/user2` passing a `/home/user` sandbox check.
pub(super) fn path_is_under(child: &str, parent: &str) -> bool {
    child == parent
        || (child.starts_with(parent) && child.as_bytes().get(parent.len()) == Some(&b'/'))
}

/// Canonicalize `path`, mapping the OS error to a short string suitable for
/// the `error` field of an API response.
pub(super) fn try_canonicalize(path: &str) -> Result<String, String> {
    std::fs::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|e| format!("cannot resolve path: {e}"))
}

/// Structured outcome of resolving an fs-endpoint path against the `$HOME`
/// sandbox. The resolution logic is shared (`resolve_under_home`); each handler
/// maps a variant to its own status code so the security-critical sandbox check
/// lives in exactly one place.
enum FsResolveError {
    /// `$HOME` is unset.
    HomeUnset,
    /// `$HOME` itself cannot be canonicalized (server misconfig).
    HomeUnresolved(String),
    /// The requested path does not exist (canonicalize failed).
    NotFound(String),
    /// The requested path resolves outside `$HOME`.
    OutsideHome { raw: String },
}

impl FsResolveError {
    /// Stable message for the `error` JSON field, matching the wording `fs_dirs`
    /// has always produced.
    fn message(&self) -> String {
        match self {
            Self::HomeUnset => "HOME not set".to_string(),
            Self::HomeUnresolved(e) => format!("cannot resolve HOME: {e}"),
            Self::NotFound(e) => format!("path does not exist: {e}"),
            Self::OutsideHome { raw } => {
                format!("access denied: {raw} is outside home directory")
            }
        }
    }

    /// Status code `fs_dirs` returns for this error (preserved verbatim from
    /// the pre-extraction inline handling).
    fn dirs_status(&self) -> StatusCode {
        match self {
            Self::OutsideHome { .. } => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Status code `fs/file` returns: 403 outside `$HOME`, 404 for a missing
    /// file, 500 for a server-side `$HOME` misconfig.
    fn file_status(&self) -> StatusCode {
        match self {
            Self::OutsideHome { .. } => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

/// Resolve `raw` against the shared `$HOME` sandbox used by the fs endpoints:
/// expand a leading `~`, canonicalize, and require the result to live under
/// `$HOME`. Returns `(home_canonical, target_canonical)` on success, or a
/// structured error each handler maps to its own status code. This is the ONE
/// place the sandbox check is performed — `fs_dirs` and `fs/file` both go
/// through it.
fn resolve_under_home(
    home: Option<&str>,
    raw: &str,
) -> Result<(String, std::path::PathBuf), FsResolveError> {
    let home_raw = home.ok_or(FsResolveError::HomeUnset)?;
    let home_canon = std::fs::canonicalize(home_raw)
        .map_err(|e| FsResolveError::HomeUnresolved(e.to_string()))?;
    let home_canon_str = home_canon.to_string_lossy().to_string();

    let expanded = expand_tilde_in(raw, home);
    let target =
        std::fs::canonicalize(&expanded).map_err(|e| FsResolveError::NotFound(e.to_string()))?;

    let target_str = target.to_string_lossy().to_string();
    if !path_is_under(&target_str, &home_canon_str) {
        return Err(FsResolveError::OutsideHome {
            raw: raw.to_string(),
        });
    }

    Ok((home_canon_str, target))
}

/// Query for `GET /v1/fs/dirs`.
#[derive(Debug, serde::Deserialize)]
pub(super) struct FsDirsQuery {
    /// Path to list subdirectories of. Defaults to `$HOME` when omitted.
    #[serde(default)]
    pub(super) path: Option<String>,
    /// When truthy (`1`/`true`/`yes`/`on`, parsed like the SSE `?all=` flag),
    /// the response also includes `files[]` — the regular files in the
    /// directory (dotfiles INCLUDED; the workspace tree filters client-side).
    /// Defaults off, in which case `files[]` is omitted entirely.
    #[serde(default)]
    pub(super) files: Option<String>,
}

/// `GET /v1/fs/dirs?path=&files=1` — list subdirectories under a path,
/// sandboxed to `$HOME`. Dot-directories are skipped; only directories are
/// returned under `dirs[]` (alphabetical) with `"is_repo"` and `"git_branch"`
/// per entry via a pure filesystem HEAD read. `parent` is the canonical parent
/// directory, `null` at `$HOME` or the filesystem root. With `files=1` the
/// response also gains `files[]` — the regular files in the directory (dotfiles
/// INCLUDED), each `{name, path, size}`, sorted by name; `files[]` is omitted
/// entirely when the flag is unset, so callers that never ask for it see the
/// same body they always have. Private credential files (`is_private_path`),
/// by entry name or symlink target, and anything in or pointing into a
/// [`PRIVATE_FOLDERS`] folder or the daemon's config or state folder, are left
/// out of `files[]`, as are hard links to config files.
pub(super) async fn fs_dirs(Query(q): Query<FsDirsQuery>) -> (StatusCode, Json<serde_json::Value>) {
    fs_dirs_in(
        std::env::var("HOME").ok().as_deref(),
        &ocean_agent::config_dir_from_env(),
        crate::device_actions::state_dir().as_deref(),
        q,
    )
}

fn fs_dirs_in(
    home: Option<&str>,
    config: &std::path::Path,
    state: Option<&std::path::Path>,
    q: FsDirsQuery,
) -> (StatusCode, Json<serde_json::Value>) {
    // Default the path to `$HOME`; `resolve_under_home` reports HomeUnset
    // (→ 500 "HOME not set") when `$HOME` is unset, matching the old behavior.
    let raw = match q.path {
        Some(p) => p,
        None => home.unwrap_or_default().to_string(),
    };

    let (home_canon_str, target) = match resolve_under_home(home, &raw) {
        Ok(v) => v,
        Err(e) => {
            return (
                e.dirs_status(),
                Json(json!({"ok": false, "error": e.message()})),
            );
        }
    };
    let target_str = target.to_string_lossy().to_string();
    let include_files = query_flag_truthy(q.files.as_deref());

    // Parent is null at $HOME or at the filesystem root.
    let parent: Option<String> = if target_str == home_canon_str {
        None
    } else {
        target.parent().and_then(|p| {
            let ps = p.to_string_lossy().to_string();
            if ps.is_empty() {
                None
            } else {
                Some(ps)
            }
        })
    };

    let private_folders = PrivateFolders::under(home, config, state);
    let mut dirs: Vec<serde_json::Value> = Vec::new();
    let mut files: Vec<serde_json::Value> = Vec::new();
    match std::fs::read_dir(&target) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy().to_string();
                let path = entry.path();
                if path.is_dir() {
                    // Dot-directories are skipped (existing behavior).
                    if name_str.starts_with('.') {
                        continue;
                    }
                    let (is_repo, git_branch) = ocean_agent::git_head_info(&path);
                    dirs.push(json!({
                        "name": name_str,
                        "path": path.to_string_lossy().to_string(),
                        "is_repo": is_repo,
                        "git_branch": git_branch,
                    }));
                } else if include_files && path.is_file() {
                    // An entry whose target cannot be resolved is omitted too.
                    if is_private_path(&path)
                        || private_folders.refuses(&path)
                        || private_folders.is_config_hard_link(&path)
                        || std::fs::canonicalize(&path).map_or(true, |t| is_private_path(&t))
                    {
                        continue;
                    }
                    // Regular files — dotfiles INCLUDED; the workspace tree
                    // filters client-side. `size` falls back to 0 if stat fails.
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    files.push(json!({
                        "name": name_str,
                        "path": path.to_string_lossy().to_string(),
                        "size": size,
                    }));
                }
            }
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"ok": false, "error": format!("cannot read directory: {e}")})),
            );
        }
    }

    dirs.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });
    files.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });

    // Build the response; only attach `files[]` when requested so the no-flag
    // body is byte-compatible with the pre-existing shape.
    let mut resp = json!({
        "ok": true,
        "path": target_str,
        "parent": parent,
        "home": home_canon_str,
        "dirs": dirs,
    });
    if include_files {
        resp["files"] = json!(files);
    }
    (StatusCode::OK, Json(resp))
}

/// Query for `GET /v1/fs/file`.
#[derive(Debug, serde::Deserialize)]
pub(super) struct FsFileQuery {
    /// Absolute (or `~`-relative) path of the file to read. Required.
    pub(super) path: String,
}

/// Maximum number of bytes returned in `content`. Reads fetch `cap + 1` bytes
/// so truncation is detectable without a second syscall; `content` is capped at
/// exactly `FS_FILE_CAP` lossy-UTF-8 bytes.
pub(super) const FS_FILE_CAP: usize = 512 * 1024;

/// Number of leading bytes inspected for a NUL when deciding the file is binary.
const FS_FILE_BINARY_SNIFF: usize = 8 * 1024;

/// `GET /v1/fs/file?path=<abs>` — read a (small) file sandboxed to `$HOME`,
/// the same guard `fs_dirs` uses. Returns up to `FS_FILE_CAP` bytes as lossy
/// UTF-8 text; a NUL byte in the first 8 KiB marks the file binary (empty
/// content). The response is a uniform envelope `{path, content, truncated,
/// binary, size, error}` — `error` is `null` on success and the consumer's
/// success predicate is `error.is_none()` (the daemon does NOT send an `ok`
/// field on this route). Errors map to 403 (outside `$HOME`, a private
/// credential file name, anything in a [`PRIVATE_FOLDERS`] folder or the
/// daemon's config or state folder, present or not, or a hard link to a config
/// file) or 404 (missing/unreadable).
pub(super) async fn fs_file(Query(q): Query<FsFileQuery>) -> (StatusCode, Json<serde_json::Value>) {
    fs_file_in(
        std::env::var("HOME").ok().as_deref(),
        &ocean_agent::config_dir_from_env(),
        crate::device_actions::state_dir().as_deref(),
        &q.path,
    )
}

fn fs_file_in(
    home: Option<&str>,
    config: &std::path::Path,
    state: Option<&std::path::Path>,
    raw: &str,
) -> (StatusCode, Json<serde_json::Value>) {
    let refused = || {
        (
            StatusCode::FORBIDDEN,
            Json(fs_file_error_body("access denied: file is private")),
        )
    };
    let private_folders = PrivateFolders::under(home, config, state);
    // The requested name and folder are checked before resolving, so a missing
    // private file answers exactly like a present one.
    if is_private_path(std::path::Path::new(raw))
        || private_folders.refuses(std::path::Path::new(&expand_tilde_in(raw, home)))
    {
        return refused();
    }
    let (_home, target) = match resolve_under_home(home, raw) {
        Ok(v) => v,
        Err(e) => {
            return (e.file_status(), Json(fs_file_error_body(&e.message())));
        }
    };
    // The canonical name catches symlinks and `..`.
    if is_private_path(&target) || private_folders.is_config_hard_link(&target) {
        return refused();
    }
    let target_str = target.to_string_lossy().to_string();

    // Stat first for an honest `size` and a clean 404 when the path is gone.
    let size = match std::fs::metadata(&target) {
        Ok(m) => m.len(),
        Err(e) => {
            return (
                StatusCode::NOT_FOUND,
                Json(fs_file_error_body(&format!("cannot read file: {e}"))),
            );
        }
    };

    // Read up to cap + 1 bytes: the +1 lets us detect truncation precisely.
    let mut bytes = match read_capped(&target, FS_FILE_CAP) {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::NOT_FOUND,
                Json(fs_file_error_body(&format!("cannot read file: {e}"))),
            );
        }
    };
    let truncated = bytes.len() > FS_FILE_CAP;

    // Binary sniff: a NUL anywhere in the first 8 KiB.
    let sniff_end = bytes.len().min(FS_FILE_BINARY_SNIFF);
    let binary = bytes[..sniff_end].contains(&0u8);

    let content = if binary {
        String::new()
    } else {
        if bytes.len() > FS_FILE_CAP {
            bytes.truncate(FS_FILE_CAP);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    };

    (
        StatusCode::OK,
        Json(json!({
            "path": target_str,
            "content": content,
            "truncated": truncated,
            "binary": binary,
            "size": size,
            "error": null,
        })),
    )
}

/// Read at most `cap + 1` bytes of `path`. Returns the bytes actually read
/// (length `0..=cap+1`) so the caller detects truncation via `len > cap`.
fn read_capped(path: &std::path::Path, cap: usize) -> Result<Vec<u8>, std::io::Error> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; cap + 1];
    let n = f.read(&mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

/// Uniform error envelope for `fs_file` — every field the success body carries
/// is present (defaults for the non-error fields) so a single consumer struct
/// deserializes both success and error and keys off `error.is_none()`.
fn fs_file_error_body(message: &str) -> serde_json::Value {
    json!({
        "path": "",
        "content": "",
        "truncated": false,
        "binary": false,
        "size": 0,
        "error": message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_errors_preserve_messages_and_endpoint_statuses() {
        let cases = [
            (
                FsResolveError::OutsideHome {
                    raw: "/other".into(),
                },
                "access denied: /other is outside home directory",
                403,
                403,
            ),
            (
                FsResolveError::NotFound("missing".into()),
                "path does not exist: missing",
                400,
                404,
            ),
            (FsResolveError::HomeUnset, "HOME not set", 500, 500),
            (
                FsResolveError::HomeUnresolved("denied".into()),
                "cannot resolve HOME: denied",
                500,
                500,
            ),
        ];

        for (error, message, dirs, file) in cases {
            assert_eq!(error.message(), message);
            assert_eq!(error.dirs_status().as_u16(), dirs, "{message}");
            assert_eq!(error.file_status().as_u16(), file, "{message}");
        }
    }

    #[test]
    fn file_error_body_has_exact_fields_and_defaults() {
        assert_eq!(
            fs_file_error_body("read failed"),
            json!({
                "path": "",
                "content": "",
                "truncated": false,
                "binary": false,
                "size": 0,
                "error": "read failed",
            })
        );
    }

    #[test]
    fn read_capped_keeps_one_extra_byte_only_when_over_cap() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"abcd").unwrap();

        assert_eq!(read_capped(file.path(), 5).unwrap(), b"abcd");
        assert_eq!(read_capped(file.path(), 4).unwrap(), b"abcd");
        assert_eq!(read_capped(file.path(), 2).unwrap(), b"abc");
    }

    #[test]
    fn read_capped_reports_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let error = read_capped(&dir.path().join("missing"), 4).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn try_canonicalize_returns_canonical_path_for_existing_dir() {
        let dir = tempfile::tempdir().unwrap();
        let expected = std::fs::canonicalize(dir.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(try_canonicalize(dir.path().to_str().unwrap()), Ok(expected));
    }

    #[test]
    fn try_canonicalize_reports_missing_path() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let error = try_canonicalize(missing.to_str().unwrap()).unwrap_err();
        assert!(error.starts_with("cannot resolve path:"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn try_canonicalize_resolves_symlink_to_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let expected = std::fs::canonicalize(&target)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(try_canonicalize(link.to_str().unwrap()), Ok(expected));
    }

    const PRIVATE_NAMES: &[&str] = &[
        ".env",
        ".env.local",
        ".env.production",
        ".netrc",
        ".npmrc",
        ".pypirc",
        ".git-credentials",
        "auth.json",
        "server.pem",
        "server.key",
        "cert.p12",
        "cert.pfx",
        ".ENV",
        ".Env.Local",
        "AUTH.json",
        "Server.PEM",
        ".env.\u{17f}ample.bak",
    ];

    const PUBLIC_NAMES: &[&str] = &[
        ".env.example",
        ".env.sample",
        ".env.template",
        ".ENV.Example",
        "main.rs",
    ];

    fn default_config(home: &std::path::Path) -> std::path::PathBuf {
        home.join(".config/ocean-rs")
    }

    fn file_in(home: &std::path::Path, raw: &str) -> (u16, serde_json::Value) {
        let (status, Json(body)) = fs_file_in(home.to_str(), &default_config(home), None, raw);
        (status.as_u16(), body)
    }

    fn listed_files(home: &std::path::Path) -> Vec<String> {
        let query = FsDirsQuery {
            path: None,
            files: Some("1".into()),
        };
        let (status, Json(body)) = fs_dirs_in(home.to_str(), &default_config(home), None, query);
        assert_eq!(status, StatusCode::OK);
        body["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap().to_string())
            .collect()
    }

    fn refusal() -> (u16, serde_json::Value) {
        (403, fs_file_error_body("access denied: file is private"))
    }

    #[test]
    fn private_names_are_refused_whether_present_or_missing() {
        for name in PRIVATE_NAMES {
            let home = tempfile::tempdir().unwrap();
            let raw = format!("~/{name}");
            assert_eq!(file_in(home.path(), &raw), refusal(), "missing {name}");

            std::fs::write(home.path().join(name), "secret-value").unwrap();
            assert_eq!(file_in(home.path(), &raw), refusal(), "present {name}");
            assert!(listed_files(home.path()).is_empty(), "listed {name}");
        }
    }

    #[test]
    fn templates_and_source_files_are_served_and_listed() {
        for name in PUBLIC_NAMES {
            let home = tempfile::tempdir().unwrap();
            std::fs::write(home.path().join(name), "hello").unwrap();

            let (status, body) = file_in(home.path(), &format!("~/{name}"));
            assert_eq!(status, 200, "{name}");
            assert_eq!(body["content"], "hello", "{name}");
            assert_eq!(body["error"], serde_json::Value::Null, "{name}");
            assert_eq!(listed_files(home.path()), [*name]);
        }
    }

    #[test]
    fn dot_dot_cannot_get_around_the_private_check() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("sub")).unwrap();
        std::fs::write(home.path().join(".env"), "secret-value").unwrap();
        std::fs::write(home.path().join("main.rs"), "hello").unwrap();

        assert_eq!(file_in(home.path(), "~/sub/../.env"), refusal());
        assert_eq!(file_in(home.path(), "~/sub/../main.rs").0, 200);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_judged_by_both_their_name_and_target() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        std::fs::write(root.join(".env"), "secret-value").unwrap();
        std::fs::write(root.join("main.rs"), "hello").unwrap();
        symlink(root.join(".env"), root.join("notes.txt")).unwrap();
        symlink(root.join("main.rs"), root.join("link.key")).unwrap();

        assert_eq!(file_in(root, "~/notes.txt"), refusal());
        assert_eq!(file_in(root, "~/link.key"), refusal());
        assert_eq!(listed_files(root), ["main.rs"]);
    }

    fn write_in(home: &std::path::Path, rel: &str) {
        let path = home.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "secret-value").unwrap();
    }

    fn listed_in(home: &std::path::Path, dir: &str) -> Vec<String> {
        let query = FsDirsQuery {
            path: Some(dir.into()),
            files: Some("1".into()),
        };
        let (status, Json(body)) = fs_dirs_in(home.to_str(), &default_config(home), None, query);
        assert_eq!(status, StatusCode::OK, "{dir}");
        body["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn every_private_folder_is_refused_present_or_missing_in_any_case() {
        for folder in PRIVATE_FOLDERS {
            let home = tempfile::tempdir().unwrap();
            let root = home.path();
            let paths = [
                format!("~/{folder}"),
                format!("~/{folder}/config"),
                format!("~/{folder}/deep/er"),
                format!("~/{}/config", folder.to_uppercase()),
                format!("{}/{folder}/config", root.display()),
            ];
            for raw in &paths[1..] {
                assert_eq!(file_in(root, raw), refusal(), "missing {raw}");
            }

            write_in(root, &format!("{folder}/config"));
            write_in(root, &format!("{folder}/deep/er"));
            for raw in &paths {
                assert_eq!(file_in(root, raw), refusal(), "present {raw}");
            }
            assert!(listed_in(root, &format!("~/{folder}")).is_empty());
            assert!(listed_in(root, &format!("~/{folder}/deep")).is_empty());
        }
    }

    #[test]
    fn dot_dot_cannot_reach_or_probe_a_private_folder() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        write_in(root, ".ssh/sub/config");
        write_in(root, "src/main.rs");

        for raw in [
            "~/src/../.ssh/config",
            "~/nope/../.ssh/config",
            "~/.ssh/sub/../../src/main.rs",
            "~/.ssh/nope/../../src/main.rs",
        ] {
            assert_eq!(file_in(root, raw), refusal(), "{raw}");
        }
        assert_eq!(file_in(root, "~/.ssh/../src/main.rs").0, 200);
    }

    #[test]
    fn look_alike_siblings_stay_readable_and_listed() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        for dir in [
            ".sshfoo",
            ".config/ghx",
            "Library/Keychains-old",
            "src/.ssh",
        ] {
            write_in(root, &format!("{dir}/notes"));
            assert_eq!(file_in(root, &format!("~/{dir}/notes")).0, 200, "{dir}");
            assert_eq!(listed_in(root, &format!("~/{dir}")), ["notes"], "{dir}");
            assert_eq!(file_in(root, &format!("~/{dir}/nope")).0, 404, "{dir}");
        }
    }

    #[test]
    fn the_daemons_log_and_reports_are_refused_and_not_listed() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let config = default_config(root);
        let state = root.join(".local/state/ocean");
        let read = |raw: &str| {
            let (status, Json(body)) = fs_file_in(root.to_str(), &config, Some(&state), raw);
            (status.as_u16(), body)
        };
        for name in ["daemon.log", "daemon.log.1", "hang-20261224T100000Z.txt"] {
            let path = format!(".local/state/ocean/logs/{name}");
            assert_eq!(read(&format!("~/{path}")), refusal(), "missing {name}");
            write_in(root, &path);
            assert_eq!(read(&format!("~/{path}")), refusal(), "present {name}");
        }
        write_in(root, ".local/state/other/a.log");
        assert_eq!(read("~/.local/state/other/a.log").0, 200);

        let query = FsDirsQuery {
            path: Some("~/.local/state/ocean/logs".into()),
            files: Some("1".into()),
        };
        let (status, Json(body)) = fs_dirs_in(root.to_str(), &config, Some(&state), query);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["files"], json!([]));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_into_a_private_folder_are_refused_and_not_listed() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        write_in(root, ".ssh/config");
        write_in(root, "main.rs");
        symlink(root.join(".ssh/config"), root.join("file-link")).unwrap();
        symlink(root.join(".ssh"), root.join("dir-link")).unwrap();
        symlink(".ssh/missing", root.join("dangling")).unwrap();
        symlink(root.join("main.rs"), root.join(".ssh/out")).unwrap();

        for raw in [
            "~/file-link",
            "~/dir-link/config",
            "~/dir-link/missing",
            "~/dangling",
            "~/.ssh/out",
        ] {
            assert_eq!(file_in(root, raw), refusal(), "{raw}");
        }
        assert_eq!(listed_in(root, "~"), ["main.rs"]);
        assert!(listed_in(root, "~/dir-link").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_private_folder_that_is_a_symlink_covers_its_target() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        write_in(root, "vault/ssh/config");
        symlink(root.join("vault/ssh"), root.join(".ssh")).unwrap();
        // Dangling: the target does not exist yet.
        symlink(root.join("vault/aws"), root.join(".aws")).unwrap();
        // A parent of a listed folder is the symlink.
        write_in(root, "dotfiles/gh/hosts.yml");
        symlink(root.join("dotfiles"), root.join(".config")).unwrap();

        for raw in [
            "~/vault/ssh/config",
            "~/vault/ssh/missing",
            "~/vault/aws/missing",
            "~/.ssh/config",
            "~/dotfiles/gh/hosts.yml",
        ] {
            assert_eq!(file_in(root, raw), refusal(), "{raw}");
        }
        assert!(listed_in(root, "~/vault/ssh").is_empty());
        assert!(listed_in(root, "~/dotfiles/gh").is_empty());
    }

    fn config_status(home: &std::path::Path, config: &std::path::Path, raw: &str) -> u16 {
        let (status, Json(body)) = fs_file_in(home.to_str(), config, None, raw);
        if status == StatusCode::FORBIDDEN {
            assert_eq!(body, refusal().1, "{raw}");
        }
        status.as_u16()
    }

    fn config_listing(home: &std::path::Path, config: &std::path::Path, dir: &str) -> Vec<String> {
        let query = FsDirsQuery {
            path: Some(dir.into()),
            files: Some("1".into()),
        };
        let (status, Json(body)) = fs_dirs_in(home.to_str(), config, None, query);
        assert_eq!(status, StatusCode::OK, "{dir}");
        body["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn default_and_custom_config_folders_are_refused_present_or_missing() {
        for folder in [".config/ocean-rs", "custom/ocean-home"] {
            let home = tempfile::tempdir().unwrap();
            let root = home.path();
            let config = root.join(folder);
            let paths = [
                format!("~/{folder}/settings.toml"),
                format!("~/{folder}/sessions/one.json"),
                format!("~/{}/settings.toml", folder.to_uppercase()),
                format!(
                    "~/{folder}/../{}/settings.toml",
                    config.file_name().unwrap().to_str().unwrap()
                ),
                format!("~/nope/../{folder}/settings.toml"),
            ];
            for raw in &paths {
                assert_eq!(config_status(root, &config, raw), 403, "missing {raw}");
            }

            write_in(root, &format!("{folder}/settings.toml"));
            write_in(root, &format!("{folder}/sessions/one.json"));
            write_in(root, "src/main.rs");
            for raw in &paths {
                assert_eq!(config_status(root, &config, raw), 403, "present {raw}");
            }
            assert_eq!(config_status(root, &config, "~/src/main.rs"), 200);
            assert!(config_listing(root, &config, &format!("~/{folder}")).is_empty());
            assert!(config_listing(root, &config, &format!("~/{folder}/sessions")).is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_and_hard_links_to_config_files_are_refused_and_not_listed() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let outside = tempfile::tempdir().unwrap();
        // The configured path is itself a symlink to a folder outside home.
        let config = root.join("ocean-config");
        symlink(outside.path(), &config).unwrap();
        write_in(outside.path(), "settings.toml");
        write_in(outside.path(), "sub/deeper/token");
        std::fs::create_dir(root.join("project")).unwrap();
        let project = root.join("project");
        symlink(config.join("settings.toml"), project.join("soft")).unwrap();
        std::fs::hard_link(outside.path().join("settings.toml"), project.join("hard")).unwrap();
        std::fs::hard_link(
            outside.path().join("sub/deeper/token"),
            project.join("nested"),
        )
        .unwrap();
        symlink(project.join("hard"), project.join("soft-to-hard")).unwrap();
        write_in(root, "project/main.rs");
        std::fs::hard_link(project.join("main.rs"), project.join("copy.rs")).unwrap();

        for name in ["soft", "hard", "nested", "soft-to-hard"] {
            let raw = format!("~/project/{name}");
            assert_eq!(config_status(root, &config, &raw), 403, "{name}");
        }
        for name in ["main.rs", "copy.rs"] {
            let raw = format!("~/project/{name}");
            assert_eq!(config_status(root, &config, &raw), 200, "{name}");
        }
        assert_eq!(
            config_listing(root, &config, "~/project"),
            ["copy.rs", "main.rs"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_config_walk_does_not_follow_symlinked_subfolders() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let config = default_config(root);
        write_in(root, "project/main.rs");
        std::fs::hard_link(root.join("project/main.rs"), root.join("project/copy.rs")).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        std::os::unix::fs::symlink(root.join("project"), config.join("link")).unwrap();

        assert_eq!(config_status(root, &config, "~/project/main.rs"), 200);
    }
}
