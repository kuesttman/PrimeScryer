use scryer_domain::{AppPermission, User};
use scryer_google_drive::{DriveItem, DriveItemKind};
use unicode_normalization::UnicodeNormalization;

use super::archive_scope::DiscardPath;
use super::execution_review::{Block, Reads, ReviewDrive, single_parent};
use super::refusal;
use crate::library::recycle_bin::RECYCLE_DIR_NAME;
use crate::{AppError, AppResult, AppUseCase, RECYCLE_BIN_PATH_KEY, SETTINGS_SCOPE_MEDIA};

const MAX_DISCARD_COMPONENTS: usize = super::MAX_DEPTH - 2;

pub(super) fn parse_discard_path(path: &str) -> AppResult<Vec<String>> {
    let parts = path.split('/').collect::<Vec<_>>();
    if path.len() > super::MAX_PATH_BYTES
        || parts.len() > MAX_DISCARD_COMPONENTS
        || parts.iter().any(|part| {
            part.trim().is_empty()
                || matches!(*part, "." | "..")
                || part.eq_ignore_ascii_case(RECYCLE_DIR_NAME)
                || part.chars().any(|ch| ch.is_control() || ch == '\\')
        })
    {
        return Err(refused(refusal::EXEC_DISCARD_PATH_INVALID));
    }
    Ok(parts.iter().map(|part| part.nfc().collect()).collect())
}

/// Resolves the extant prefix and stops at the first missing segment.
pub(super) async fn resolve_discard_path(
    reads: &mut Reads<'_>,
    drive_id: &str,
    path: &[String],
) -> Result<Vec<DriveItem>, Block> {
    let mut folders = vec![reads.folder(drive_id).await?];
    extend_folder_path(reads, &mut folders, path).await?;
    Ok(folders)
}

pub(super) async fn extend_folder_path(
    reads: &mut Reads<'_>,
    folders: &mut Vec<DriveItem>,
    path: &[String],
) -> Result<(), Block> {
    for name in path {
        let parent = folders
            .last()
            .ok_or(Block(refusal::EXEC_DESTINATION_MISSING))?;
        let Some(listed) = reads.child(parent, name).await? else {
            break;
        };
        if listed.kind() != DriveItemKind::Folder {
            return Err(Block(refusal::PLAN_DESTINATION_CONFLICT));
        }
        let folder = reads.folder(&listed.id).await?;
        if folder.name.nfc().ne(name.chars()) || single_parent(&folder) != Some(parent.id.as_str())
        {
            return Err(Block(refusal::PLAN_DESTINATION_CONFLICT));
        }
        folders.push(folder);
    }
    Ok(())
}

pub(super) async fn prove_discard_path(
    drive: &dyn ReviewDrive,
    drive_id: &str,
    root_id: &str,
    path: &[String],
    libraries: &[String],
    entries: &[String],
) -> AppResult<()> {
    let mut reads = Reads::new(drive, drive_id);
    let folders = resolve_discard_path(&mut reads, drive_id, path)
        .await
        .map_err(|block| refused(block.0))?;
    if !folders.iter().any(|folder| folder.id == root_id) {
        return Err(refused(refusal::EXEC_DESTINATION_MISSING));
    }
    let ids: std::collections::HashSet<_> =
        folders.iter().map(|folder| folder.id.as_str()).collect();
    let target = folders.last().filter(|_| folders.len() == path.len() + 1);
    for protected in libraries.iter().chain(entries) {
        if ids.contains(protected.as_str()) {
            return Err(refused(refusal::EXEC_AREA_OVERLAP));
        }
        if let Some(target) = target
            && reads
                .chain(protected)
                .await
                .map_err(|block| refused(block.0))?
                .iter()
                .any(|ancestor| ancestor.id == target.id)
        {
            return Err(refused(refusal::EXEC_AREA_OVERLAP));
        }
    }
    Ok(())
}

impl AppUseCase {
    pub async fn intake_discard_path(
        &self,
        actor: &User,
        drive_id: &str,
    ) -> AppResult<DiscardPath> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        let store = &self.drive_connections()?.intake_execution_review()?.store;
        Ok(store.archive_drive(drive_id).await?.discard)
    }

    pub async fn set_intake_discard_path(
        &self,
        actor: &User,
        drive_id: &str,
        expected_version: i64,
        path: &str,
    ) -> AppResult<DiscardPath> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        let segments = parse_discard_path(path)?;
        let drive = self.drive_connections()?;
        let store = &drive.intake_execution_review()?.store;
        let connection = store.archive_drive(drive_id).await?;
        if connection.discard.version != expected_version {
            return Err(refused(refusal::EXEC_VERSION_CHANGED));
        }
        self.ensure_intake_recycle_disjoint().await?;
        let scope = store.archive_scope(&connection).await?;
        if !scope.complete {
            return Err(refused(refusal::EXEC_ROOT_BINDING_REQUIRED));
        }
        let entries = store.profile_entry_ids(drive_id).await?;
        let reader = drive.review_reader(&connection.inventory).await?;
        super::archive_scope::verify_live_folders(&reader, drive_id, &scope).await?;
        let libraries: Vec<_> = scope.protected_folders.keys().cloned().collect();
        prove_discard_path(
            &reader,
            drive_id,
            &connection.inventory.source.root_id,
            &segments,
            &libraries,
            &entries,
        )
        .await?;
        let _dispatch = self.intake_dispatch_guard().await;
        self.ensure_intake_recycle_disjoint().await?;
        store
            .save_discard_path(connection, scope, entries, segments.join("/"))
            .await
    }

    pub(super) async fn ensure_intake_recycle_disjoint(&self) -> AppResult<()> {
        let custom = self
            .read_setting_string_value_for_scope(SETTINGS_SCOPE_MEDIA, RECYCLE_BIN_PATH_KEY, None)
            .await?;
        if custom.is_some_and(|path| !path.trim().is_empty()) {
            return Err(refused(refusal::EXEC_DISCARD_RECYCLE_UNPROVED));
        }
        Ok(())
    }
}

fn refused(code: &'static str) -> AppError {
    refusal::execution_boundary(code)
}
