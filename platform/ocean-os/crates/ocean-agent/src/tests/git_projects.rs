//! A Git repository in which somebody chats is a project.

use super::session_goal::{goal_runtime, turn_in, Requests};
use super::*;
use crate::dead_disk::DeadDisk;
use std::{fs, time::Duration};

pub(super) struct Fixture {
    pub(super) temp: tempfile::TempDir,
    pub(super) runtime: AgentRuntime,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_config(ProviderId::Fake, "fake-ok", false);
        let runtime = runtime(temp.path().join("config"), provider);
        fs::create_dir(temp.path().join("config")).unwrap();
        Self { temp, runtime }
    }

    pub(super) fn path(&self, name: &str) -> String {
        let root = self.temp.path().canonicalize().unwrap();
        root.join(name).to_string_lossy().into_owned()
    }

    pub(super) fn git(&self, folder: &str, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(self.path(folder))
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .status();
        assert!(status.unwrap().success(), "git {args:?}");
    }

    /// A repository with one commit, in a new folder.
    pub(super) fn repository(&self, name: &str, origin: Option<&str>) {
        fs::create_dir(self.path(name)).unwrap();
        self.git(name, &["init", "-q"]);
        self.git(name, &["commit", "-q", "--allow-empty", "-m", "first"]);
        if let Some(origin) = origin {
            self.git(name, &["remote", "add", "origin", origin]);
        }
    }

    pub(super) fn worktree(&self, repository: &str, name: &str) {
        let path = self.path(name);
        self.git(repository, &["worktree", "add", "-q", "--detach", &path]);
    }

    pub(super) fn chat(&self, folder: &str, updated_ms: i64) {
        let route = ("fake-ok".to_owned(), "fake".to_owned());
        let mut session = session::Session::new_with_route(SessionId::new_v4(), route.0, route.1);
        session.workspace_root = Some(self.path(folder));
        session.updated_ms = updated_ms;
        session::save(&self.runtime.config_dir, &session).unwrap();
    }

    pub(super) fn register(&self, folder: &str) -> Project {
        let project = Project {
            id: uuid::Uuid::new_v4(),
            name: "registered".into(),
            workspace_root: self.path(folder),
            config: Default::default(),
            created_ms: 1,
            updated_ms: 1,
            implicit: false,
        };
        self.runtime.upsert_project(project, 1).unwrap()
    }

    fn of(&self, folder: &str) -> Option<Project> {
        let folder = self.path(folder);
        self.runtime.project_of_folder(&folder).unwrap()
    }

    /// In the lists of a client and for the memories of a chat.
    fn belongs_to(&self, folder: &str, project: &Project) {
        assert_eq!(self.of(folder).as_ref(), Some(project), "{folder}");
        assert_eq!(
            self.runtime
                .project_of_notes(&self.path(folder))
                .unwrap()
                .map(|notes| notes.id),
            Some(project.id),
            "{folder}"
        );
    }

    fn listed(&self) -> Vec<Project> {
        self.runtime.list_projects_page(None, None).unwrap().items
    }
}

#[test]
fn every_working_copy_of_a_repository_is_one_project() {
    let fixture = Fixture::new();
    fixture.repository(
        "first",
        Some("https://user:secret@Example.com/Team/App.git"),
    );
    fixture.worktree("first", "linked");
    fixture.repository("second", Some("git@example.com:team/app"));
    fixture.repository("third", Some("ssh://git@example.com/team/app/"));
    fs::create_dir_all(fixture.path("first/src/deep")).unwrap();

    let first = fixture.of("first").unwrap();
    assert!(first.implicit);
    assert_eq!(first.name, "first");
    assert_eq!(first.workspace_root, fixture.path("first"));
    assert_eq!(fixture.of("linked").unwrap(), first);
    assert_eq!(fixture.of("first/src/deep").unwrap(), first);
    for clone in ["second", "third"] {
        let project = fixture.of(clone).unwrap();
        assert_eq!(project.id, first.id);
        assert_eq!(project.workspace_root, fixture.path(clone));
    }

    fixture.repository("other", Some("https://example.com/team/other"));
    fs::create_dir(fixture.path("no-repository")).unwrap();
    assert_ne!(fixture.of("other").unwrap().id, first.id);
    assert_eq!(fixture.of("no-repository"), None);
    assert_eq!(fixture.of("missing"), None);
}

#[test]
fn a_repository_without_an_address_is_known_by_its_folder() {
    let fixture = Fixture::new();
    fixture.repository("first", None);
    fixture.repository("second", Some("../first"));
    fixture.repository("third", Some("file:///srv/app.git"));
    fixture.worktree("first", "linked");
    let first = fixture.of("first").unwrap();
    assert_eq!(fixture.of("linked").unwrap(), first);
    let second = fixture.of("second").unwrap();
    let third = fixture.of("third").unwrap();
    assert_ne!(first.id, second.id);
    assert_ne!(first.id, third.id);
    assert_ne!(second.id, third.id);
}

#[test]
fn a_worktree_of_a_bare_repository_is_its_own_folder() {
    let fixture = Fixture::new();
    fixture.repository("source", None);
    let bare = fixture.path("app.git");
    fixture.git("source", &["clone", "-q", "--bare", ".", &bare]);
    fixture.worktree("app.git", "one");
    fixture.worktree("app.git", "two");
    let (one, two) = (fixture.of("one").unwrap(), fixture.of("two").unwrap());
    assert_eq!(one.id, two.id);
    assert_eq!(one.workspace_root, fixture.path("one"));
    assert_eq!(two.workspace_root, fixture.path("two"));

    // The usual way to give such a repository a folder.
    fs::create_dir(fixture.path("app")).unwrap();
    fs::rename(&bare, fixture.path("app/.bare")).unwrap();
    fs::write(fixture.path("app/.git"), "gitdir: ./.bare\n").unwrap();
    fixture.git("app", &["worktree", "add", "-q", "--detach", "three"]);
    let three = fixture.of("app/three").unwrap();
    assert_eq!(three.workspace_root, fixture.path("app"));
}

#[test]
fn the_folder_that_holds_a_bare_repository_owns_its_worktrees() {
    let fixture = Fixture::new();
    fixture.repository("source", None);
    fs::create_dir(fixture.path("app")).unwrap();
    let bare = fixture.path("app/app.git");
    fixture.git("source", &["clone", "-q", "--bare", ".", &bare]);
    fixture.worktree("app/app.git", "app/inside");
    fixture.worktree("app/app.git", "elsewhere");
    let project = fixture.register("app");
    for folder in ["app/inside", "elsewhere"] {
        fixture.belongs_to(folder, &project);
        let owner = fixture
            .runtime
            .owning_project_for_root(&fixture.path(folder));
        assert_eq!(owner.as_ref(), Some(&project), "{folder}");
    }
}

#[test]
fn a_registered_folder_owns_the_repositories_below_it() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.path("work/team/notes")).unwrap();
    for repository in ["work/app", "work/team/tool", "workshop"] {
        fixture.repository(repository, None);
        fixture.chat(repository, 1);
    }
    let work = fixture.register("work");
    let team = fixture.register("work/team");
    fs::create_dir_all(fixture.path("work/app/client/src")).unwrap();
    fixture.belongs_to("work/app", &work);
    fixture.belongs_to("work/team/tool", &team);
    fixture.belongs_to("work/team/notes", &team);
    assert!(fixture.of("workshop").unwrap().implicit);
    let app = fixture.register("work/app");
    let client = fixture.register("work/app/client");
    fixture.belongs_to("work/app", &app);
    fixture.belongs_to("work/app/client/src", &client);

    let listed = fixture.listed().into_iter();
    let listed: Vec<_> = listed.filter(|project| project.implicit).collect();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "workshop");
}

#[test]
fn the_repositories_of_the_chats_are_listed_after_the_registered_projects() {
    let fixture = Fixture::new();
    let address = Some("https://example.com/team/app");
    fixture.repository("old-clone", address);
    fixture.repository("clone", address);
    fixture.worktree("clone", "linked");
    fixture.repository("tool", None);
    fixture.repository("known", None);
    fixture.worktree("known", "known-linked");
    fs::create_dir(fixture.path("notes")).unwrap();
    let known = fixture.register("known");
    for (folder, updated_ms) in [
        ("old-clone", 100),
        ("linked", 400),
        ("tool", 300),
        ("known", 500),
        ("known-linked", 600),
        ("notes", 700),
    ] {
        fixture.chat(folder, updated_ms);
    }

    let listed = fixture.listed();
    let names: Vec<_> = listed.iter().map(|project| &*project.name).collect();
    assert_eq!(names, ["registered", "clone", "tool"]);
    assert_eq!(listed[0], known);
    assert!(listed[1].implicit && listed[2].implicit);
    assert_eq!((listed[1].created_ms, listed[1].updated_ms), (100, 400));
    assert_eq!(listed[1].workspace_root, fixture.path("clone"));

    let find = |id| fixture.runtime.find_project(id).unwrap();
    for project in &listed {
        assert_eq!(find(project.id).as_ref(), Some(project));
    }
    assert_eq!(find(uuid::Uuid::new_v4()), None);
    let page = fixture.runtime.list_projects_page(None, Some(2)).unwrap();
    let next = fixture
        .runtime
        .list_projects_page(page.next_cursor.as_deref(), Some(2))
        .unwrap();
    assert_eq!(next.items, listed[2..]);

    // Registered projects are the only ones with a file and an extension scope.
    assert_eq!(fixture.runtime.list_projects().unwrap(), [known]);
    let stored = fs::read_to_string(fixture.runtime.config_dir.join("projects.json")).unwrap();
    assert!(!stored.contains("implicit"), "{stored}");

    fs::remove_dir_all(fixture.path("tool")).unwrap();
    assert_eq!(fixture.listed().len(), 2);
    assert_eq!(find(listed[2].id), None);
}

#[test]
fn a_registered_project_owns_its_worktrees_in_every_answer() {
    let fixture = Fixture::new();
    fixture.repository("main", Some("https://example.com/team/app"));
    fixture.worktree("main", "linked");
    let project = fixture.register("main");
    let folders = ["main", "linked"].map(|folder| fixture.path(folder));
    let index = fixture.runtime.project_index(folders.to_vec()).unwrap();
    for folder in ["main", "linked"] {
        assert_eq!(fixture.of(folder).unwrap(), project);
        let path = fixture.path(folder);
        assert_eq!(index.project_of(&path).unwrap(), project);
        assert_eq!(
            fixture.runtime.owning_project_for_root(&path).unwrap(),
            project
        );
    }
}

/// A list of thousands of chats must not ask the disk about each folder again.
#[test]
fn a_list_looks_at_a_folder_once_and_one_chat_looks_again() {
    let fixture = Fixture::new();
    fixture.repository("app", None);
    let path = fixture.path("app");
    let in_a_list = || {
        let index = fixture.runtime.project_index(vec![path.clone()]);
        index.unwrap().project_of(&path)
    };
    let project = in_a_list().unwrap();
    fixture.git(
        "app",
        &["remote", "add", "origin", "https://example.com/team/app"],
    );
    assert_eq!(in_a_list().unwrap(), project);
    let moved = fixture.of("app").unwrap();
    assert_ne!(moved.id, project.id);
    assert_eq!(in_a_list().unwrap(), moved);
}

/// Only the first to ask wait for a disk that does not answer, and nobody loses a project
/// that is on another one, not even in the folder beside. The one that is there can be
/// removed.
#[tokio::test]
async fn nobody_waits_long_for_a_disk_that_does_not_answer() {
    let mut fixture = super::saved_notes::with_store();
    fixture.repository("app", Some("https://example.com/team/app"));
    fixture.worktree("app", "linked");
    for name in ["other", "dead", "dead-1", "dead-2", "dead-3", "fresh"] {
        fixture.repository(name, None);
    }
    for folder in ["linked", "other", "dead-1", "dead-2", "dead-3"] {
        fixture.chat(folder, 1);
    }
    let app = fixture.register("app");
    let dead = fixture.register("dead");
    // As after a start, when nobody has looked at anything.
    fixture.runtime.git_projects = Default::default();
    let runtime = &fixture.runtime;
    assert_eq!(fixture.listed().len(), 6);

    let disk = DeadDisk::with("/dead");
    let looks = || disk.looks().0;
    let linked = fixture.path("linked");
    let owner = runtime.owning_project_for_root(&linked);
    assert_eq!(owner, Some(app.clone()));
    assert_eq!(looks(), 1, "only the registered one is of interest");
    assert!(runtime.notes_in(&linked).await.is_some());
    assert!(runtime.notes_in(&fixture.path("fresh")).await.is_some());
    assert!(runtime.notes_in(&fixture.path("dead")).await.is_none());
    fixture.belongs_to("app", &app);
    assert_eq!(looks(), 1, "nobody waits for it again");

    // Nobody knows that the others there are gone.
    for _ in 0..2 {
        assert_eq!(fixture.listed().len(), 6);
        assert_eq!(looks(), 4);
    }
    let folder = fixture.path("dead");
    let note = runtime.save_memory("Lemons.", Some(Path::new(&folder)));
    assert!(note.unwrap_err().to_string().contains("does not answer"));
    assert!(runtime.delete_project(dead.id).unwrap());
    assert_eq!(runtime.list_projects().unwrap(), [app]);
    assert_eq!(looks(), 4);

    drop(disk);
    let is_back = async || {
        while runtime.notes_in(&folder).await.is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let is_back = tokio::time::timeout(Duration::from_secs(60), is_back());
    is_back.await.expect("the disk answers again");
}

/// A turn reads in its folder on async threads, so it waits for the disk before that. It
/// says why, it can be stopped, and it goes on when the disk answers.
#[tokio::test]
async fn a_turn_waits_for_its_folder() {
    let fixture = Fixture::new();
    fixture.repository("asleep", None);
    let folder = fixture.path("asleep");
    let requests = Arc::<Requests>::default();
    let runtime = goal_runtime(&fixture.runtime.config_dir, &requests);
    let asked = || requests.0.lock().unwrap().len();
    let disk = DeadDisk::with("/asleep");

    let cancel = CancellationToken::new();
    let (sink, mut events) = mpsc::unbounded_channel();
    let control = PromptControl::yolo(true)
        .with_cancel(cancel.clone())
        .with_event_sink(sink);
    let mut request = prompt_req("go", None);
    request.cwd = folder.clone();
    let stop = async {
        let mut phase = None;
        while phase.is_none() {
            if let AgentEvent::ProviderWaiting { phase: it, .. } = events.recv().await.unwrap() {
                phase = Some(it.as_str());
            }
        }
        cancel.cancel();
        phase
    };
    let both = async { tokio::join!(runtime.prompt(request, control), stop) };
    let both = tokio::time::timeout(Duration::from_secs(60), both);
    let (answer, phase) = both.await.expect("a stopped turn ends");
    assert_eq!((&*answer.stop_reason, phase), ("cancelled", Some("folder")));

    let turn = turn_in(
        &runtime,
        SessionId::new_v4(),
        "go",
        "tui",
        Path::new(&folder),
    );
    let wakes = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!((asked(), disk.looks().0), (0, 1));
        drop(disk);
    };
    let both = tokio::time::timeout(Duration::from_secs(60), async { tokio::join!(turn, wakes) });
    both.await.expect("the turn goes on");
    assert_eq!(asked(), 1);
}

/// Each folder of a slow disk answers before anybody would lose patience with it.
#[test]
fn many_folders_of_a_slow_disk_are_looked_at_side_by_side() {
    let fixture = Fixture::new();
    let names: Vec<_> = (0..40)
        .map(|n| fixture.path(&format!("slow-{n}")))
        .collect();
    for name in &names {
        fs::create_dir(name).unwrap();
    }
    let disk = DeadDisk::slow("/slow-", Duration::from_millis(50));
    let found = fixture.runtime.folders(names.clone());
    assert_eq!(found.len(), names.len());
    let (looks, at_once) = disk.looks();
    assert_eq!(looks, names.len());
    assert!(at_once > 1, "one after the other");
}
