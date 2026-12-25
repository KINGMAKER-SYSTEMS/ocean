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
    sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    thread,
    time::{Duration, Instant},
};

use anyhow::Context as _;
use ocean_core::{Project, ProjectConfig, ProjectId, SessionSummary};
use ocean_memory::{NoteReach, SqliteMemoryStore};
use uuid::Uuid;

use crate::{paginate_by_id, project, sort_projects_newest_first, AgentRuntime, Page};

/// How long somebody waits to hear whose notes a folder uses. That takes a look at the
/// folders of all registered projects, and one can be on a disk that does not answer.
const LOOK: Duration = Duration::from_secs(3);
/// The same for a new project, whose folder can have many chats.
const LONG_LOOK: Duration = Duration::from_secs(20);
/// Once so many have waited longer, another one would only wait beside them.
const MAX_STUCK: usize = 4;
const NO_ANSWER: &str = "the disk of a project does not answer";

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
    /// When each [`Look`] began that has not ended.
    looks: HashMap<u64, Instant>,
    last_look: u64,
}

/// A thread asks the disk something. It can wait there for ever.
struct Look {
    git: Arc<GitProjects>,
    number: u64,
}

impl Drop for Look {
    fn drop(&mut self) {
        self.git.known().looks.remove(&self.number);
    }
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

    /// Another list of projects may be without the disk that does not answer.
    fn look_again(&self) {
        self.known().looks.clear();
    }

    fn begin_look(self: &Arc<Self>) -> anyhow::Result<Look> {
        let mut known = self.known();
        let stuck = known.looks.values().filter(|began| began.elapsed() >= LOOK);
        anyhow::ensure!(stuck.count() < MAX_STUCK, NO_ANSWER);
        known.last_look += 1;
        let number = known.last_look;
        known.looks.insert(number, Instant::now());
        Ok(Look {
            git: self.clone(),
            number,
        })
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
    /// The other projects that an Ocean from before 2026-12-26 may have taken for this
    /// folder. A chat there keeps the notes from then.
    pub(crate) older: Vec<ProjectId>,
}

impl NoteProject {
    pub(crate) fn reach(&self, store: &mut SqliteMemoryStore) -> ocean_memory::Result<NoteReach> {
        let mut reach = store.project_reach(self.id, self.place.as_deref())?;
        store.add_older(&mut reach, &self.older)?;
        Ok(reach)
    }

    fn has_all_of(&self, before: &Self) -> bool {
        let is_same = self.id == before.id && self.place == before.place;
        is_same && before.older.iter().all(|it| self.older.contains(it))
    }
}

/// Answers which project a folder belongs to, for many folders from one reading
/// of `projects.json`.
pub struct ProjectIndex<'a> {
    /// By folder, each with at least one. The first owns it.
    registered: HashMap<String, Vec<Project>>,
    git: &'a GitProjects,
    /// See [`Self::registered_copy`].
    copies: OnceLock<HashMap<ProjectId, HashSet<ProjectId>>>,
}

impl ProjectIndex<'_> {
    /// The project registered for this folder or for the nearest one above it in the
    /// same working copy, else for its main checkout, else for the nearest folder
    /// above. Otherwise the repository itself.
    pub fn project_of(&self, folder: &str) -> Option<Project> {
        if let Some(projects) = self.registered.get(folder) {
            return projects.first().cloned();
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
            let project = self.registered_at(folder).first()?;
            Some((folder, project))
        })
    }

    fn registered_at(&self, folder: &Path) -> &[Project] {
        let projects = self.registered.get(&*folder.to_string_lossy());
        projects.map_or(&[], Vec::as_slice)
    }

    /// The projects that an Ocean from before 2026-12-26 may have taken for this place
    /// in place of `now`. Of several for one folder it took the newest, and for a linked
    /// worktree that of a folder above before that of its main checkout.
    fn older(&self, place: &Place, now: ProjectId) -> Vec<ProjectId> {
        let main = place.checkout.iter().map(|it| it.holder.as_path());
        let folders = place.real.ancestors().chain(main);
        let projects = folders
            .map(|folder| self.registered_at(folder))
            .find(|projects| !projects.is_empty());
        let ids = projects.into_iter().flatten().map(|project| project.id);
        ids.filter(|id| *id != now).collect()
    }

    fn notes_of(&self, folder: &str) -> Option<NoteProject> {
        let place = self.git.kept(folder);
        let registered = self.registered_for(&place);
        let Some(checkout) = &place.checkout else {
            let (_, project) = registered?;
            return Some(NoteProject {
                id: project.id,
                place: Some(project.id.to_string()),
                older: self.older(&place, project.id),
            });
        };
        let mark = checkout.mark();
        let (id, name) = match registered {
            Some((at, project)) if at != checkout.holder => (
                project.id,
                mark.map(|mark| format!("{mark} {}", project.id)),
            ),
            Some((_, project)) => (project.id, mark),
            None => {
                let copy = self.registered_copy(checkout.id);
                (copy.unwrap_or(checkout.id), mark)
            }
        };
        Some(NoteProject {
            id,
            place: name,
            older: self.older(&place, id),
        })
    }

    /// The project of a repository of which one copy is registered, for the others. None
    /// when several are, because nobody can tell which one is meant.
    fn registered_copy(&self, repository: ProjectId) -> Option<ProjectId> {
        let copies = self.copies.get_or_init(|| {
            let mut copies: HashMap<_, HashSet<_>> = HashMap::new();
            for (folder, projects) in &self.registered {
                let checkout = Checkout::at(Path::new(folder));
                if let Some(copy) = checkout.filter(|it| it.holder == Path::new(folder)) {
                    copies.entry(copy.id).or_default().insert(projects[0].id);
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
        let as_named = projects
            .iter()
            .filter(|project| !project.workspace_root.is_empty())
            .map(|project| (project.workspace_root.clone(), project));
        let canonical = projects.iter().filter_map(|project| {
            let root = Path::new(&project.workspace_root).canonicalize().ok()?;
            Some((root.to_string_lossy().into_owned(), project))
        });
        let mut registered: HashMap<String, Vec<Project>> = HashMap::new();
        for (folder, project) in as_named.chain(canonical) {
            let here = registered.entry(folder).or_default();
            if here.iter().all(|other| other.id != project.id) {
                here.push(project.clone());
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

    /// What `look` finds, unless a disk does not answer it for so long. Blocks.
    pub(crate) fn look<T: Send + 'static>(
        &self,
        limit: Duration,
        look: impl FnOnce(&Self) -> anyhow::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let begun = self.git_projects.begin_look()?;
        let runtime = self.clone();
        let (tell, answer) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("ocean-look".into())
            .spawn(move || {
                let _begun = begun;
                let _ = tell.send(look(&runtime));
            })?;
        answer.recv_timeout(limit).context(NO_ANSWER)?
    }

    /// [`Self::project_of_notes`], or an error when a disk does not answer.
    pub(crate) fn look_for_notes(&self, folder: String) -> anyhow::Result<Option<NoteProject>> {
        self.look(LOOK, move |runtime| runtime.project_of_notes(&folder))
    }

    /// Create or replace a project (by id), stamping `updated_ms` to `now_ms`. The chats
    /// that belong to it from now on keep the notes that they could use.
    pub fn upsert_project(&self, project: Project, now_ms: i64) -> anyhow::Result<Project> {
        let chats = self.notes_below(&project).unwrap_or_else(|error| {
            tracing::warn!(%error, "older notes may not follow to a project");
            Vec::new()
        });
        let project = project::upsert(&self.config_dir, project, now_ms)?;
        self.git_projects.look_again();
        if let Err(error) = self.keep_notes(chats) {
            tracing::warn!(%error, "older notes do not follow to a project");
        }
        Ok(project)
    }

    /// Remove a project. `false` if it did not exist. Chats are untouched. When another
    /// project is registered for the same folder, those there keep the notes that they
    /// could use, unless a disk does not answer: that is a reason to remove the project
    /// there.
    pub fn delete_project(&self, id: ProjectId) -> anyhow::Result<bool> {
        let folder = project::find_by_id(&self.config_dir, id)?
            .map(|project| project.workspace_root)
            .filter(|folder| !folder.is_empty() && self.memory_factory.is_some());
        let before = folder.map(|folder| (folder.clone(), self.look_for_notes(folder)));
        let deleted = project::delete(&self.config_dir, id)?;
        self.git_projects.look_again();
        if let Some((folder, before)) = before {
            let kept = before.and_then(|before| self.hand_over(folder, before));
            if let Err(error) = kept {
                tracing::warn!(%error, "notes of a removed project may be only in /memory now");
            }
        }
        Ok(deleted)
    }

    /// The chats in this folder could use these notes until its project was removed.
    fn hand_over(&self, folder: String, before: Option<NoteProject>) -> anyhow::Result<()> {
        let index = self.project_index()?;
        let real = self.git_projects.kept(&folder).real;
        match before {
            Some(before) if !index.registered_at(&real).is_empty() => {
                self.keep_notes(vec![(folder, before)])
            }
            _ => Ok(()),
        }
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
        let root = root.clone();
        self.look(LONG_LOOK, move |runtime| {
            let mut folders = HashSet::from([root.clone()]);
            for chat in runtime.list_sessions(None)? {
                folders.extend(chat.cwd.or(chat.workspace_root));
            }
            let index = runtime.project_index()?;
            let root = runtime.git_projects.read(&root).real;
            let folders = folders.into_iter().filter(|folder| {
                let place = runtime.git_projects.read(folder);
                place.real.starts_with(&root)
            });
            Ok(folders
                .filter_map(|folder| {
                    let notes = index.notes_of(&folder)?;
                    Some((folder, notes))
                })
                .collect())
        })
    }

    fn keep_notes(&self, chats: Vec<(String, NoteProject)>) -> anyhow::Result<()> {
        if chats.is_empty() {
            return Ok(());
        }
        let index = self.project_index()?;
        let moved = chats.into_iter().filter_map(|(folder, before)| {
            let now = index.notes_of(&folder)?;
            (!now.has_all_of(&before)).then_some((before, now))
        });
        let moved: HashSet<_> = moved.collect();
        if moved.is_empty() {
            return Ok(());
        }
        let mut store = self.note_store()?.lock();
        let mut kept = Vec::new();
        for (before, now) in &moved {
            if let Some(place) = &now.place {
                let before = before.reach(&mut store)?;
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
