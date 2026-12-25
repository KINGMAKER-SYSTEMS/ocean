//! Workspace-scoped project compatibility and confined instruction reads.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use ocean_skills::files::open_unlinked;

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
        match open_unlinked(path) {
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

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap().join("project");
            fs::create_dir_all(root.join(".git")).unwrap();
            Self { _temp: temp, root }
        }
        fn write(&self, relative: &str, body: impl AsRef<[u8]>) -> PathBuf {
            let path = self.root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
            path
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
}
