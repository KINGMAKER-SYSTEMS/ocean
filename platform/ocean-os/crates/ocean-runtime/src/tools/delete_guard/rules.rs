//! What the delete guard refuses.
//!
//! [`decide`] looks at the arguments of one `rm`, `unlink`, `mv`, `find` or
//! `rsync` and says whether the real program may run. It reads file metadata
//! and the list of mounted disks and never changes anything, so tests can ask
//! it about `/` or the account's own home folder without running a command.
//!
//! The table it implements is in `docs/OPERATIONS.md`, "Delete guard".

use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

/// A program the guard stands in for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Rm,
    Unlink,
    Mv,
    Find,
    Rsync,
}

impl Program {
    pub const ALL: [Program; 5] = [
        Program::Rm,
        Program::Unlink,
        Program::Mv,
        Program::Find,
        Program::Rsync,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Program::Rm => "rm",
            Program::Unlink => "unlink",
            Program::Mv => "mv",
            Program::Find => "find",
            Program::Rsync => "rsync",
        }
    }

    pub fn from_name(name: &OsStr) -> Option<Self> {
        Self::ALL.into_iter().find(|program| name == program.name())
    }
}

/// The folders to protect, as absolute paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Protected {
    pub homes: Vec<PathBuf>,
    /// Only one named file at a time, and nothing big.
    pub sealed: Vec<PathBuf>,
    /// Nothing inside can be deleted.
    pub locked: Vec<PathBuf>,
    /// Each item directly inside is kept.
    pub keep_children: Vec<PathBuf>,
    /// Folders that disks are mounted in. The root folder of a disk is kept.
    pub disks: Vec<PathBuf>,
}

impl Protected {
    /// What is protected without any settings: the home folders, their login
    /// and settings folders, other settings folders the daemon was given, and
    /// mounted disks.
    pub(super) fn built_in(
        homes: impl IntoIterator<Item = PathBuf>,
        settings_folders: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let mac = cfg!(target_os = "macos");
        let disks: &[&str] = if mac {
            &["/Volumes"]
        } else {
            &["/mnt", "/media", "/run/media"]
        };
        let mut protected = Self {
            disks: disks.iter().map(PathBuf::from).collect(),
            ..Self::default()
        };
        for home in homes {
            if protected.homes.contains(&home) {
                continue;
            }
            protected
                .sealed
                .extend([home.join(".config"), home.join(".local")]);
            protected.locked.push(home.join(".ssh"));
            if mac {
                let library = home.join("Library");
                protected.sealed.push(library.join("Application Support"));
                protected.locked.push(library.join("Keychains"));
            }
            let second_path = on_data_volume(&home);
            protected.homes.push(home);
            protected.homes.extend(second_path);
        }
        for folder in settings_folders {
            if !protected.sealed.contains(&folder) {
                protected.sealed.push(folder);
            }
        }
        protected
    }
}

/// Where macOS shows the disk that holds `/Users` a second time.
const MAC_DATA_VOLUME: &str = "/System/Volumes/Data";

/// The second path of a home folder on macOS. It is the same folder, but the
/// folders above it are others.
fn on_data_volume(home: &Path) -> Option<PathBuf> {
    let path = Path::new(MAC_DATA_VOLUME).join(home.strip_prefix("/").ok()?);
    let id = |path: &Path| Some(id_of(&std::fs::metadata(path).ok()?));
    (cfg!(target_os = "macos") && id(home)? == id(&path)?).then_some(path)
}

/// The bash call a command belongs to.
#[derive(Debug, Clone)]
pub struct Call {
    pub id: String,
    pub working_folder: PathBuf,
    pub started: SystemTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Run the real program.
    Pass,
    /// Run the real program if this file is the call's one allowed file.
    AllowOne(PathBuf),
    Refuse(Refusal),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The command's targets, the refused one first.
    pub paths: Vec<PathBuf>,
    pub protected: PathBuf,
    pub reason: String,
}

/// Decide about one command. `folder` is the folder it runs in.
pub fn decide(
    protected: &Protected,
    call: Option<&Call>,
    program: Program,
    args: &[OsString],
    folder: &Path,
) -> Decision {
    let rules = Rules::new(protected, call, program, folder);
    let result = match program {
        Program::Rm | Program::Unlink => rules.remove(args),
        Program::Mv => rules.rename(args),
        Program::Find => rules.find(args),
        Program::Rsync => rules.rsync(args),
    };
    match result {
        Ok(None) => Decision::Pass,
        Ok(Some(path)) => Decision::AllowOne(path),
        Err(refusal) => Decision::Refuse(refusal),
    }
}

/// Folders at this level or deeper in a sealed folder can be deleted.
const FREE_LEVEL: usize = 5;
/// A working folder at this level or deeper in a sealed folder owns its content.
const WORK_LEVEL: usize = 3;

type Id = (u64, u64);

fn id_of(meta: &Metadata) -> Id {
    (meta.dev(), meta.ino())
}

/// One folder on the way from an item up to `/`.
#[derive(Debug, Clone)]
struct Node {
    path: PathBuf,
    id: Option<Id>,
}

impl Node {
    /// Identity catches links, letter case and folders mounted in two places;
    /// the name is enough when a folder cannot be read.
    fn is(&self, other: &Node) -> bool {
        self.path == other.path || (self.id.is_some() && self.id == other.id)
    }
}

/// `real` and every folder above it, innermost first.
fn chain(real: &Path) -> Vec<Node> {
    real.ancestors()
        .map(|path| Node {
            path: path.to_path_buf(),
            id: std::fs::symlink_metadata(path)
                .ok()
                .map(|meta| id_of(&meta)),
        })
        .collect()
}

/// An existing file, folder or link, at its real location.
#[derive(Debug)]
struct Item {
    chain: Vec<Node>,
    meta: Metadata,
}

impl Item {
    fn path(&self) -> &Path {
        &self.chain[0].path
    }

    fn parent(&self) -> Option<&Node> {
        self.chain.get(1)
    }

    /// How many names this item is below `folder`.
    fn level_in(&self, folder: &Zone) -> Option<usize> {
        level(&self.chain, folder)
    }

    fn contains(&self, folder: &Zone) -> bool {
        folder.chain[1..].iter().any(|node| node.is(&self.chain[0]))
    }

    fn hidden(&self) -> bool {
        self.path()
            .file_name()
            .is_some_and(|name| name.as_bytes().starts_with(b"."))
    }
}

fn level(chain: &[Node], folder: &Zone) -> Option<usize> {
    chain.iter().position(|node| node.is(&folder.chain[0]))
}

/// A protected folder that exists, at its real location.
#[derive(Debug)]
struct Zone {
    chain: Vec<Node>,
}

impl Zone {
    fn path(&self) -> &Path {
        &self.chain[0].path
    }

    fn all(paths: &[PathBuf]) -> Vec<Zone> {
        let mut zones: Vec<Zone> = Vec::new();
        for path in paths {
            let real = match std::fs::canonicalize(path) {
                Ok(real) => real,
                // Nothing there, so nothing to protect.
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(_) => path.clone(),
            };
            zones.push(Zone {
                chain: chain(&real),
            });
            // A protected name can itself be a link. Keep the link too.
            let is_link = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink());
            if let (true, Some(parent), Some(name)) = (is_link, path.parent(), path.file_name()) {
                if let Ok(parent) = std::fs::canonicalize(parent) {
                    zones.push(Zone {
                        chain: chain(&parent.join(name)),
                    });
                }
            }
        }
        zones
    }
}

enum Found {
    Missing,
    At(Item),
    /// It exists, but its real location cannot be worked out.
    Unknown(PathBuf),
}

/// Find what a command argument names. A link is judged by where the link
/// sits; a path that goes through a link, by where it leads.
fn locate(folder: &Path, arg: &OsStr, follow: bool) -> Found {
    if arg.is_empty() {
        return Found::Missing;
    }
    let path = folder.join(arg);
    let bytes = arg.as_bytes();
    let last = bytes.rsplit(|byte| *byte == b'/').next().unwrap_or(bytes);
    let missing = |error: &std::io::Error| {
        matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
    };
    if follow || matches!(last, b"" | b"." | b"..") {
        return match std::fs::canonicalize(&path) {
            Ok(real) => match std::fs::symlink_metadata(&real) {
                Ok(meta) => Found::At(Item {
                    chain: chain(&real),
                    meta,
                }),
                Err(_) => Found::Unknown(path),
            },
            Err(error) if missing(&error) => Found::Missing,
            Err(_) => Found::Unknown(path),
        };
    }
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if missing(&error) => return Found::Missing,
        Err(_) => return Found::Unknown(path),
    };
    let real = path
        .parent()
        .and_then(|parent| std::fs::canonicalize(parent).ok())
        .zip(path.file_name())
        .map(|(parent, name)| parent.join(name));
    match real {
        Some(real) => Found::At(Item {
            chain: chain(&real),
            meta,
        }),
        None => Found::Unknown(path),
    }
}

/// What the table says about one item.
enum Rule {
    Allow,
    AllowOne,
    Refuse(PathBuf),
}

/// `Ok(Some(path))` means: allowed if `path` is the call's one file.
type Outcome = Result<Option<PathBuf>, Refusal>;

struct Rules<'a> {
    homes: Vec<Zone>,
    sealed: Vec<Zone>,
    locked: Vec<Zone>,
    keep_children: Vec<Zone>,
    disks: Vec<Zone>,
    call: Option<&'a Call>,
    /// The folder the turn runs in, which can differ from `folder`.
    working: Option<Zone>,
    program: Program,
    folder: &'a Path,
}

impl<'a> Rules<'a> {
    fn new(
        protected: &Protected,
        call: Option<&'a Call>,
        program: Program,
        folder: &'a Path,
    ) -> Self {
        Self {
            homes: Zone::all(&protected.homes),
            sealed: Zone::all(&protected.sealed),
            locked: Zone::all(&protected.locked),
            keep_children: Zone::all(&protected.keep_children),
            disks: Zone::all(&protected.disks),
            call,
            working: call.and_then(|call| {
                let real = std::fs::canonicalize(&call.working_folder).ok()?;
                Some(Zone {
                    chain: chain(&real),
                })
            }),
            program,
            folder,
        }
    }

    // --- The table -------------------------------------------------------

    /// The table for one target.
    fn judge(&self, item: &Item) -> Rule {
        let protected = self
            .holds_protected(item)
            .or_else(|| self.holds_kept_items(item));
        if let Some(protected) = protected {
            return Rule::Refuse(protected);
        }
        if let Some(locked) = self.locked.iter().find(|z| item.level_in(z).is_some()) {
            return Rule::Refuse(locked.path().to_path_buf());
        }
        if let Some((level, sealed)) = self.sealed_level(&item.chain) {
            let refuse = Rule::Refuse(match level {
                0 => sealed.path().to_path_buf(),
                _ => item.path().to_path_buf(),
            });
            return if level == 0 {
                refuse
            } else if self.in_deep_working_folder(item, sealed) || self.is_new(&item.meta) {
                Rule::Allow
            } else if level == 1 {
                refuse
            } else if level >= FREE_LEVEL {
                Rule::Allow
            } else if item.meta.is_dir() {
                refuse
            } else {
                Rule::AllowOne
            };
        }
        if self.is_kept(item) && !self.is_new_home_folder(item) {
            return Rule::Refuse(item.path().to_path_buf());
        }
        Rule::Allow
    }

    /// `/`, a home folder, a parent of one, or any folder that holds a
    /// protected folder. Returns the folder that must stay.
    fn holds_protected(&self, item: &Item) -> Option<PathBuf> {
        if item.parent().is_none() {
            return Some(item.path().to_path_buf());
        }
        if let Some(home) = self
            .homes
            .iter()
            .find(|z| item.level_in(z) == Some(0) || item.contains(z))
        {
            return Some(home.path().to_path_buf());
        }
        self.sealed
            .iter()
            .chain(&self.locked)
            .find(|z| item.contains(z))
            .map(|z| z.path().to_path_buf())
    }

    /// A `keep_children` folder, the root folder of a disk, or a folder that
    /// holds one. Deleting it would delete every item that must be kept.
    fn holds_kept_items(&self, item: &Item) -> Option<PathBuf> {
        self.keep_children
            .iter()
            .find(|z| item.level_in(z) == Some(0) || item.contains(z))
            .map(|z| z.path().to_path_buf())
            .or_else(|| self.disk_in(&item.chain))
    }

    /// The root folder of a mounted disk that this folder is or holds.
    fn disk_in(&self, chain: &[Node]) -> Option<PathBuf> {
        let level = self.disks.iter().find_map(|z| level(chain, z))?;
        let folder = &chain[0].path;
        if cfg!(target_os = "macos") {
            return (level == 1).then(|| folder.clone());
        }
        // Elsewhere a disk can be mounted at any depth. The folder itself
        // comes before the folders in it.
        let disks = mounted_disks().into_iter();
        disks.filter(|disk| disk.starts_with(folder)).min()
    }

    fn is_protected_folder(&self, item: &Item) -> bool {
        let mut zones = self.sealed.iter().chain(&self.locked);
        zones.any(|z| item.level_in(z) == Some(0))
    }

    /// The level in the nearest sealed folder. The nearest one is the
    /// strictest when one sealed folder sits inside another.
    fn sealed_level(&self, chain: &[Node]) -> Option<(usize, &Zone)> {
        self.sealed
            .iter()
            .filter_map(|z| Some((level(chain, z)?, z)))
            .min_by_key(|(level, _)| *level)
    }

    /// Inside the working folder, when that is deep enough in a sealed folder.
    fn in_deep_working_folder(&self, item: &Item, sealed: &Zone) -> bool {
        self.working.as_ref().is_some_and(|working| {
            item.level_in(working).is_some_and(|level| level > 0)
                && level(&working.chain, sealed).is_some_and(|level| level >= WORK_LEVEL)
        })
    }

    fn is_working_folder(&self, item: &Item) -> bool {
        self.working
            .as_ref()
            .is_some_and(|working| item.level_in(working) == Some(0))
    }

    /// Created since this bash call began. An unknown creation time is old.
    fn is_new(&self, meta: &Metadata) -> bool {
        self.call
            .is_some_and(|call| meta.created().is_ok_and(|created| created >= call.started))
    }

    fn is_new_home_folder(&self, item: &Item) -> bool {
        item.meta.is_dir() && !item.hidden() && self.in_home(item) && self.is_new(&item.meta)
    }

    fn in_home(&self, item: &Item) -> bool {
        self.homes.iter().any(|home| item.level_in(home) == Some(1))
    }

    fn is_kept(&self, item: &Item) -> bool {
        let Some(parent) = item.parent() else {
            return true;
        };
        // On macOS `/tmp`, `/var` and `/etc` are links into `/private`.
        let like_root = ["/private", MAC_DATA_VOLUME].map(Path::new);
        if item.chain.len() == 2
            || (cfg!(target_os = "macos") && like_root.iter().any(|path| parent.path == *path))
        {
            return true;
        }
        if self.in_home(item) && (item.meta.is_dir() || item.hidden()) {
            return true;
        }
        if cfg!(target_os = "macos")
            && parent.path.file_name() == Some(OsStr::new("Library"))
            && self.homes.iter().any(|home| item.level_in(home) == Some(2))
        {
            return true;
        }
        self.keep_children
            .iter()
            .any(|z| item.level_in(z) == Some(1))
    }

    // --- Whole commands --------------------------------------------------

    fn refuse(&self, items: &[Item], path: &Path, protected: PathBuf, reason: String) -> Refusal {
        let mut paths = vec![path.to_path_buf()];
        paths.extend(
            items
                .iter()
                .map(|item| item.path().to_path_buf())
                .filter(|other| other != path),
        );
        Refusal {
            paths,
            protected,
            reason,
        }
    }

    fn refuse_unknown(&self, path: &Path) -> Refusal {
        self.refuse(
            &[],
            path,
            path.to_path_buf(),
            format!(
                "the real location of {} could not be worked out",
                path.display()
            ),
        )
    }

    /// "this rm would delete X, which Ocean protects"
    fn refuse_item(&self, items: &[Item], item: &Item, protected: PathBuf) -> Refusal {
        let verb = match self.program {
            Program::Mv => "move",
            Program::Rm | Program::Unlink => "delete",
            Program::Find | Program::Rsync if item.meta.is_dir() => "delete files in",
            Program::Find | Program::Rsync => "delete",
        };
        let holds = protected != item.path() && protected.starts_with(item.path());
        let why = if holds {
            format!(
                "which holds {}, and Ocean protects that",
                protected.display()
            )
        } else {
            "which Ocean protects".to_owned()
        };
        let reason = format!(
            "this {} would {verb} {}, {why}",
            self.program.name(),
            item.path().display()
        );
        self.refuse(items, item.path(), protected, reason)
    }

    /// Locate the arguments. Missing ones are left to the real program.
    fn items(&self, args: &[OsString], follow: bool) -> Result<Vec<Item>, Refusal> {
        let mut items = Vec::new();
        for arg in args {
            match locate(self.folder, arg, follow) {
                Found::Missing => {}
                Found::At(item) => items.push(item),
                Found::Unknown(path) => return Err(self.refuse_unknown(&path)),
            }
        }
        Ok(items)
    }

    /// Turn the per-item results into one answer for the whole command.
    fn settle<'i>(
        &self,
        items: &[Item],
        rules: impl IntoIterator<Item = (&'i Item, Rule)>,
    ) -> Outcome {
        let mut one: Option<&Item> = None;
        let mut second: Option<&Item> = None;
        for (item, rule) in rules {
            match rule {
                Rule::Allow => {}
                Rule::Refuse(protected) => return Err(self.refuse_item(items, item, protected)),
                Rule::AllowOne => match one {
                    None => one = Some(item),
                    Some(first) if first.path() != item.path() => second = second.or(Some(item)),
                    Some(_) => {}
                },
            }
        }
        // Without a call there is nothing to count the one file against.
        let too_many = second.or(one.filter(|_| self.call.is_none()));
        if let Some(item) = too_many {
            return Err(one_file_refusal(self.program, item.path()));
        }
        Ok(one.map(|item| item.path().to_path_buf()))
    }

    /// Refuse when the named items are everything visible in a folder that
    /// matters.
    fn check_emptied(&self, all: &[Item], leaving: &[&Item]) -> Result<(), Refusal> {
        let mut groups: BTreeMap<&Path, Vec<&Item>> = BTreeMap::new();
        for item in leaving {
            if let Some(parent) = item.parent() {
                groups.entry(&parent.path).or_default().push(item);
            }
        }
        for (folder, items) in groups {
            // With only new items, nothing from before the call would be lost.
            if items.len() < 2 || items.iter().all(|item| self.is_new(&item.meta)) {
                continue;
            }
            let chain = &items[0].chain[1..];
            let is_working = self
                .working
                .as_ref()
                .is_some_and(|working| working.chain[0].is(&chain[0]));
            let is_disk = self.disk_in(chain).is_some_and(|disk| disk == folder);
            let watched = is_disk
                || if is_working {
                    self.sealed_level(chain).is_some()
                } else {
                    self.homes.iter().any(|home| level(chain, home) == Some(1))
                        && !std::fs::symlink_metadata(folder).is_ok_and(|meta| self.is_new(&meta))
                };
            if watched && empties(folder, &items) {
                return Err(self.refuse(
                    all,
                    folder,
                    folder.to_path_buf(),
                    format!("this would empty {}", folder.display()),
                ));
            }
        }
        Ok(())
    }

    fn remove(&self, args: &[OsString]) -> Outcome {
        let items = self.items(&removal_targets(args), false)?;
        let outcome = self.settle(&items, items.iter().map(|item| (item, self.judge(item))))?;
        self.check_emptied(&items, &items.iter().collect::<Vec<_>>())?;
        Ok(outcome)
    }

    fn rename(&self, args: &[OsString]) -> Outcome {
        let parsed = MoveArgs::parse(args);
        let Some((target, sources)) = parsed.split() else {
            return Ok(None); // Not a complete command; the real one explains.
        };
        let path = self.folder.join(&target);
        let kept_link = parsed.keep_target_link
            && std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_symlink());
        let into_folder = parsed.target_folder.is_some()
            || (!parsed.exact_target
                && !kept_link
                && std::fs::metadata(&path).is_ok_and(|meta| meta.is_dir()));
        let target_folder = self.target_folder(&target, into_folder);
        let mut moves: Vec<(Item, Option<Zone>)> = Vec::new();
        for source in sources {
            let item = match locate(self.folder, source, false) {
                Found::Missing => continue,
                Found::At(item) => item,
                Found::Unknown(path) => return Err(self.refuse_unknown(&path)),
            };
            let replaced = if into_folder {
                item.path()
                    .file_name()
                    .map(|name| Path::new(&target).join(name).into_os_string())
            } else {
                Some(target.clone())
            };
            let replaced = replaced.map(|path| locate(self.folder, &path, false));
            if let Some(Found::At(replaced)) = replaced {
                self.check_empty_replacement(&item, &replaced)?;
                if parsed.exchange {
                    let parent = item.parent().map(|node| Zone {
                        chain: chain(&node.path),
                    });
                    moves.push((replaced, parent));
                }
            }
            let target_folder = target_folder
                .as_deref()
                .map(|real| Zone { chain: chain(real) });
            moves.push((item, target_folder));
        }
        let rules: Vec<Rule> = moves
            .iter()
            .map(|(item, target)| self.judge_move(item, target.as_ref()))
            .collect();
        let mut leaving = vec![false; moves.len()];
        for (leaves, (item, target)) in leaving.iter_mut().zip(&moves) {
            // Moving into a folder below the old one does not empty it.
            *leaves = !target.as_ref().is_some_and(|target| {
                item.parent()
                    .is_some_and(|parent| target.chain.iter().any(|node| node.is(parent)))
            });
        }
        let items: Vec<Item> = moves.into_iter().map(|(item, _)| item).collect();
        let outcome = self.settle(&items, items.iter().zip(rules))?;
        let leaving: Vec<&Item> = items
            .iter()
            .zip(leaving)
            .filter_map(|(item, leaves)| leaves.then_some(item))
            .collect();
        self.check_emptied(&items, &leaving)?;
        Ok(outcome)
    }

    /// The real folder that moved items land in.
    fn target_folder(&self, target: &OsStr, into_folder: bool) -> Option<PathBuf> {
        let path = self.folder.join(target);
        let folder = if into_folder { &path } else { path.parent()? };
        std::fs::canonicalize(folder).ok()
    }

    fn judge_move(&self, item: &Item, target: Option<&Zone>) -> Rule {
        // A protected folder can itself be a link, which must stay in place.
        let must_stay = self.holds_protected(item).is_some()
            || self.holds_kept_items(item).is_some()
            || self.is_protected_folder(item);
        if let (Some(target), false) = (target, must_stay) {
            let same_folder = item
                .parent()
                .is_some_and(|parent| parent.is(&target.chain[0]));
            if same_folder && !item.meta.is_dir() {
                return Rule::Allow;
            }
            if !self.locked.iter().any(|z| item.level_in(z).is_some()) {
                if let Some((from, sealed)) = self.sealed_level(&item.chain) {
                    if from >= 2 && level(&target.chain, sealed).is_some() {
                        return Rule::Allow;
                    }
                }
            }
        }
        self.judge(item)
    }

    /// Programs save a file by moving a finished copy over it. An empty copy
    /// over a file with content means the copy was never finished.
    fn check_empty_replacement(&self, item: &Item, replaced: &Item) -> Result<(), Refusal> {
        let empty_over_content = item.meta.is_file()
            && item.meta.len() == 0
            && replaced.meta.is_file()
            && replaced.meta.len() > 0;
        let matters = self.is_kept(replaced)
            || self.sealed_level(&replaced.chain).is_some()
            || self.locked.iter().any(|z| replaced.level_in(z).is_some());
        if empty_over_content && matters {
            let path = replaced.path();
            return Err(self.refuse(
                &[],
                path,
                path.to_path_buf(),
                format!("an empty file would replace {}", path.display()),
            ));
        }
        Ok(())
    }

    /// The rule for a folder whose content a command would delete.
    fn judge_sweep(&self, item: &Item, filtered: bool) -> Rule {
        if let Some(protected) = self.holds_protected(item) {
            return Rule::Refuse(protected);
        }
        if is_temporary_folder(item) {
            return Rule::Allow;
        }
        if !item.meta.is_dir() {
            return self.judge(item);
        }
        if let Some(locked) = self.locked.iter().find(|z| item.level_in(z).is_some()) {
            return Rule::Refuse(locked.path().to_path_buf());
        }
        let refuse = Rule::Refuse(item.path().to_path_buf());
        if let Some((level, sealed)) = self.sealed_level(&item.chain) {
            let allowed = if level == 0 {
                false
            } else if self.is_working_folder(item) {
                filtered && level >= WORK_LEVEL
            } else {
                level >= FREE_LEVEL
                    || self.in_deep_working_folder(item, sealed)
                    || self.is_new(&item.meta)
            };
            return if allowed { Rule::Allow } else { refuse };
        }
        let kept =
            self.is_kept(item) && !self.is_working_folder(item) && !self.is_new_home_folder(item);
        if (kept || self.holds_kept_items(item).is_some()) && !filtered {
            refuse
        } else {
            Rule::Allow
        }
    }

    fn sweep(&self, items: &[Item], filtered: bool) -> Outcome {
        let rules = items
            .iter()
            .map(|item| (item, self.judge_sweep(item, filtered)));
        let outcome = self.settle(items, rules)?;
        if !filtered {
            self.check_emptied(items, &items.iter().collect::<Vec<_>>())?;
        }
        Ok(outcome)
    }

    fn find(&self, args: &[OsString]) -> Outcome {
        let parsed = FindArgs::parse(args);
        if !parsed.deletes {
            return Ok(None);
        }
        if parsed.starts_from_file {
            return Err(self.refuse(
                &[],
                self.folder,
                self.folder.to_path_buf(),
                "this find reads its starting folders from a file, so they could not be checked"
                    .to_owned(),
            ));
        }
        let items = self.items(&parsed.starts, parsed.follow)?;
        self.sweep(&items, parsed.filtered)
    }

    fn rsync(&self, args: &[OsString]) -> Outcome {
        let parsed = RsyncArgs::parse(args);
        if parsed.dry_run {
            return Ok(None);
        }
        let last = parsed.operands.len().saturating_sub(1);
        if last == 0 {
            return Ok(None); // One path only lists it.
        }
        let mut items = Vec::new();
        if parsed.deletes {
            // The first path is always a source.
            for target in last.saturating_sub(parsed.uncertain).max(1)..=last {
                items.extend(self.mirrored(&parsed, target)?);
            }
        }
        let staying = items.len();
        if parsed.removes_sources {
            let sources = parsed.operands[..last].iter();
            let local: Vec<_> = sources.filter(|path| !is_remote(path)).cloned().collect();
            items.extend(self.items(&local, false)?);
        }
        let rules = items
            .iter()
            .map(|item| (item, self.judge_sweep(item, false)));
        let outcome = self.settle(&items, rules)?;
        // A folder that rsync copies to stays, so it leaves nothing empty.
        self.check_emptied(&items, &items[staying..].iter().collect::<Vec<_>>())?;
        Ok(outcome)
    }

    /// The folders in which `rsync --delete` deletes when the operand at
    /// `target` is the destination: `dest/src` for the source `src`, and
    /// `dest` itself for `src/`.
    fn mirrored(&self, parsed: &RsyncArgs, target: usize) -> Result<Vec<Item>, Refusal> {
        let (sources, target) = (&parsed.operands[..target], &parsed.operands[target]);
        if is_remote(target) {
            return Ok(Vec::new());
        }
        let mut whole = parsed.whole_target;
        let mut folders = Vec::new();
        for source in sources {
            match name_in_target(source) {
                Some(name) => folders.push(Path::new(target).join(name).into_os_string()),
                None => whole = true,
            }
        }
        // rsync writes through a link to the folder behind it.
        let mut items = self.items(&folders, true)?;
        // A file is only replaced, as it is without `--delete`.
        items.retain(|item| item.meta.is_dir());
        if whole {
            items.extend(self.items(std::slice::from_ref(target), true)?);
        }
        Ok(items)
    }
}

/// The refusal once a call has used its one file.
pub(super) fn one_file_refusal(program: Program, path: &Path) -> Refusal {
    Refusal {
        paths: vec![path.to_path_buf()],
        protected: path.to_path_buf(),
        reason: format!(
            "this {} would {} {}, and only one file per command can be removed from this folder",
            program.name(),
            if program == Program::Mv {
                "move"
            } else {
                "delete"
            },
            path.display()
        ),
    }
}

/// Whether `items`, all directly in `folder`, are every visible item in it.
fn empties(folder: &Path, items: &[&Item]) -> bool {
    let names: HashSet<_> = items.iter().map(|item| item.path().file_name()).collect();
    let ids: HashSet<Id> = items.iter().map(|item| id_of(&item.meta)).collect();
    let Ok(entries) = std::fs::read_dir(folder) else {
        return true; // It cannot be ruled out.
    };
    let mut visible = 0;
    for entry in entries {
        let Ok(entry) = entry else { return true };
        let name = entry.file_name();
        if name.as_bytes().starts_with(b".") {
            continue;
        }
        visible += 1;
        // The name can differ in letter case, so compare identity too.
        if !names.contains(&Some(name.as_os_str()))
            && !entry
                .metadata()
                .is_ok_and(|meta| ids.contains(&id_of(&meta)))
        {
            return false;
        }
    }
    visible > 0
}

/// Where Linux has mounted something, from its own list.
fn mounted_disks() -> Vec<PathBuf> {
    let mounts = std::fs::read("/proc/self/mounts").unwrap_or_default();
    String::from_utf8_lossy(&mounts)
        .lines()
        .filter_map(|line| line.split(' ').nth(1))
        .map(|folder| {
            // The list has some characters as octal numbers.
            let folder = folder.replace("\\040", " ").replace("\\011", "\t");
            PathBuf::from(folder.replace("\\012", "\n").replace("\\134", "\\"))
        })
        .collect()
}

/// A system temporary folder, or the link to one.
fn is_temporary_folder(item: &Item) -> bool {
    ["/tmp", "/var/tmp"].iter().any(|path| {
        item.path() == Path::new(path)
            || std::fs::canonicalize(path).is_ok_and(|real| real == item.path())
    })
}

// --- Arguments -----------------------------------------------------------

/// Every argument that can name a target. Some systems accept options after
/// the first target and others read them as file names, so those are checked
/// as well; one that is really an option names no file and changes nothing.
fn removal_targets(args: &[OsString]) -> Vec<OsString> {
    let mut targets = Vec::new();
    let mut only_paths = false;
    for arg in args {
        let bytes = arg.as_bytes();
        if only_paths || !targets.is_empty() || !bytes.starts_with(b"-") || bytes == b"-" {
            if only_paths || bytes != b"--" {
                targets.push(arg.clone());
            } else {
                only_paths = true;
            }
        } else if bytes == b"--" {
            only_paths = true;
        }
    }
    targets
}

/// The value of `--name=value`, or the next argument for `--name value`.
/// `name` may be shortened, as GNU programs allow.
fn long_value(
    arg: &str,
    name: &str,
    shortest: usize,
    rest: &mut std::slice::Iter<'_, OsString>,
) -> Option<Option<OsString>> {
    let body = arg.strip_prefix("--")?;
    let (key, value) = match body.split_once('=') {
        Some((key, value)) => (key, Some(value)),
        None => (body, None),
    };
    if key.len() < shortest || !name.starts_with(key) {
        return None;
    }
    Some(match value {
        Some(value) => Some(OsString::from(value)),
        None => rest.next().cloned(),
    })
}

#[derive(Default)]
struct MoveArgs {
    operands: Vec<OsString>,
    target_folder: Option<OsString>,
    /// `-T`: the last path is the new name, not a folder.
    exact_target: bool,
    /// `-h` on BSD: the same, when the last path is a link.
    keep_target_link: bool,
    exchange: bool,
}

impl MoveArgs {
    fn parse(args: &[OsString]) -> Self {
        let mut parsed = Self::default();
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            let bytes = arg.as_bytes();
            if bytes == b"--" {
                parsed.operands.extend(rest.by_ref().cloned());
            } else if bytes.starts_with(b"--") {
                let text = arg.to_string_lossy();
                if let Some(folder) = long_value(&text, "target-directory", 1, &mut rest) {
                    // Keep the exact bytes of an attached value.
                    parsed.target_folder = bytes
                        .iter()
                        .position(|byte| *byte == b'=')
                        .map(|at| OsStr::from_bytes(&bytes[at + 1..]).to_os_string())
                        .or(folder);
                } else if text.len() > 5 && "--no-target-directory".starts_with(&*text) {
                    parsed.exact_target = true;
                } else if text == "--exchange" {
                    parsed.exchange = true;
                } else {
                    // Takes a value that must not be read as a path.
                    let _ = long_value(&text, "suffix", 2, &mut rest);
                }
            } else if bytes.len() > 1 && bytes[0] == b'-' {
                for (at, flag) in bytes.iter().enumerate().skip(1) {
                    match flag {
                        b't' | b'S' => {
                            let attached = &bytes[at + 1..];
                            let value = if attached.is_empty() {
                                rest.next().cloned()
                            } else {
                                Some(OsStr::from_bytes(attached).to_os_string())
                            };
                            if *flag == b't' {
                                parsed.target_folder = value;
                            }
                            break;
                        }
                        b'T' => parsed.exact_target = true,
                        b'h' => parsed.keep_target_link = true,
                        _ => {}
                    }
                }
            } else {
                parsed.operands.push(arg.clone());
            }
        }
        parsed
    }

    /// The target, and the paths moved to it.
    fn split(&self) -> Option<(OsString, &[OsString])> {
        if let Some(folder) = &self.target_folder {
            return Some((folder.clone(), &self.operands));
        }
        let (target, sources) = self.operands.split_last()?;
        (!sources.is_empty()).then(|| (target.clone(), sources))
    }
}

#[derive(Default)]
struct FindArgs {
    starts: Vec<OsString>,
    starts_from_file: bool,
    follow: bool,
    deletes: bool,
    /// Every action that deletes comes after a test that picks out files.
    filtered: bool,
}

/// What is known of a find expression, or of a `(` group in it, up to the
/// word being read.
#[derive(Default)]
struct FindGroup {
    /// There is a filter since the last `-o`.
    filtered: bool,
    /// Something before the last `-o` has no filter.
    unfiltered_before: bool,
    /// A filter in front of the group applies to all of it.
    filtered_outside: bool,
    /// The group follows a `!`.
    negated: bool,
}

impl FindArgs {
    fn parse(args: &[OsString]) -> Self {
        let mut parsed = Self::default();
        let mut index = 0;
        while let Some(arg) = args.get(index) {
            let bytes = arg.as_bytes();
            match bytes {
                b"--" => {
                    index += 1;
                    break;
                }
                b"-D" => index += 2,
                b"-f" => {
                    parsed.starts.extend(args.get(index + 1).cloned());
                    index += 2;
                }
                _ if bytes.starts_with(b"-O") => index += 1,
                [b'-', flags @ ..]
                    if !flags.is_empty() && flags.iter().all(|f| b"HLPEXdsx".contains(f)) =>
                {
                    for flag in flags {
                        match flag {
                            b'H' | b'L' => parsed.follow = true,
                            b'P' => parsed.follow = false,
                            _ => {}
                        }
                    }
                    index += 1;
                }
                _ => break,
            }
        }
        while let Some(arg) = args.get(index) {
            let bytes = arg.as_bytes();
            if (bytes.starts_with(b"-") && bytes.len() > 1)
                || matches!(bytes, b"(" | b")" | b"!" | b",")
            {
                break;
            }
            parsed.starts.push(arg.clone());
            index += 1;
        }
        if parsed.starts.is_empty() {
            parsed.starts.push(OsString::from("."));
        }
        parsed.read_tests(&args[index..]);
        parsed
    }

    fn read_tests(&mut self, tests: &[OsString]) {
        self.filtered = true;
        let mut group = FindGroup::default();
        let mut outer = Vec::new();
        // A test after `!` only leaves something out, so it is no filter. An
        // age picks out files on either side of a date.
        let mut negated = false;
        let mut index = 0;
        while let Some(test) = tests.get(index) {
            index += 1;
            let test = test.to_string_lossy();
            let mut filter = false;
            let mut age = false;
            match &*test {
                "!" | "-not" => {
                    negated = true;
                    continue;
                }
                "(" => {
                    let inner = FindGroup {
                        filtered_outside: group.filtered || group.filtered_outside,
                        negated,
                        ..FindGroup::default()
                    };
                    outer.push(std::mem::replace(&mut group, inner));
                }
                ")" => {
                    if let Some(around) = outer.pop() {
                        let inner = std::mem::replace(&mut group, around);
                        group.filtered |=
                            inner.filtered && !inner.unfiltered_before && !inner.negated;
                    }
                }
                "-o" | "-or" => {
                    group.unfiltered_before |= !group.filtered;
                    group.filtered = false;
                }
                "," => {
                    group.unfiltered_before = false;
                    group.filtered = false;
                }
                "-files0-from" => self.starts_from_file = true,
                "-delete" => self.delete_here(&group),
                "-exec" | "-execdir" | "-ok" | "-okdir" => {
                    let program = tests.get(index).map(Path::new).and_then(Path::file_name);
                    if program
                        .and_then(Program::from_name)
                        .is_some_and(|p| matches!(p, Program::Rm | Program::Unlink | Program::Mv))
                    {
                        self.delete_here(&group);
                    }
                    // Skip the command, so its words are not read as tests.
                    while let Some(word) = tests.get(index) {
                        index += 1;
                        if word == ";" || (word == "+" && tests[index - 2] == "{}") {
                            break;
                        }
                    }
                }
                "-name" | "-iname" | "-path" | "-ipath" | "-wholename" | "-iwholename"
                | "-lname" | "-ilname" | "-regex" | "-iregex" => {
                    let everything: &[u8] = if test.ends_with("regex") {
                        b".*/^$+()?"
                    } else {
                        b"*?/"
                    };
                    filter = tests.get(index).is_some_and(|pattern| {
                        !pattern
                            .as_bytes()
                            .iter()
                            .all(|byte| everything.contains(byte))
                    });
                    index += 1;
                }
                "-empty" | "-size" | "-used" => filter = true,
                "-mtime" | "-atime" | "-ctime" | "-mmin" | "-amin" | "-cmin" | "-Btime"
                | "-Bmin" | "-anewer" | "-cnewer" | "-Bnewer" => age = true,
                other if other.starts_with("-newer") => age = true,
                _ => {}
            }
            group.filtered |= age || (filter && !negated);
            negated = false;
        }
    }

    fn delete_here(&mut self, group: &FindGroup) {
        self.deletes = true;
        self.filtered &= group.filtered || group.filtered_outside;
    }
}

/// rsync options that take their value from the next argument.
const RSYNC_VALUES: [&str; 63] = [
    "address",
    "backup-dir",
    "block-size",
    "bwlimit",
    "cc",
    "checksum-choice",
    "checksum-seed",
    "chmod",
    "chown",
    "compare-dest",
    "compress-choice",
    "compress-level",
    "compress-threads",
    "config",
    "contimeout",
    "copy-as",
    "copy-dest",
    "debug",
    "dparam",
    "early-input",
    "exclude",
    "exclude-from",
    "files-from",
    "filter",
    "groupmap",
    "iconv",
    "include",
    "include-from",
    "info",
    "link-dest",
    "log-file",
    "log-file-format",
    "log-format",
    "max-alloc",
    "max-delete",
    "max-size",
    "min-size",
    "modify-window",
    "only-write-batch",
    "out-format",
    "outbuf",
    "partial-dir",
    "password-file",
    "port",
    "protocol",
    "read-batch",
    "remote-option",
    "rsh",
    "rsync-path",
    "skip-compress",
    "sockopts",
    "stderr",
    "stop-after",
    "stop-at",
    "suffix",
    "temp-dir",
    "time-limit",
    "timeout",
    "usermap",
    "write-batch",
    "zc",
    "zl",
    "zt",
];

/// rsync options without a value. `--no-` in front of a name has none either.
const RSYNC_FLAGS: [&str; 78] = [
    "8-bit-output",
    "acls",
    "append",
    "append-verify",
    "archive",
    "atimes",
    "backup",
    "blocking-io",
    "cache",
    "checksum",
    "compress",
    "copy-devices",
    "copy-dirlinks",
    "copy-links",
    "copy-unsafe-links",
    "crtimes",
    "cvs-exclude",
    "delay-updates",
    "devices",
    "dirs",
    "executability",
    "existing",
    "extended-attributes",
    "fake-super",
    "force",
    "from0",
    "fsync",
    "fuzzy",
    "group",
    "hard-links",
    "human-readable",
    "ignore-errors",
    "ignore-existing",
    "ignore-missing-args",
    "ignore-non-existing",
    "ignore-times",
    "inc-recursive",
    "inplace",
    "ipv4",
    "ipv6",
    "itemize-changes",
    "keep-dirlinks",
    "links",
    "mkpath",
    "munge-links",
    "new-compress",
    "numeric-ids",
    "old-args",
    "old-compress",
    "old-dirs",
    "omit-dir-times",
    "omit-link-times",
    "one-file-system",
    "open-noatime",
    "owner",
    "partial",
    "perms",
    "preallocate",
    "progress",
    "protect-args",
    "prune-empty-dirs",
    "quiet",
    "recursive",
    "relative",
    "safe-links",
    "secluded-args",
    "size-only",
    "sparse",
    "specials",
    "stats",
    "super",
    "times",
    "trust-sender",
    "update",
    "verbose",
    "whole-file",
    "write-devices",
    "xattrs",
];

#[derive(Default)]
struct RsyncArgs {
    operands: Vec<OsString>,
    /// How many of the last operands can be the value of an option that this
    /// parser does not know. Then the destination is an earlier one.
    uncertain: usize,
    deletes: bool,
    /// The names of the sources do not say where in the destination it deletes.
    whole_target: bool,
    removes_sources: bool,
    dry_run: bool,
}

impl RsyncArgs {
    fn parse(args: &[OsString]) -> Self {
        let mut parsed = Self::default();
        let mut rest = args.iter();
        let mut after_unknown = false;
        while let Some(arg) = rest.next() {
            let bytes = arg.as_bytes();
            let may_be_value = std::mem::take(&mut after_unknown);
            if bytes == b"--" {
                for operand in rest.by_ref() {
                    parsed.operand(operand, false);
                }
            } else if let Some(name) = bytes.strip_prefix(b"--") {
                let name = String::from_utf8_lossy(name);
                let (name, attached) = match name.split_once('=') {
                    Some((name, _)) => (name, true),
                    None => (&*name, false),
                };
                parsed.whole_target |=
                    matches!(name, "relative" | "files-from" | "delete-missing-args");
                match name {
                    "del" => parsed.deletes = true,
                    "remove-source-files" | "remove-sent-files" => parsed.removes_sources = true,
                    "dry-run" | "list-only" => parsed.dry_run = true,
                    name if name.starts_with("delete") => parsed.deletes = true,
                    name if RSYNC_VALUES.contains(&name) => {
                        if !attached {
                            rest.next();
                        }
                    }
                    name if name.starts_with("no-") || RSYNC_FLAGS.contains(&name) => {}
                    _ => {
                        parsed.whole_target = true;
                        after_unknown = !attached;
                    }
                }
            } else if bytes.len() > 1 && bytes[0] == b'-' {
                for (at, flag) in bytes.iter().enumerate().skip(1) {
                    match flag {
                        b'n' => parsed.dry_run = true,
                        b'R' => parsed.whole_target = true,
                        b'e' | b'f' | b'T' | b'M' | b'B' | b'@' => {
                            if at + 1 == bytes.len() {
                                rest.next();
                            }
                            break;
                        }
                        _ => {}
                    }
                }
            } else {
                parsed.operand(arg, may_be_value);
            }
        }
        parsed
    }

    fn operand(&mut self, operand: &OsStr, may_be_value: bool) {
        self.operands.push(operand.to_os_string());
        self.uncertain = if may_be_value { self.uncertain + 1 } else { 0 };
    }
}

/// The local path that an rsync command copies to, if that is certain.
pub(super) fn rsync_destination(args: &[OsString]) -> Option<OsString> {
    let mut parsed = RsyncArgs::parse(args);
    let certain = parsed.uncertain == 0 && parsed.operands.len() > 1;
    let destination = parsed.operands.pop().filter(|_| certain)?;
    (!is_remote(&destination)).then_some(destination)
}

/// The name that a source gets in the destination. `None` when rsync copies
/// what is in the source, or when another computer decides what it names.
fn name_in_target(source: &OsStr) -> Option<&OsStr> {
    let name = source.as_bytes().rsplit(|byte| *byte == b'/').next()?;
    let itself = !matches!(name, b"" | b"." | b"..") && !is_remote(source);
    itself.then(|| OsStr::from_bytes(name))
}

/// `host:path`, `host::module` or `rsync://host/path`.
fn is_remote(path: &OsStr) -> bool {
    path.as_bytes()
        .iter()
        .find(|byte| matches!(byte, b':' | b'/'))
        == Some(&b':')
}

#[cfg(test)]
#[path = "rules_tests.rs"]
mod tests;
