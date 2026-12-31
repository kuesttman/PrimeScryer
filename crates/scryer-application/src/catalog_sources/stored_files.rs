//! Encrypted local playlists. Names are immutable. Publication is the account
//! transaction's switch of the active reference, never an overwrite in place.
use std::cell::Cell;
use std::io::{BufWriter, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::fetch::{CatalogListBody, MAX_LIST_BYTES};
use super::file_blocks::Blocks;
use super::{CatalogRefusal, refusal};
use crate::AppResult;
use crate::disk::{
    Access, Disk, EntryKind, FileInFolderRemoval, FolderFilesRemoval, IfPresent, Open, OwnerOnly,
    Parents, capacity::StorageCapacity,
};

pub trait FileKey: Send + Sync {
    fn seal(&self, aad: &[u8], bytes: &[u8]) -> Option<Vec<u8>>;
    fn open(&self, aad: &[u8], bytes: &[u8]) -> Option<Vec<u8>>;
}

#[derive(Clone, PartialEq, Eq)]
pub struct FileIdentity {
    pub account_id: String,
    pub id: String,
}

impl FileIdentity {
    pub(super) fn new(account: Option<String>) -> Self {
        Self {
            account_id: account.unwrap_or_else(|| Uuid::new_v4().to_string()),
            id: Uuid::new_v4().to_string(),
        }
    }

    fn name(&self, temporary: bool) -> Result<String, CatalogRefusal> {
        let id = Uuid::parse_str(&self.id).map_err(|_| unknown())?;
        if id.get_version_num() != 4 || id.to_string() != self.id {
            return Err(unknown());
        }
        Ok(format!("{id}.{}", if temporary { "part" } else { "m3ue" }))
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct StoredFile {
    pub identity: FileIdentity,
    pub size: i64,
    pub uploaded_at: DateTime<Utc>,
    /// Only present on a new upload, never on reads from the database.
    pub activation: Option<Activation>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Activation {
    Create,
    Replace { revision: i64 },
}

#[async_trait]
pub trait FileStore: Send + Sync {
    async fn target(&self, account: &str) -> AppResult<(i64, Option<FileIdentity>)>;
    async fn register(
        &self,
        file: FileIdentity,
        now: DateTime<Utc>,
        in_flight: u64,
    ) -> AppResult<()>;
    async fn uploaded(&self, id: String, size: i64, now: DateTime<Utc>) -> AppResult<()>;
    /// Charge a failed upload without extending its original discard deadline.
    async fn record_partial(&self, id: String, size: i64) -> AppResult<()>;
    /// The flag is true on the first claim, including across restarts.
    async fn claim_discard(&self, now: DateTime<Utc>) -> AppResult<Vec<(FileIdentity, bool)>>;
    async fn forget(&self, ids: Vec<String>) -> AppResult<()>;
    async fn known_ids(&self, ids: Vec<String>) -> AppResult<std::collections::HashSet<String>>;
}

pub(super) fn failed() -> CatalogRefusal {
    CatalogRefusal::new(refusal::FILE_STORAGE_FAILED)
}

/// Four maximum-size playlists, or up to 64 smaller confirmations.
pub const MAX_PENDING_BYTES: u64 = 4 * MAX_LIST_BYTES;
pub const MAX_PENDING_FILES: i64 = 64;

/// Shared by all owners of one runtime. Keep the guard with the blocking
/// writer even if the request times out while the writer is still running.
pub(super) struct SpaceReservation {
    pool: Arc<Mutex<u64>>,
    bytes: u64,
}

impl SpaceReservation {
    pub(super) fn acquire(
        pool: Arc<Mutex<u64>>,
        length: Option<u64>,
        available: impl FnOnce() -> Result<u64, CatalogRefusal>,
    ) -> Result<Self, CatalogRefusal> {
        let mut reservation = Self { pool, bytes: 0 };
        reservation.grow(length.unwrap_or(MAX_LIST_BYTES), 0, available)?;
        Ok(reservation)
    }

    fn grow(
        &mut self,
        bytes: u64,
        written: u64,
        available: impl FnOnce() -> Result<u64, CatalogRefusal>,
    ) -> Result<(), CatalogRefusal> {
        if bytes > MAX_LIST_BYTES {
            return Err(CatalogRefusal::new(refusal::FILE_TOO_LARGE));
        }
        let mut reserved = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        let total = *reserved - self.bytes + bytes;
        // Allow for incompressible frames, tags, header and terminal frame.
        // Free space already excludes the frames that reached the file.
        let remaining = (total + total / 50 + 4096 * 4).saturating_sub(written);
        if available()? < remaining {
            return Err(CatalogRefusal::new(refusal::FILE_SPACE_LOW));
        }
        *reserved = total;
        self.bytes = bytes;
        Ok(())
    }
}

impl Drop for SpaceReservation {
    fn drop(&mut self) {
        *self.pool.lock().unwrap_or_else(|e| e.into_inner()) -= self.bytes;
    }
}

fn unknown() -> CatalogRefusal {
    CatalogRefusal::new(refusal::FILE_UNKNOWN)
}

fn missing() -> CatalogRefusal {
    CatalogRefusal::new(refusal::FILE_UPLOAD_REQUIRED)
}

#[derive(Clone)]
pub struct FileVault {
    directory: PathBuf,
    key: Arc<dyn FileKey>,
}

impl FileVault {
    pub fn new(directory: PathBuf, key: Arc<dyn FileKey>) -> Self {
        Self { directory, key }
    }

    fn check_directory(&self) -> Result<(), CatalogRefusal> {
        if !Disk::process()
            .uncached_blocking(&self.directory)
            .is(EntryKind::Directory)
        {
            return Err(unknown());
        }
        Ok(())
    }

    pub(super) fn prepare(&self) -> Result<(), CatalogRefusal> {
        let disk = Disk::process();
        let dir = &self.directory;
        disk.create_dir_as_blocking(dir, Parents::Create, Access::OwnerOnly)
            .map_err(|_| failed())?;
        self.check_directory()?;
        disk.restrict_to_owner_blocking(dir, OwnerOnly::Directory)
            .map_err(|_| failed())?;
        Ok(())
    }

    pub(super) fn available(&self) -> Result<u64, CatalogRefusal> {
        StorageCapacity::process()
            .refresh_blocking(&self.directory)
            .map(|space| space.available_bytes)
            .map_err(|_| failed())
    }

    pub(super) fn save<T>(
        &self,
        file: &FileIdentity,
        mut reservation: SpaceReservation,
        stored: &Cell<u64>,
        fill: impl FnOnce(&mut dyn Write) -> Result<T, CatalogRefusal>,
    ) -> Result<T, CatalogRefusal> {
        let disk = Disk::process();
        let dir = &self.directory;
        self.check_directory()?;
        let tmp = dir.join(file.name(true)?);
        let path = dir.join(file.name(false)?);
        let mut out = disk
            .open_blocking(
                &tmp,
                Open::create_new()
                    .without_following_links()
                    .with_access(Access::OwnerOnly),
            )
            .map_err(|_| failed())?;
        out.try_lock().map_err(|_| failed())?;
        let mut frames = Blocks::new(CountedFile(&mut out, stored), self.key.as_ref(), file);
        frames.start().map_err(|_| failed())?;
        let result = {
            let mut writer = BufWriter::with_capacity(64 * 1024, &mut frames);
            let result = fill(&mut ReservedWriter {
                vault: self,
                reservation: &mut reservation,
                writer: &mut writer,
                written: 0,
                stored,
            })?;
            writer.flush().map_err(|_| failed())?;
            result
        };
        frames.finish().map_err(|_| failed())?;
        disk.finish_blocking(&tmp, out)
            .map_err(|_| failed())?
            .required()
            .map_err(|_| failed())?;
        disk.move_exclusive_blocking(&tmp, &path)
            .map_err(|_| failed())?;
        disk.sync_dir_blocking(dir)
            .map_err(|_| failed())?
            .required()
            .map_err(|_| failed())?;
        Ok(result)
    }

    pub(super) fn read<T>(
        &self,
        file: &FileIdentity,
        consume: impl FnOnce(&mut dyn Read) -> Result<T, CatalogRefusal>,
    ) -> Result<T, CatalogRefusal> {
        self.check_directory().map_err(|_| missing())?;
        let path = self.directory.join(file.name(false)?);
        let input = Disk::process()
            .open_blocking(&path, Open::read().without_following_links())
            .map_err(|_| missing())?;
        input.try_lock_shared().map_err(|_| missing())?;
        let mut frames = Blocks::new(input, self.key.as_ref(), file);
        frames.verify_header().map_err(|_| missing())?;
        consume(&mut frames)
    }

    /// A closed channel without an explicit EOF is a failed read. Bound the
    /// bridge to two frames and stop the producer when its consumer leaves.
    pub fn body(self, file: FileIdentity) -> Box<dyn CatalogListBody> {
        let (send, recv) = mpsc::channel(2);
        tokio::task::spawn_blocking(move || {
            let result = self.read(&file, |reader| {
                loop {
                    let mut data = vec![0; 64 * 1024];
                    let n = reader.read(&mut data).map_err(|_| missing())?;
                    if n == 0 {
                        return Ok(None);
                    }
                    data.truncate(n);
                    send.blocking_send(Ok(Some(data))).map_err(|_| failed())?;
                }
            });
            let _ = send.blocking_send(result);
        });
        Box::new(LocalBody(recv))
    }

    fn discard(&self, file: &FileIdentity) -> Result<(), CatalogRefusal> {
        self.check_directory()?;
        let disk = Disk::process();
        for temporary in [true, false] {
            let name = file.name(temporary)?;
            let path = self.directory.join(&name);
            let Some(mut handle) = disk
                .open_blocking(&path, Open::read().without_following_links())
                .if_present()
                .map_err(|_| unknown())?
            else {
                continue;
            };
            // Never unlink a file in use, or data with a different owner.
            // A retry after interruption can find either name already gone.
            handle.try_lock().map_err(|_| failed())?;
            Blocks::new(&mut handle, self.key.as_ref(), file)
                .verify_header()
                .map_err(|_| unknown())?;
            match disk.remove_files_in_folder_unfollowed_blocking(&self.directory, &[name.into()]) {
                FolderFilesRemoval::Held(results)
                    if matches!(
                        results.as_slice(),
                        [FileInFolderRemoval::Removed | FileInFolderRemoval::AlreadyAbsent]
                    ) => {}
                _ => return Err(failed()),
            }
        }
        Ok(())
    }

    pub(super) async fn clean(
        &self,
        store: &dyn FileStore,
        now: DateTime<Utc>,
    ) -> AppResult<usize> {
        let due = store.claim_discard(now).await?;
        if due.is_empty() {
            return Ok(0);
        }
        let vault = self.clone();
        let (ids, warnings) = tokio::task::spawn_blocking(move || {
            let mut removed = Vec::new();
            let mut warnings = Vec::new();
            for (file, first) in due {
                match vault.discard(&file) {
                    Ok(()) => removed.push(file.id),
                    Err(error) if first => warnings.push(error.reason()),
                    Err(_) => {}
                }
            }
            (removed, warnings)
        })
        .await
        .map_err(|_| failed().into_app_error())?;
        for reason in warnings {
            tracing::warn!(reason, "catalog file retained");
        }
        let count = ids.len();
        if count != 0 {
            store.forget(ids).await?;
        }
        Ok(count)
    }

    /// Inventory is diagnostic only. A directory entry is never authority
    /// for deletion, even when its name looks like one of ours.
    pub(super) async fn audit(&self, store: Arc<dyn FileStore>) -> Inventory {
        let dir = self.directory.clone();
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            use crate::disk::{FolderVisit, Visited};
            use std::ops::ControlFlow;

            let mut inventory = Inventory::default();
            let mut batch = Vec::new();
            let check = |entries: Vec<(String, Visited)>, inventory: &mut Inventory| {
                let ids = entries.iter().map(|(id, _)| id.clone()).collect();
                let Ok(known) = handle.block_on(store.known_ids(ids)) else {
                    inventory.incomplete = true;
                    return;
                };
                for (id, entry) in entries {
                    if !known.contains(&id) {
                        inventory.record(&entry);
                    }
                }
            };
            let outcome = Disk::process().visit_folder_unfollowed_blocking(&dir, |entry| {
                if let Ok(entry) = entry {
                    let id = entry.name().to_str().and_then(|name| {
                        name.strip_suffix(".m3ue")
                            .or_else(|| name.strip_suffix(".part"))
                    });
                    if let Some(id) = id
                        && Uuid::parse_str(id).is_ok()
                        && matches!(entry.kind(), Ok(EntryKind::File))
                    {
                        batch.push((id.to_owned(), entry));
                        if batch.len() == 128 {
                            check(std::mem::take(&mut batch), &mut inventory);
                        }
                    } else {
                        inventory.record(&entry);
                    }
                } else {
                    inventory.incomplete = true;
                }
                ControlFlow::Continue(())
            });
            if !batch.is_empty() {
                check(batch, &mut inventory);
            }
            inventory.incomplete |= !matches!(outcome, FolderVisit::NotFound | FolderVisit::Listed);
            inventory
        })
        .await
        .unwrap_or(Inventory {
            incomplete: true,
            ..Inventory::default()
        })
    }
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct Inventory {
    files: u64,
    bytes: u64,
    fingerprint: u64,
    incomplete: bool,
}

impl Inventory {
    fn record(&mut self, entry: &crate::disk::Visited) {
        use std::hash::{DefaultHasher, Hash, Hasher};

        self.files += 1;
        // A rename can leave both totals unchanged. Listing order is unstable.
        let mut hash = DefaultHasher::new();
        entry.name().hash(&mut hash);
        // Only unknown entries need a size. Visited::len never follows links.
        match entry.len() {
            Ok(size) => {
                self.bytes = self.bytes.saturating_add(size);
                size.hash(&mut hash);
            }
            Err(_) => self.incomplete = true,
        }
        self.fingerprint ^= hash.finish();
    }

    pub(super) fn report(self, previous: &Mutex<Self>) {
        let mut last = previous.lock().unwrap_or_else(|e| e.into_inner());
        if *last != self && (self.files != 0 || self.incomplete) {
            tracing::warn!(
                reason = refusal::FILE_UNKNOWN,
                unknown_files = self.files,
                unknown_bytes = self.bytes,
                incomplete = self.incomplete,
                "unregistered catalog files retained"
            );
        }
        *last = self;
    }
}

// Count successful writes below buffering, compression and encryption,
// including partial writes before an I/O error.
struct CountedFile<'a>(&'a mut dyn Write, &'a Cell<u64>);

impl Write for CountedFile<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(bytes)?;
        self.1.set(self.1.get() + n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// Content-Length bounds the wire, not the decoded gzip stream. Extend
/// the reservation before writing beyond that length, in geometric steps.
struct ReservedWriter<'a> {
    vault: &'a FileVault,
    reservation: &'a mut SpaceReservation,
    writer: &'a mut dyn Write,
    written: u64,
    stored: &'a Cell<u64>,
}

impl Write for ReservedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let end = self.written + bytes.len() as u64;
        if end > self.reservation.bytes {
            let target = end.max((self.reservation.bytes * 2).min(MAX_LIST_BYTES));
            self.reservation
                .grow(target, self.stored.get(), || self.vault.available())
                .map_err(std::io::Error::other)?;
        }
        let n = self.writer.write(bytes)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.writer.flush()
    }
}

struct LocalBody(mpsc::Receiver<Result<Option<Vec<u8>>, CatalogRefusal>>);

#[async_trait]
impl CatalogListBody for LocalBody {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, CatalogRefusal> {
        self.0.recv().await.unwrap_or_else(|| Err(missing()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gzip_growth_only_needs_space_for_the_remaining_bytes() {
        let pool = Arc::new(Mutex::new(0));
        let mut upload =
            SpaceReservation::acquire(pool.clone(), Some(100_000), || Ok(200_000)).unwrap();
        let _other = SpaceReservation::acquire(pool.clone(), Some(50_000), || Ok(200_000)).unwrap();
        let written = 80_000;
        // 170,000 outstanding bytes plus 5,000 frame overhead and 16 KiB margin.
        let remaining = 191_384;
        assert_eq!(
            upload
                .grow(200_000, written, || Ok(remaining - 1))
                .unwrap_err()
                .reason(),
            refusal::FILE_SPACE_LOW
        );
        assert_eq!(*pool.lock().unwrap(), 150_000);
        upload.grow(200_000, written, || Ok(remaining)).unwrap();
        assert_eq!(*pool.lock().unwrap(), 250_000);
    }

    #[test]
    fn capacity_includes_frame_overhead_and_names_are_canonical() {
        let pool = Arc::new(Mutex::new(0));
        let reserve =
            |length| SpaceReservation::acquire(pool.clone(), length, || Ok(MAX_LIST_BYTES));
        assert_eq!(
            reserve(None).err().unwrap().reason(),
            refusal::FILE_SPACE_LOW
        );
        let mut first = reserve(Some(MAX_LIST_BYTES / 2)).unwrap();
        assert_eq!(
            first
                .grow(MAX_LIST_BYTES, 0, || Ok(MAX_LIST_BYTES))
                .unwrap_err()
                .reason(),
            refusal::FILE_SPACE_LOW
        );
        assert_eq!(*pool.lock().unwrap(), MAX_LIST_BYTES / 2);
        assert_eq!(
            reserve(Some(MAX_LIST_BYTES / 2)).err().unwrap().reason(),
            refusal::FILE_SPACE_LOW
        );
        drop(first);
        assert!(reserve(Some(MAX_LIST_BYTES / 2)).is_ok());
        assert_eq!(*pool.lock().unwrap(), 0);
        let mut file = FileIdentity::new(None);
        assert!(file.name(false).unwrap().ends_with(".m3ue"));
        for foreign in [
            "../something",
            "not-ours",
            "00000000-0000-0000-0000-000000000000",
        ] {
            file.id = foreign.to_owned();
            assert_eq!(file.name(true).unwrap_err().reason(), refusal::FILE_UNKNOWN);
        }
    }
}
