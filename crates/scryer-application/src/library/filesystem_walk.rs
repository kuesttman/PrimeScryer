use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use crate::disk::{Disk, EntryKind, PathReading};
use crate::{AppError, AppResult};
use scryer_domain::is_standalone_video_file as is_video_file;

/// How many times a directory that reads back with zero entries is re-read
/// before the empty listing is accepted as the truth.
pub(crate) const EMPTY_DIRECTORY_READ_ATTEMPTS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalkFilterPolicy {
    None,
    LibraryScanJunkOnly,
    LibraryProbe,
    EpisodicTitleScan,
    MovieTitleScan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalkFilePolicy {
    All,
    SupportedVideoOnly,
    SupportedVideoAndNfo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalkReadBehavior {
    Fail,
    SkipUnreadableSubdirectories,
}

#[derive(Clone, Debug, Default)]
pub struct WalkedDirectory {
    pub path: PathBuf,
    pub subdirs: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
    pub filenames_lower: HashSet<String>,
    symlinked_subdirs: HashSet<PathBuf>,
    followed_links: HashMap<PathBuf, PathReading>,
    unresolved_entries: bool,
    listed_empty: bool,
    depth_limited: bool,
    dead_links: Vec<PathBuf>,
}

impl WalkedDirectory {
    pub(crate) fn is_linked_subdir(&self, path: &Path) -> bool {
        self.symlinked_subdirs.contains(path)
    }

    pub(crate) fn dead_links(&self) -> &[PathBuf] {
        &self.dead_links
    }

    pub(crate) fn followed_link(&self, path: &Path) -> Option<PathReading> {
        self.followed_links.get(path).copied()
    }
}

/// Names and kinds seen by a refresh walk, before catalog or file analysis.
#[derive(Clone, Debug, Default)]
pub struct RefreshListing {
    names: blake3::Hasher,
    pub(crate) empty_directories: HashSet<PathBuf>,
    pub(crate) reconciliation_limited: bool,
}

impl PartialEq for RefreshListing {
    fn eq(&self, other: &Self) -> bool {
        self.names.finalize() == other.names.finalize()
    }
}

impl Eq for RefreshListing {}

impl RefreshListing {
    pub fn note(&mut self, listing: &WalkedDirectory) {
        let dirs = listing.subdirs.iter().map(|path| {
            let kind = if listing.is_linked_subdir(path) {
                b'L'
            } else {
                b'D'
            };
            (kind, path)
        });
        let files = listing.files.iter().map(|path| (b'F', path));
        let dead_links = listing.dead_links.iter().map(|path| (b'M', path));
        let directory = (
            if listing.listed_empty { b'E' } else { b'R' },
            &listing.path,
        );
        for (kind, path) in std::iter::once(directory)
            .chain(dirs)
            .chain(files)
            .chain(dead_links)
        {
            self.names.update(&[kind]);
            self.names.update(path.as_os_str().as_encoded_bytes());
            self.names.update(&[0]);
        }
        if listing.listed_empty {
            self.empty_directories.insert(listing.path.clone());
        }
        self.reconciliation_limited |= listing.depth_limited || !listing.dead_links.is_empty();
    }
}

/// The linked folders a walk listed, outermost only: a link inside a linked
/// folder is reproduced with the folder that holds it.
#[derive(Clone, Debug, Default)]
pub struct LinkedSubdirs(Vec<PathBuf>);

impl LinkedSubdirs {
    /// Keep the linked folders `walked` listed. Reads nothing.
    pub fn note(&mut self, walked: &WalkedDirectory) {
        self.0.extend(walked.symlinked_subdirs.iter().cloned());
    }

    /// The linked folders noted, sorted, without those inside another.
    pub fn into_outermost(mut self) -> Vec<PathBuf> {
        self.0.sort();
        self.0.dedup();
        let mut outermost: Vec<PathBuf> = Vec::with_capacity(self.0.len());
        for path in self.0 {
            // Sorted by component, a folder's descendants follow it at once.
            if !outermost.last().is_some_and(|kept| path.starts_with(kept)) {
                outermost.push(path);
            }
        }
        outermost
    }
}

#[derive(Clone, Debug)]
pub struct FilesystemWalker {
    read_behavior: WalkReadBehavior,
    filter_policy: WalkFilterPolicy,
    file_policy: WalkFilePolicy,
    max_depth: Option<usize>,
    follow_symlinked_directories: bool,
    confine_to_root: bool,
    files_by_name: bool,
}

impl Default for FilesystemWalker {
    fn default() -> Self {
        Self::new()
    }
}

impl FilesystemWalker {
    pub fn new() -> Self {
        Self {
            read_behavior: WalkReadBehavior::Fail,
            filter_policy: WalkFilterPolicy::None,
            file_policy: WalkFilePolicy::All,
            max_depth: None,
            follow_symlinked_directories: true,
            confine_to_root: false,
            files_by_name: false,
        }
    }

    pub fn skip_unreadable_subdirectories(mut self) -> Self {
        self.read_behavior = WalkReadBehavior::SkipUnreadableSubdirectories;
        self
    }

    pub fn skip_library_scan_junk(mut self) -> Self {
        self.filter_policy = WalkFilterPolicy::LibraryScanJunkOnly;
        self
    }

    pub fn for_library_probe() -> Self {
        Self {
            read_behavior: WalkReadBehavior::SkipUnreadableSubdirectories,
            filter_policy: WalkFilterPolicy::LibraryProbe,
            files_by_name: true,
            max_depth: Some(crate::library_discovery::LIBRARY_SCAN_MAX_RECURSIVE_DEPTH),
            ..Self::new()
        }
    }

    pub fn skip_episodic_scan_junk_and_trailers(mut self) -> Self {
        self.filter_policy = WalkFilterPolicy::EpisodicTitleScan;
        self
    }

    pub fn skip_movie_scan_junk_and_extras(mut self) -> Self {
        self.filter_policy = WalkFilterPolicy::MovieTitleScan;
        self
    }

    pub fn supported_video_files_only(mut self) -> Self {
        self.file_policy = WalkFilePolicy::SupportedVideoOnly;
        self
    }

    pub fn supported_video_and_nfo_files(mut self) -> Self {
        self.file_policy = WalkFilePolicy::SupportedVideoAndNfo;
        self
    }

    pub fn max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = Some(max_depth);
        self
    }

    pub fn skip_symlinked_directories(mut self) -> Self {
        self.follow_symlinked_directories = false;
        self
    }

    /// Follow symlinked directories only when their canonical targets remain
    /// within the canonical walk root.
    pub fn confine_to_root(mut self) -> Self {
        self.confine_to_root = true;
        self
    }

    /// Take a listed regular file whose name says it is a file as a file,
    /// without reading it, where the folder's listings hide links. A link so
    /// named, a dead one included, is then listed as a file; only a name that
    /// could be a linked folder is read. For library scans, which judge
    /// a file they cannot read with the files they did not find.
    pub fn decide_files_by_name(mut self) -> Self {
        self.files_by_name = true;
        self
    }

    pub fn list_child_directories(&self, root: &Path) -> AppResult<Vec<PathBuf>> {
        let mut deduped = Vec::new();
        self.visit_child_directories(root, |path| {
            deduped.push(path);
            Ok(())
        })?;
        deduped.sort();

        Ok(deduped)
    }

    pub fn visit_child_directories<F>(&self, root: &Path, mut visitor: F) -> AppResult<()>
    where
        F: FnMut(PathBuf) -> AppResult<()>,
    {
        let (listing, _) = self.read_directory(root, false)?;
        let symlinked_subdirs = listing.symlinked_subdirs.clone();
        let subdirs = listing.subdirs;
        let root_visit_key = canonical(root)?;
        let mut seen = HashSet::new();

        for path in subdirs {
            let visit_key =
                visit_key_for_child(&root_visit_key, &path, symlinked_subdirs.contains(&path))?;
            if seen.insert(visit_key) {
                visitor(path)?;
            }
        }

        Ok(())
    }

    pub fn walk_with<F>(&self, root: &Path, visitor: F) -> AppResult<()>
    where
        F: FnMut(WalkedDirectory) -> AppResult<bool>,
    {
        self.walk_with_skipped(root, visitor).map(drop)
    }

    /// [`Self::walk_with`], true when an unreadable folder was left out.
    pub fn walk_with_skipped<F>(&self, root: &Path, mut visitor: F) -> AppResult<bool>
    where
        F: FnMut(WalkedDirectory) -> AppResult<bool>,
    {
        self.walk_with_status(root, &mut visitor)
            .map(|(skipped, _)| skipped)
    }

    /// Whether the walk covered the complete inventory within its filters.
    pub fn walk_with_completeness<F>(&self, root: &Path, mut visitor: F) -> AppResult<bool>
    where
        F: FnMut(WalkedDirectory) -> AppResult<bool>,
    {
        self.walk_with_status(root, &mut visitor)
            .map(|(_, complete)| complete)
    }

    fn walk_with_status<F>(&self, root: &Path, visitor: &mut F) -> AppResult<(bool, bool)>
    where
        F: FnMut(WalkedDirectory) -> AppResult<bool>,
    {
        let root_visit_key = canonical(root)?;
        let mut stack = vec![(root.to_path_buf(), root_visit_key.clone(), 0usize)];
        let mut visited = HashSet::new();
        let mut has_visited_root = false;
        let mut skipped = false;
        let mut complete = true;

        while let Some((dir, visit_key, depth)) = stack.pop() {
            if !visited.insert(visit_key.clone()) {
                complete = false;
                continue;
            }

            let keep_link_readings =
                depth == 0 && self.filter_policy == WalkFilterPolicy::LibraryProbe;
            let (mut listing, _) = match self.read_directory(&dir, keep_link_readings) {
                Ok(listing) => listing,
                Err(error)
                    if has_visited_root
                        && self.read_behavior == WalkReadBehavior::SkipUnreadableSubdirectories =>
                {
                    tracing::warn!(
                        path = %dir.display(),
                        error = %error,
                        "skipping unreadable path during filesystem walk"
                    );
                    skipped = true;
                    continue;
                }
                Err(error) => return Err(error),
            };

            has_visited_root = true;
            let refresh = self.filter_policy == WalkFilterPolicy::LibraryProbe;
            complete &= !listing.unresolved_entries
                && (refresh
                    || (listing.dead_links.is_empty() && (depth != 0 || !listing.listed_empty)));
            self.apply_walk_filter(root, &mut listing);
            if self.max_depth.is_none_or(|max_depth| depth < max_depth) {
                stack.extend(
                    listing
                        .subdirs
                        .iter()
                        .rev()
                        .filter(|path| {
                            self.follow_symlinked_directories
                                || !listing.symlinked_subdirs.contains(*path)
                        })
                        .cloned()
                        .filter_map(|path| {
                            let child_visit_key = visit_key_for_child(
                                &visit_key,
                                &path,
                                listing.symlinked_subdirs.contains(&path),
                            )
                            .unwrap_or_else(|_| {
                                complete = false;
                                path.clone()
                            });
                            if self.confine_to_root && !child_visit_key.starts_with(&root_visit_key)
                            {
                                complete = false;
                                return None;
                            }
                            Some((path, child_visit_key, depth.saturating_add(1)))
                        }),
                );
            } else if !listing.subdirs.is_empty() {
                listing.depth_limited = true;
                complete &= refresh;
            }
            if !visitor(listing)? {
                return Ok((skipped, false));
            }
        }

        Ok((skipped, complete && !skipped))
    }

    pub fn walk(&self, root: &Path) -> AppResult<Vec<WalkedDirectory>> {
        let mut walked = Vec::new();
        self.walk_with(root, |listing| {
            walked.push(listing);
            Ok(true)
        })?;
        Ok(walked)
    }

    /// Read a directory, treating a zero-entry listing as unverified.
    ///
    /// A successful `read_dir` that yields no entries at all is not proof that
    /// the directory is empty. Docker Desktop's shared-folder mount answers a
    /// readdir under concurrent load with an empty listing and no error, which
    /// made whole show folders look like they held neither seasons nor files.
    /// An empty listing is therefore re-read a bounded number of times before
    /// it is accepted; a genuinely empty directory only costs the extra
    /// readdirs.
    fn read_directory(
        &self,
        dir: &Path,
        keep_link_readings: bool,
    ) -> AppResult<(WalkedDirectory, usize)> {
        let mut attempt = 1usize;
        loop {
            let (listing, entry_count) = self.read_directory_once(dir, keep_link_readings)?;
            if entry_count > 0 {
                if attempt > 1 {
                    tracing::warn!(
                        path = %dir.display(),
                        attempt,
                        entries = entry_count,
                        "directory listing was empty on an earlier read; a re-read returned entries"
                    );
                }
                return Ok((listing, entry_count));
            }
            if attempt >= EMPTY_DIRECTORY_READ_ATTEMPTS {
                return Ok((listing, entry_count));
            }
            attempt = attempt.saturating_add(1);
        }
    }

    /// One `read_dir` pass, returning the listing and the number of raw
    /// directory entries it saw before any policy filtering.
    fn read_directory_once(
        &self,
        dir: &Path,
        keep_link_readings: bool,
    ) -> AppResult<(WalkedDirectory, usize)> {
        let disk = Disk::process();
        let mut entries = Vec::new();
        let mut failure = None;
        disk.visit_blocking(dir, |entry| {
            let kind = match entry {
                Ok(entry) => match entry.kind_by_name_first(|path| {
                    self.files_by_name && crate::library::discovery::link_name_is_a_file(path)
                }) {
                    Ok(kind) => Ok((entry.into_path(), kind)),
                    Err(error) => Err((
                        "failed to inspect filesystem entry",
                        entry.into_path(),
                        error,
                    )),
                },
                Err(error) => Err(("failed to read entry in", dir.to_path_buf(), error)),
            };
            match kind {
                Ok(entry) => {
                    entries.push(entry);
                    ControlFlow::Continue(())
                }
                Err(failed) => {
                    failure = Some(failed);
                    ControlFlow::Break(())
                }
            }
        })
        .map_err(|error| {
            AppError::Repository(format!(
                "failed to read directory {}: {}",
                dir.display(),
                error.words()
            ))
        })?;
        if let Some((what, path, error)) = failure {
            return Err(AppError::Repository(format!(
                "{what} {}: {}",
                path.display(),
                error.words()
            )));
        }

        let mut subdirs = Vec::new();
        let mut files = Vec::new();
        let mut filenames_lower = HashSet::new();
        let mut symlinked_subdirs = HashSet::new();
        let mut followed_links = HashMap::new();
        let entry_count = entries.len();
        let mut unresolved_entries = false;
        let mut dead_links = Vec::new();

        for (path, kind) in entries {
            let via_symlink = kind == EntryKind::Symlink;
            let followed = via_symlink.then(|| disk.follow_blocking(&path));
            if keep_link_readings && let Some(reading) = followed {
                followed_links.insert(path.clone(), reading);
            }
            match followed.map_or(Some(kind), PathReading::kind) {
                Some(EntryKind::Directory) => {
                    if via_symlink {
                        symlinked_subdirs.insert(path.clone());
                    }
                    subdirs.push(path);
                }
                Some(EntryKind::File) => {
                    if !self.should_include_file(&path) {
                        continue;
                    }
                    if let Some(name) = path.file_name().and_then(|value| value.to_str()) {
                        filenames_lower.insert(name.to_ascii_lowercase());
                    }
                    files.push(path);
                }
                Some(_) => {}
                None if followed.is_some_and(|reading| reading.exists() == Some(false)) => {
                    dead_links.push(path);
                }
                None => unresolved_entries = true,
            }
        }

        subdirs.sort();
        files.sort();
        dead_links.sort();

        Ok((
            WalkedDirectory {
                path: dir.to_path_buf(),
                subdirs,
                files,
                filenames_lower,
                symlinked_subdirs,
                followed_links,
                unresolved_entries,
                listed_empty: entry_count == 0,
                depth_limited: false,
                dead_links,
            },
            entry_count,
        ))
    }

    fn apply_walk_filter(&self, root: &Path, listing: &mut WalkedDirectory) {
        // A scan notes folders holding a per-pass archive workspace for
        // housekeeping, from the names already listed, before hidden ones
        // are dropped.
        if self.filter_policy != WalkFilterPolicy::None
            && (self.filter_policy != WalkFilterPolicy::LibraryProbe || listing.path == root)
        {
            for subdir in &listing.subdirs {
                crate::import::archive_extraction::note_pass_workspace_parent(
                    &listing.path,
                    subdir,
                );
            }
        }
        if self.filter_policy == WalkFilterPolicy::LibraryProbe {
            listing.dead_links.retain(|path| {
                !crate::library_discovery::should_skip_episodic_library_subpath(root, path, false)
            });
        }
        match self.filter_policy {
            WalkFilterPolicy::None => {}
            WalkFilterPolicy::LibraryScanJunkOnly => {
                listing.subdirs.retain(|path| {
                    !crate::library_discovery::should_skip_library_subpath(root, path, true)
                });
                listing.files.retain(|path| {
                    !crate::library_discovery::should_skip_library_subpath(root, path, false)
                });
            }
            WalkFilterPolicy::EpisodicTitleScan | WalkFilterPolicy::LibraryProbe => {
                listing.subdirs.retain(|path| {
                    !crate::library_discovery::should_skip_episodic_library_subpath(
                        root, path, true,
                    )
                });
                listing.files.retain(|path| {
                    !crate::library_discovery::should_skip_episodic_library_subpath(
                        root, path, false,
                    )
                });
            }
            WalkFilterPolicy::MovieTitleScan => {
                listing.subdirs.retain(|path| {
                    !crate::library_discovery::should_skip_movie_library_subpath(root, path, true)
                });
                listing.files.retain(|path| {
                    !crate::library_discovery::should_skip_movie_library_subpath(root, path, false)
                });
            }
        }

        listing
            .symlinked_subdirs
            .retain(|path| listing.subdirs.binary_search(path).is_ok());
    }

    fn should_include_file(&self, path: &Path) -> bool {
        match self.file_policy {
            WalkFilePolicy::All => true,
            WalkFilePolicy::SupportedVideoOnly => is_supported_video_file(path),
            WalkFilePolicy::SupportedVideoAndNfo => {
                is_supported_video_file(path) || path_has_extension(path, "nfo")
            }
        }
    }
}

fn is_supported_video_file(path: &Path) -> bool {
    is_video_file(path)
}

fn path_has_extension(path: &Path, expected: &str) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case(expected))
}

fn canonical(path: &Path) -> AppResult<PathBuf> {
    Disk::process()
        .canonicalize_blocking(path)
        .map_err(|error| {
            AppError::Repository(format!(
                "failed to resolve directory {}: {}",
                path.display(),
                error.words()
            ))
        })
}

fn visit_key_for_child(
    parent_visit_key: &Path,
    path: &Path,
    via_symlink: bool,
) -> AppResult<PathBuf> {
    if via_symlink {
        canonical(path)
    } else {
        Ok(match path.file_name() {
            Some(name) => parent_visit_key.join(name),
            None => path.to_path_buf(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(unix)]
    #[test]
    fn walker_follows_symlinked_directories() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target");
        let link = dir.path().join("linked-target");
        fs::create_dir_all(&target).expect("target dir");
        fs::write(target.join("episode.mkv"), b"video").expect("video");
        symlink(&target, &link).expect("symlink");

        let walked = FilesystemWalker::new().walk(dir.path()).expect("walk");
        let files = walked
            .iter()
            .flat_map(|entry| entry.files.iter())
            .cloned()
            .collect::<Vec<_>>();

        assert!(files.iter().any(|path| path.ends_with("episode.mkv")));
    }

    #[cfg(unix)]
    #[test]
    fn walker_can_skip_symlinked_directories() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target");
        let link = dir.path().join("linked-target");
        fs::create_dir_all(&target).expect("target dir");
        fs::write(target.join("episode.mkv"), b"video").expect("video");
        symlink(&target, &link).expect("symlink");

        let walked = FilesystemWalker::new()
            .skip_symlinked_directories()
            .walk(dir.path())
            .expect("walk");

        assert!(walked.iter().any(|entry| entry.path == dir.path()));
        assert!(!walked.iter().any(|entry| entry.path == link));
    }

    #[cfg(unix)]
    #[test]
    fn walker_can_follow_only_symlinked_directories_contained_by_root() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("root tempdir");
        let outside = tempfile::tempdir().expect("outside tempdir");
        fs::write(outside.path().join("episode.mkv"), b"video").expect("video");
        let link = root.path().join("outside-link");
        symlink(outside.path(), &link).expect("symlink");

        let mut walked = Vec::new();
        let complete = FilesystemWalker::new()
            .confine_to_root()
            .walk_with_completeness(root.path(), |listing| {
                walked.push(listing);
                Ok(true)
            })
            .expect("walk");

        assert!(!complete);
        assert!(walked.iter().any(|entry| entry.path == root.path()));
        assert!(!walked.iter().any(|entry| entry.path == link));
        assert!(walked.iter().all(|entry| entry.files.is_empty()));
    }

    #[cfg(unix)]
    #[test]
    fn child_directories_include_symlinked_directories() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("real-series");
        let link = dir.path().join("linked-series");
        fs::create_dir_all(&target).expect("target dir");
        symlink(&target, &link).expect("symlink");

        let child_dirs = FilesystemWalker::new()
            .list_child_directories(dir.path())
            .expect("child dirs");

        assert_eq!(child_dirs, vec![link]);
    }

    #[cfg(unix)]
    #[test]
    fn walker_avoids_symlink_loops() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let series = dir.path().join("series");
        fs::create_dir_all(&series).expect("series dir");
        fs::write(series.join("episode.mkv"), b"video").expect("video");
        symlink(dir.path(), series.join("loop")).expect("symlink");

        let walked = FilesystemWalker::new().walk(dir.path()).expect("walk");
        let file_count = walked.iter().map(|entry| entry.files.len()).sum::<usize>();

        assert_eq!(file_count, 1);
    }

    #[cfg(unix)]
    #[test]
    fn walk_with_can_stop_after_root_listing() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("tempdir");
        let root_file = dir.path().join("movie.mkv");
        let child_dir = dir.path().join("Season 1");
        let child_file = child_dir.join("episode.mkv");
        fs::write(&root_file, b"movie").expect("root file");
        fs::create_dir_all(&child_dir).expect("child dir");
        fs::write(&child_file, b"episode").expect("child file");
        symlink(&child_dir, dir.path().join("Linked Season 1")).expect("symlink");

        let mut visited = Vec::new();
        FilesystemWalker::new()
            .walk_with(dir.path(), |listing| {
                visited.push(listing.path);
                Ok(false)
            })
            .expect("walk with early stop");

        assert_eq!(visited, vec![dir.path().to_path_buf()]);
    }

    #[test]
    fn walker_recognizes_video_but_never_catalogs_a_companion() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("episode.xvid"), b"synthetic video").unwrap();
        fs::write(dir.path().join("VIDEO_TS.ifo"), b"synthetic companion").unwrap();
        let walked = FilesystemWalker::new()
            .supported_video_files_only()
            .walk(dir.path())
            .unwrap();
        assert_eq!(walked.len(), 1);
        assert_eq!(walked[0].files, vec![dir.path().join("episode.xvid")]);
        assert!(scryer_domain::is_video_file(
            &dir.path().join("VIDEO_TS.ifo")
        ));
    }

    #[test]
    fn walker_can_filter_to_supported_video_files_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("episode.mkv"), b"video").expect("video");
        fs::write(dir.path().join("episode-thumb.jpg"), b"thumb").expect("thumb");
        fs::write(dir.path().join("episode.nfo"), b"<episodedetails />").expect("nfo");

        let walked = FilesystemWalker::new()
            .supported_video_files_only()
            .walk(dir.path())
            .expect("walk");

        assert_eq!(walked.len(), 1);
        assert_eq!(walked[0].files, vec![dir.path().join("episode.mkv")]);
    }

    #[test]
    fn walker_can_filter_to_supported_video_and_nfo_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("movie.mkv"), b"video").expect("video");
        fs::write(dir.path().join("movie.nfo"), b"<movie />").expect("nfo");
        fs::write(dir.path().join("poster.jpg"), b"poster").expect("poster");

        let walked = FilesystemWalker::new()
            .supported_video_and_nfo_files()
            .walk(dir.path())
            .expect("walk");

        assert_eq!(walked.len(), 1);
        assert_eq!(
            walked[0].files,
            vec![dir.path().join("movie.mkv"), dir.path().join("movie.nfo")]
        );
    }

    #[test]
    fn walker_accepts_a_genuinely_empty_directory_after_bounded_re_reads() {
        let dir = tempfile::tempdir().expect("tempdir");

        let walked = FilesystemWalker::new().walk(dir.path()).expect("walk");

        assert_eq!(walked.len(), 1);
        assert!(walked[0].files.is_empty());
        assert!(walked[0].subdirs.is_empty());
    }

    #[test]
    fn walker_keeps_directories_whose_only_entries_are_filtered_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("poster.jpg"), b"poster").expect("poster");

        let walked = FilesystemWalker::new()
            .supported_video_files_only()
            .walk(dir.path())
            .expect("walk");

        assert_eq!(walked.len(), 1);
        assert!(walked[0].files.is_empty());
    }

    #[test]
    fn walker_reports_an_empty_root_as_incomplete() {
        let dir = tempfile::tempdir().expect("tempdir");
        let complete = FilesystemWalker::new()
            .walk_with_completeness(dir.path(), |_| Ok(true))
            .expect("walk");

        assert!(!complete);
    }

    #[test]
    fn read_directory_once_counts_raw_entries_before_filtering() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("poster.jpg"), b"poster").expect("poster");

        let (listing, entry_count) = FilesystemWalker::new()
            .supported_video_files_only()
            .read_directory_once(dir.path(), false)
            .expect("read directory");

        assert_eq!(entry_count, 1);
        assert!(listing.files.is_empty());

        let (empty_listing, empty_count) = FilesystemWalker::new()
            .read_directory_once(tempfile::tempdir().expect("tempdir").path(), false)
            .expect("read directory");

        assert_eq!(empty_count, 0);
        assert!(empty_listing.files.is_empty());
    }

    /// A title folder with a season, an episode, and one hidden directory.
    fn title_folder_with_hidden(root: &Path, hidden: &str) -> PathBuf {
        let title = root.join("Synthetic Walk Show");
        fs::create_dir_all(title.join("Season 01")).expect("season");
        fs::write(
            title
                .join("Season 01")
                .join("Synthetic.Walk.Show.S01E01.mkv"),
            b"video",
        )
        .expect("episode");
        fs::create_dir_all(title.join(hidden).join("out")).expect("hidden");
        fs::write(title.join(hidden).join("out").join("Inner.mkv"), b"video").expect("inner");
        title
    }

    /// The walk relative to its root: each directory with its subdirectories
    /// and files.
    fn relative_walk(
        walker: &FilesystemWalker,
        root: &Path,
    ) -> Vec<(PathBuf, Vec<PathBuf>, Vec<PathBuf>)> {
        let relative = |path: &PathBuf| path.strip_prefix(root).unwrap().to_path_buf();
        walker
            .walk(root)
            .expect("walk")
            .iter()
            .map(|dir| {
                (
                    relative(&dir.path),
                    dir.subdirs.iter().map(relative).collect(),
                    dir.files.iter().map(relative).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn a_scan_walk_notes_a_folder_holding_a_pass_workspace_and_returns_the_same_listing() {
        let scan = FilesystemWalker::new()
            .skip_episodic_scan_junk_and_trailers()
            .supported_video_files_only();
        let noted = crate::import::archive_extraction::noted_pass_workspace_folders_for_test;
        let other = tempfile::tempdir().expect("tempdir");
        title_folder_with_hidden(other.path(), ".synthetic-hidden");
        let with_workspace = tempfile::tempdir().expect("tempdir");
        let title = title_folder_with_hidden(with_workspace.path(), ".scryer-ax-0123456789abcdef");

        let other_walk = relative_walk(&scan, other.path());
        assert!(
            noted(other.path()).is_empty(),
            "other hidden names note nothing"
        );
        let unfiltered = relative_walk(&FilesystemWalker::new(), with_workspace.path());
        assert!(
            noted(with_workspace.path()).is_empty(),
            "a walk that is not a scan notes nothing"
        );

        let workspace_walk = relative_walk(&scan, with_workspace.path());

        assert_eq!(
            workspace_walk, other_walk,
            "the walk returns the same listing"
        );
        assert!(
            unfiltered.len() > workspace_walk.len(),
            "the workspace is still skipped"
        );
        #[cfg(feature = "runtime-archives")]
        assert_eq!(noted(with_workspace.path()), vec![title]);
        #[cfg(not(feature = "runtime-archives"))]
        {
            let _ = title;
            assert!(
                noted(with_workspace.path()).is_empty(),
                "without archive support nothing is noted"
            );
        }
    }

    /// A library root whose listings show links as regular files, as macOS's
    /// SMB client lists them: its files, sidecars, a live and a dead link to
    /// a video, a real season folder and a linked one.
    #[cfg(unix)]
    fn link_hiding_show(
        root: &Path,
        outside: &Path,
    ) -> (
        crate::disk::test_support::InstalledVolumes,
        crate::disk::test_support::RootReads,
    ) {
        use std::os::unix::fs::symlink;

        for name in [
            "Fixture.Show.S01E01.mkv",
            "poster.jpg",
            "Fixture.Show.S01E01.en.srt",
            "tvshow.nfo",
        ] {
            fs::write(root.join(name), b"x").expect("file");
        }
        fs::create_dir(root.join("Season 01")).expect("season");
        fs::write(root.join("Season 01/Fixture.Show.S01E04.mkv"), b"x").expect("video");
        fs::write(outside.join("Fixture.Show.S01E02.mkv"), b"x").expect("target");
        symlink(
            outside.join("Fixture.Show.S01E02.mkv"),
            root.join("Fixture.Show.S01E02.mkv"),
        )
        .expect("link");
        symlink(
            outside.join("gone.mkv"),
            root.join("Fixture.Show.S01E03.mkv"),
        )
        .expect("dead link");
        fs::create_dir(outside.join("season-two")).expect("linked season");
        fs::write(outside.join("season-two/Fixture.Show.S02E01.mkv"), b"x").expect("video");
        symlink(outside.join("season-two"), root.join("Season 02")).expect("folder link");

        let disk = crate::disk::Disk::process();
        let roots = crate::disk::test_support::install_volumes(
            &disk,
            [(root.to_path_buf(), crate::disk::VolumeClass::LibraryRoot)],
        );
        let hiding =
            crate::disk::test_support::list_links_as_files(&disk, root).expect("a fresh root");
        (roots, hiding)
    }

    #[cfg(unix)]
    fn walked_files(walked: &[WalkedDirectory], root: &Path) -> Vec<PathBuf> {
        let mut files: Vec<_> = walked
            .iter()
            .flat_map(|dir| dir.files.iter())
            .map(|path| path.strip_prefix(root).unwrap().to_path_buf())
            .collect();
        files.sort();
        files
    }

    #[cfg(unix)]
    #[test]
    fn a_walk_by_name_where_listings_hide_links_reads_only_a_name_that_could_be_a_folder() {
        let root_dir = tempfile::tempdir().expect("tempdir");
        let outside_dir = tempfile::tempdir().expect("tempdir");
        let root = root_dir.path().canonicalize().unwrap();
        let outside = outside_dir.path().canonicalize().unwrap();
        let (_roots, hiding) = link_hiding_show(&root, &outside);

        let walked = FilesystemWalker::new()
            .decide_files_by_name()
            .walk(&root)
            .expect("walk");

        // The linked season is the one name read; videos, art, subtitles
        // and the NFO are taken as files by their names.
        assert_eq!(hiding.own_kind_reads(), 1);
        assert_eq!(
            walked_files(&walked, &root),
            [
                "Fixture.Show.S01E01.en.srt",
                "Fixture.Show.S01E01.mkv",
                "Fixture.Show.S01E02.mkv",
                "Fixture.Show.S01E03.mkv",
                "Season 01/Fixture.Show.S01E04.mkv",
                "Season 02/Fixture.Show.S02E01.mkv",
                "poster.jpg",
                "tvshow.nfo",
            ]
            .map(PathBuf::from)
        );
        let mut linked = LinkedSubdirs::default();
        walked.iter().for_each(|dir| linked.note(dir));
        assert_eq!(linked.into_outermost(), vec![root.join("Season 02")]);
    }

    #[cfg(unix)]
    #[test]
    fn a_walk_not_by_name_where_listings_hide_links_reads_each_listed_file() {
        let root_dir = tempfile::tempdir().expect("tempdir");
        let outside_dir = tempfile::tempdir().expect("tempdir");
        let root = root_dir.path().canonicalize().unwrap();
        let outside = outside_dir.path().canonicalize().unwrap();
        let (_roots, hiding) = link_hiding_show(&root, &outside);

        let walked = FilesystemWalker::new().walk(&root).expect("walk");

        // Every entry listed as a regular file is read: six at the top, the
        // linked season, and one file in each season.
        assert_eq!(hiding.own_kind_reads(), 9);
        assert_eq!(
            walked_files(&walked, &root),
            [
                "Fixture.Show.S01E01.en.srt",
                "Fixture.Show.S01E01.mkv",
                "Fixture.Show.S01E02.mkv",
                "Season 01/Fixture.Show.S01E04.mkv",
                "Season 02/Fixture.Show.S02E01.mkv",
                "poster.jpg",
                "tvshow.nfo",
            ]
            .map(PathBuf::from)
        );
    }
}
