//! Moves on a FUSE mount that offers neither an exclusive rename nor a hard
//! link, as cloud storage mounts do.

use super::copying::Lacking;
use super::*;
use std::time::Duration;

/// What such a mount does with an empty file made at a name: it is a write to
/// upload, sent some seconds later by name. A file renamed onto that name in
/// the meantime does not cancel it, so the upload empties the file that
/// arrived. Observed with rclone 1.73.3 in its `writes` and `full` cache modes.
/// In `minimal` and `off` each handle uploads as it closes: an empty one kept
/// open while another writes the file closes last and stores it empty.
#[derive(Default)]
pub(super) struct Cloud {
    /// The device the mount says it is FUSE on; it does not when absent.
    pub(super) fuse_device: Option<u64>,
    reserved: Mutex<Vec<PathBuf>>,
    doomed: Mutex<Vec<PathBuf>>,
    replaced: Mutex<Vec<PathBuf>>,
    /// Run once, by the next rename, before it takes effect.
    before_rename: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Cloud {
    pub(super) fn reserved(&self, at: &Path) {
        self.reserved.lock().unwrap().push(at.to_path_buf());
    }
    /// A name opened for writing by a second handle, the empty one that made
    /// it still open.
    pub(super) fn opened_again(&self, at: &Path) {
        if self.reserved.lock().unwrap().contains(&at.to_path_buf()) {
            self.doomed.lock().unwrap().push(at.to_path_buf());
        }
    }
    pub(super) fn renamed(&self, source: &Path, dest: &Path) {
        let before = self.before_rename.lock().unwrap().take();
        if let Some(before) = before {
            before();
        }
        let reserved = self.reserved.lock().unwrap().contains(&dest.to_path_buf());
        if reserved {
            self.doomed.lock().unwrap().push(dest.to_path_buf());
        } else if dest.exists() {
            self.replaced.lock().unwrap().push(dest.to_path_buf());
        }
        // The pending upload follows the name it was made for.
        let mut doomed = self.doomed.lock().unwrap();
        if doomed.contains(&source.to_path_buf()) {
            doomed.push(dest.to_path_buf());
        }
    }
    /// Sends what is pending, as the mount does by itself later.
    fn upload(&self) {
        for at in self.doomed.lock().unwrap().iter().filter(|at| at.is_file()) {
            std::fs::write(at, b"").unwrap();
        }
    }
}

struct Mount {
    temp: tempfile::TempDir,
    cloud: Arc<Cloud>,
    disk: Disk,
}

impl Mount {
    fn new(says_fuse: bool) -> Self {
        Self::with_links(says_fuse, false)
    }
    fn with_links(says_fuse: bool, hard_link: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let cloud = Arc::new(Cloud {
            fuse_device: says_fuse.then_some(41),
            ..Cloud::default()
        });
        let backend = Lacking {
            hard_link,
            cloud: Some(cloud.clone()),
            ..Lacking::default()
        };
        let disk = Disk::with_seams(Arc::new(backend), ManualClock::at(at(0)));
        Self { temp, cloud, disk }
    }
    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }
    fn holds(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

const RENAME: Placement = Placement {
    method: Method::Move,
    fallback: Fallback::Copy,
    replace: Replace::Never,
    verify: Verify::Quick,
    parents: Parents::Create,
};

/// Every way a file takes a free name on the mount, each named.
fn every_move(mount: &Mount) -> Vec<(&'static str, PathBuf, Vec<u8>)> {
    let disk = &mount.disk;
    let mut moved = Vec::new();
    let mut check = |what: &'static str, name: &str, bytes: &[u8]| {
        moved.push((what, mount.path(name), bytes.to_vec()));
    };

    let source = mount.holds("in/placed.mkv", b"placed");
    disk.place_blocking(&source, &mount.path("Show/S01/placed.mkv"), RENAME)
        .unwrap();
    check("place", "Show/S01/placed.mkv", b"placed");

    // Only the case changes, which goes through a name between the two.
    let source = mount.holds("Show/case s01e01.mkv", b"case");
    disk.place_blocking(&source, &mount.path("Show/case S01E01.mkv"), RENAME)
        .unwrap();
    check("case-only", "Show/case S01E01.mkv", b"case");

    let source = mount.holds("in/exclusive.mkv", b"exclusive");
    disk.move_exclusive_blocking(&source, &mount.path("Show/exclusive.mkv"))
        .unwrap();
    check("move_exclusive", "Show/exclusive.mkv", b"exclusive");

    let source = mount.holds("in/claimed.mkv", b"claimed");
    disk.move_claimed_blocking(&source, &mount.path("Show/claimed.mkv"))
        .unwrap();
    check("move_claimed", "Show/claimed.mkv", b"claimed");

    let copy = Placement {
        method: Method::Copy,
        fallback: Fallback::None,
        ..RENAME
    };
    let source = mount.holds("copied.mkv", b"copied");
    disk.place_blocking(&source, &mount.path("Show/copied.mkv"), copy)
        .unwrap();
    assert!(source.exists());
    check("copy", "Show/copied.mkv", b"copied");

    disk.write_atomic_blocking(
        &mount.path("Show/tvshow.nfo"),
        b"written",
        Replace::Never,
        Access::Default,
    )
    .unwrap();
    check("write_atomic", "Show/tvshow.nfo", b"written");
    moved
}

#[test]
fn a_move_on_a_cloud_mount_keeps_its_content_once_the_mount_uploads() {
    let mount = Mount::new(true);
    let moved = every_move(&mount);
    mount.cloud.upload();
    for (what, at, bytes) in &moved {
        assert_eq!(&std::fs::read(at).unwrap(), bytes, "{what}");
        let reserved = mount.cloud.reserved.lock().unwrap();
        assert!(!reserved.contains(at), "{what} made an empty file there");
    }
    let mut left: Vec<_> = std::fs::read_dir(mount.path("Show"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with('.'))
        .collect();
    left.sort();
    assert_eq!(left, Vec::<String>::new());
    assert_eq!(std::fs::read_dir(mount.path("in")).unwrap().count(), 0);
}

/// The same moves on a mount taken for one that holds a reservation lose
/// files: what the test above rules out is what this model does.
#[test]
fn a_reservation_on_a_cloud_mount_empties_the_file_moved_onto_it() {
    let mount = Mount::new(false);
    let moved = every_move(&mount);
    mount.cloud.upload();
    for (what, at, _) in &moved {
        assert_eq!(std::fs::read(at).unwrap(), b"", "{what}");
    }
}

#[test]
fn a_folder_is_renamed_on_a_cloud_mount() {
    let mount = Mount::new(true);
    mount.holds("Show (2030)/S01/one.mkv", b"one");
    let (from, to) = (mount.path("Show (2030)"), mount.path("Show (2031)"));
    mount.disk.move_exclusive_blocking(&from, &to).unwrap();
    assert_eq!(std::fs::read(to.join("S01/one.mkv")).unwrap(), b"one");
    assert!(!from.exists());
}

#[test]
fn a_name_already_held_on_a_cloud_mount_is_refused_and_kept() {
    let mount = Mount::new(true);
    let dest = mount.holds("Show/held.mkv", b"held");
    let source = mount.holds("in/held.mkv", b"arriving");
    let refused = mount
        .disk
        .place_blocking(&source, &dest, RENAME)
        .expect_err("the name is held");
    assert_eq!(refused.refused, Refused::DestinationExists);
    for error in [
        mount.disk.move_exclusive_blocking(&source, &dest),
        mount.disk.move_claimed_blocking(&source, &dest),
    ] {
        let error = error.expect_err("the name is held");
        assert_eq!(error.reason(), reason::DISK_DESTINATION_EXISTS);
        assert_eq!(error.left(), None);
    }
    assert_eq!(std::fs::read(&dest).unwrap(), b"held");
    assert_eq!(std::fs::read(&source).unwrap(), b"arriving");
}

/// Moves of one process to one name take turns, so the later one finds the
/// name held instead of replacing what the earlier one put there.
#[test]
fn moves_of_this_process_to_one_name_never_replace_each_other() {
    let mount = Mount::new(true);
    std::fs::create_dir(mount.path("Show")).unwrap();
    let dest = mount.path("Show/one.mkv");
    let sources: Vec<_> = (0..8)
        .map(|n| mount.holds(&format!("in/{n}.mkv"), format!("file {n}").as_bytes()))
        .collect();
    let start = std::sync::Barrier::new(sources.len());
    let answers: Vec<_> = std::thread::scope(|scope| {
        let moves: Vec<_> = sources
            .iter()
            .map(|source| {
                scope.spawn(|| {
                    start.wait();
                    mount.disk.move_exclusive_blocking(source, &dest)
                })
            })
            .collect();
        moves.into_iter().map(|one| one.join().unwrap()).collect()
    });
    let won = answers.iter().position(Result::is_ok).expect("one lands");
    assert_eq!(
        std::fs::read(&dest).unwrap(),
        format!("file {won}").as_bytes()
    );
    for (n, answer) in answers.iter().enumerate().filter(|(n, _)| *n != won) {
        let error = answer.as_ref().expect_err("the name is held");
        assert_eq!(error.reason(), reason::DISK_DESTINATION_EXISTS);
        assert!(sources[n].exists());
    }
    assert!(mount.cloud.replaced.lock().unwrap().is_empty());
}

/// Starts `other` while a move onto `Show/one.mkv` is between its read of
/// that name and its rename, and lets the move go on once `other` waits for
/// its turn or has made `goes_on` more calls. `other` is refused, and the
/// file that was there first stays.
fn loses_to_a_move_under_way(
    mount: &Mount,
    goes_on: (&'static str, u64),
    other: impl FnOnce(&Disk) -> Result<(), DiskError> + Send + 'static,
) {
    let first = mount.holds("in/first.mkv", b"first");
    let (answer, answered) = std::sync::mpsc::channel();
    let disk = mount.disk.clone();
    *mount.cloud.before_rename.lock().unwrap() = Some(Box::new(move || {
        let (call, more) = goes_on;
        let enough = disk.calls(call) + more;
        let moving = disk.clone();
        std::thread::spawn(move || answer.send(other(&moving)));
        let bound = std::time::Instant::now() + Duration::from_secs(60);
        while disk.calls("fuse_turn_wait") == 0 && disk.calls(call) < enough {
            assert!(std::time::Instant::now() < bound, "the other never came");
            std::thread::yield_now();
        }
    }));
    mount
        .disk
        .move_exclusive_blocking(&first, &mount.path("Show/one.mkv"))
        .expect("the name is free");
    let refused = answered
        .recv_timeout(Duration::from_secs(60))
        .expect("the other ends")
        .expect_err("the name is held by the first");
    assert_eq!(refused.reason(), reason::DISK_DESTINATION_EXISTS);
    assert_eq!(std::fs::read(mount.path("Show/one.mkv")).unwrap(), b"first");
}

/// The turn is the mount's, not the name's: one folder can be spelled more
/// than one way, by a link, a bind mount or its case.
#[cfg(unix)]
#[test]
fn moves_to_one_name_through_a_link_never_replace_each_other() {
    let mount = Mount::new(true);
    std::fs::create_dir(mount.path("Show")).unwrap();
    std::os::unix::fs::symlink(mount.path("Show"), mount.path("alias")).unwrap();
    let source = mount.holds("in/other.mkv", b"other");
    let (from, to) = (source.clone(), mount.path("alias/one.mkv"));
    // Unhindered it reads its source and then the free name.
    loses_to_a_move_under_way(&mount, ("lstat", 2), move |disk| {
        disk.move_exclusive_blocking(&from, &to).map(|_| ())
    });
    assert_eq!(std::fs::read(&source).unwrap(), b"other");
}

/// Where the mount has hard links a staged file is linked onto its name,
/// which takes the same turn.
#[test]
fn a_staged_file_is_not_linked_onto_a_name_a_move_is_taking() {
    let mount = Mount::with_links(true, true);
    std::fs::create_dir(mount.path("Show")).unwrap();
    let staged = mount.holds("Show/.staged.partial", b"staged");
    let (from, to) = (staged.clone(), mount.path("Show/one.mkv"));
    // Unhindered it removes the staged name once the link is made.
    loses_to_a_move_under_way(&mount, ("remove_file", 1), move |disk| {
        disk.promote_staged_blocking(&from, &to)
    });
    assert_eq!(std::fs::read(&staged).unwrap(), b"staged");
}

const SOURCE: &str = "/srv/fixture-media/in/sample.mkv";
const DEST: &str = "/srv/fixture-media/Fixture Show/sample.mkv";
const MISSING: Result<RawStat, io::ErrorKind> = Err(io::ErrorKind::NotFound);

fn folder() -> RawStat {
    RawStat {
        kind: EntryKind::Directory,
        ..file(7)
    }
}

/// A scripted FUSE mount without the exclusive rename; the source is a file
/// of 7 bytes.
fn scripted_fuse() -> (Disk, Arc<Scripted>) {
    let (disk, backend) = owner(&ManualClock::at(at(0)));
    *backend.fuse_device.lock().unwrap() = Some(41);
    let refused = vec![p(SOURCE), p(DEST)];
    *backend.ambiguous_renames.lock().unwrap() = refused;
    backend.stats_in_turn(&p(SOURCE), &[Ok(file(7)), MISSING]);
    backend.stats_in_turn(&p(DEST), &[MISSING, Ok(file(7))]);
    (disk, backend)
}

/// One read of each name before the rename and one after, and one of what
/// the mount is.
#[test]
fn a_move_on_a_cloud_mount_reads_each_name_twice_and_the_mount_once() {
    let (disk, backend) = scripted_fuse();
    disk.move_exclusive_blocking(&p(SOURCE), &p(DEST)).unwrap();
    assert_eq!(
        backend.paths_of("fuse_device"),
        [p("/srv/fixture-media/Fixture Show")]
    );
    assert_eq!(
        backend.paths_of("lstat"),
        [p(SOURCE), p(DEST), p(DEST), p(SOURCE)]
    );
    assert_eq!(backend.calls_of("rename"), 1);
    assert_eq!(
        backend.calls_of("rename_claimed") + backend.calls_of("open"),
        0
    );
}

/// A device number can come back as another mount at any moment, so what an
/// earlier move learned of it never lets a later one reserve a name.
#[test]
fn a_cloud_mount_on_a_device_number_used_before_is_given_no_reservation() {
    let (disk, backend) = scripted_fuse();
    let device = backend.fuse_device.lock().unwrap().take();
    disk.move_exclusive_blocking(&p(SOURCE), &p(DEST)).unwrap();
    assert_eq!(backend.calls_of("rename_claimed"), 1);

    *backend.fuse_device.lock().unwrap() = device;
    disk.move_exclusive_blocking(&p(SOURCE), &p(DEST)).unwrap();
    assert_eq!(backend.calls_of("rename_claimed"), 1);
    assert_eq!(backend.calls_of("rename"), 1);
}

/// Any other filesystem without an exclusive rename still reserves the name.
#[test]
fn a_share_that_is_not_fuse_still_reserves_the_name() {
    let (disk, backend) = scripted_fuse();
    *backend.fuse_device.lock().unwrap() = None;
    disk.move_exclusive_blocking(&p(SOURCE), &p(DEST)).unwrap();
    assert_eq!(backend.paths_of("rename_claimed"), [p(SOURCE)]);
    assert_eq!(backend.calls_of("rename") + backend.calls_of("lstat"), 0);
}

/// A mount whose type cannot be read is not guessed at: nothing is moved and
/// nothing is reserved.
#[test]
fn a_mount_whose_type_is_unknown_moves_nothing() {
    let (disk, backend) = scripted_fuse();
    backend.always_fails("fuse_device", io::ErrorKind::TimedOut);
    let error = disk
        .move_exclusive_blocking(&p(SOURCE), &p(DEST))
        .expect_err("the type is unknown");
    assert_eq!(error.reason(), reason::DISK_TIMED_OUT);
    assert_eq!(error.left(), None);
    assert_eq!(
        backend.calls_of("rename") + backend.calls_of("rename_claimed"),
        0
    );
}

/// Only a destination that reads as missing is free.
#[test]
fn a_destination_that_cannot_be_read_is_not_taken_for_free() {
    let (disk, backend) = scripted_fuse();
    backend.stats_in_turn(&p(DEST), &[Err(io::ErrorKind::TimedOut)]);
    let error = disk
        .move_exclusive_blocking(&p(SOURCE), &p(DEST))
        .expect_err("the destination is unread");
    assert_eq!(error.reason(), reason::DISK_TIMED_OUT);
    assert_eq!(backend.calls_of("rename"), 0);
}

/// A rename that reported success and does not read as one is an error that
/// says where the file may be; nothing is removed.
#[test]
fn a_rename_that_does_not_read_as_done_is_an_error_and_removes_nothing() {
    for (what, source_after, dest_after) in [
        ("another length", MISSING, Ok(file(0))),
        ("another kind", MISSING, Ok(folder())),
        ("nothing there", MISSING, MISSING),
        ("dest unread", MISSING, Err(io::ErrorKind::TimedOut)),
        ("source still there", Ok(file(7)), Ok(file(7))),
        ("source unread", Err(io::ErrorKind::TimedOut), Ok(file(7))),
    ] {
        let (disk, backend) = scripted_fuse();
        backend.stats_in_turn(&p(SOURCE), &[Ok(file(7)), source_after]);
        backend.stats_in_turn(&p(DEST), &[MISSING, dest_after]);
        let refusal = disk
            .place_blocking(&p(SOURCE), &p(DEST), RENAME)
            .expect_err(what);
        assert_eq!(refusal.refused, Refused::Failed, "{what}");
        assert_eq!(
            refusal.left,
            [Leftover::AtReservedName { at: p(DEST) }],
            "{what}"
        );
        assert_eq!(backend.calls_of("remove_file"), 0, "{what}");
        assert_eq!(backend.calls_of("open"), 0, "{what}");
    }
}

/// A rename that reports failure leaves the source where it was. One that may
/// have applied and lost its reply says the destination may hold the file.
#[test]
fn a_failed_rename_on_a_cloud_mount_removes_nothing() {
    for (dest_after, left) in [
        (MISSING, vec![]),
        (Ok(file(7)), vec![Leftover::AtReservedName { at: p(DEST) }]),
    ] {
        let (disk, backend) = scripted_fuse();
        backend.fails("rename", SOURCE, io::ErrorKind::TimedOut);
        backend.stats_in_turn(&p(DEST), &[MISSING, dest_after]);
        let refusal = disk
            .place_blocking(&p(SOURCE), &p(DEST), RENAME)
            .expect_err("the rename failed");
        assert_eq!(refusal.refused, Refused::TimedOut(Side::Either));
        assert_eq!(refusal.left, left);
        assert_eq!(backend.calls_of("remove_file"), 0);
    }
}

/// A move from another volume needs a copy, or a symlink made again, and the
/// source would go on the word of a mount that has yet to store it: it is
/// refused, and nothing is made there or removed, a file it may replace
/// included.
#[test]
fn a_move_from_another_volume_to_a_cloud_mount_is_refused_and_keeps_the_source() {
    let link = RawStat {
        kind: EntryKind::Symlink,
        ..file(7)
    };
    for (source, replace) in [
        (file(7), Replace::Never),
        (file(7), Replace::Allowed),
        (link, Replace::Never),
        (link, Replace::Allowed),
    ] {
        let (disk, backend) = scripted_fuse();
        backend.stats_in_turn(&p(SOURCE), &[Ok(source), Ok(source)]);
        for rename in ["rename_no_replace", "rename"] {
            backend.fails(rename, SOURCE, io::ErrorKind::CrossesDevices);
        }
        let answer = disk.place_blocking(&p(SOURCE), &p(DEST), Placement { replace, ..RENAME });
        let what = format!("{:?}, {replace:?}", source.kind);
        for changed in ["open", "symlink", "remove_file"] {
            assert_eq!(backend.calls_of(changed), 0, "{what}: {changed}");
        }
        let refusal = answer.expect_err("what lands there cannot be proven");
        assert_eq!(refusal.refused, Refused::NeedsCopy, "{what}");
        assert_eq!(refusal.refused.reason(), reason::DISK_MOVE_NEEDS_COPY);
        assert_eq!(refusal.left, [], "{what}");
    }
}

/// A move within the mount is never a copy.
#[test]
fn a_move_on_a_cloud_mount_is_a_rename_and_never_a_copy() {
    let (disk, backend) = scripted_fuse();
    let placed = disk.place_blocking(&p(SOURCE), &p(DEST), RENAME).unwrap();
    assert_eq!(placed.done, Done::Renamed);
    assert_eq!(backend.paths_of("rename"), [p(SOURCE)]);
    assert_eq!(backend.calls_of("open"), 0);
}
