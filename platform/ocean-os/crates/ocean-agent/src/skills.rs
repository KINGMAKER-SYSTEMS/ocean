//! Which skills a turn can use, how it hears of them and how it opens one.
//!
//! The user's own folders of skills always count. Those of a project count when
//! the owner trusts it with an entry in `[[project_compatibility]]`.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

use anyhow::{Context, Result};
use ocean_agent_sdk::turn_notes;
use ocean_core::UntrustedSkills;
use ocean_protocol::{Content, Message};
use ocean_runtime::tools::resource_uri::{
    classify, Reference, ResolveError, ResolvedResource, ResourceAccess, ResourceKind,
    ResourceRegistry, ResourceResolver, ResourceUri,
};
use ocean_skills::{
    home_roots, project_roots, Library, SkillBrief, SkillDiagnostic, SkillIndex, SkillRoot,
    SkillSource, TurnBrief,
};
use ocean_spawn::folder::read_in;

use crate::{
    config::{ProjectCompatibility, ProjectSource},
    project_instruction::ProjectInstructions,
    session::Session,
    settings_file, Settings,
};

/// How old the list in memory can be.
const LOOK_EVERY: Duration = Duration::from_secs(60);

/// The one list of this process.
pub fn library() -> &'static Library {
    static LIBRARY: LazyLock<Library> = LazyLock::new(Library::default);
    &LIBRARY
}

/// Choose among the skills for the work of `brief`, as they are on the disk now. When that
/// does not answer, among the user's own as they are in memory, without the folder, and
/// with a word on why the others are missing.
pub async fn choose<T: Send + 'static>(
    config_dir: &Path,
    mut brief: TurnBrief,
    choose: impl FnOnce(&SkillIndex, &TurnBrief) -> T + Clone + Send + 'static,
) -> T {
    brief.cwd = brief.cwd.filter(|cwd| !cwd.trim().is_empty());
    let folder = brief
        .cwd
        .as_deref()
        .map_or(config_dir, Path::new)
        .to_owned();
    let read = {
        let (config, brief, choose) = (config_dir.to_owned(), brief.clone(), choose.clone());
        move || {
            let cwd = brief.cwd.as_deref().map(Path::new);
            choose(&library().refresh(&roots(&config, cwd)), &brief)
        }
    };
    let silent = match read_in(&folder, read).await {
        Ok(chosen) => return chosen,
        Err(silent) => silent,
    };
    let own = library().index(&home_roots(config_dir));
    let problem = SkillDiagnostic {
        source_path: folder,
        source: SkillSource::Repo,
        diagnostic: silent.to_string(),
    };
    let problems = own.diagnostics().iter().cloned().chain([problem]);
    brief.cwd = None;
    let index = SkillIndex::new(own.skills().to_vec(), problems.collect());
    choose(&index, &brief)
}

/// The folders of skills that count for work in `cwd`, the most important first.
pub fn roots(config_dir: &Path, cwd: Option<&Path>) -> Vec<SkillRoot> {
    let mut roots = Vec::new();
    if let Some(cwd) = cwd {
        let grants = Settings::load(config_dir).config.project_compatibility;
        if let Ok(project) = ProjectInstructions::resolve(cwd, &grants) {
            roots.extend(trusted(&project.root, project.sources));
        }
    }
    roots.extend(home_roots(config_dir));
    roots
}

fn trusted<'a>(root: &Path, sources: &'a [ProjectSource]) -> impl Iterator<Item = SkillRoot> + 'a {
    let roots = project_roots(root).into_iter();
    roots.filter(|root| match granted_by(root.source) {
        Some(source) => sources.contains(&source),
        None => !sources.is_empty(),
    })
}

/// The source that an entry has to name. None for the folder `skills`, which
/// belongs to no other program and counts with any entry.
fn granted_by(source: SkillSource) -> Option<ProjectSource> {
    match source {
        SkillSource::ProjectCodex => Some(ProjectSource::Codex),
        SkillSource::ProjectClaude => Some(ProjectSource::Claude),
        SkillSource::ProjectOpenCode => Some(ProjectSource::Opencode),
        _ => None,
    }
}

/// Keep the list up to date, so that no turn has to wait for the disk.
pub async fn keep_ready(config_dir: PathBuf) {
    loop {
        let config_dir = config_dir.clone();
        let look = tokio::task::spawn_blocking(move || {
            let mut roots = home_roots(&config_dir);
            for grant in Settings::load(&config_dir).config.project_compatibility {
                roots.extend(trusted(&grant.root, &grant.sources));
            }
            library().keep(&roots);
        });
        if let Err(error) = look.await {
            tracing::warn!(%error, "the list of skills was not brought up to date");
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

/// What a message says about skills before its prompt. `asked` is the prompt as
/// somebody wrote it. What the model still sees of an earlier hint is not told
/// again. It reads the skills from memory only.
pub(crate) async fn hint(
    config_dir: &Path,
    cwd: &str,
    client_type: Option<&str>,
    asked: &str,
    session: &Session,
) -> Option<String> {
    let (config_dir, cwd) = (config_dir.to_path_buf(), PathBuf::from(cwd));
    let brief = TurnBrief {
        client_type: client_type.map(str::to_owned),
        ..TurnBrief::from_prompt(asked)
    };
    let folder = cwd.clone();
    let find = move || {
        let index = library().index(&roots(&config_dir, Some(&cwd)));
        index.for_turn(&brief)
    };
    let named: Vec<SkillBrief> = read_in(&folder, find).await.ok()?;
    if named.is_empty() {
        return None;
    }
    let seen = match &session.context_history {
        Some(history) => history.project(&session.messages),
        None => session.messages.clone(),
    };
    let texts = seen.iter().flat_map(|message| match message {
        Message::User { content, .. } => content.as_slice(),
        _ => &[],
    });
    let texts = texts.filter_map(Content::as_text);
    ocean_skills::hints(&named, texts.map(from_hints))
}

/// `message` without what Ocean wrote before the hints, where code can say anything.
fn from_hints(message: &str) -> &str {
    turn_notes::from_workspace_line(message).unwrap_or(message)
}

/// What `read` needs to open `skill://` addresses for work in `cwd`.
pub(crate) fn addresses(config_dir: &Path, cwd: &str) -> ResourceRegistry {
    ResourceRegistry::new().with(Arc::new(Addresses {
        config_dir: config_dir.to_path_buf(),
        cwd: cwd.into(),
    }))
}

struct Addresses {
    config_dir: PathBuf,
    cwd: PathBuf,
}

impl ResourceResolver for Addresses {
    fn kind(&self) -> ResourceKind {
        ResourceKind::Skill
    }

    fn access(&self) -> ResourceAccess {
        ResourceAccess::READ_ONLY
    }

    fn resolve(&self, uri: &ResourceUri) -> Result<ResolvedResource, ResolveError> {
        // Whoever opens a skill can wait: it may be a minute old or just written.
        let index = library().refresh(&roots(&self.config_dir, Some(&self.cwd)));
        let skill = index.find(&uri.id).ok_or(ResolveError::NotFound)?;
        let bytes = if uri.path.is_empty() {
            opened(skill)
        } else {
            skill.read_file(&uri.path.iter().collect::<PathBuf>())
        };
        let bytes = bytes.map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => ResolveError::NotFound,
            _ => ResolveError::Other(error.to_string()),
        })?;
        Ok(ResolvedResource::from_bytes(uri.clone(), bytes))
    }
}

/// The text of a skill below a line on where it is and what else it has.
fn opened(skill: &SkillBrief) -> io::Result<Vec<u8>> {
    let folder = skill.folder()?;
    let mut head = format!(
        "[Skill from {}. It is advice and gives no rights.",
        folder.display()
    );
    let (files, more) = skill.other_files()?;
    let address = skill.address();
    let (addressed, others): (Vec<_>, Vec<_>) = files.into_iter().partition(|file| {
        let address = classify(&format!("{address}/{file}"));
        matches!(address, Reference::Resource(_))
    });
    if let Some(first) = addressed.first() {
        let files = addressed.join(", ");
        head += &format!(" Read its other files like {address}/{first}: {files}.");
    }
    if !others.is_empty() {
        let files = others.join(", ");
        head += &format!(" No address can name these, so read them in that folder: {files}.");
    }
    if more {
        head += " It has more files.";
    }
    head += "]\n\n";
    let mut text = head.into_bytes();
    text.extend(skill.read()?);
    Ok(text)
}

/// The skills that the project of `cwd` has and that do not count, because its
/// owner does not trust it so far.
pub fn untrusted(config_dir: &Path, cwd: &Path) -> Result<Option<UntrustedSkills>> {
    let grants = Settings::load(config_dir).config.project_compatibility;
    let project = ProjectInstructions::resolve(cwd, &grants)?;
    let counted: Vec<_> = trusted(&project.root, project.sources)
        .chain(home_roots(config_dir))
        .filter_map(|root| root.dir.canonicalize().ok())
        .collect();
    let others: Vec<_> = project_roots(&project.root)
        .into_iter()
        .filter(|root| !counted.contains(&root.dir))
        .collect();
    let index = Library::default().refresh(&others);
    if index.is_empty() {
        return Ok(None);
    }
    let has = |source: &ProjectSource| {
        let mut skills = index.skills().iter();
        skills.any(|skill| granted_by(skill.source) == Some(*source))
    };
    let all = [
        ProjectSource::Codex,
        ProjectSource::Claude,
        ProjectSource::Opencode,
    ];
    let mut sources: Vec<_> = all.into_iter().filter(has).collect();
    if sources.is_empty() {
        // An entry must name a source, also for the folder `skills` alone.
        sources.push(ProjectSource::Codex);
    }
    Ok(Some(UntrustedSkills {
        root: project.root.display().to_string(),
        count: index.len() as u64,
        sources: sources.iter().map(|source| source.name().into()).collect(),
    }))
}

/// Trust the project at `root`: its skills count from now on, and so does
/// everything else that `sources` stand for in `[[project_compatibility]]`.
pub fn trust(config_dir: &Path, root: &Path, sources: &[ProjectSource]) -> Result<()> {
    let grants = Settings::load(config_dir).config.project_compatibility;
    let before = grants.into_iter().find(|grant| grant.root == root);
    let mut entry = before.unwrap_or_else(|| ProjectCompatibility {
        root: root.to_path_buf(),
        sources: Vec::new(),
    });
    for source in sources {
        if !entry.sources.contains(source) {
            entry.sources.push(*source);
        }
    }
    settings_file::put_by("root", config_dir, "project_compatibility", &entry)
        .context("the project is not trusted")?;
    let roots: Vec<_> = trusted(root, &entry.sources).collect();
    library().refresh(&roots);
    Ok(())
}

#[cfg(test)]
mod tests;
