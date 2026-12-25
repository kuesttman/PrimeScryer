//! Taking a free name on a FUSE mount that has no exclusive rename.
//!
//! Everywhere else a filesystem without that rename gets a reservation: an
//! empty file made at the name, which the rename then replaces. A cloud
//! storage mount such as rclone cannot be given one. It takes the empty file
//! for a write to upload and sends it seconds later, by name, after the
//! rename: the file moved there is then emptied, or keeps its length and
//! loses its bytes, with no error anywhere. So on FUSE nothing is made at a
//! name before the file that belongs there: the name is read, and a plain
//! rename follows.
//!
//! What that gives up is the one step that both refuses a held name and takes
//! a free one. [`Disk::rename_onto_free_name`] says what is left.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};

use super::reading::EntryKind;
use super::{Disk, Leftover, Unmoved};

/// How long the type of a device's filesystem is reused. An unmounted
/// device's number can come back as another mount.
pub(crate) const TYPE_REUSE: Duration = Duration::from_secs(60);

/// What is kept between renames on mounts without an exclusive one.
#[derive(Debug, Default)]
pub(crate) struct FuseRenames {
    /// Whether each device is a FUSE mount, and when it said so.
    types: Mutex<HashMap<u64, (bool, DateTime<Utc>)>>,
    /// The names a rename of this process is taking now.
    names: Mutex<HashSet<PathBuf>>,
    let_go: Condvar,
}

/// The turn of one rename at the name it takes.
struct NameTurn<'a> {
    renames: &'a FuseRenames,
    name: &'a Path,
}

impl FuseRenames {
    /// Waits until no other rename of this process is taking `name`.
    fn turn_at<'a>(&'a self, name: &'a Path) -> NameTurn<'a> {
        let names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        let mut names = self
            .let_go
            .wait_while(names, |names| names.contains(name))
            .unwrap_or_else(PoisonError::into_inner);
        names.insert(name.to_path_buf());
        NameTurn {
            renames: self,
            name,
        }
    }
}

impl Drop for NameTurn<'_> {
    fn drop(&mut self) {
        self.renames
            .names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(self.name);
        self.renames.let_go.notify_all();
    }
}

impl Disk {
    /// For a rename onto `dest` that found no exclusive rename there: `None`
    /// where the caller may reserve the name, else what came of moving
    /// `source` without a reservation, as [`Self::rename_onto_free_name`]
    /// moves it. A filesystem whose type cannot be read is not guessed at:
    /// nothing is moved.
    ///
    /// Probes: one read of the folder of `dest`, for its device, which tells
    /// apart mounts below one configured root; one `statfs` per device and
    /// [`TYPE_REUSE`].
    pub(crate) fn rename_unreserved(
        &self,
        source: &Path,
        dest: &Path,
    ) -> Option<Result<(), Unmoved>> {
        match self.is_on_fuse(dest) {
            Ok(false) => None,
            Ok(true) => Some(self.rename_onto_free_name(source, dest)),
            Err(error) => Some(Err(error.into())),
        }
    }

    fn is_on_fuse(&self, path: &Path) -> io::Result<bool> {
        let folder = match path.parent() {
            Some(parent) if !parent.is_empty() => parent,
            _ => Path::new("."),
        };
        let backend = &self.inner.backend;
        let Some(device) = self.call("device_of", || backend.device_of(folder))? else {
            return Ok(false);
        };
        let types = || {
            let types = &self.inner.fuse_renames.types;
            types.lock().unwrap_or_else(PoisonError::into_inner)
        };
        let now = self.inner.clock.now();
        let known = types().get(&device).copied();
        if let Some((is_fuse, said_at)) = known
            && (now - said_at).to_std().is_ok_and(|age| age < TYPE_REUSE)
        {
            return Ok(is_fuse);
        }
        let is_fuse = self.call("is_fuse", || backend.is_fuse(folder))?;
        types().insert(device, (is_fuse, now));
        Ok(is_fuse)
    }

    /// Moves `source` onto `dest` by a plain rename, once `dest` reads as
    /// missing. Nothing is made at `dest` or removed, whatever happens.
    ///
    /// This is weaker than an exclusive rename or a reservation. Moves of
    /// this process to one name, spelled the same, take turns, so they never
    /// replace each other. What is not covered is a file that appears at
    /// `dest` between its read and the rename from anywhere else: another
    /// process on the mount, a write of this process that is not a move, or
    /// another client of the storage, whose new file the mount may not show
    /// yet. The rename replaces that file.
    ///
    /// Afterwards `dest` must read as the kind of entry that was moved, a
    /// file with the length it had, and `source` as missing. That shows the
    /// mount applied the rename. It says nothing about the content: a mount
    /// that uploads later can still show the right length over other bytes.
    /// Anything else is an error that names `dest` as where the file may be.
    ///
    /// Probes: `source` and `dest` read before the rename and after it, links
    /// not followed. The first read of `dest` stands for the refusal the
    /// mount does not offer, the other three for what a lost or partial
    /// rename would hide.
    fn rename_onto_free_name(&self, source: &Path, dest: &Path) -> Result<(), Unmoved> {
        let _turn = self.inner.fuse_renames.turn_at(dest);
        let backend = &self.inner.backend;
        let read = |path: &Path| self.call("lstat", || backend.lstat(path));
        let is_missing = |error: &io::Error| error.kind() == io::ErrorKind::NotFound;
        let at_dest = || Some(Leftover::AtReservedName { at: dest.into() });

        let before = read(source)?;
        match read(dest) {
            Err(error) if is_missing(&error) => {}
            Err(error) => return Err(error.into()),
            Ok(_) => return Err(io::Error::from(io::ErrorKind::AlreadyExists).into()),
        }
        if let Err(error) = self.call("rename", || backend.rename(source, dest)) {
            // A rename can apply and lose its reply.
            let left = match read(dest) {
                Err(error) if is_missing(&error) => None,
                _ => at_dest(),
            };
            return Err(Unmoved { error, left });
        }

        let (arrived, remains) = (read(dest), read(source));
        let doubt = match (&arrived, &remains) {
            (Ok(there), _) if there.kind != before.kind => {
                "the destination holds another kind of entry".to_string()
            }
            (Ok(there), _) if before.kind == EntryKind::File && there.len != before.len => {
                format!(
                    "the destination has {} bytes, the source had {}",
                    there.len, before.len
                )
            }
            (Err(error), _) => format!("the destination does not read: {error}"),
            (_, Ok(_)) => "the source is still there".to_string(),
            (_, Err(error)) if !is_missing(error) => format!("the source does not read: {error}"),
            _ => return Ok(()),
        };
        Err(Unmoved {
            error: io::Error::other(format!(
                "the mount reported the rename to {} as done, but {doubt}; nothing was removed",
                dest.display()
            )),
            left: at_dest(),
        })
    }
}
