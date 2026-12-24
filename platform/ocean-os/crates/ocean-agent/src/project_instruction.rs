//! Workspace-scoped project compatibility and confined instruction reads.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};

use crate::config::{ProjectCompatibility, ProjectSource};

pub(crate) struct ProjectInstructions<'a> {
    pub(crate) root: PathBuf,
    cwd: PathBuf,
    pub(crate) sources: &'a [ProjectSource],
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
            Some(ProjectSource::Opencode) => "OpenCode project file",
        };
        self.open_confined(path, source)
    }

    pub(crate) fn open_confined(
        &self,
        path: &Path,
        source: &'static str,
    ) -> Result<Option<InstructionFile>> {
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
    pub(crate) fn size(&self) -> Result<u64> {
        Ok(self.file.metadata()?.len())
    }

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
    // Preserve forbidden whitespace controls so snapshot validation sees them.
    let text = text.trim_matches(|c: char| {
        c.is_whitespace() && (!c.is_control() || matches!(c, '\n' | '\r' | '\t'))
    });
    Ok((text.to_owned(), truncated))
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

/// Discover only granted project skill manifests, using the same workspace
/// boundary as project instructions. No home settings or executable assets.
pub fn project_skill_markdown(
    cwd: &Path,
    config_dir: &Path,
) -> Vec<(ProjectSource, PathBuf, String)> {
    let result = (|| -> Result<_> {
        let config = crate::config::DaemonConfig::load(config_dir)?;
        let workspace = ProjectInstructions::resolve(cwd, &config.project_compatibility)?;
        let mut files = Vec::new();
        for (source, relative) in [
            (ProjectSource::Codex, ".agents/skills"),
            (ProjectSource::OpenCode, ".opencode/skills"),
            (ProjectSource::Claude, ".claude/skills"),
        ] {
            if !workspace.sources.contains(&source) {
                continue;
            }
            let dir = workspace.root.join(relative);
            // Refuse redirected roots before enumerating directory entries.
            match dir.canonicalize() {
                Ok(canonical) if canonical == dir => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                _ => {
                    tracing::warn!(?source, path = ?dir, "project skill root is not confined");
                    continue;
                }
            }
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(_) => {
                    tracing::warn!(?source, path = ?dir, "cannot enumerate project skills");
                    continue;
                }
            };
            for entry in entries.flatten() {
                let path = entry.path().join("SKILL.md");
                // Only the manifest is opened, never scripts or adjacent files.
                match workspace.open(Some(source), &path).and_then(|file| {
                    file.map(|file| {
                        let mut bytes = Vec::new();
                        file.file.take(64 * 1024 + 1).read_to_end(&mut bytes)?;
                        anyhow::ensure!(bytes.len() <= 64 * 1024, "skill exceeds byte limit");
                        Ok::<_, anyhow::Error>(String::from_utf8(bytes)?)
                    })
                    .transpose()
                }) {
                    Ok(Some(body)) => files.push((source, path, body)),
                    Ok(None) => {}
                    _ => tracing::warn!(
                        ?source,
                        ?path,
                        "project skill is unreadable, linked, or exceeds 64 KiB"
                    ),
                }
            }
        }
        files.sort_by(|a, b| a.1.cmp(&b.1));
        Ok(files)
    })();
    result.unwrap_or_else(|_| {
        tracing::warn!("project skill compatibility configuration or workspace is invalid");
        Vec::new()
    })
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
    let mut incomplete = Vec::new();
    for (source, folder) in [
        (ProjectSource::Codex, ".agents/skills"),
        (ProjectSource::Opencode, ".opencode/skills"),
        (ProjectSource::Claude, ".claude/skills"),
    ] {
        if !project.sources.contains(&source) {
            continue;
        }
        let dir = project.root.join(folder);
        let entries = match dir.canonicalize() {
            // Missing optional source directories are complete empty listings.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Ok(path) if path == dir => fs::read_dir(&dir)
                .and_then(|entries| entries.take(257).collect::<io::Result<Vec<_>>>()),
            _ => Err(io::Error::other("unconfined project skill directory")),
        };
        // One incomplete source can hide a duplicate of ANY project candidate.
        // Keep only source diagnostics if any granted listing is incomplete.
        let entries = match entries {
            Ok(entries) if entries.len() <= 256 => entries,
            _ => {
                incomplete.push(ProjectSkillFile {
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
    if !incomplete.is_empty() {
        files = incomplete;
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

#[cfg(test)]
mod project_skill_tests {
    use super::*;

    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        grants: Vec<ProjectCompatibility>,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap().join("project");
            fs::create_dir_all(root.join(".git")).unwrap();
            let config = temp.path().canonicalize().unwrap().join("config");
            fs::create_dir_all(&config).unwrap();
            fs::write(config.join("ocean.toml"), format!(
                "[[project_compatibility]]\nroot = {:?}\nsources = [\"codex\", \"opencode\", \"claude\"]\n", root.to_str().unwrap()
            )).unwrap();
            let grants = crate::config::DaemonConfig::load(&config)
                .unwrap()
                .project_compatibility;
            Self {
                _temp: temp,
                root,
                grants,
            }
        }
        fn write(&self, relative: &str, body: impl AsRef<[u8]>) -> PathBuf {
            let path = self.root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
            path
        }
        fn files(&self) -> Vec<ProjectSkillFile> {
            project_skill_files(&self.root, &self.grants)
        }
    }

    #[test]
    fn resolve_and_directories_stop_at_nearest_git_marker() {
        let f = Fixture::new();
        let root = f.root.join("nested");
        f.write("nested/.git", "gitdir: /not-consulted");
        let parent = root.join("src");
        let cwd = parent.join("deep");
        fs::create_dir_all(&cwd).unwrap();

        let instructions = ProjectInstructions::resolve(&cwd, &[]).unwrap();

        assert_eq!(instructions.root, root);
        assert_eq!(
            instructions.directories().collect::<Vec<_>>(),
            [cwd.as_path(), parent.as_path(), root.as_path()]
        );
    }

    #[test]
    fn resolve_uses_cwd_without_git_marker() {
        let temp = tempfile::tempdir().unwrap();
        let temp_path = temp.path().canonicalize().unwrap();
        // If TMPDIR is inside a checkout, use an existing directory above all
        // Git markers so this branch can be tested without writing outside TMPDIR.
        let cwd = temp_path
            .ancestors()
            .filter(|dir| fs::symlink_metadata(dir.join(".git")).is_ok())
            .last()
            .map_or(temp_path.as_path(), |checkout| checkout.parent().unwrap());

        let instructions = ProjectInstructions::resolve(cwd, &[]).unwrap();

        assert_eq!(instructions.root, cwd);
        assert_eq!(instructions.directories().collect::<Vec<_>>(), [cwd]);
    }

    #[test]
    fn open_confined_rejects_paths_outside_workspace_or_with_parent_components() {
        let f = Fixture::new();
        let path = f.write("docs/guide.md", "Project guidance");
        let outside = f.root.parent().unwrap().join("outside.md");
        fs::write(&outside, "Outside the workspace").unwrap();
        let instructions = ProjectInstructions::resolve(&f.root, &[]).unwrap();
        let parent_component = f.root.join("docs/../docs/guide.md");
        assert_eq!(parent_component.canonicalize().unwrap(), path);

        for path in [&outside, &f.root, &parent_component] {
            let error = instructions
                .open_confined(path, "test instruction")
                .err()
                .expect("expected a workspace boundary error");
            assert!(error
                .to_string()
                .ends_with("expected a path inside the workspace"));
        }
    }

    #[test]
    fn open_confined_returns_none_for_missing_file() {
        let f = Fixture::new();
        let instructions = ProjectInstructions::resolve(&f.root, &[]).unwrap();

        assert!(instructions
            .open_confined(&f.root.join("missing.md"), "test instruction")
            .unwrap()
            .is_none());
    }

    #[test]
    fn open_confined_reads_existing_file() {
        let f = Fixture::new();
        let contents = "Project guidance";
        let path = f.write("docs/guide.md", contents);
        let instructions = ProjectInstructions::resolve(&f.root, &[]).unwrap();

        let file = instructions
            .open_confined(&path, "test instruction")
            .unwrap()
            .expect("existing in-root file should open");

        assert_eq!(file.read(contents.len()).unwrap(), (contents.into(), false));
    }

    #[test]
    fn project_skill_sources_and_checkout_grants() {
        let f = Fixture::new();
        for (folder, source) in [
            (".agents", ProjectSource::Codex),
            (".opencode", ProjectSource::Opencode),
            (".claude", ProjectSource::Claude),
        ] {
            let path = f.write(&format!("{folder}/skills/example/SKILL.md"), "# Advisory\n");
            let files = f.files();
            let file = files.iter().find(|file| file.path == path).unwrap();
            assert_eq!(file.source, source);
            assert_eq!(file.markdown.as_deref(), Ok("# Advisory"));
            let grants = [ProjectCompatibility {
                root: f.root.clone(),
                sources: vec![source],
            }];
            assert_eq!(project_skill_files(&f.root, &grants).len(), 1);
        }
        assert!(project_skill_files(&f.root, &[]).is_empty());
        let child = f.root.join("src/deep");
        fs::create_dir_all(&child).unwrap();
        assert_eq!(project_skill_files(&child, &f.grants).len(), 3);
        f.write("src/deep/.git", "gitdir: /not-consulted");
        assert!(project_skill_files(&child, &f.grants).is_empty());
        let own = [ProjectCompatibility {
            root: child.clone(),
            sources: vec![ProjectSource::Codex],
        }];
        f.write("src/deep/.agents/skills/own/SKILL.md", "Own checkout");
        assert_eq!(project_skill_files(&child, &own).len(), 1);
        let other = f.root.parent().unwrap().join("other");
        fs::create_dir_all(other.join(".git")).unwrap();
        assert!(project_skill_files(&other, &f.grants).is_empty());
        let alias = [ProjectCompatibility {
            root: f.root.join("../project"),
            sources: vec![ProjectSource::Codex],
        }];
        assert!(project_skill_files(&f.root, &alias).is_empty());
    }

    #[test]
    fn project_skill_markdown_bounds_and_manifest_only() {
        let f = Fixture::new();
        let path = f.write(
            ".agents/skills/example/SKILL.md",
            "x".repeat(PROJECT_SKILL_BYTES),
        );
        f.write(".agents/skills/example/scripts/run.sh", "never executed");
        f.write(".agents/skills/example/support.md", "not imported");
        f.write(".agents/skills/example/nested/SKILL.md", "not imported");
        assert_eq!(f.files().len(), 1);
        assert_eq!(
            f.files()[0].markdown.as_ref().unwrap().len(),
            PROJECT_SKILL_BYTES
        );
        for bytes in [
            vec![b'x'; PROJECT_SKILL_BYTES + 1],
            vec![0xff],
            b"\0binary".to_vec(),
            b"\x0btrimmed control\x0c".to_vec(),
            "\u{0085}control".as_bytes().to_vec(),
        ] {
            fs::write(&path, bytes).unwrap();
            let files = f.files();
            let error = files[0].markdown.as_ref().unwrap_err();
            assert!(error.starts_with("project skill "));
            assert!(!error.contains("binary"));
        }
        for entry in 0..255 {
            f.write(&format!(".agents/skills/filler-{entry}"), "not a skill");
        }
        fs::write(&path, "valid").unwrap();
        assert_eq!(
            f.files()
                .iter()
                .filter(|file| file.markdown.is_ok())
                .count(),
            1
        );
        f.write(".agents/skills/overflow", "");
        let files = f.files();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, f.root.join(".agents/skills"));
        assert_eq!(
            files[0].markdown.as_ref().unwrap_err(),
            "project skill directory exceeds entry limit or is unreadable"
        );
    }

    fn grant_config(f: &Fixture, sources: &[&str]) -> PathBuf {
        let config = f.root.parent().unwrap().join("config");
        let sources = sources
            .iter()
            .map(|source| format!("{source:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        fs::write(
            config.join("ocean.toml"),
            format!(
                "[[project_compatibility]]\nroot = {:?}\nsources = [{sources}]\n",
                f.root.to_str().unwrap()
            ),
        )
        .unwrap();
        config
    }

    #[test]
    fn project_skill_markdown_empty_without_config_or_grants() {
        let f = Fixture::new();
        f.write(".agents/skills/example/SKILL.md", "# Advisory");
        let missing = f.root.parent().unwrap().join("no-config");
        assert!(project_skill_markdown(&f.root, &missing).is_empty());
        let config = grant_config(&f, &[]);
        assert!(project_skill_markdown(&f.root, &config).is_empty());
        let config = grant_config(&f, &["codex"]);
        assert_eq!(project_skill_markdown(&f.root, &config).len(), 1);
    }

    #[test]
    fn project_skill_markdown_returns_only_granted_sources() {
        let f = Fixture::new();
        let codex = f.write(".agents/skills/one/SKILL.md", "# Codex skill\n");
        f.write(".claude/skills/two/SKILL.md", "# Claude skill");
        f.write(".opencode/skills/three/SKILL.md", "# OpenCode skill");
        let config = grant_config(&f, &["codex"]);
        let skills = project_skill_markdown(&f.root, &config);
        assert_eq!(
            skills,
            vec![(ProjectSource::Codex, codex, "# Codex skill\n".to_owned())]
        );
        let config = grant_config(&f, &["claude", "opencode"]);
        let skills = project_skill_markdown(&f.root, &config);
        let sources: Vec<_> = skills.iter().map(|skill| skill.0).collect();
        assert_eq!(skills.len(), 2);
        assert!(sources.contains(&ProjectSource::Claude));
        assert!(sources.contains(&ProjectSource::Opencode));
        assert!(!sources.contains(&ProjectSource::Codex));
    }

    #[test]
    fn project_skill_markdown_skips_missing_skill_dirs() {
        let f = Fixture::new();
        let claude = f.write(".claude/skills/only/SKILL.md", "# Only");
        let config = grant_config(&f, &["codex", "opencode", "claude"]);
        let skills = project_skill_markdown(&f.root, &config);
        assert_eq!(
            skills,
            vec![(ProjectSource::Claude, claude, "# Only".to_owned())]
        );
    }

    #[cfg(unix)]
    #[test]
    fn project_skill_markdown_refuses_symlinked_skill_root() {
        let f = Fixture::new();
        let external = f.root.parent().unwrap().join("elsewhere");
        fs::create_dir_all(external.join("stolen")).unwrap();
        fs::write(external.join("stolen/SKILL.md"), "secret").unwrap();
        fs::create_dir_all(f.root.join(".agents")).unwrap();
        std::os::unix::fs::symlink(&external, f.root.join(".agents/skills")).unwrap();
        let claude = f.write(".claude/skills/real/SKILL.md", "# Real");
        let config = grant_config(&f, &["codex", "claude"]);
        let skills = project_skill_markdown(&f.root, &config);
        assert_eq!(
            skills,
            vec![(ProjectSource::Claude, claude, "# Real".to_owned())]
        );
    }

    #[cfg(unix)]
    #[test]
    fn project_skill_leaf_and_ancestor_links() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let path = f.write(".agents/skills/example/SKILL.md", "original");
        let outside = f.root.parent().unwrap().join("outside");
        fs::write(&outside, "secret").unwrap();
        fs::remove_file(&path).unwrap();
        symlink(&outside, &path).unwrap();
        assert!(f.files().iter().all(|file| file.markdown.is_err()));
        fs::remove_file(&path).unwrap();
        fs::hard_link(&outside, &path).unwrap();
        assert!(f.files().iter().all(|file| file.markdown.is_err()));
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(f.files().iter().all(|file| file.markdown.is_err()));
        let external = f.root.parent().unwrap().join("external");
        fs::create_dir_all(external.join("linked")).unwrap();
        fs::write(external.join("linked/SKILL.md"), "secret").unwrap();
        symlink(&external, f.root.join(".agents/skills/redirected")).unwrap();
        assert!(f.files().iter().all(|file| file.markdown.is_err()));
        fs::create_dir(f.root.join(".claude")).unwrap();
        symlink(&external, f.root.join(".claude/skills")).unwrap();
        symlink(&external, f.root.join(".opencode")).unwrap();
        assert!(f.files().iter().all(|file| file.markdown.is_err()));
    }
}
