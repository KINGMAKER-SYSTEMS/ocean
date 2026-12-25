//! Puts a copy back in the place of the present data, and deletes nothing.
//!
//! The copy is unpacked and checked first. Then a folder `restore` appears beside
//! the copies, with the unpacked data and a plan. From that rename on the restore
//! will happen: neither a daemon nor a copy starts before it is complete, and
//! [`Restore::finish`] goes on wherever a run was cut off. Each item of the present
//! data moves to `replaced-<time>` in the state folder before the one from the
//! copy takes its place.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{ensure, Context, Result};
use chrono::Utc;
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};

use super::second_disk::Hashed;
use super::{
    finished, lock, new_file, packed, private_folder, sync_folder, Before, Kind, Work, LIST, TIME,
};
use crate::places::{lock_data, Places};

const RESTORE: &str = "restore";
const PLAN: &str = "plan.json";
const UNPACKED: &str = "unpacked";
/// SQLite's files beside a database. An old one damages another database.
const BESIDE_A_DATABASE: [&str; 3] = ["-wal", "-shm", "-journal"];

#[derive(Serialize, Deserialize)]
struct Plan {
    /// The name of the copy.
    copy: String,
    /// The folder that the present data moves to.
    replaced: PathBuf,
    items: Vec<Item>,
}

/// One item of the copy and the path it belongs at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    pub path: PathBuf,
    database: bool,
}

/// What a restore did.
#[derive(Debug)]
pub struct Restored {
    /// The name of the copy.
    pub copy: String,
    /// The folder with the data from before.
    pub replaced: PathBuf,
}

/// Fails while a restore is not complete: half of the data is then from the copy.
pub fn refuse_unfinished_restore(copies: &Path) -> Result<()> {
    ensure!(
        !copies.join(RESTORE).exists(),
        "a restore was interrupted: `ocean restore --use` finishes it"
    );
    Ok(())
}

/// Unpacks the copy that `name` stands for into a new folder of the state folder,
/// checks it and returns where it is. `name` is as for [`Restore::prepare`].
pub fn unpack(places: &Places, name: &str) -> Result<PathBuf> {
    let _lock = lock(&places.copies, &|| false)?;
    let copy = find(&places.copies, name)?;
    let to = places.state.join(format!("restored-{}", name_of(&copy)));
    ensure!(
        !to.exists(),
        "the copy is already unpacked in {}",
        to.display()
    );
    let work = Work::new(&places.copies)?;
    let folder = work.0.join(UNPACKED);
    unpack_into(&copy, &folder)?;
    private_folder(&places.state)?;
    fs::rename(&folder, &to).with_context(|| format!("creating {}", to.display()))?;
    Ok(to)
}

/// The right to replace the data: no daemon runs on it, and nothing copies it.
pub struct Restore<'a> {
    places: &'a Places,
    data: Option<File>,
    _copies: File,
}

impl<'a> Restore<'a> {
    pub fn new(places: &'a Places) -> Result<Self> {
        // In the middle of a restore the chats can be on their way. The lock would
        // put an empty folder in their place, and no daemon starts anyway.
        let moving =
            places.copies.join(RESTORE).exists() && !places.config.join("sessions").exists();
        let data = (!moving)
            .then(|| lock_data(&places.config))
            .transpose()
            .context("stop the daemon first")?;
        Ok(Self {
            places,
            data,
            _copies: lock(&places.copies, &|| false)?,
        })
    }

    /// Unpacks a copy and checks it. Nothing of the present data changes. `name`
    /// is the number or the name of a copy, or the path of one that lies elsewhere.
    pub fn prepare(self, name: &str) -> Result<Ready<'a>> {
        let places = self.places;
        refuse_unfinished_restore(&places.copies)?;
        let copy = find(&places.copies, name)?;
        let work = Work::new(&places.copies)?;
        let folder = work.0.join(RESTORE);
        let unpacked = folder.join(UNPACKED);
        unpack_into(&copy, &unpacked)?;

        let (mut items, mut stays) = (Vec::new(), Vec::new());
        for source in &places.items {
            let path = std::path::absolute(&source.path)?;
            if unpacked.join(source.name).exists() {
                items.push(Item {
                    name: source.name.to_owned(),
                    path,
                    database: matches!(source.kind, Kind::Database | Kind::DailyDatabase),
                });
            } else if path.exists() {
                stays.push(source.name);
            }
        }
        let mut unknown = Vec::new();
        for entry in fs::read_dir(&unpacked)? {
            let name = entry?.file_name();
            if !items.iter().any(|item| name == *item.name) {
                unknown.push(name.to_string_lossy().into_owned());
            }
        }
        unknown.sort();
        let replaced = format!("replaced-{}", Utc::now().format(TIME));
        let plan = Plan {
            copy: name_of(&copy),
            replaced: std::path::absolute(&places.state)?.join(replaced),
            items,
        };
        for path in plan.items.iter().map(|item| &item.path) {
            on_the_same_disk(&unpacked, path)?;
        }
        on_the_same_disk(&unpacked, &plan.replaced)?;
        let file = new_file(&folder.join(PLAN), false)?;
        serde_json::to_writer_pretty(&file, &plan)?;
        file.sync_all()?;
        Ok(Ready {
            restore: self,
            work,
            plan,
            stays,
            unknown,
        })
    }

    /// Completes the restore that [`refuse_unfinished_restore`] found.
    pub fn finish(self) -> Result<Restored> {
        let folder = self.places.copies.join(RESTORE);
        // Windows does not move a folder with an open file in it, and from here on
        // no daemon starts.
        drop(self.data);
        let plan = fs::read(folder.join(PLAN)).context("reading the plan of the restore")?;
        let plan: Plan = serde_json::from_slice(&plan)?;
        private_folder(&plan.replaced)?;
        for item in &plan.items {
            let new = folder.join(UNPACKED).join(&item.name);
            if new.exists() {
                item.put(&new, &plan.replaced).with_context(|| {
                    let path = item.path.display();
                    format!("putting {path} back; `ocean restore --use` goes on from here")
                })?;
            }
        }
        // Only the plan and what this Ocean does not know are left.
        let removed = Work::new(&self.places.copies)?.remove(&folder);
        removed.with_context(|| format!("removing {}", folder.display()))?;
        Ok(Restored {
            copy: plan.copy,
            replaced: plan.replaced,
        })
    }
}

/// A copy that is unpacked and correct, before anything has changed.
pub struct Ready<'a> {
    restore: Restore<'a>,
    work: Work,
    plan: Plan,
    /// The data that the copy does not have. A restore leaves it alone.
    pub stays: Vec<&'static str>,
    /// What a newer Ocean has put into the copy and this one does not know. It is
    /// not put back.
    pub unknown: Vec<String>,
}

impl<'a> Ready<'a> {
    pub fn items(&self) -> &[Item] {
        &self.plan.items
    }

    /// The folder that the present data moves to.
    pub fn replaced(&self) -> &Path {
        &self.plan.replaced
    }

    pub fn put_back(self) -> Result<Restored> {
        self.commit()?.finish()
    }

    /// From here on a second run finishes the restore.
    pub(super) fn commit(self) -> Result<Restore<'a>> {
        let copies = &self.restore.places.copies;
        fs::rename(self.work.0.join(RESTORE), copies.join(RESTORE))
            .and_then(|()| sync_folder(copies))
            .context("writing the plan of the restore")?;
        Ok(self.restore)
    }
}

impl Item {
    fn put(&self, new: &Path, replaced: &Path) -> Result<()> {
        let folder = self.path.parent().context("it has no folder")?;
        private_folder(folder)?;
        let beside: &[&str] = if self.database {
            &BESIDE_A_DATABASE
        } else {
            &[]
        };
        for end in [""].iter().chain(beside) {
            let mut present = self.path.clone().into_os_string();
            present.push(end);
            if Path::new(&present).symlink_metadata().is_ok() {
                let to = free_place(replaced, &format!("{}{end}", self.name));
                let folder = to.parent().unwrap_or(replaced);
                private_folder(folder)?;
                fs::rename(&present, &to)?;
                sync_folder(folder)?;
            }
        }
        fs::rename(new, &self.path)?;
        Ok(sync_folder(folder)?)
    }
}

/// Only a program that does not know about restores can have made an item again
/// between two runs. Both stay.
fn free_place(replaced: &Path, name: &str) -> PathBuf {
    let mut place = replaced.join(name);
    let mut next = 2;
    while place.symlink_metadata().is_ok() {
        place = replaced.join(next.to_string()).join(name);
        next += 1;
    }
    place
}

fn find(copies: &Path, name: &str) -> Result<PathBuf> {
    let number = name.parse().ok();
    let known = finished(copies)?
        .into_iter()
        .find(|copy| Some(copy.number) == number || name_of(&copy.path) == name)
        .map(|copy| copy.path);
    let elsewhere = || {
        let path = fs::canonicalize(name).ok()?;
        path.join(LIST).is_file().then_some(path)
    };
    known
        .or_else(elsewhere)
        .with_context(|| format!("there is no copy {name}: `ocean restore` lists them"))
}

fn name_of(copy: &Path) -> String {
    let name = copy.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

fn unpack_into(copy: &Path, to: &Path) -> Result<()> {
    let list = Before::read(copy)
        .with_context(|| format!("reading the list of {}", copy.display()))?
        .list;
    private_folder(to)?;
    for (name, entry) in &list.files {
        let mut parts = Path::new(name).components();
        ensure!(
            parts.all(|part| matches!(part, Component::Normal(_))),
            "{name:?} in the list of the copy is not the name of a file in it"
        );
        let mut from = GzDecoder::new(
            File::open(packed(copy, name))
                .with_context(|| format!("reading {name} in the copy"))?,
        )
        .take(entry.size + 1);
        let path = to.join(name);
        let mut unpacked = Hashed::new(
            new_file(&path, entry.executable)
                .with_context(|| format!("creating {}", path.display()))?,
        );
        let size =
            io::copy(&mut from, &mut unpacked).with_context(|| format!("unpacking {name}"))?;
        let (file, sha256) = unpacked.finish();
        ensure!(
            size == entry.size && sha256 == entry.sha256,
            "{name} in the copy is damaged: use another copy"
        );
        file.set_modified(entry.modified.into())?;
        file.sync_all()?;
    }
    Ok(())
}

/// A move to another disk could be cut off in the middle of a file.
fn on_the_same_disk(unpacked: &Path, path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let unpacked = fs::metadata(unpacked)?;
        let mut above = path.ancestors().skip(1);
        let disk = path
            .symlink_metadata()
            .ok()
            .or_else(|| above.find_map(|folder| folder.metadata().ok()));
        ensure!(
            disk.is_some_and(|disk| disk.dev() == unpacked.dev()),
            "{} is on another disk than the copies: put this copy back by hand, as \
             docs/OPERATIONS.md says",
            path.display()
        );
    }
    #[cfg(not(unix))]
    let _ = (unpacked, path);
    Ok(())
}
