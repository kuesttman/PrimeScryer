//! Recovery evidence for local moves recorded by the renamer.

use crate::disk::{EntryKind, PathReading};

pub mod refusal;

/// How a recorded intent settled, without making any filesystem changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryDecision {
    Moved { reason: Option<&'static str> },
    NotMoved,
    Ambiguous(&'static str),
}

/// A missing reading is distinct from an unreadable path. Only a regular
/// file of the expected size can corroborate a move of a catalog media file.
/// A file still where the catalog says, with nothing at the destination, was
/// not moved whatever its size is now.
pub fn decide_recovery(
    source: PathReading,
    destination: PathReading,
    expected_size: Option<u64>,
    companion: bool,
) -> RecoveryDecision {
    use RecoveryDecision::*;
    use refusal::*;

    let present = match (source.exists(), destination.exists()) {
        (Some(true), Some(false)) if !source.is(EntryKind::Directory) => return NotMoved,
        (Some(true), Some(false)) => return Ambiguous(UNEXPECTED_ENTRY_KIND),
        (Some(false), Some(true)) => destination,
        (Some(true), Some(true)) => return Ambiguous(BOTH_PATHS_PRESENT),
        (Some(false), Some(false)) => return Ambiguous(BOTH_PATHS_MISSING),
        _ => return Ambiguous(PATH_UNREADABLE),
    };
    if !present.is(EntryKind::File) {
        return Ambiguous(UNEXPECTED_ENTRY_KIND);
    }
    let reason = match (expected_size, present.size()) {
        (Some(expected), Some(actual)) if actual != expected => return Ambiguous(SIZE_CHANGED),
        (Some(_), Some(_)) => None,
        (None, _) if companion => Some(PROOF_UNAVAILABLE),
        _ => return Ambiguous(PROOF_UNAVAILABLE),
    };
    Moved { reason }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::Disk;

    #[tokio::test]
    async fn file_journal_recovers_on_either_side_of_the_move_without_touching_disk() {
        let directory = tempfile::tempdir().unwrap();
        let old = directory.path().join("old.mkv");
        let new = directory.path().join("new.mkv");
        let disk = Disk::process();
        let examine = |expected_size, companion| {
            let (disk, old, new) = (disk.clone(), old.clone(), new.clone());
            async move {
                decide_recovery(
                    disk.uncached(old).await,
                    disk.uncached(new).await,
                    expected_size,
                    companion,
                )
            }
        };
        std::fs::write(&old, b"abc").unwrap();
        assert_eq!(examine(Some(3), false).await, RecoveryDecision::NotMoved);
        assert_eq!(examine(None, true).await, RecoveryDecision::NotMoved);
        assert_eq!(examine(Some(4), false).await, RecoveryDecision::NotMoved);
        std::fs::rename(&old, &new).unwrap();
        assert_eq!(
            examine(Some(3), false).await,
            RecoveryDecision::Moved { reason: None },
        );
        assert_eq!(
            examine(None, true).await,
            RecoveryDecision::Moved {
                reason: Some(refusal::PROOF_UNAVAILABLE)
            },
        );
        assert_eq!(
            examine(None, false).await,
            RecoveryDecision::Ambiguous(refusal::PROOF_UNAVAILABLE),
        );
        assert_eq!(
            examine(Some(4), false).await,
            RecoveryDecision::Ambiguous(refusal::SIZE_CHANGED),
        );
        std::fs::write(&old, b"def").unwrap();
        assert_eq!(
            examine(Some(3), false).await,
            RecoveryDecision::Ambiguous(refusal::BOTH_PATHS_PRESENT),
        );
        assert_eq!(std::fs::read(&old).unwrap(), b"def");
        assert_eq!(std::fs::read(&new).unwrap(), b"abc");
        std::fs::remove_file(&old).unwrap();
        std::fs::remove_file(&new).unwrap();
        assert_eq!(
            examine(Some(3), false).await,
            RecoveryDecision::Ambiguous(refusal::BOTH_PATHS_MISSING),
        );
    }
}

/// The catalog identity and evidence recorded before a local rename.
#[derive(Clone, Debug, serde::Serialize)]
pub struct FileMoveIntent {
    pub id: String,
    pub sequence: i64,
    pub stage: i64,
    pub file_id: Option<String>,
    pub collection_id: Option<String>,
    pub primary_operation_id: Option<String>,
    pub source_path: String,
    pub destination_path: String,
    pub intermediate_path: Option<String>,
    pub size_bytes: Option<i64>,
    #[serde(skip)]
    pub previous_reason: Option<String>,
}

#[derive(Default)]
pub struct OpenFileMoveClaims {
    pub title_ids: std::collections::HashSet<String>,
    pub file_ids: std::collections::HashSet<String>,
    pub destinations: std::collections::HashSet<String>,
}

#[derive(Clone, Debug)]
pub struct FileMoveBatch {
    pub id: String,
    pub title_id: String,
    pub actor_user_id: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub had_moves: bool,
    pub destination_folder: Option<String>,
    pub operations: Vec<FileMoveIntent>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileMoveState {
    Open,
    Done,
    Failed,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct FileMoveOutcome {
    #[serde(flatten)]
    pub intent: FileMoveIntent,
    pub state: FileMoveState,
    pub reason_code: Option<String>,
}

#[derive(Debug)]
pub enum FileJournalCloseError {
    BeforeCommit(crate::AppError),
    CommitUnknown(crate::AppError),
}

#[derive(Clone, Debug, Default)]
pub struct FileOperationFilter {
    pub from: Option<chrono::DateTime<chrono::Utc>>,
    pub until: Option<chrono::DateTime<chrono::Utc>>,
    pub title_id: Option<String>,
    pub batch_id: Option<String>,
    pub kind: Option<String>,
    pub state: Option<String>,
    pub limit: Option<usize>,
    pub offset: usize,
}

#[derive(Debug)]
pub struct FileOperationRecord {
    pub id: String,
    pub batch_id: String,
    pub sequence: i32,
    pub title_id: String,
    pub file_id: Option<String>,
    pub primary_operation_id: Option<String>,
    pub kind: String,
    pub state: String,
    pub source_path: String,
    pub destination_path: String,
    pub intermediate_path: Option<String>,
    pub reason_code: Option<String>,
    pub created_at: String,
    pub closed_at: Option<String>,
}

impl crate::AppUseCase {
    pub(crate) async fn delete_missing_media_file_if_unreserved(
        &self,
        file_id: &str,
    ) -> crate::AppResult<bool> {
        let media_files = &self.services.library.media_files;
        if media_files.supports_file_journal() {
            // The FK cascades for downloads and probe state share the same
            // guarded deletion, so a refused deletion keeps those rows too.
            media_files
                .delete_missing_media_file_if_unreserved(file_id)
                .await
        } else {
            self.delete_media_file_record_with_dependents(file_id)
                .await
                .map(|()| true)
        }
    }

    pub(crate) async fn scan_file_move_claims(
        &self,
    ) -> crate::AppResult<std::sync::Arc<OpenFileMoveClaims>> {
        let load = || async {
            self.services
                .library
                .media_files
                .open_file_move_claims()
                .await
                .map(std::sync::Arc::new)
        };
        match crate::folder_ownership::ScanOwnershipContext::current() {
            Some(context) => context.file_moves.get_or_init(load).await.clone(),
            None => load().await,
        }
    }

    pub async fn list_file_operations(
        &self,
        actor: &scryer_domain::User,
        mut filter: FileOperationFilter,
    ) -> crate::AppResult<(Vec<FileOperationRecord>, bool)> {
        let libraries = self.require_privileged_library_ids(actor, None).await?;
        let limit = filter.limit.unwrap_or(50).clamp(1, 200);
        filter.limit = Some(limit + 1);
        let mut page = self
            .services
            .library
            .media_files
            .list_file_operations(&libraries, &filter)
            .await?;
        let has_more = page.len() > limit;
        page.truncate(limit);
        Ok((page, has_more))
    }
}
