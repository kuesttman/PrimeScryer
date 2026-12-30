//! The original run version seals the scope of an inverse execution.

use scryer_domain::User;
use scryer_google_drive::{DriveItem, DriveWriteDestination, DriveWriteParent, DriveWriteSnapshot};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use super::{Execution, InventoryList, Run, journal_cursor, libraries, page, worker::Binding};
use crate::intake::archive_scope::{ArchiveDrive, ArchiveScope};
use crate::intake::execution_review::{Proof, Reads, ReviewContext, single_parent};
use crate::intake::{identification::check_group_id, inventory::check_id, refusal};
use crate::{AppResult, AppUseCase};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoScope {
    pub run_id: String,
    pub group_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoRequest {
    pub scope: UndoScope,
    pub expected_version: i64,
    pub request_id: String,
}

pub struct UndoItem {
    pub sequence: i64,
    pub group_id: String,
    pub origin: Proof,
    pub archived: Option<Proof>,
    pub reason: Option<String>,
    pub undone_by_run_id: Option<String>,
}

pub struct UndoPage {
    pub run: Run,
    pub binding: super::worker::Binding,
    pub items: Vec<UndoItem>,
    pub file_count: Option<i64>,
}

pub struct UndoPreview {
    pub version: i64,
    pub effects: InventoryList<UndoItem>,
    pub file_count: Option<i64>,
}

/// Optional work selected by the undo preview caller.
pub struct PreviewFields {
    /// Check the displayed candidate moves against live Drive metadata.
    pub verify_live: bool,
    /// Count eligible files across the entire journal scope.
    pub count_files: bool,
}

fn check_scope(scope: &UndoScope) -> AppResult<()> {
    check_id(&scope.run_id, refusal::EXEC_NOT_FOUND)?;
    if let Some(group) = &scope.group_id {
        check_group_id(group)?;
    }
    Ok(())
}

impl Binding {
    pub fn undo_discard_path(&self) -> AppResult<&str> {
        self.undo_discard
            .as_deref()
            .or_else(|| {
                self.context
                    .as_ref()?
                    .archive_scope
                    .as_ref()
                    .map(|scope| scope.discard.path.as_str())
            })
            .ok_or_else(|| refusal::execution_boundary(refusal::EXEC_REVIEW_STALE))
    }

    pub fn check_undo_drive(&self, drive: &ArchiveDrive) -> AppResult<()> {
        let inventory = &drive.inventory;
        // Older journals can only attest the exact credential revision.
        let same_principal = self.principal.as_ref().map_or(
            self.credential_revision == inventory.credential_revision,
            |principal| principal == &drive.principal,
        );
        if self.account_id != inventory.account_id
            || self.source.drive_id != inventory.source.drive_id
            || !same_principal
        {
            return Err(refusal::execution_boundary(refusal::EXEC_REVIEW_STALE));
        }
        Ok(())
    }

    pub fn current_undo_context(
        &self,
        drive: ArchiveDrive,
        scope: ArchiveScope,
    ) -> AppResult<ReviewContext> {
        if !scope.complete {
            return Err(refusal::execution_boundary(
                refusal::EXEC_ROOT_BINDING_REQUIRED,
            ));
        }
        let mut inventory = drive.inventory;
        // This anchor belongs to the proof of the original relative path.
        inventory
            .source
            .folder_id
            .clone_from(&self.source.folder_id);
        Ok(ReviewContext {
            format: 1,
            inventory,
            routes: vec![],
            archive_scope: Some(scope),
        })
    }
}

impl Execution {
    pub async fn preview_undo(
        &self,
        app: &AppUseCase,
        actor: &User,
        scope: UndoScope,
        after: Option<&str>,
        first: u32,
        fields: PreviewFields,
    ) -> AppResult<UndoPreview> {
        check_scope(&scope)?;
        let original = self.get(app, actor, &scope.run_id).await?;
        let prefix = format!(
            "{}:undo:{}:{}:",
            original.id,
            original.version,
            scope.group_id.as_deref().unwrap_or_default()
        );
        let before = journal_cursor(&prefix, after, first)?.unwrap_or(i64::MAX);
        let review = self
            .store
            .undo_page(&actor.id, &scope, before, first + 1, fields.count_files)
            .await?;
        let mut effects = page(review.items, first, &prefix, |item| item.sequence);
        if fields.verify_live && effects.items.iter().any(|item| item.reason.is_none()) {
            let drive = app.drive_connections()?;
            let store = &drive.intake_execution_review()?.store;
            let connected = store.archive_drive(&review.binding.source.drive_id).await?;
            review.binding.check_undo_drive(&connected)?;
            let scope = store.archive_scope(&connected).await?;
            let context = review.binding.current_undo_context(connected, scope)?;
            let discard = review.binding.undo_discard_path()?;
            let scope = context
                .archive_scope
                .as_ref()
                .expect("current inverse scope");
            let reader = drive.review_reader(&context.inventory).await?;
            let protected: Vec<_> = scope.protected_folders.keys().cloned().collect();
            let result = tokio::time::timeout(crate::intake::PAGE_BUDGET, async {
                crate::intake::archive_scope::verify_live_folders(
                    &reader,
                    &context.inventory.source.drive_id,
                    scope,
                )
                .await?;
                let mut reads = Reads::new(&reader, &context.inventory.source.drive_id);
                for item in effects
                    .items
                    .iter_mut()
                    .filter(|item| item.reason.is_none())
                {
                    item.reason = match &item.archived {
                        Some(archived) => preflight(
                            &mut reads,
                            &context,
                            archived,
                            &item.origin,
                            discard,
                            &protected,
                            true,
                        )
                        .await
                        .err()
                        .map(str::to_owned),
                        None => Some(refusal::UNDO_EFFECT_CHANGED.into()),
                    };
                }
                Ok::<(), crate::AppError>(())
            })
            .await
            .map_err(|_| refusal::execution_boundary(refusal::EXEC_DRIVE_READ))?;
            result?;
        }
        let current = self.store.get(&actor.id, &scope.run_id).await?;
        if current.undo_expired {
            return Err(refusal::execution_boundary(refusal::UNDO_EXPIRED));
        }
        if current.version != original.version || review.run.version != original.version {
            return Err(refusal::execution_boundary(refusal::EXEC_VERSION_CHANGED));
        }
        Ok(UndoPreview {
            version: original.version,
            effects,
            file_count: review.file_count,
        })
    }

    pub async fn confirm_undo(
        &self,
        app: &AppUseCase,
        actor: &User,
        request: UndoRequest,
    ) -> AppResult<Run> {
        check_scope(&request.scope)?;
        super::check_request_id(&request.request_id)?;
        let drive = app.drive_connections()?;
        let allowed = libraries(app, actor).await?;
        let _guard = self.dispatch_guard().await;
        let result = self
            .store
            .confirm_undo(&actor.id, &allowed, &request, drive.intake_now())
            .await;
        self.wake.notify_one();
        result
    }
}

pub(in crate::intake) async fn preflight(
    reads: &mut Reads<'_>,
    context: &ReviewContext,
    archived: &Proof,
    origin: &Proof,
    discard: &str,
    protected: &[String],
    check_name: bool,
) -> Result<(DriveWriteSnapshot, DriveWriteDestination), &'static str> {
    let source = &context.inventory.source;
    let origin_error = refusal::UNDO_ORIGIN_MISSING;
    let changed = refusal::UNDO_EFFECT_CHANGED;
    let file = reads
        .file(&archived.id)
        .await
        .map_err(|block| block.for_execution(changed))?;
    if archived.id != origin.id || !archived.matches_since(&file) {
        return Err(changed);
    }
    let archive_parent = archived.parent_id.as_deref().ok_or(changed)?;
    let archive_chain = reads
        .chain(archive_parent)
        .await
        .map_err(|block| block.for_execution(changed))?;
    let discard = crate::intake::discard_path::parse_discard_path(discard).map_err(|_| changed)?;
    let path = archive_chain
        .iter()
        .rev()
        .skip(1)
        .map(|folder| folder.name.nfc().collect::<String>())
        .collect::<Vec<_>>();
    if !path.starts_with(&discard)
        || path.len() != discard.len() + 2
        || format!("{}/{}", path.join("/"), file.name) != archived.path
        || !archive_chain
            .iter()
            .any(|folder| folder.id == source.root_id)
        || archive_chain.iter().any(|folder| {
            folder.id == source.folder_id || protected.contains(&folder.id) || recycled(folder)
        })
    {
        return Err(changed);
    }
    let parent_id = origin.parent_id.as_deref().ok_or(origin_error)?;
    let chain = reads
        .chain(parent_id)
        .await
        .map_err(|block| block.for_execution(origin_error))?;
    let entry = chain
        .iter()
        .position(|folder| folder.id == source.folder_id)
        .ok_or(origin_error)?;
    let parent = chain.first().ok_or(origin_error)?;
    let origin_path = chain[..entry]
        .iter()
        .rev()
        .map(|folder| folder.name.nfc().collect::<String>())
        .chain([origin.name.nfc().collect()])
        .collect::<Vec<_>>()
        .join("/");
    if origin_path != origin.path
        || !chain.iter().any(|folder| folder.id == source.root_id)
        || chain
            .iter()
            .any(|folder| protected.contains(&folder.id) || recycled(folder))
    {
        return Err(origin_error);
    }
    // Dispatch already checks the name in the writer, after taking its turn.
    if check_name {
        match reads.child(parent, &origin.name).await {
            Ok(None) => {}
            Ok(Some(_))
            | Err(crate::intake::execution_review::Block(refusal::PLAN_DESTINATION_CONFLICT)) => {
                return Err(refusal::UNDO_ORIGIN_OCCUPIED);
            }
            Err(block) => return Err(block.0),
        }
    }
    Ok((
        DriveWriteSnapshot {
            id: file.id,
            parent_id: archived.parent_id.clone(),
            name: file.name,
            drive_id: source.drive_id.clone(),
            mime_type: file.mime_type,
            size: file.size,
            md5: file.md5,
            version: file.version.ok_or(changed)?,
        },
        DriveWriteDestination {
            name: origin.name.clone(),
            parent: DriveWriteParent {
                id: parent.id.clone(),
                parent_id: single_parent(parent).map(str::to_owned),
                name: parent.name.clone(),
                drive_id: source.drive_id.clone(),
            },
        },
    ))
}

fn recycled(folder: &DriveItem) -> bool {
    folder
        .name
        .eq_ignore_ascii_case(crate::library::recycle_bin::RECYCLE_DIR_NAME)
}
