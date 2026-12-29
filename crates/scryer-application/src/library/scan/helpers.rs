use super::*;
use crate::library::library::library_scan_cancel_requested;
use crate::library_scan_coordinator::{LibraryScanCoordinator, LibraryScanProjectionReplay};
use std::collections::HashSet;
use tokio_util::sync::CancellationToken;

const LIBRARY_SCAN_DISCOVERY_WORK_QUEUE_CAPACITY: usize = 16;

pub(crate) fn spawn_library_discovery_queue<T>(
    app: AppUseCase,
    session_id: String,
    mut discovered_batches: tokio::sync::mpsc::Receiver<AppResult<Vec<T>>>,
    track_file_total: bool,
    mark_complete_on_drain: bool,
    cancel_token: Option<CancellationToken>,
) -> tokio::sync::mpsc::Receiver<AppResult<Vec<T>>>
where
    T: Send + 'static,
{
    let (queued_batches_tx, queued_batches_rx) =
        tokio::sync::mpsc::channel(LIBRARY_SCAN_DISCOVERY_WORK_QUEUE_CAPACITY);

    app.restore_coordinator().clone().spawn_task(async move {
        let coordinator = LibraryScanCoordinator::new(app.clone(), session_id.clone());
        while let Some(batch_result) =
            await_cancellable(cancel_token.as_ref(), discovered_batches.recv())
                .await
                .flatten()
        {
            if library_scan_cancel_requested(cancel_token.as_ref()) {
                return;
            }
            let batch = match batch_result {
                Ok(batch) => batch,
                Err(error) => {
                    let _ = queued_batches_tx.send(Err(error)).await;
                    return;
                }
            };

            if batch.is_empty() {
                continue;
            }

            coordinator
                .register_discovery_batch(batch.len(), track_file_total)
                .await;
            coordinator.publish_progress().await;
            let Some(send_result) =
                await_cancellable(cancel_token.as_ref(), queued_batches_tx.send(Ok(batch))).await
            else {
                return;
            };
            if send_result.is_err() {
                return;
            }
        }

        if mark_complete_on_drain {
            coordinator.mark_discovery_complete(track_file_total).await;
            coordinator.publish_progress().await;
        }
    });

    queued_batches_rx
}

pub(crate) enum LibraryScanRootState {
    Ready,
    Empty,
    Missing,
    Unavailable(Option<std::io::Error>),
}

/// Whether the root lists anything. A share can list a full folder as empty
/// once, so an empty reading is repeated before it counts.
pub(crate) async fn read_library_scan_root(root: &Path) -> std::io::Result<bool> {
    for _ in 0..crate::filesystem_walk::EMPTY_DIRECTORY_READ_ATTEMPTS {
        if crate::disk::Disk::process().has_entries(root).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) async fn library_scan_roots_with_catalog<'a>(
    app: &AppUseCase,
    readings: impl IntoIterator<Item = (&'a str, &'a str, &'a std::io::Result<bool>)>,
) -> AppResult<HashSet<usize>> {
    let (indexes, candidates): (Vec<_>, Vec<_>) = readings
        .into_iter()
        .enumerate()
        .filter_map(|(index, (library_id, path, reading))| match reading {
            Ok(false) => Some((index, (library_id, path))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Some((index, (library_id, path)))
            }
            _ => None,
        })
        .unzip();
    if candidates.is_empty() {
        return Ok(HashSet::new());
    }
    let occupied = app
        .services
        .catalog
        .libraries
        .catalogued_scan_roots(&candidates)
        .await?;
    Ok(occupied.into_iter().map(|index| indexes[index]).collect())
}

pub(crate) fn classify_library_scan_root(
    reading: std::io::Result<bool>,
    has_catalog: bool,
) -> LibraryScanRootState {
    match reading {
        Ok(true) => LibraryScanRootState::Ready,
        Ok(false) if !has_catalog => LibraryScanRootState::Empty,
        Ok(false) => LibraryScanRootState::Unavailable(None),
        Err(error) if !has_catalog && error.kind() == std::io::ErrorKind::NotFound => {
            LibraryScanRootState::Missing
        }
        Err(error) => LibraryScanRootState::Unavailable(Some(error)),
    }
}

pub(crate) fn library_scan_root_unavailable(
    root: &Path,
    error: Option<std::io::Error>,
) -> AppError {
    use std::io::ErrorKind;

    if root.as_os_str().is_empty() {
        return AppError::validation_refused(
            crate::error_reasons::library::ROOTS_NOT_CONFIGURED,
            "library roots are not configured",
        );
    }
    let message = match error {
        Some(error) => match error.kind() {
            ErrorKind::NotFound => "The library root does not exist.".to_string(),
            ErrorKind::NotADirectory => "The library root is not a directory.".to_string(),
            ErrorKind::NotConnected => "The library root is disconnected.".to_string(),
            _ => format!("The library root could not be read ({error})."),
        },
        None => "The library root is empty.".to_string(),
    };
    AppError::validation_refused_with_facts(
        crate::error_reasons::library::SCAN_ROOT_UNAVAILABLE,
        message,
        vec![crate::RefusalFact::new(
            "path",
            crate::stored_paths::path_to_stored_string(root),
        )],
    )
}

#[cfg(test)]
#[test]
fn root_read_errors_other_than_absence_are_unavailable_with_or_without_catalog() {
    use std::io::ErrorKind;

    let root = Path::new("/synthetic/library");
    for kind in [
        ErrorKind::NotConnected,
        ErrorKind::PermissionDenied,
        ErrorKind::NotADirectory,
    ] {
        for catalogued in [true, false] {
            let LibraryScanRootState::Unavailable(error) =
                classify_library_scan_root(Err(kind.into()), catalogued)
            else {
                panic!("read error {kind:?} must be unavailable");
            };
            assert_eq!(error.as_ref().unwrap().kind(), kind);
            let error = library_scan_root_unavailable(root, error);
            assert_eq!(
                error.validation_reason(),
                Some("LIBRARY_SCAN_ROOT_UNAVAILABLE")
            );
            assert_eq!(
                error.refusal_facts(),
                &[crate::RefusalFact::new("path", "/synthetic/library")]
            );
        }
    }
}

pub(crate) struct LibraryScanSessionDropGuard {
    app: AppUseCase,
    session_id: String,
    armed: bool,
}

impl LibraryScanSessionDropGuard {
    pub(crate) fn new(app: AppUseCase, session_id: String) -> Self {
        Self {
            app,
            session_id,
            armed: true,
        }
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for LibraryScanSessionDropGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }

        let app = self.app.clone();
        let session_id = self.session_id.clone();
        app.restore_coordinator().clone().spawn_task(async move {
            LibraryScanCoordinator::new(app, session_id).fail().await;
        });
    }
}

pub(crate) async fn wait_for_projected_library_scan_session(
    app: &AppUseCase,
    session_id: &str,
) -> AppResult<LibraryScanSession> {
    let mut receiver = app.runtime.library.library_scan_tracker.subscribe();
    // One fold that survives the loop. Each pass folds only the events
    // appended since the previous one, which is the same projection a fresh
    // replay from sequence 0 would produce - see `LibraryScanProjectionReplay`.
    let mut replay = LibraryScanProjectionReplay::new(session_id);

    loop {
        if let Some(session) = app
            .runtime
            .library
            .library_scan_tracker
            .get_session(session_id)
            .await
            && (matches!(
                session.status,
                LibraryScanStatus::Failed | LibraryScanStatus::Canceled
            ) || matches!(
                session.status,
                LibraryScanStatus::Completed | LibraryScanStatus::Warning
            ) || session.is_ready_to_complete())
        {
            return Ok(session);
        }

        let projected_session = replay.advance(app).await?;
        if let Some(session) = projected_session
            && (matches!(
                session.status,
                LibraryScanStatus::Failed | LibraryScanStatus::Canceled
            ) || matches!(
                session.status,
                LibraryScanStatus::Completed | LibraryScanStatus::Warning
            ) || session.is_ready_to_complete())
        {
            return Ok(session);
        }

        match receiver.recv().await {
            Ok(session) => {
                if session.session_id == session_id
                    && (matches!(
                        session.status,
                        LibraryScanStatus::Failed | LibraryScanStatus::Canceled
                    ) || matches!(
                        session.status,
                        LibraryScanStatus::Completed | LibraryScanStatus::Warning
                    ) || session.is_ready_to_complete())
                {
                    return Ok(session);
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                if let Some(session) = replay.advance(app).await?
                    && (matches!(
                        session.status,
                        LibraryScanStatus::Failed | LibraryScanStatus::Canceled
                    ) || matches!(
                        session.status,
                        LibraryScanStatus::Completed | LibraryScanStatus::Warning
                    ) || session.is_ready_to_complete())
                {
                    return Ok(session);
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                return Err(AppError::Repository(
                    "library scan tracker broadcast closed before completion".into(),
                ));
            }
        }
    }
}
