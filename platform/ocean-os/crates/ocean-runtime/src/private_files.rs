//! Which files hold credentials. The daemon's file routes refuse them, and the
//! undo record never copies them.

#[cfg(unix)]
use std::collections::HashSet;
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Folders under home whose whole contents are private.
pub const PRIVATE_FOLDERS: &[&str] = &[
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
    ".local/state/ocean",
    "Library/Keychains",
];

fn fold_case(name: &OsStr) -> String {
    // Upper then lower also folds characters such as `ſ` that a
    // case-insensitive filesystem treats as ASCII letters.
    name.to_string_lossy().to_uppercase().to_lowercase()
}

/// Resolve `path` one component at a time like `canonicalize`, but carry on
/// past components that are missing, including a dangling symlink's target.
/// `visit` sees every location passed through, symlinks before following them.
fn resolve_lossy(path: &Path, mut visit: impl FnMut(&Path)) -> PathBuf {
    let owned =
        |p: &Path| -> Vec<OsString> { p.components().map(|c| c.as_os_str().to_owned()).collect() };
    let mut pending = VecDeque::from(owned(path));
    let mut resolved = PathBuf::new();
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
pub fn is_within(path: &Path, folder: &Path) -> bool {
    let mut parts = path.components();
    folder.components().all(|expected| {
        parts
            .next()
            .is_some_and(|part| fold_case(part.as_os_str()) == fold_case(expected.as_os_str()))
    })
}

/// [`PRIVATE_FOLDERS`] under one home plus the daemon's own folders, all as
/// listed and as resolved, so a folder that is itself a symlink is covered.
pub struct PrivateFolders {
    folders: Vec<PathBuf>,
    #[cfg(unix)]
    own: Vec<PathBuf>,
    /// `(device, inode)` of every file in `own`, read on first need. `None`
    /// when part of a folder could not be read.
    #[cfg(unix)]
    own_files: std::sync::OnceLock<Option<HashSet<(u64, u64)>>>,
}

impl PrivateFolders {
    pub fn under(home: Option<&Path>, own: &[PathBuf]) -> Self {
        let mut folders: Vec<_> = own
            .iter()
            .map(|folder| std::path::absolute(folder).unwrap_or_else(|_| folder.clone()))
            .collect();
        let own: Vec<_> = folders
            .iter()
            .map(|folder| resolve_lossy(folder, |_| {}))
            .collect();
        folders.extend_from_slice(&own);
        // An unusable home is for the caller to report.
        if let Some(home) = home.and_then(|h| std::fs::canonicalize(h).ok()) {
            folders.extend(PRIVATE_FOLDERS.iter().flat_map(|name| {
                let listed = home.join(name);
                let resolved = resolve_lossy(&listed, |_| {});
                [listed, resolved]
            }));
        }
        Self {
            folders,
            #[cfg(unix)]
            own,
            #[cfg(unix)]
            own_files: Default::default(),
        }
    }

    /// True when `path` is another name for a file in one of the daemon's own
    /// folders. They are only walked for a file with more than one link, and
    /// such a file is refused if the walk fails.
    #[cfg(unix)]
    pub fn is_own_hard_link(&self, path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        if !meta.is_file() || meta.nlink() < 2 {
            return false;
        }
        self.own_files
            .get_or_init(|| file_ids(&self.own).ok())
            .as_ref()
            .is_none_or(|ids| ids.contains(&(meta.dev(), meta.ino())))
    }

    #[cfg(not(unix))]
    pub fn is_own_hard_link(&self, _path: &Path) -> bool {
        false
    }

    /// The private folders at or below `root`, for a caller that lists `root`
    /// without following links and so can compare names with [`is_within`].
    pub fn below(&self, root: &Path) -> Vec<PathBuf> {
        let mut below = self.folders.clone();
        below.retain(|folder| is_within(folder, root));
        below
    }

    /// True when `path`, present or not, resolves to a private folder or into
    /// one. Passing through the inside of one and back out (`..`, or a symlink)
    /// counts too, as the answer would otherwise reveal what exists there.
    pub fn refuses(&self, path: &Path) -> bool {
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

/// `(device, inode)` of every non-folder under `folders`, never following a
/// symlink. A missing entry is skipped.
#[cfg(unix)]
fn file_ids(folders: &[PathBuf]) -> std::io::Result<HashSet<(u64, u64)>> {
    use std::os::unix::fs::MetadataExt;
    let missing = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    let mut ids = HashSet::new();
    let mut pending = folders.to_vec();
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
/// credentials, so Ocean must neither serve, list nor copy it. Matching is
/// case-insensitive.
pub fn is_private_path(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let name = fold_case(name);
    match name.as_str() {
        ".env.example" | ".env.sample" | ".env.template" => false,
        ".env" | ".netrc" | ".npmrc" | ".pypirc" | ".git-credentials" | "auth.json"
        | "mcp-logins.json" => true,
        _ => {
            name.starts_with(".env.")
                || [".pem", ".key", ".p12", ".pfx"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
        }
    }
}
