//! A Git repository in which somebody chats is a project, also when nobody
//! registered it. Such a project lives in memory only and is never written to
//! `projects.json`. What is asked of Git is read from its files: a list of
//! chats must not start a program for each folder.

#[cfg(unix)]
use std::time::UNIX_EPOCH;
use std::{
    cmp::Reverse,
    collections::{hash_map::Entry, HashMap, HashSet},
    fs::File,
    io::Read as _,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
};

use ocean_core::{Project, ProjectConfig, ProjectId, SessionSummary};
use uuid::Uuid;

use crate::{paginate_by_id, project, sort_projects_newest_first, AgentRuntime, Page};

/// Far above any `.git/config`, so that no other file fills the memory.
const FILE_LIMIT: u64 = 1024 * 1024;

/// The working copy that a folder belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Checkout {
    /// The top folder of this working copy.
    top: PathBuf,
    /// The main checkout, also for a linked worktree. One of a bare repository has
    /// none and is its own.
    root: PathBuf,
    /// The folder that holds Git's common one: `root`, except for a bare repository.
    holder: PathBuf,
    /// Git's common folder.
    common: PathBuf,
    /// The same for every working copy of one repository.
    id: ProjectId,
}

impl Checkout {
    pub(crate) fn of(folder: &Path) -> Option<Self> {
        let folder = folder.canonicalize().ok()?;
        folder.ancestors().find_map(Self::at)
    }

    /// `top` has to be the top folder of a working copy.
    fn at(top: &Path) -> Option<Self> {
        let state = git_dir(top)?;
        let common = match read_file(&state.join("commondir")) {
            Some(common) => state.join(common.trim()),
            None => state,
        };
        let common = common.canonicalize().ok()?;
        if !common.join("HEAD").is_file() {
            return None;
        }
        let holder = common.parent()?;
        let state = git_dir(holder).and_then(|state| state.canonicalize().ok());
        let is_checkout = state.as_ref() == Some(&common);
        let config = read_file(&common.join("config")).unwrap_or_default();
        let name = origin(&config)
            .and_then(address)
            .unwrap_or_else(|| common.to_string_lossy().into_owned());
        Some(Self {
            top: top.to_owned(),
            root: if is_checkout { holder } else { top }.to_owned(),
            holder: holder.to_owned(),
            common: common.clone(),
            id: Uuid::new_v5(&Uuid::NAMESPACE_URL, name.as_bytes()),
        })
    }

    /// The folders with which somebody can have registered the repository, for
    /// every working copy of it.
    pub(crate) fn homes(&self) -> [&Path; 2] {
        [&self.holder, &self.root]
    }

    /// What stays when the repository is moved, registered or gets another `origin`,
    /// and what one that comes into the same folder later does not get. None where
    /// the disk does not tell when a folder was made.
    #[cfg(unix)]
    pub(crate) fn mark(&self) -> Option<String> {
        use std::os::unix::fs::MetadataExt as _;
        let folder = self.common.metadata().ok()?;
        let made = folder.created().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(format!("{}-{}", folder.ino(), made.as_nanos()))
    }

    /// Windows gives a new folder the age of one with its name that has just gone.
    #[cfg(not(unix))]
    pub(crate) fn mark(&self) -> Option<String> {
        None
    }

    fn project(&self) -> Project {
        let name = self.root.file_name().unwrap_or(self.root.as_os_str());
        Project {
            id: self.id,
            name: name.to_string_lossy().into_owned(),
            workspace_root: self.root.to_string_lossy().into_owned(),
            config: ProjectConfig::default(),
            created_ms: 0,
            updated_ms: 0,
            implicit: true,
        }
    }
}

/// Where Git keeps the state of the working copy with this top folder: `.git`,
/// or the folder that the file `.git` of a worktree or a submodule names.
pub(crate) fn git_dir(top: &Path) -> Option<PathBuf> {
    let dot_git = top.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let link = read_file(&dot_git)?;
    let target = link.lines().next()?.strip_prefix("gitdir:")?.trim();
    (!target.is_empty()).then(|| top.join(target))
}

fn read_file(path: &Path) -> Option<String> {
    // Opening a pipe would wait for its other end.
    if !path.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    let file = File::open(path).ok()?;
    file.take(FILE_LIMIT).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The address of `origin` in the text of a Git configuration.
fn origin(config: &str) -> Option<&str> {
    let mut lines = config.lines().map(str::trim);
    lines.find(|line| *line == r#"[remote "origin"]"#)?;
    lines
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("url"))
        .map(|(_, url)| url.trim())
}

/// Host and path of a repository, the same for every way to write its address.
/// `None` for one on this disk, which is known by its folder.
fn address(url: &str) -> Option<String> {
    let (host, path) = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?,
        None => url
            .split_once(':')
            .filter(|(host, _)| !host.contains('/'))?,
    };
    let host = host.rsplit('@').next()?.to_lowercase();
    let path = path.trim_matches('/').to_lowercase();
    let path = path.strip_suffix(".git").unwrap_or(&path);
    (!host.is_empty() && !path.is_empty()).then(|| format!("{host}/{path}"))
}

/// A folder of a chat, as it was when somebody looked.
#[derive(Debug, Clone)]
struct Place {
    /// Without links. As the chat names it when it does not exist.
    real: PathBuf,
    /// None when it is in no repository.
    checkout: Option<Checkout>,
}

/// What is known about the folders of the chats.
#[derive(Debug, Default)]
pub(crate) struct GitProjects(Mutex<Known>);

#[derive(Debug, Default)]
struct Known {
    /// By the folder as a chat names it. Read once and kept; see
    /// [`GitProjects::read`].
    places: HashMap<String, Place>,
    /// What [`ProjectIndex::unregistered`] found last.
    projects: HashMap<ProjectId, Project>,
}

impl GitProjects {
    /// Never hold this while the disk is asked: one that does not answer would
    /// stop everybody.
    fn known(&self) -> MutexGuard<'_, Known> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self, folder: &str) -> Place {
        let real = Path::new(folder).canonicalize();
        let real = real.unwrap_or_else(|_| folder.into());
        let place = Place {
            checkout: Checkout::of(&real),
            real,
        };
        self.known().places.insert(folder.into(), place.clone());
        place
    }

    /// The repositories of all folders that somebody asked about, also those that no
    /// chat ran in.
    pub(crate) fn seen(&self) -> Vec<Project> {
        let known = self.known();
        let checkouts = known.places.values().flat_map(|place| &place.checkout);
        checkouts.map(Checkout::project).collect()
    }

    fn kept(&self, folder: &str) -> Place {
        let kept = self.known().places.get(folder).cloned();
        kept.unwrap_or_else(|| self.read(folder))
    }
}

/// Whose notes a chat uses.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct NoteProject {
    pub(crate) id: ProjectId,
    /// Names the chats that keep their notes together when their project becomes another
    /// one. All of them must have the same project at any time. It is the mark of the
    /// repository when the project stands for all of it. A project of one folder in it,
    /// of one worktree or of a folder above is named as well.
    pub(crate) place: Option<String>,
}

/// Answers which project a folder belongs to, for many folders from one reading
/// of `projects.json`.
pub struct ProjectIndex<'a> {
    registered: HashMap<String, Project>,
    git: &'a GitProjects,
    /// See [`Self::registered_copy`].
    copies: OnceLock<HashMap<ProjectId, HashSet<ProjectId>>>,
}

impl ProjectIndex<'_> {
    /// The project registered for this folder or for the nearest one above it in the
    /// same working copy, else for its main checkout, else for the nearest folder
    /// above. Otherwise the repository itself.
    pub fn project_of(&self, folder: &str) -> Option<Project> {
        if let Some(project) = self.registered.get(folder) {
            return Some(project.clone());
        }
        let place = self.git.kept(folder);
        match self.registered_for(&place) {
            Some((_, project)) => Some(project.clone()),
            None => Some(place.checkout?.project()),
        }
    }

    /// With the folder that it is registered for.
    fn registered_for<'p>(&self, place: &'p Place) -> Option<(&'p Path, &Project)> {
        let Place { real, checkout } = place;
        let is_inside = |folder: &&Path| {
            let checkout = checkout.as_ref();
            checkout.is_some_and(|checkout| folder.starts_with(&checkout.top))
        };
        let inside = real.ancestors().take_while(is_inside);
        let homes = checkout.iter().flat_map(Checkout::homes);
        let mut folders = inside.chain(homes).chain(real.ancestors());
        folders.find_map(|folder| {
            let project = self.registered.get(&*folder.to_string_lossy())?;
            Some((folder, project))
        })
    }

    fn notes_of(&self, folder: &str) -> Option<NoteProject> {
        let place = self.git.kept(folder);
        let registered = self.registered_for(&place);
        let Some(checkout) = &place.checkout else {
            let (_, project) = registered?;
            return Some(NoteProject {
                id: project.id,
                place: Some(project.id.to_string()),
            });
        };
        let mark = checkout.mark();
        Some(match registered {
            Some((at, project)) if at != checkout.holder => NoteProject {
                id: project.id,
                place: mark.map(|mark| format!("{mark} {}", project.id)),
            },
            Some((_, project)) => NoteProject {
                id: project.id,
                place: mark,
            },
            None => NoteProject {
                id: self.registered_copy(checkout.id).unwrap_or(checkout.id),
                place: mark,
            },
        })
    }

    /// The project of a repository of which one copy is registered, for the others. None
    /// when several are, because nobody can tell which one is meant.
    fn registered_copy(&self, repository: ProjectId) -> Option<ProjectId> {
        let copies = self.copies.get_or_init(|| {
            let mut copies: HashMap<_, HashSet<_>> = HashMap::new();
            for (folder, project) in &self.registered {
                let checkout = Checkout::at(Path::new(folder));
                if let Some(copy) = checkout.filter(|it| it.holder == Path::new(folder)) {
                    copies.entry(copy.id).or_default().insert(project.id);
                }
            }
            copies
        });
        let copies = copies.get(&repository)?;
        copies.iter().next().copied().filter(|_| copies.len() == 1)
    }

    /// The repositories of these chats that nobody registered, newest first. Of
    /// several working copies the one used last gives the folder.
    fn unregistered(&self, mut sessions: Vec<SessionSummary>) -> Vec<Project> {
        sessions.sort_by_key(|session| Reverse(session.updated_ms));
        let mut found: HashMap<ProjectId, Project> = HashMap::new();
        for session in sessions {
            let folder = session.workspace_root.unwrap_or_default();
            let used = session.updated_ms.unwrap_or_default();
            let Some(project) = self.project_of(&folder).filter(|found| found.implicit) else {
                continue;
            };
            match found.entry(project.id) {
                Entry::Occupied(mut newer) => newer.get_mut().created_ms = used,
                Entry::Vacant(place) => {
                    if Path::new(&project.workspace_root).is_dir() {
                        place.insert(Project {
                            created_ms: used,
                            updated_ms: used,
                            ..project
                        });
                    }
                }
            }
        }
        self.git.known().projects.clone_from(&found);
        let mut projects: Vec<Project> = found.into_values().collect();
        sort_projects_newest_first(&mut projects);
        projects
    }
}

impl AgentRuntime {
    /// Which project each folder belongs to. A folder is looked at once and then
    /// kept, so that a list of chats does not wait for the disk.
    pub fn project_index(&self) -> anyhow::Result<ProjectIndex<'_>> {
        let projects = project::load_all(&self.config_dir)?;
        let canonical: Vec<_> = projects
            .iter()
            .map(|project| Path::new(&project.workspace_root).canonicalize().ok())
            .collect();
        let mut registered = HashMap::new();
        for project in projects.iter().filter(|it| !it.workspace_root.is_empty()) {
            registered
                .entry(project.workspace_root.clone())
                .or_insert_with(|| project.clone());
        }
        for (project, root) in projects.into_iter().zip(canonical) {
            if let Some(root) = root {
                registered
                    .entry(root.to_string_lossy().into_owned())
                    .or_insert(project);
            }
        }
        Ok(ProjectIndex {
            registered,
            git: &self.git_projects,
            copies: OnceLock::new(),
        })
    }

    /// The project of one folder, as its files say at this moment.
    pub fn project_of_folder(&self, folder: &str) -> anyhow::Result<Option<Project>> {
        let index = self.project_index()?;
        self.git_projects.read(folder);
        Ok(index.project_of(folder))
    }

    /// The project whose notes a chat in this folder uses. An unregistered copy of a
    /// repository uses those of the registered one.
    pub(crate) fn project_of_notes(&self, folder: &str) -> anyhow::Result<Option<NoteProject>> {
        let index = self.project_index()?;
        self.git_projects.read(folder);
        Ok(index.notes_of(folder))
    }

    /// Create or replace a project (by id), stamping `updated_ms` to `now_ms`. The chats
    /// that belong to it from now on keep the notes that they could use.
    pub fn upsert_project(&self, project: Project, now_ms: i64) -> anyhow::Result<Project> {
        let chats = self.notes_below(&project).unwrap_or_else(|error| {
            tracing::warn!(%error, "older notes may not follow to a project");
            Vec::new()
        });
        let project = project::upsert(&self.config_dir, project, now_ms)?;
        if let Err(error) = self.keep_notes(chats) {
            tracing::warn!(%error, "older notes do not follow to a project");
        }
        Ok(project)
    }

    /// Whose notes the chats in the folder of a project use, before that project is
    /// registered for it.
    fn notes_below(&self, project: &Project) -> anyhow::Result<Vec<(String, NoteProject)>> {
        let known = project::find_by_id(&self.config_dir, project.id)?;
        let root = &project.workspace_root;
        if self.memory_factory.is_none()
            || root.is_empty()
            || known.is_some_and(|known| known.workspace_root == *root)
        {
            return Ok(Vec::new());
        }
        let mut folders = self.folders_of_chats()?;
        folders.insert(root.clone());
        let index = self.project_index()?;
        let root = self.git_projects.read(root).real;
        let folders = folders.into_iter().filter(|folder| {
            let place = self.git_projects.read(folder);
            place.real.starts_with(&root)
        });
        Ok(folders
            .filter_map(|folder| {
                let notes = index.notes_of(&folder)?;
                Some((folder, notes))
            })
            .collect())
    }

    fn folders_of_chats(&self) -> anyhow::Result<HashSet<String>> {
        let chats = self.list_sessions(None)?.into_iter();
        Ok(chats
            .filter_map(|chat| chat.cwd.or(chat.workspace_root))
            .collect())
    }

    /// An Ocean from before 2026-12-25 kept no places, and took another project for some
    /// folders: of several for one folder the newest, and for a linked worktree that of
    /// a folder above before that of its main checkout. The chats there keep the notes
    /// that they could use. Only before anything else uses the store, and only once:
    /// later this would hand them newer notes of a project that is not theirs.
    pub(crate) fn keep_older_notes(&self) -> anyhow::Result<()> {
        let Some(store) = &self.memory_factory else {
            return Ok(());
        };
        let projects = self.list_projects()?;
        if projects.is_empty() || store.lock().knows_places()? {
            return Ok(());
        }
        let mut newest = HashMap::new();
        for project in &projects {
            if let Ok(root) = Path::new(&project.workspace_root).canonicalize() {
                newest.entry(root).or_insert(project);
            }
        }
        let mut folders = self.folders_of_chats()?;
        folders.extend(projects.iter().map(|it| it.workspace_root.clone()));
        let chats = folders.into_iter().filter_map(|folder| {
            let place = self.git_projects.read(&folder);
            let above = place.real.ancestors();
            let main = place.checkout.iter().map(|it| it.holder.as_path());
            let named = projects.iter().find(|it| it.workspace_root == folder);
            let project =
                named.or_else(|| above.chain(main).find_map(|it| newest.get(it).copied()))?;
            let notes = NoteProject {
                id: project.id,
                place: None,
            };
            Some((folder, notes))
        });
        self.keep_notes(chats.collect())
    }

    fn keep_notes(&self, chats: Vec<(String, NoteProject)>) -> anyhow::Result<()> {
        let index = self.project_index()?;
        let moved = chats.into_iter().filter_map(|(folder, before)| {
            let now = index.notes_of(&folder)?;
            (now != before).then_some((before, now))
        });
        let moved: HashSet<_> = moved.collect();
        if moved.is_empty() {
            return Ok(());
        }
        let mut store = self.note_store()?.lock();
        let mut kept = Vec::new();
        for (before, now) in &moved {
            if let Some(place) = &now.place {
                let before = store.project_reach(before.id, before.place.as_deref())?;
                kept.push((before, now.id, place.as_str()));
            }
        }
        Ok(store.keep_reach(&kept)?)
    }

    /// One bounded page of projects: the registered ones, as
    /// [`Self::list_projects`] orders them, and after them the repositories of the
    /// chats. Continue with `after = next_cursor`; see [`paginate_by_id`].
    pub fn list_projects_page(
        &self,
        after: Option<&str>,
        limit: Option<usize>,
    ) -> anyhow::Result<Page<Project>> {
        let mut projects = self.list_projects()?;
        projects.extend(self.unregistered_projects()?);
        Ok(paginate_by_id(projects, after, limit, |project| {
            project.id.to_string()
        }))
    }

    /// One project by its id, registered or not.
    pub fn find_project(&self, id: ProjectId) -> anyhow::Result<Option<Project>> {
        if let Some(project) = project::find_by_id(&self.config_dir, id)? {
            return Ok(Some(project));
        }
        let kept = self.git_projects.known().projects.get(&id).cloned();
        if let Some(project) = kept.filter(|it| Path::new(&it.workspace_root).is_dir()) {
            return Ok(Some(project));
        }
        let mut projects = self.unregistered_projects()?.into_iter();
        Ok(projects.find(|project| project.id == id))
    }

    fn unregistered_projects(&self) -> anyhow::Result<Vec<Project>> {
        let sessions = self.list_sessions(None).unwrap_or_else(|error| {
            tracing::warn!(%error, "no chats to find projects with");
            Vec::new()
        });
        Ok(self.project_index()?.unregistered(sessions))
    }
}
