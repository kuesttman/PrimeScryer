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
//!
//! A copy into such a mount cannot be proven either: what is read back comes
//! from the mount, not from the storage it uploads to later. A move that
//! needs a copy into one, or a symlink made again there, is therefore
//! refused, and its source stays.
//!
//! Told apart on Linux alone. Anywhere else, and where a FUSE mount is
//! reached as something else, as through an NFS or SMB export of it, the name
//! is reserved as before and the file moved there can still be lost.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use super::reading::{EntryKind, is_cross_device_error};
use super::{Disk, Leftover, Unmoved};

/// Who in this process is putting something at a name now.
#[derive(Debug, Default)]
pub(crate) struct FuseTurns {
    now: Mutex<Naming>,
    let_go: Condvar,
}

#[derive(Debug, Default)]
struct Naming {
    /// The FUSE mounts, by device, on which a move has the turn.
    taken: HashSet<u64>,
    /// How many are doing it in [`Disk::take_name`], on any filesystem.
    others: usize,
}

impl FuseTurns {
    fn now(&self) -> MutexGuard<'_, Naming> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The one turn at moving onto a free name on a FUSE mount, during which nobody
/// else puts anything there. It covers the whole mount rather than the name: a
/// folder can be spelled more than one way, by a link, a bind mount or its
/// case, and its device is the same by all of them. Held through the rename,
/// so one the mount is slow to answer keeps the others on that mount waiting.
#[must_use]
pub(crate) struct MountTurn<'a> {
    turns: &'a FuseTurns,
    device: u64,
}

impl Drop for MountTurn<'_> {
    fn drop(&mut self) {
        self.turns.now().taken.remove(&self.device);
        self.turns.let_go.notify_all();
    }
}

/// Counted in [`Naming::others`] until dropped.
struct Other<'a>(&'a FuseTurns);

impl Drop for Other<'_> {
    fn drop(&mut self) {
        self.0.now().others -= 1;
        self.0.let_go.notify_all();
    }
}

/// How many links in a row Linux follows before it gives up.
const MOST_LINKS: usize = 40;

fn too_many_links() -> io::Error {
    #[cfg(unix)]
    {
        io::Error::from_raw_os_error(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        io::Error::other("too many links in a row")
    }
}

impl Disk {
    /// The device of the FUSE mount `path` is on, or would be; `None` when
    /// its folder is on no such mount. Asked each time and never kept: a
    /// device number can come back as another mount at any moment, and one
    /// taken for the mount it used to be would be given a reservation.
    ///
    /// Probes: one `statfs` of the folder, and on a FUSE mount one read of
    /// it. Callers ask only after a rename found no exclusive one there,
    /// before a copy that stands in for a move, or while a move has a turn.
    pub(crate) fn fuse_mount_of(&self, path: &Path) -> io::Result<Option<u64>> {
        let folder = match path.parent() {
            Some(parent) if !parent.is_empty() => parent,
            _ => Path::new("."),
        };
        self.call("fuse_device", || self.inner.backend.fuse_device(folder))
    }

    /// The turn at taking the name `dest`, waited for, when it is on a FUSE
    /// mount; `None` where the name may be reserved. A filesystem whose type
    /// cannot be read is not guessed at.
    ///
    /// Whoever began before the turn was taken, on any filesystem, is waited
    /// for too: none of them has said where it is. Never called inside
    /// [`Self::take_name`], nor that while holding a turn: each would wait for
    /// itself.
    pub(crate) fn turn_on_fuse(&self, dest: &Path) -> io::Result<Option<MountTurn<'_>>> {
        let Some(device) = self.fuse_mount_of(dest)? else {
            return Ok(None);
        };
        let turns = &self.inner.fuse_turns;
        let mut now = self.wait_while(turns.now(), |now| now.taken.contains(&device));
        // Taken before the wait for the others, so that none begins on this
        // mount from here on.
        now.taken.insert(device);
        drop(self.wait_while(now, |now| now.others > 0));
        Ok(Some(MountTurn { turns, device }))
    }

    fn wait_while<'a>(
        &'a self,
        now: MutexGuard<'a, Naming>,
        busy: impl Fn(&Naming) -> bool,
    ) -> MutexGuard<'a, Naming> {
        let waiting = self.inner.fuse_turns.let_go.wait_while(now, |now| {
            let busy = busy(now);
            if busy {
                self.call("fuse_turn_wait", || ());
            }
            busy
        });
        waiting.unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes `call`, named `operation`, which puts something at the name
    /// `dest`, replacing what is there or not. It never falls between the read
    /// of a name and the rename onto it of [`Self::rename_onto_free_name`],
    /// which would replace what it put there: it waits for a move on the same
    /// mount to end, and a move that comes later waits for it. Every backend
    /// call that can do that to a name a move may want goes through here.
    /// Making a folder does not: no file is renamed over one, and one made
    /// since a folder's own move read the name is still empty, as what goes in
    /// it waits. Nor does making the hidden file a write is staged in: nothing
    /// is moved onto a name of that kind.
    ///
    /// `follows` says that `call` makes a file through a link at `dest`, and so
    /// at the name the link leads to, which can be on another mount.
    ///
    /// Probes: none while no move has a turn, which is always where no FUSE
    /// mount is moved on. Otherwise what [`Self::fuse_mount_of`] asks, after
    /// what [`Self::made_through_links`] reads for one that `follows`. What
    /// cannot be read is a failure with `call` not made.
    pub(crate) fn take_name<T>(
        &self,
        operation: &'static str,
        dest: &Path,
        follows: bool,
        call: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let turns = &self.inner.fuse_turns;
        let begin = |mut now: MutexGuard<'_, Naming>| {
            now.others += 1;
            Other(turns)
        };
        let now = turns.now();
        let _other = if now.taken.is_empty() {
            Some(begin(now))
        } else {
            // Asked with the lock let go: a filesystem can be slow to answer.
            drop(now);
            let mount = match follows {
                true => self.fuse_mount_of(&self.made_through_links(dest)?)?,
                false => self.fuse_mount_of(dest)?,
            };
            mount.map(|device| {
                begin(self.wait_while(turns.now(), |now| now.taken.contains(&device)))
            })
        };
        self.call(operation, call)
    }

    /// The name at which opening `path` to create a file makes it, following
    /// the links at its end as the open does. Links that lead back to each
    /// other are the error the open would give.
    ///
    /// Probes: one read of `path`, links not followed, and for each link one of
    /// the link and one of the name it leads to.
    fn made_through_links(&self, path: &Path) -> io::Result<PathBuf> {
        let backend = &self.inner.backend;
        let mut at = path.to_path_buf();
        for _ in 0..=MOST_LINKS {
            match self.call("lstat", || backend.lstat(&at)) {
                Ok(there) if there.kind == EntryKind::Symlink => {}
                Ok(_) => return Ok(at),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(at),
                Err(error) => return Err(error),
            }
            let leads_to = self.call("read_link", || backend.read_link(&at))?;
            // From the link's own folder; an absolute one stands alone.
            at.pop();
            at.push(leads_to);
        }
        Err(too_many_links())
    }

    /// Moves `source` onto `dest` by a plain rename, once `dest` reads as
    /// missing. Nothing is made at `dest` or removed, whatever happens.
    ///
    /// This is weaker than an exclusive rename or a reservation. Whatever
    /// this process puts at a name on the mount, by a move, a rename that may
    /// replace, a link or a file it creates, waits for the turn
    /// ([`Self::take_name`]), so this never replaces it. Two cases are not
    /// covered, and in both the rename replaces the file that was there:
    /// - A file made at `dest` between its read and the rename by another
    ///   process on the mount, one this process started included, or through
    ///   a second mount of the same storage.
    /// - A file another client of the storage wrote *before* the move began.
    ///   The mount answers from its own listing, which it refreshes by asking
    ///   the storage for changes at an interval (rclone's `--poll-interval`,
    ///   a minute unless set) and otherwise keeps for as long as it is told
    ///   to (`--dir-cache-time`). The interval is no bound: a change reported
    ///   late, or a poll that fails, takes longer. Until the change is
    ///   noticed `dest` reads as missing, and nothing here can make the mount
    ///   look again.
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
    pub(crate) fn rename_onto_free_name(
        &self,
        _turn: &MountTurn<'_>,
        source: &Path,
        dest: &Path,
    ) -> Result<(), Unmoved> {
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
            // A rename can apply and lose its reply; one refused across
            // volumes never did.
            let left = match is_cross_device_error(&error) {
                true => None,
                false => match read(dest) {
                    Err(error) if is_missing(&error) => None,
                    _ => at_dest(),
                },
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
