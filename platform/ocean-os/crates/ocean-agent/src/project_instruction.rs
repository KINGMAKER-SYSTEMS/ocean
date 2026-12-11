//! Workspace-scoped project compatibility and confined instruction reads.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};

use crate::config::{ProjectCompatibility, ProjectSource};

pub(crate) struct ProjectInstructions<'a> {
    root: PathBuf,
    cwd: PathBuf,
    sources: &'a [ProjectSource],
}

impl<'a> ProjectInstructions<'a> {
    pub(crate) fn resolve(cwd: &Path, grants: &'a [ProjectCompatibility]) -> Result<Self> {
        let cwd = cwd
            .canonicalize()
            .context("resolve turn working directory")?;
        anyhow::ensure!(cwd.is_dir(), "turn working directory is not a directory");

        // A directory checkout and a linked worktree both have a local .git
        // marker. Its presence is a boundary even if the marker is malformed.
        // Never follow it to a common Git directory or consult project records.
        let mut root = cwd.clone();
        for dir in cwd.ancestors() {
            match fs::symlink_metadata(dir.join(".git")) {
                Ok(_) => {
                    root = dir.to_path_buf();
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("inspect workspace boundary"),
            }
        }
        let sources = grants
            .iter()
            .find(|grant| grant.root == root)
            .map_or(&[][..], |grant| grant.sources.as_slice());
        Ok(Self { root, cwd, sources })
    }

    pub(crate) fn directories(&self) -> impl Iterator<Item = &Path> {
        self.cwd
            .ancestors()
            .take_while(|dir| dir.starts_with(&self.root))
    }

    /// Open a regular project file for a subsequent bounded read. A named
    /// compatibility source must be enabled before its path is accessed.
    /// Pass `None` for native Ocean guidance.
    pub(crate) fn open(
        &self,
        source: Option<ProjectSource>,
        path: &Path,
    ) -> Result<Option<InstructionFile>> {
        if source.is_some_and(|source| !self.sources.contains(&source)) {
            return Ok(None);
        }
        let source = match source {
            None => "Ocean AGENTS.md",
            Some(ProjectSource::Codex) => "Codex AGENTS.override.md",
            Some(ProjectSource::Claude) => "Claude CLAUDE.md",
            Some(ProjectSource::Opencode) => "OpenCode project Markdown",
        };
        let relative = path.strip_prefix(&self.root).ok();
        anyhow::ensure!(
            relative.is_some_and(|child| !child.as_os_str().is_empty()
                && child
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))),
            "{source} {path:?}: expected a path inside the workspace"
        );
        match open_regular(path) {
            Ok(file) => Ok(Some(InstructionFile {
                file,
                source,
                path: path.to_path_buf(),
            })),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("{source} {path:?}")),
        }
    }
}

pub(crate) struct InstructionFile {
    file: File,
    pub(crate) source: &'static str,
    pub(crate) path: PathBuf,
}

impl InstructionFile {
    /// Read only enough to fill the byte budget and detect truncation. UTF-8
    /// must be valid through the retained prefix, excluding a cut-off scalar.
    pub(crate) fn read(self, limit: usize) -> Result<(String, bool)> {
        read_prefix(self.file, limit).with_context(|| format!("{} {:?}", self.source, self.path))
    }
}

fn read_prefix(file: File, limit: usize) -> Result<(String, bool)> {
    let mut bytes = Vec::new();
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .context("read instruction file")?;
    let truncated = bytes.len() > limit;
    bytes.truncate(limit);
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()])?
        }
        Err(error) => return Err(error).context("instruction file must be UTF-8"),
    };
    Ok((text.trim().to_owned(), truncated))
}

#[cfg(unix)]
fn open_regular(path: &Path) -> io::Result<File> {
    use rustix::fs::{open, openat, statat, AtFlags, FileType, Mode, OFlags};
    use std::os::unix::fs::MetadataExt;

    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let directory_flags = flags | OFlags::DIRECTORY;
    let mut dir = open("/", directory_flags, Mode::empty())?;
    for part in path.parent().expect("validated file path").components() {
        if let Component::Normal(name) = part {
            dir = openat(&dir, name, directory_flags, Mode::empty())?;
        }
    }

    let name = path.file_name().expect("validated file path");
    let stat = statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
        return Err(io::Error::other("expected a regular file without links"));
    }
    let file = File::from(openat(
        &dir,
        name,
        flags | OFlags::NONBLOCK | OFlags::NOCTTY,
        Mode::empty(),
    )?);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(io::Error::other("expected a regular file without links"));
    }
    Ok(file)
}

#[cfg(windows)]
fn open_regular(path: &Path) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, GetFileType, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_TYPE_DISK,
    };

    // Pin each parent while opening its children. Denying write and delete
    // sharing prevents changing an inspected parent into a junction or moving
    // it aside while the next component is opened.
    let mut parents = Vec::new();
    let ancestors: Vec<_> = path
        .ancestors()
        .take_while(|part| part.has_root())
        .collect();
    for current in ancestors.into_iter().rev() {
        let is_leaf = current == path;
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(current)?;
        let handle = file.as_raw_handle();
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the file owns a live handle and info is writable.
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let is_dir = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other(
                "project instruction paths must not contain reparse points",
            ));
        }
        if !is_leaf && is_dir {
            parents.push(file);
        } else if is_leaf && !is_dir && info.nNumberOfLinks == 1
            // SAFETY: the file still owns the handle.
            && unsafe { GetFileType(handle) } == FILE_TYPE_DISK
        {
            return Ok(file);
        } else {
            return Err(io::Error::other(
                "expected a directory or a regular file without links",
            ));
        }
    }
    Err(io::Error::other("missing project instruction path"))
}

#[cfg(not(any(unix, windows)))]
fn open_regular(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "confined project instruction reads are unavailable",
    ))
}

/// Maximum imported Markdown size; scripts and supporting files are never read.
pub const PROJECT_SKILL_BYTES: usize = 64 * 1024;

/// A bounded, no-follow snapshot from an explicitly granted project source.
#[derive(Debug)]
pub struct ProjectSkillFile {
    pub path: PathBuf,
    pub source: ProjectSource,
    pub markdown: Result<String, String>,
}

/// Resolve exactly the same checkout boundary and operator grants as project
/// instructions. Only immediate `<source>/skills/<skill>/SKILL.md` files count.
pub fn project_skill_files(cwd: &Path, grants: &[ProjectCompatibility]) -> Vec<ProjectSkillFile> {
    let Ok(project) = ProjectInstructions::resolve(cwd, grants) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    let mut incomplete = false;
    for (source, folder) in [
        (ProjectSource::Codex, ".agents/skills"),
        (ProjectSource::Opencode, ".opencode/skills"),
        (ProjectSource::Claude, ".claude/skills"),
    ] {
        if !project.sources.contains(&source) {
            continue;
        }
        let entries = match fs::read_dir(project.root.join(folder)) {
            Ok(entries) => entries.take(257).collect::<io::Result<Vec<_>>>(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => Err(error),
        };
        // Refuse an overflowing/unreadable listing rather than exposing a
        // partial set which could hide an ambiguous name beyond the limit.
        let entries = match entries {
            Ok(entries) if entries.len() <= 256 => entries,
            _ => {
                incomplete = true;
                files.push(ProjectSkillFile {
                    path: project.root.join(folder),
                    source,
                    markdown: Err(
                        "project skill directory exceeds entry limit or is unreadable".to_owned(),
                    ),
                });
                continue;
            }
        };
        for entry in entries {
            let path = entry.path().join("SKILL.md");
            match project.open(Some(source), &path) {
                Ok(None) => {}
                opened => {
                    let markdown = opened
                        .and_then(|file| file.expect("present file").read(PROJECT_SKILL_BYTES))
                        .map_err(|_| "project skill could not be read without links".to_owned())
                        .and_then(|(text, truncated)| {
                            if truncated {
                                Err("project skill exceeds Markdown byte limit".to_owned())
                            } else if text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
                                Err("project skill must contain Markdown text without control bytes".to_owned())
                            } else {
                                Ok(text)
                            }
                        });
                    files.push(ProjectSkillFile {
                        path,
                        source,
                        markdown,
                    });
                }
            }
        }
    }
    if incomplete {
        // Unseen definitions can collide with any other project source.
        // Retain origins and fixed diagnostics without exposing candidates.
        for file in &mut files {
            if file.markdown.is_ok() {
                file.markdown = Err("project skill set is incomplete".to_owned());
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}
