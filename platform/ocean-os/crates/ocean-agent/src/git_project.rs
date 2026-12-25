//! A Git repository in which somebody chats is a project, also when nobody
//! registered it. Such a project lives in memory only and is never written to
//! `projects.json`. What is asked of Git is read from its files: a list of
//! chats must not start a program for each folder.
//!
//! A folder can be on a disk that does not answer, and then whoever asks waits for
//! ever. So only [`GitProjects::ask`] does, and it leaves out what hangs.

#[cfg(unix)]
use std::time::UNIX_EPOCH;
use std::{
    cmp::Reverse,
    collections::{hash_map::Entry, HashMap, HashSet, VecDeque},
    fs::File,
    io::Read as _,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    thread,
    time::{Duration, Instant},
};

use ocean_core::{Project, ProjectConfig, ProjectId};
use ocean_memory::{NoteReach, SqliteMemoryStore};
use ocean_runtime::{agent_loop::announce_waiting, types::WaitPhase, AgentError};
use uuid::Uuid;

use crate::{
    git_head_info, paginate_by_id, project, sort_projects_newest_first, AgentRuntime, Page,
    PromptControl,
};

#[cfg(any(test, feature = "test-observe"))]
pub mod dead_disk;

/// A folder that has said nothing for so long does not answer.
const PATIENCE: Duration = Duration::from_secs(3);
/// After so long, the folders that still wait for their turn get as many threads again.
const PAUSE: Duration = Duration::from_millis(200);

/// A turn that waits for its folder looks again after so long.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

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
    /// The same for every working copy of one repository.
    id: ProjectId,
    /// What stays when the repository is moved, registered or gets another `origin`,
    /// and what one that comes into the same folder later does not get. None where
    /// the disk does not tell when a folder was made.
    mark: Option<String>,
}

impl Checkout {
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
            id: Uuid::new_v5(&Uuid::NAMESPACE_URL, name.as_bytes()),
            mark: mark(&common),
        })
    }

    /// The folders with which somebody can have registered the repository, for
    /// every working copy of it.
    fn homes(&self) -> [&Path; 2] {
        [&self.holder, &self.root]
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

/// See [`Checkout::mark`], for Git's common folder.
#[cfg(unix)]
fn mark(common: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt as _;
    let folder = common.metadata().ok()?;
    let made = folder.created().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(format!("{}-{}", folder.ino(), made.as_nanos()))
}

/// Windows gives a new folder the age of one with its name that has just gone.
#[cfg(not(unix))]
fn mark(_: &Path) -> Option<String> {
    None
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

/// A folder, as it was when somebody looked.
#[derive(Debug, Clone)]
struct Place {
    /// Without links. As it was named when it does not exist.
    real: PathBuf,
    /// None when it is in no repository.
    checkout: Option<Checkout>,
    /// None when it does not exist.
    folder: Option<Folder>,
}

impl Place {
    fn look_at(named: &str) -> Self {
        let real = Path::new(named).canonicalize();
        let Some(real) = real.ok().filter(|real| real.is_dir()) else {
            return Self {
                real: named.into(),
                checkout: None,
                folder: None,
            };
        };
        let (is_checkout, branch) = git_head_info(&real);
        Self {
            checkout: real.ancestors().find_map(Checkout::at),
            folder: Some(Folder {
                path: real.clone(),
                is_checkout,
                branch,
            }),
            real,
        }
    }
}

/// Why Ocean cannot use a folder that somebody names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderError {
    NotFound,
    NoAnswer,
}

impl std::fmt::Display for FolderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotFound => "Ocean does not find this folder on its computer",
            Self::NoAnswer => "the disk with this folder does not answer",
        })
    }
}

impl std::error::Error for FolderError {}

/// See [`AgentRuntime::folders`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    /// Without links.
    pub path: PathBuf,
    /// Whether it is the top folder of a working copy.
    pub is_checkout: bool,
    /// What is checked out there: see [`git_head_info`].
    pub branch: Option<String>,
}

/// What is known about the folders of the chats and of the projects.
#[derive(Debug, Clone, Default)]
pub(crate) struct GitProjects(Arc<Mutex<Known>>);

#[derive(Debug, Default)]
struct Known {
    /// By the folder as somebody names it. Read once and kept; see
    /// [`GitProjects::read`].
    places: HashMap<String, Place>,
    /// What [`AgentRuntime::unregistered_projects`] found last.
    projects: HashMap<ProjectId, Project>,
    /// The looks that have not ended, by a number of their own.
    looks: HashMap<u64, Look>,
    last_look: u64,
}

/// A thread looks at this folder.
#[derive(Debug)]
struct Look {
    folder: String,
    /// It has said nothing for too long, and nobody waits for it any more.
    hangs: bool,
}

/// The number of a [`Look`], which ends with this.
struct Looking {
    git: GitProjects,
    number: u64,
}

impl Drop for Looking {
    fn drop(&mut self) {
        self.git.known().looks.remove(&self.number);
    }
}

impl GitProjects {
    /// Never hold this while the disk is asked: one that does not answer would
    /// stop everybody.
    fn known(&self) -> MutexGuard<'_, Known> {
        lock(&self.0)
    }

    /// Look at these folders now, as [`Self::ask`] does.
    fn read(&self, folders: Vec<String>) -> HashMap<String, Place> {
        let git = self.clone();
        self.ask(folders, move |folder| {
            let place = Place::look_at(folder);
            git.known().places.insert(folder.into(), place.clone());
            place
        })
    }

    /// Ask the disk the same about each of these folders. One that does not answer is left
    /// out, now and until it does, and holds up no other. Blocks, but not for ever: never
    /// call this while you hold what others wait for, such as the store of notes.
    fn ask<T: Send + 'static>(
        &self,
        mut folders: Vec<String>,
        question: impl Fn(&str) -> T + Send + Sync + 'static,
    ) -> HashMap<String, T> {
        {
            let known = self.known();
            let hangs = |folder: &String| {
                let mut looks = known.looks.values();
                looks.any(|look| look.hangs && look.folder == *folder)
            };
            folders.retain(|folder| !hangs(folder));
        }
        let mut found = HashMap::new();
        let question = Arc::new(question);
        let mut open: HashSet<String> = folders.iter().cloned().collect();
        let waiting = Arc::new(Mutex::new(VecDeque::from(folders)));
        let (tell, told) = mpsc::channel();
        let mut threads = 0;
        let mut heard = Instant::now();
        let mut help_at = heard;
        while !open.is_empty() && heard.elapsed() < PATIENCE {
            let now = Instant::now();
            if now >= help_at {
                help_at = now + PAUSE;
                let more = lock(&waiting).len().min(threads.max(1));
                let start = |_: &usize| self.start_asking(&waiting, &question, &tell);
                let started = (0..more).take_while(start);
                let started = started.count();
                threads += started;
                if started > 0 {
                    heard = now;
                }
                if threads == 0 {
                    break;
                }
            }
            if let Ok((folder, answer)) =
                told.recv_timeout(help_at.saturating_duration_since(Instant::now()))
            {
                open.remove(&folder);
                found.insert(folder, answer);
                heard = Instant::now();
            }
        }
        // Nobody asks for these any more, should a thread come back.
        lock(&waiting).clear();
        for look in self.known().looks.values_mut() {
            if open.contains(&look.folder) && !look.hangs {
                look.hangs = true;
                tracing::warn!(look.folder, "the disk with this folder does not answer");
            }
        }
        found
    }

    /// [`Self::ask`] about one folder. None when its disk does not answer.
    pub(crate) fn ask_one<T: Send + 'static>(
        &self,
        folder: &str,
        question: impl Fn(&Path) -> T + Send + Sync + 'static,
    ) -> Option<T> {
        let question = move |folder: &str| question(Path::new(folder));
        self.ask(vec![folder.into()], question).remove(folder)
    }

    /// Ask about one waiting folder after the other, on a new thread. False when there is
    /// none to be had.
    fn start_asking<T: Send + 'static>(
        &self,
        waiting: &Arc<Mutex<VecDeque<String>>>,
        question: &Arc<impl Fn(&str) -> T + Send + Sync + 'static>,
        tell: &mpsc::Sender<(String, T)>,
    ) -> bool {
        let (git, waiting, tell) = (self.clone(), waiting.clone(), tell.clone());
        let question = question.clone();
        let ask = move || loop {
            let Some(folder) = lock(&waiting).pop_front() else {
                return;
            };
            let answer = git.look(&folder, &*question);
            let _ = tell.send((folder, answer));
        };
        let thread = thread::Builder::new().name("ocean-folders".into());
        let started = thread.spawn(ask);
        started
            .inspect_err(|error| tracing::warn!(%error, "no thread to look at folders with"))
            .is_ok()
    }

    fn look<T>(&self, folder: &str, question: impl Fn(&str) -> T) -> T {
        let _looking = {
            let mut known = self.known();
            known.last_look += 1;
            let number = known.last_look;
            let look = Look {
                folder: folder.into(),
                hangs: false,
            };
            known.looks.insert(number, look);
            Looking {
                git: self.clone(),
                number,
            }
        };
        #[cfg(any(test, feature = "test-observe"))]
        dead_disk::wait_for(folder);
        question(folder)
    }

    /// The repositories of all folders that somebody asked about, also those that no
    /// chat ran in.
    pub(crate) fn seen(&self) -> Vec<Project> {
        let known = self.known();
        let checkouts = known.places.values().flat_map(|place| &place.checkout);
        checkouts.map(Checkout::project).collect()
    }

    /// Those of these folders that somebody has looked at before.
    fn kept(&self, folders: &[String]) -> HashMap<String, Place> {
        let known = self.known();
        let kept = folders
            .iter()
            .filter_map(|folder| known.places.get_key_value(folder));
        kept.map(|(folder, place)| (folder.clone(), place.clone()))
            .collect()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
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
/// of `projects.json`. It does not look at the disk any more.
#[derive(Debug)]
pub struct ProjectIndex {
    /// By folder, each with at least one. The first owns it.
    registered: HashMap<String, Vec<Project>>,
    /// The folders that it was made for and those of the registered projects, except
    /// for one whose disk does not answer.
    places: HashMap<String, Place>,
    /// See [`Self::registered_copy`].
    copies: OnceLock<HashMap<ProjectId, HashSet<ProjectId>>>,
}

impl ProjectIndex {
    /// The project registered for this folder or for the nearest one above it in the
    /// same working copy, else for its main checkout, else for the nearest folder
    /// above. Otherwise the repository itself.
    pub fn project_of(&self, folder: &str) -> Option<Project> {
        if let Some(projects) = self.registered.get(folder) {
            return projects.first().cloned();
        }
        let place = self.places.get(folder)?;
        match self.registered_for(place) {
            Some((_, project)) => Some(project.clone()),
            None => Some(place.checkout.as_ref()?.project()),
        }
    }

    /// With the folder that it is registered for.
    fn registered_for<'p>(&self, place: &'p Place) -> Option<(&'p Path, &Project)> {
        let Place { real, checkout, .. } = place;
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
        let place = self.places.get(folder)?;
        let registered = self.registered_for(place);
        let Some(checkout) = &place.checkout else {
            let (_, project) = registered?;
            return Some(NoteProject {
                id: project.id,
                place: Some(project.id.to_string()),
                older: self.older(place, project.id),
            });
        };
        let mark = checkout.mark.clone();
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
            older: self.older(place, id),
        })
    }

    /// The project of a repository of which one copy is registered, for the others. None
    /// when several are, because nobody can tell which one is meant.
    fn registered_copy(&self, repository: ProjectId) -> Option<ProjectId> {
        let copies = self.copies.get_or_init(|| {
            let mut copies: HashMap<_, HashSet<_>> = HashMap::new();
            for project in self.registered.values().flatten() {
                let Some(place) = self.places.get(&project.workspace_root) else {
                    continue;
                };
                let whole = place.checkout.iter().find(|it| it.holder == place.real);
                let owner = self.registered_at(&place.real).first();
                if let Some((copy, owner)) = whole.zip(owner) {
                    copies.entry(copy.id).or_default().insert(owner.id);
                }
            }
            copies
        });
        let copies = copies.get(&repository)?;
        copies.iter().next().copied().filter(|_| copies.len() == 1)
    }
}

impl AgentRuntime {
    /// These folders at this moment, by the names that were asked for. One that is not
    /// there or whose disk does not answer is missing. Blocks, but not for ever: whoever
    /// looks at the folder of a chat or a project in another way may wait for ever.
    pub fn folders(&self, named: Vec<String>) -> HashMap<String, Folder> {
        let places = self.git_projects.read(named).into_iter();
        let there = places.filter_map(|(name, place)| Some((name, place.folder?)));
        there.collect()
    }

    /// Wait until the disk with the folder of a turn answers, whether the folder is there
    /// or not. The rest of the turn reads there on async threads, and one that waits for a
    /// dead disk is lost to the daemon. Clients hear why nothing happens.
    pub(crate) async fn wait_for_folder(
        &self,
        folder: &str,
        control: &PromptControl,
    ) -> Result<(), AgentError> {
        let cancel = control.cancel.clone().unwrap_or_default();
        let (sink, begun) = (&control.event_sink, Instant::now());
        let tell = announce_waiting(sink, &None, WaitPhase::Folder, begun, || None);
        let mut tell = std::pin::pin!(tell);
        loop {
            let (git, named) = (self.git_projects.clone(), folder.to_owned());
            let look = move || git.ask_one(&named, |folder| folder.exists());
            if !matches!(tokio::task::spawn_blocking(look).await, Ok(None)) {
                return Ok(());
            }
            tokio::select! {
                () = cancel.cancelled() => return Err(AgentError::Cancelled),
                () = tokio::time::sleep(LOOK_AGAIN) => {}
                never = &mut tell => match never {},
            }
        }
    }

    /// One of [`Self::folders`], and why it is missing.
    pub(crate) fn folder(&self, named: &str) -> Result<Folder, FolderError> {
        let place = self.git_projects.read(vec![named.into()]).remove(named);
        let place = place.ok_or(FolderError::NoAnswer)?;
        place.folder.ok_or(FolderError::NotFound)
    }

    /// Which project each of these folders belongs to. A folder is looked at once and
    /// then kept, so that a list of chats does not wait for the disk.
    pub fn project_index(&self, folders: Vec<String>) -> anyhow::Result<ProjectIndex> {
        let kept = self.git_projects.kept(&folders);
        self.index(folders, kept)
    }

    /// The same, with these folders as they are at this moment.
    fn new_index(&self, folders: Vec<String>) -> anyhow::Result<ProjectIndex> {
        self.index(folders, HashMap::new())
    }

    fn index(
        &self,
        mut folders: Vec<String>,
        mut places: HashMap<String, Place>,
    ) -> anyhow::Result<ProjectIndex> {
        let mut projects = project::load_all(&self.config_dir)?;
        projects.retain(|project| !project.workspace_root.is_empty());
        let mut once = HashSet::new();
        folders.retain(|folder| !places.contains_key(folder));
        folders.extend(
            projects
                .iter()
                .map(|project| project.workspace_root.clone()),
        );
        folders.retain(|folder| once.insert(folder.clone()));
        places.extend(self.git_projects.read(folders));

        let as_named = projects
            .iter()
            .map(|project| (project.workspace_root.clone(), project));
        let without_links = projects.iter().filter_map(|project| {
            let place = places.get(&project.workspace_root)?;
            Some((place.real.to_string_lossy().into_owned(), project))
        });
        let mut registered: HashMap<String, Vec<Project>> = HashMap::new();
        for (folder, project) in as_named.chain(without_links) {
            let here = registered.entry(folder).or_default();
            if here.iter().all(|other| other.id != project.id) {
                here.push(project.clone());
            }
        }
        Ok(ProjectIndex {
            registered,
            places,
            copies: OnceLock::new(),
        })
    }

    /// The project of one folder, as its files say at this moment.
    pub fn project_of_folder(&self, folder: &str) -> anyhow::Result<Option<Project>> {
        let index = self.new_index(vec![folder.into()])?;
        Ok(index.project_of(folder))
    }

    /// The project whose notes a chat in this folder uses. An unregistered copy of a
    /// repository uses those of the registered one. An error when nobody can tell.
    pub(crate) fn project_of_notes(&self, folder: &str) -> anyhow::Result<Option<NoteProject>> {
        let index = self.new_index(vec![folder.into()])?;
        anyhow::ensure!(index.places.contains_key(folder), FolderError::NoAnswer);
        Ok(index.notes_of(folder))
    }

    /// The registered project that owns a chat's folder: the one with exactly this path,
    /// else the one whose path leads to the same folder (macOS has `/var` and
    /// `/private/var`), else the one of the main checkout of its repository. None on any
    /// failure.
    pub fn owning_project_for_root(&self, workspace_root: &str) -> Option<Project> {
        let projects = self.list_projects().ok()?;
        let mut exact = projects.iter();
        if let Some(project) = exact.find(|it| it.workspace_root == workspace_root) {
            return Some(project.clone());
        }
        if projects.is_empty() {
            return None;
        }
        let index = self.new_index(vec![workspace_root.into()]).ok()?;
        let place = index.places.get(workspace_root)?;
        let owner = |home: &Path| {
            projects.iter().find(|project| {
                let root = index.places.get(&project.workspace_root);
                root.is_some_and(|root| root.real == home)
            })
        };
        let homes = place.checkout.iter().flat_map(Checkout::homes);
        let mut homes = std::iter::once(&*place.real).chain(homes);
        homes.find_map(owner).cloned()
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

    /// Remove a project. `false` if it did not exist. Chats are untouched. When another
    /// project is registered for the same folder, those there keep the notes that they
    /// could use, unless its disk does not answer: that is a reason to remove a project.
    pub fn delete_project(&self, id: ProjectId) -> anyhow::Result<bool> {
        let folder = project::find_by_id(&self.config_dir, id)?
            .map(|project| project.workspace_root)
            .filter(|folder| !folder.is_empty() && self.memory_factory.is_some());
        let before = folder.map(|folder| (self.project_of_notes(&folder), folder));
        let deleted = project::delete(&self.config_dir, id)?;
        if let Some((before, folder)) = before {
            let kept = before.and_then(|before| self.hand_over(folder, before));
            if let Err(error) = kept {
                tracing::warn!(%error, "notes of a removed project may be only in /memory now");
            }
        }
        Ok(deleted)
    }

    /// The chats in this folder could use these notes until its project was removed.
    fn hand_over(&self, folder: String, before: Option<NoteProject>) -> anyhow::Result<()> {
        let index = self.project_index(vec![folder.clone()])?;
        let place = index.places.get(&folder);
        let has_project = place.is_some_and(|it| !index.registered_at(&it.real).is_empty());
        match before.filter(|_| has_project) {
            Some(before) => self.keep_notes(vec![(folder, before)]),
            None => Ok(()),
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
        let chats = self.list_sessions(None)?.into_iter();
        let folders = chats.filter_map(|chat| chat.cwd.or(chat.workspace_root));
        let index = self.new_index(std::iter::once(root.clone()).chain(folders).collect())?;
        let root = index.places.get(root).ok_or(FolderError::NoAnswer)?;
        let below = index.places.iter();
        let below = below.filter(|(_, place)| place.real.starts_with(&root.real));
        Ok(below
            .filter_map(|(folder, _)| Some((folder.clone(), index.notes_of(folder)?)))
            .collect())
    }

    fn keep_notes(&self, chats: Vec<(String, NoteProject)>) -> anyhow::Result<()> {
        if chats.is_empty() {
            return Ok(());
        }
        let folders = chats.iter().map(|(folder, _)| folder.clone());
        let index = self.project_index(folders.collect())?;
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
        if let Some(project) = kept {
            if self.gone([&project].into_iter()).is_empty() {
                return Ok(Some(project));
            }
        }
        let mut projects = self.unregistered_projects()?.into_iter();
        Ok(projects.find(|project| project.id == id))
    }

    /// The folders of those of these repositories that are gone. One whose disk does not
    /// answer may still be there.
    fn gone<'a>(&self, projects: impl Iterator<Item = &'a Project>) -> HashSet<String> {
        let folders: HashSet<_> = projects.map(|it| it.workspace_root.clone()).collect();
        let places = self.git_projects.read(folders.into_iter().collect());
        let gone = places.into_iter().filter(|(_, it)| it.checkout.is_none());
        gone.map(|(folder, _)| folder).collect()
    }

    /// The repositories of the chats that nobody registered, newest first. Of several
    /// working copies the one used last gives the folder.
    fn unregistered_projects(&self) -> anyhow::Result<Vec<Project>> {
        let mut sessions = self.list_sessions(None).unwrap_or_else(|error| {
            tracing::warn!(%error, "no chats to find projects with");
            Vec::new()
        });
        sessions.sort_by_key(|session| Reverse(session.updated_ms));
        let folders = sessions.iter().filter_map(|it| it.workspace_root.clone());
        let index = self.project_index(folders.collect())?;
        let used: Vec<_> = sessions
            .iter()
            .filter_map(|session| {
                let project = index.project_of(session.workspace_root.as_deref()?)?;
                Some((project, session.updated_ms.unwrap_or_default()))
            })
            .filter(|(project, _)| project.implicit)
            .collect();
        let gone = self.gone(used.iter().map(|(project, _)| project));
        let mut found: HashMap<ProjectId, Project> = HashMap::new();
        for (project, used_ms) in used {
            match found.entry(project.id) {
                Entry::Occupied(mut newer) => newer.get_mut().created_ms = used_ms,
                Entry::Vacant(place) => {
                    if !gone.contains(&project.workspace_root) {
                        place.insert(Project {
                            created_ms: used_ms,
                            updated_ms: used_ms,
                            ..project
                        });
                    }
                }
            }
        }
        self.git_projects.known().projects.clone_from(&found);
        let mut projects: Vec<Project> = found.into_values().collect();
        sort_projects_newest_first(&mut projects);
        Ok(projects)
    }
}
