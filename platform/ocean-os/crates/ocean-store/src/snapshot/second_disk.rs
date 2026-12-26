//! One file a day on another disk, for the day when this one breaks.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, NaiveDate, Utc};
use flate2::read::GzDecoder;
use rusqlite::Connection;
use sha2::{Digest, Sha256};

use super::{
    finished, lock, new_file, packed, private, write_list, Before, Copies, Draft, Work, LIST,
    ROOMS_DATABASE,
};

const KEPT_DAYS: usize = 14;
const UNFINISHED: &str = "ocean-unfinished";
/// Beside the copies: the path of the last file that was written.
const LAST_TAR: &str = "last-tar";

impl Copies {
    /// Writes the newest copy as `ocean-<date>.tar` into `folder`, once a day,
    /// with its SHA-256 beside it. The keys of shared rooms are left out, because
    /// such a disk may not protect its files. Returns the file it wrote.
    pub fn to_second_disk(
        &self,
        folder: &Path,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<PathBuf>> {
        let now = Utc::now();
        if self.has_day(folder, now) {
            return Ok(None);
        }
        on_another_disk(folder, &self.root)?;
        self.write_day(folder, now, stop)
    }

    /// Whether `folder` still has to get the file of this day. It does not look at the
    /// disk, which may be asleep or gone again.
    pub fn has_work_for(&self, folder: &Path) -> bool {
        !self.has_day(folder, Utc::now())
    }

    fn has_day(&self, folder: &Path, now: DateTime<Utc>) -> bool {
        let last = fs::read_to_string(self.root.join(LAST_TAR)).unwrap_or_default();
        last == tar_of(folder, now).to_string_lossy()
    }

    pub(super) fn write_day(
        &self,
        folder: &Path,
        now: DateTime<Utc>,
        stop: &dyn Fn() -> bool,
    ) -> Result<Option<PathBuf>> {
        let tar = tar_of(folder, now);
        let day = format!("ocean-{}", now.date_naive());
        let _lock = lock(&self.root, stop)?;
        let work = Work::new(&self.root)?;
        let Some(copy) = finished(&self.root)?.into_iter().next() else {
            return Ok(None);
        };
        let Before {
            folder: copy,
            mut list,
        } = Before::read(&copy.path)?;

        let mut own = Draft::new(work.0.join("copy"), Before::default(), now, stop);
        if let Some(rooms) = list.files.get(ROOMS_DATABASE) {
            let database = work.0.join(ROOMS_DATABASE);
            let mut unpacked = GzDecoder::new(File::open(packed(&copy, ROOMS_DATABASE))?);
            io::copy(&mut unpacked, &mut new_file(&database, false)?)?;
            remove_keys(&database).context("removing the keys from rooms.db")?;
            own.pack(
                ROOMS_DATABASE,
                File::open(&database)?,
                rooms.modified,
                false,
            )?;
        }
        list.files.append(&mut own.files);
        write_list(&own.folder, &list)?;

        let unfinished = folder.join(UNFINISHED);
        let written = (|| {
            let file = Hashed::new(replace(&unfinished)?);
            let mut archive = tar::Builder::new(BufWriter::with_capacity(1 << 20, file));
            archive.append_path_with_name(own.folder.join(LIST), format!("{day}/{LIST}"))?;
            for name in list.files.keys() {
                own.continues()?;
                // Never the copy's own rooms.db: that one has the keys.
                let from = match name.as_str() {
                    ROOMS_DATABASE => &own.folder,
                    _ => &copy,
                };
                archive.append_path_with_name(packed(from, name), format!("{day}/{name}.gz"))?;
            }
            let archive = archive.into_inner()?.into_inner();
            let (file, sha256) = archive.map_err(|error| error.into_error())?.finish();
            file.sync_all()?;
            let mut sum = replace(&folder.join(format!("{day}.tar.sha256")))?;
            writeln!(sum, "{sha256}  {day}.tar")?;
            fs::rename(&unfinished, &tar)?;
            remove_old_days(folder)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&unfinished);
        }
        written.with_context(|| format!("writing {}", tar.display()))?;
        fs::write(self.root.join(LAST_TAR), &*tar.to_string_lossy())?;
        Ok(Some(tar))
    }
}

/// A new file in place of the one that is there. That one is not opened: others
/// may have put it on the disk, as a link to a file of this computer.
fn replace(path: &Path) -> io::Result<File> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => private().create_new(true).open(path),
    }
}

fn tar_of(folder: &Path, now: DateTime<Utc>) -> PathBuf {
    folder.join(format!("ocean-{}.tar", now.date_naive()))
}

/// While a disk is not mounted, its folder is missing or an ordinary folder of
/// the disk that is always there.
fn on_another_disk(folder: &Path, copies: &Path) -> Result<()> {
    let name = folder.display();
    ensure!(folder.is_absolute(), "{name} is not an absolute path");
    ensure!(
        folder.is_dir(),
        "{name} is not there. Is the disk connected?"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let disk = |path: &Path| fs::metadata(path).map(|meta| meta.dev());
        let second = disk(folder)?;
        ensure!(
            second != disk(copies)? && second != disk(Path::new("/"))?,
            "{name} is on the disk of the system or of Ocean's data. Is the second disk connected?"
        );
    }
    #[cfg(not(unix))]
    let _ = copies;
    Ok(())
}

/// Removes every credential from an unpacked copy of `rooms.db`, and the bytes
/// they stood in. The rows go and not just the values: an empty key would be sent
/// and refused, which closes the room for good, while a room without a key takes
/// a new invitation.
fn remove_keys(rooms: &Path) -> rusqlite::Result<()> {
    let database = Connection::open(rooms)?;
    database.execute_batch(
        "DELETE FROM room_federation;
         DELETE FROM room_member_bindings;
         DELETE FROM pending_redemptions;
         UPDATE room_access SET state = 'recovering' WHERE state IN ('connecting', 'live');
         VACUUM;
         PRAGMA journal_mode = DELETE;",
    )?;
    database.close().map_err(|(_, error)| error)
}

fn remove_old_days(folder: &Path) -> Result<()> {
    let mut days = Vec::new();
    for entry in fs::read_dir(folder)? {
        let name = entry?.file_name();
        let date = name
            .to_str()
            .and_then(|name| name.strip_prefix("ocean-")?.strip_suffix(".tar"))
            .and_then(|date| NaiveDate::parse_from_str(date, "%Y-%m-%d").ok())
            .filter(|date| name == *format!("ocean-{date}.tar"));
        days.extend(date);
    }
    days.sort_unstable();
    for date in days.iter().rev().skip(KEPT_DAYS) {
        fs::remove_file(folder.join(format!("ocean-{date}.tar")))?;
        match fs::remove_file(folder.join(format!("ocean-{date}.tar.sha256"))) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    Ok(())
}

/// A file that hashes what is written to it.
pub(super) struct Hashed {
    file: File,
    sha256: Sha256,
}

impl Hashed {
    pub(super) fn new(file: File) -> Self {
        Self {
            file,
            sha256: Sha256::new(),
        }
    }

    pub(super) fn finish(self) -> (File, String) {
        (self.file, format!("{:x}", self.sha256.finalize()))
    }
}

impl Write for Hashed {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.file.write(bytes)?;
        self.sha256.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
