//! The skills on this computer, kept in memory.
//!
//! A turn asks [`Library::index`], which never touches the disk. What it finds is
//! brought up to date by [`Library::keep`], in the background, and by
//! [`Library::refresh`] for somebody who can wait. Both look at every file but
//! read only one that is new or changed.

use std::{
    collections::HashMap,
    fs, io,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::SystemTime,
};

use walkdir::WalkDir;

use crate::{
    files::{open_regular, open_unlinked},
    prepare::parse_manifest,
    SkillBrief, SkillDiagnostic, SkillIndex, SkillSource,
};

/// What makes a folder a skill. The first of them that it has counts.
const MANIFESTS: [&str; 3] = ["SKILL.md", "skill.yaml", "skill.yml"];
/// The largest file of a skill that Ocean reads.
const MAX_BYTES: u64 = 1024 * 1024;
/// How deep a folder of skills is searched, and how much of it.
const MAX_DEPTH: usize = 6;
const MAX_FOLDERS: usize = 4_096;
/// How many other files of a skill are named.
const MAX_NAMES: usize = 50;

/// One folder of skills.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SkillRoot {
    pub dir: PathBuf,
    pub source: SkillSource,
}

/// The user's own folders of skills, the most important first.
pub fn home_roots(config_dir: &Path) -> Vec<SkillRoot> {
    let own = std::env::var_os("OCEAN_SKILLS_DIR").filter(|dir| !dir.is_empty());
    let mut roots = vec![SkillRoot {
        dir: own.map_or_else(|| config_dir.join("skills"), PathBuf::from),
        source: SkillSource::Ocean,
    }];
    let home = std::env::var_os("HOME").map(PathBuf::from);
    roots.extend(home.iter().flat_map(|home| {
        [
            (".agents/skills", SkillSource::Agents),
            (".claude/skills", SkillSource::Claude),
            (".codex/skills", SkillSource::Codex),
            (".spawner/skills", SkillSource::Spawner),
        ]
        .map(|(dir, source)| SkillRoot {
            dir: home.join(dir),
            source,
        })
    }));
    roots
}

/// The folders where the project at `root` can have skills, the most important
/// first. `root` must be a real path: a project's skills may not use links.
pub fn project_roots(root: &Path) -> [SkillRoot; 4] {
    [
        ("skills", SkillSource::Repo),
        (".agents/skills", SkillSource::ProjectCodex),
        (".claude/skills", SkillSource::ProjectClaude),
        (".opencode/skills", SkillSource::ProjectOpenCode),
    ]
    .map(|(dir, source)| SkillRoot {
        dir: root.join(dir),
        source,
    })
}

impl SkillSource {
    fn is_project(self) -> bool {
        matches!(
            self,
            Self::Repo | Self::ProjectCodex | Self::ProjectClaude | Self::ProjectOpenCode
        )
    }
}

#[derive(Default)]
pub struct Library {
    /// What turns read. It is never locked while something reads the disk.
    listings: Mutex<HashMap<SkillRoot, Arc<Listing>>>,
    /// What each file said, by its real path. The lock lets one scan run at a time.
    manifests: Mutex<HashMap<PathBuf, Manifest>>,
}

#[derive(Default)]
struct Listing {
    skills: Vec<SkillBrief>,
    problems: Vec<SkillDiagnostic>,
}

#[derive(Clone)]
struct Manifest {
    version: (u64, Option<SystemTime>),
    /// The name and the description, or why there are none.
    said: Result<(String, String), &'static str>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Library {
    /// The skills in `roots` as far as they are in memory. Of two with the same
    /// address, the one in the earlier root counts.
    pub fn index(&self, roots: &[SkillRoot]) -> SkillIndex {
        let listings = lock(&self.listings);
        let known = roots.iter().filter_map(|root| listings.get(root));
        let known: Vec<_> = known.cloned().collect();
        drop(listings);
        SkillIndex::new(
            known.iter().flat_map(|one| one.skills.clone()).collect(),
            known.iter().flat_map(|one| one.problems.clone()).collect(),
        )
    }

    /// Look at `roots` on the disk, then answer like [`Self::index`].
    pub fn refresh(&self, roots: &[SkillRoot]) -> SkillIndex {
        let mut manifests = lock(&self.manifests);
        let read = self.scan(roots, &manifests);
        manifests.extend(read);
        drop(manifests);
        self.index(roots)
    }

    /// Look at `roots` on the disk and forget everything else.
    pub fn keep(&self, roots: &[SkillRoot]) {
        let mut manifests = lock(&self.manifests);
        *manifests = self.scan(roots, &manifests);
        lock(&self.listings).retain(|root, _| roots.contains(root));
    }

    /// Replace the listing of each root. Returns what its files say, from
    /// `before` where a file did not change.
    fn scan(
        &self,
        roots: &[SkillRoot],
        before: &HashMap<PathBuf, Manifest>,
    ) -> HashMap<PathBuf, Manifest> {
        let mut now = HashMap::new();
        for root in roots {
            let mut listing = Listing::default();
            let (found, problem) = find(root);
            let problem = problem.map(|why| (root.dir.clone(), why));
            let mut problems = Vec::from_iter(problem);
            for (shown, real) in found {
                let known = now.get(&real).or_else(|| before.get(&real));
                let Some(manifest) = Manifest::of(&real, root.source, known) else {
                    continue;
                };
                match manifest.said.clone() {
                    Ok((name, description)) => listing.skills.push(SkillBrief {
                        name,
                        description,
                        source_path: shown,
                        source: root.source,
                    }),
                    Err(why) => problems.push((shown, why)),
                }
                now.insert(real, manifest);
            }
            listing.problems = problems
                .into_iter()
                .map(|(source_path, why)| SkillDiagnostic {
                    source_path,
                    source: root.source,
                    diagnostic: why.to_owned(),
                })
                .collect();
            lock(&self.listings).insert(root.clone(), Arc::new(listing));
        }
        now
    }
}

impl Manifest {
    /// None when the file is gone meanwhile.
    fn of(path: &Path, source: SkillSource, known: Option<&Self>) -> Option<Self> {
        let metadata = fs::symlink_metadata(path).ok()?;
        let version = (metadata.len(), metadata.modified().ok());
        if let Some(known) = known.filter(|known| known.version == version) {
            return Some(known.clone());
        }
        let said = match read(path, source) {
            Ok(bytes) => {
                let markdown = path.extension().is_some_and(|extension| extension == "md");
                parse_manifest(&String::from_utf8_lossy(&bytes), markdown)
                    .ok_or("the file gives the skill no name")
            }
            Err(_) => Err("the file cannot be read, is a link or is larger than 1 MiB"),
        };
        if let Err(why) = said {
            tracing::warn!(path = %path.display(), why, "a skill is left out");
        }
        Some(Self { version, said })
    }
}

/// The manifest that makes `dir` a skill, by its name.
fn manifest_in(dir: &Path) -> Option<&'static str> {
    let is_file = |name: &&str| {
        let metadata = fs::symlink_metadata(dir.join(name));
        metadata.is_ok_and(|metadata| metadata.is_file())
    };
    MANIFESTS.into_iter().find(is_file)
}

/// The manifests in a folder of skills, each with the path to show for it and
/// its real path, and what is wrong with the folder.
///
/// A link counts when it leads to the folder of a skill, but not in a project,
/// where it could lead to anything of its reader's. What lies in the folder of a
/// skill belongs to that skill.
fn find(root: &SkillRoot) -> (Vec<(PathBuf, PathBuf)>, Option<&'static str>) {
    let mut found = Vec::new();
    let Ok(real) = root.dir.canonicalize() else {
        return (found, None);
    };
    if root.source.is_project() && real != root.dir {
        return (found, Some("a project's folder of skills cannot be a link"));
    }
    let mut problem = None;
    let mut waiting = vec![(root.dir.clone(), real, 0)];
    let mut visited = 0;
    while let Some((shown, real, depth)) = waiting.pop() {
        visited += 1;
        if visited > MAX_FOLDERS {
            problem = Some("too many folders; some skills are left out");
            break;
        }
        if let Some(name) = manifest_in(&real) {
            found.push((shown.join(name), real.join(name)));
            if depth > 0 {
                continue;
            }
        }
        for entry in fs::read_dir(&real).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let (shown, real) = (shown.join(&name), real.join(&name));
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && depth < MAX_DEPTH && name != ".git" && name != "node_modules" {
                waiting.push((shown, real, depth + 1));
            } else if kind.is_symlink() && !root.source.is_project() {
                let real = real.canonicalize().unwrap_or(real);
                if let Some(name) = manifest_in(&real) {
                    found.push((shown.join(name), real.join(name)));
                }
            }
        }
    }
    found.sort();
    (found, problem)
}

fn read(path: &Path, source: SkillSource) -> io::Result<Vec<u8>> {
    let file = match source.is_project() {
        true => open_unlinked(path)?,
        false => open_regular(path)?,
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(io::Error::other("the file is larger than 1 MiB"));
    }
    Ok(bytes)
}

impl SkillBrief {
    /// The real folder of the skill.
    pub fn folder(&self) -> io::Result<PathBuf> {
        let folder = self.source_path.parent();
        let folder = folder.ok_or_else(|| io::Error::other("the skill has no folder"))?;
        match self.source.is_project() {
            true => Ok(folder.to_path_buf()),
            false => folder.canonicalize(),
        }
    }

    /// The text that says how to do it.
    pub fn read(&self) -> io::Result<Vec<u8>> {
        let name = self.source_path.file_name().unwrap_or_default();
        read(&self.folder()?.join(name), self.source)
    }

    /// Another file of the skill. Nothing outside its folder, also not through a
    /// link in it.
    pub fn read_file(&self, file: &Path) -> io::Result<Vec<u8>> {
        let inside = |part| matches!(part, Component::Normal(_));
        if !file.components().all(inside) {
            return Err(io::Error::other("the path leaves the skill's folder"));
        }
        read(&self.folder()?.join(file), self.source)
    }

    /// The other files of the skill, and whether there are more than these.
    pub fn other_files(&self) -> io::Result<(Vec<String>, bool)> {
        let folder = self.folder()?;
        let hidden = |name: &std::ffi::OsStr| name.to_string_lossy().starts_with('.');
        let entries = WalkDir::new(&folder)
            .min_depth(1)
            .max_depth(MAX_DEPTH)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|entry| {
                !hidden(entry.file_name()) && entry.file_name() != "node_modules"
            });
        let files = entries
            .flatten()
            .filter(|entry| entry.file_type().is_file());
        let mut names: Vec<_> = files
            .filter(|entry| {
                Some(entry.file_name()) != self.source_path.file_name() || entry.depth() > 1
            })
            .filter_map(|entry| {
                let name = entry.path().strip_prefix(&folder).ok()?;
                let parts = name.iter().map(|part| part.to_string_lossy());
                Some(parts.collect::<Vec<_>>().join("/"))
            })
            .take(MAX_NAMES + 1)
            .collect();
        let more = names.len() > MAX_NAMES;
        names.truncate(MAX_NAMES);
        Ok((names, more))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Disk {
        _temp: tempfile::TempDir,
        root: PathBuf,
        library: Library,
    }

    impl Disk {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            Self {
                root: temp.path().canonicalize().unwrap(),
                _temp: temp,
                library: Library::default(),
            }
        }

        fn write(&self, path: &str, text: &str) -> PathBuf {
            let path = self.root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        fn skill(&self, folder: &str, name: &str) -> PathBuf {
            let text = format!("---\nname: {name}\ndescription: from {folder}\n---\nDo it.\n");
            self.write(&format!("{folder}/SKILL.md"), &text)
        }

        fn home(&self, dir: &str, source: SkillSource) -> SkillRoot {
            SkillRoot {
                dir: self.root.join(dir),
                source,
            }
        }
    }

    fn names(index: &SkillIndex) -> Vec<&str> {
        index.skills().iter().map(|one| one.name.as_str()).collect()
    }

    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    #[test]
    fn a_turn_sees_only_what_is_in_memory() {
        let disk = Disk::new();
        let roots = [
            disk.home("agents", SkillSource::Agents),
            disk.home("missing", SkillSource::Codex),
        ];
        let file = disk.skill("agents/docker", "docker");
        assert!(disk.library.index(&roots).is_empty());
        assert_eq!(names(&disk.library.refresh(&roots)), ["docker"]);

        fs::remove_file(file).unwrap();
        disk.skill("agents/deep/er/pdf", "pdf");
        assert_eq!(names(&disk.library.index(&roots)), ["docker"]);
        disk.library.keep(&roots);
        assert_eq!(names(&disk.library.index(&roots)), ["pdf"]);

        disk.library.keep(&roots[1..]);
        assert!(disk.library.index(&roots).is_empty());
        assert!(lock(&disk.library.manifests).is_empty());
    }

    #[test]
    fn a_file_is_read_once_per_version() {
        let disk = Disk::new();
        let file = disk.skill("home/a", "one");
        let root = disk.home("home", SkillSource::Ocean);
        // 500 work folders that have the home folder and one of their own.
        for project in 0..500 {
            let own = project_roots(&disk.root.join(format!("w{project}")));
            let roots: Vec<_> = own.into_iter().chain([root.clone()]).collect();
            assert_eq!(names(&disk.library.refresh(&roots)), ["one"]);
            if project == 0 {
                // The same size and time: nothing says that it changed.
                let modified = fs::metadata(&file).unwrap().modified().unwrap();
                disk.skill("home/a", "two");
                let file = fs::File::options().write(true).open(&file).unwrap();
                file.set_modified(modified).unwrap();
            }
        }
        disk.skill("home/a", "three");
        let roots = [root];
        disk.library.keep(&roots);
        assert_eq!(names(&disk.library.index(&roots)), ["three"]);
    }

    #[test]
    fn the_same_name_counts_once_and_the_more_important_folder_wins() {
        let disk = Disk::new();
        let home = [
            ("ocean", SkillSource::Ocean),
            ("agents", SkillSource::Agents),
            ("claude", SkillSource::Claude),
            ("codex", SkillSource::Codex),
            ("spawner", SkillSource::Spawner),
        ]
        .map(|(dir, source)| disk.home(dir, source));
        let project = project_roots(&disk.root.join("project"));
        let roots: Vec<_> = project.into_iter().chain(home).collect();
        for (at, root) in roots.iter().enumerate() {
            let folder = root.dir.strip_prefix(&disk.root).unwrap();
            let folder = format!("{}/docker", folder.display());
            disk.skill(&folder, if at % 2 == 0 { "Docker" } else { "docker" });
        }
        for left in 0..roots.len() {
            let index = disk.library.refresh(&roots[left..]);
            assert_eq!(index.len(), 1);
            assert_eq!(index.find("docker").unwrap().source, roots[left].source);
        }
    }

    #[test]
    fn what_cannot_be_used_is_named() {
        let disk = Disk::new();
        disk.skill("home/good", "good");
        disk.write("home/yaml/skill.yaml", "name: Yaml\n");
        // What lies in a skill is the skill's.
        disk.skill("home/good/templates/inner", "inner");
        disk.skill("home/node_modules/package", "package");
        let bad = disk.write("home/nameless/SKILL.md", "no name");
        let huge = disk.write("home/huge/SKILL.md", &"# x\n".repeat(300_000));
        let index = disk
            .library
            .refresh(&[disk.home("home", SkillSource::Ocean)]);
        assert_eq!(names(&index), ["good", "Yaml"]);
        let problems = index.diagnostics().iter();
        let problems: Vec<_> = problems.map(|one| one.source_path.clone()).collect();
        assert_eq!(problems, [huge, bad]);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_skill_is_opened_and_nothing_outside_it() {
        let disk = Disk::new();
        let docker = disk.skill("shared/docker", "docker");
        let setup = disk.write("shared/docker/docs/setup.md", "Set it up");
        disk.write("shared/docker/.hidden", "");
        disk.write("shared/key", "private");
        fs::create_dir(disk.root.join("claude")).unwrap();
        let linked = disk.root.join("claude/docker");
        symlink(disk.root.join("shared/docker"), &linked).unwrap();
        // This leads to a folder of skills, not to a skill.
        symlink(disk.root.join("shared"), disk.root.join("claude/all")).unwrap();
        symlink(
            disk.root.join("shared/key"),
            disk.root.join("shared/docker/key"),
        )
        .unwrap();
        symlink(disk.root.join("shared"), disk.root.join("shared/docker/up")).unwrap();

        let root = disk.home("claude", SkillSource::Claude);
        let index = disk.library.refresh(&[root]);
        assert_eq!(names(&index), ["docker"]);
        let skill = index.find("docker").unwrap();
        assert_eq!(skill.source_path, linked.join("SKILL.md"));
        assert_eq!(skill.folder().unwrap(), docker.parent().unwrap());
        assert_eq!(skill.read().unwrap(), fs::read(&docker).unwrap());
        assert_eq!(
            skill.other_files().unwrap(),
            (vec!["docs/setup.md".into()], false)
        );
        let read = |file: &str| skill.read_file(Path::new(file));
        assert_eq!(read("docs/setup.md").unwrap(), fs::read(&setup).unwrap());
        let whole = disk.root.join("shared/key");
        for file in [
            "key",
            "up/key",
            "../key",
            "docs/../../key",
            "none",
            whole.to_str().unwrap(),
        ] {
            assert!(read(file).is_err(), "{file}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_project_uses_no_links() {
        let disk = Disk::new();
        let outside = disk.skill("outside/secret", "secret");
        disk.skill("project/skills/own", "own");
        let project = disk.root.join("project");
        symlink(
            disk.root.join("outside/secret"),
            project.join("skills/linked"),
        )
        .unwrap();
        fs::create_dir(project.join("skills/file")).unwrap();
        symlink(&outside, project.join("skills/file/SKILL.md")).unwrap();
        fs::create_dir(project.join("skills/hard")).unwrap();
        let hard = project.join("skills/hard/SKILL.md");
        fs::hard_link(&outside, &hard).unwrap();
        fs::create_dir(project.join(".claude")).unwrap();
        let claude = project.join(".claude/skills");
        symlink(disk.root.join("outside"), &claude).unwrap();

        let roots = project_roots(&project);
        let index = disk.library.refresh(&roots);
        assert_eq!(names(&index), ["own"]);
        let problems = index.diagnostics().iter();
        let problems: Vec<_> = problems.map(|one| one.source_path.clone()).collect();
        assert_eq!(problems, [hard, claude]);

        // It was a real folder when the list was made.
        let own = index.find("own").unwrap().clone();
        fs::rename(project.join("skills"), project.join("moved")).unwrap();
        symlink(project.join("moved"), project.join("skills")).unwrap();
        assert!(own.read().is_err());
        assert!(disk.library.refresh(&roots).is_empty());
    }

    #[test]
    fn many_files_are_not_all_named() {
        let disk = Disk::new();
        disk.skill("home/big", "big");
        for file in 0..60 {
            disk.write(&format!("home/big/parts/{file:02}.md"), "");
        }
        let root = disk.home("home", SkillSource::Ocean);
        let index = disk.library.refresh(&[root]);
        let (files, more) = index.find("big").unwrap().other_files().unwrap();
        assert_eq!((files.len(), more), (MAX_NAMES, true));
        assert_eq!(files[0], "parts/00.md");
    }

    /// Run with `cargo test -p ocean-skills -- --ignored real_skill`.
    #[test]
    #[ignore = "depends on the host machine's real skill libraries"]
    fn real_skill_libraries_parse() {
        let library = Library::default();
        let config = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        let index = library.refresh(&home_roots(&config.join(".config/ocean-rs")));
        eprintln!("{} skills, {:#?}", index.len(), index.diagnostics());
        assert!(index.skills().iter().all(|skill| !skill.name.is_empty()));
    }
}
