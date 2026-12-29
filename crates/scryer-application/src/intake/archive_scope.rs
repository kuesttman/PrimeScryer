//! Verified links between the catalog's roots and a connected shared drive.

use std::collections::BTreeMap;

use async_trait::async_trait;
use scryer_domain::{AppPermission, User};
use scryer_google_drive::{DriveItem, DriveItemKind};
use serde::{Deserialize, Serialize};

use super::execution_review::{Reads, ReviewDrive, single_parent};
use super::inventory::check_first;
use super::{InventoryList, InventorySnapshot, refusal};
use crate::{AppError, AppResult, AppUseCase};

pub const BINDING_SAMPLE_LIMIT: usize = 4;
pub(super) const DEFAULT_DISCARD_PATH: &str = "Downloads/Descartados";
const MINIMUM_SAMPLE: usize = 2;
const SEARCH_PAGES: usize = 10;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ArchiveScope {
    pub fingerprint: String,
    pub complete: bool,
    pub protected_folders: BTreeMap<String, String>,
    pub discard: DiscardPath,
}

impl ArchiveScope {
    pub(super) fn protects(&self, folder: &str) -> bool {
        self.protected_folders.contains_key(folder)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveDrive {
    pub inventory: InventorySnapshot,
    pub scope_id: String,
    pub discard: DiscardPath,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DiscardPath {
    pub path: String,
    pub version: i64,
}

impl Default for DiscardPath {
    fn default() -> Self {
        Self {
            path: DEFAULT_DISCARD_PATH.into(),
            version: 1,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryDriveBinding {
    pub root_id: String,
    pub library_id: String,
    pub path: String,
    pub root_revision: String,
    pub folder_id: Option<String>,
    pub version: i64,
    pub verified: bool,
}

#[derive(Clone, Debug)]
pub struct SetLibraryDriveBinding {
    pub drive_id: String,
    pub root_id: String,
    pub folder_id: Option<String>,
    pub outside_drive: bool,
    pub expected_version: i64,
}

#[derive(Clone, Debug)]
pub struct CatalogSample {
    pub path: String,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct ProvenFolder {
    pub id: String,
    pub ancestry: String,
}

#[async_trait]
pub trait ArchiveRepository: Send + Sync {
    async fn archive_drive(&self, drive_id: &str) -> AppResult<ArchiveDrive>;
    async fn binding_page(
        &self,
        drive: &ArchiveDrive,
        after: &str,
        first: u32,
    ) -> AppResult<Vec<LibraryDriveBinding>>;
    async fn library_drive_binding(
        &self,
        drive: &ArchiveDrive,
        root: &str,
    ) -> AppResult<LibraryDriveBinding>;
    async fn binding_sample(&self, root: &LibraryDriveBinding) -> AppResult<Vec<CatalogSample>>;
    async fn save_library_drive_binding(
        &self,
        drive: ArchiveDrive,
        binding: LibraryDriveBinding,
        folder: Option<ProvenFolder>,
    ) -> AppResult<LibraryDriveBinding>;
    async fn archive_scope(&self, drive: &ArchiveDrive) -> AppResult<ArchiveScope>;
    async fn profile_entry_ids(&self, drive_id: &str) -> AppResult<Vec<String>>;
    async fn save_discard_path(
        &self,
        drive: ArchiveDrive,
        scope: ArchiveScope,
        entries: Vec<String>,
        path: String,
    ) -> AppResult<DiscardPath>;
}

impl AppUseCase {
    pub async fn intake_library_drive_bindings(
        &self,
        actor: &User,
        drive_id: &str,
        after: Option<&str>,
        first: u32,
    ) -> AppResult<InventoryList<LibraryDriveBinding>> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        check_first(first)?;
        if after.is_some_and(|id| !valid_id(id)) {
            return Err(refused(refusal::CURSOR_INVALID));
        }
        let store = &self.drive_connections()?.intake_execution_review()?.store;
        let drive = store.archive_drive(drive_id).await?;
        let mut items = store
            .binding_page(&drive, after.unwrap_or_default(), first + 1)
            .await?;
        let more = items.len() > first as usize;
        items.truncate(first as usize);
        let next_cursor = items.last().filter(|_| more).map(|row| row.root_id.clone());
        Ok(InventoryList { items, next_cursor })
    }

    pub async fn set_intake_library_drive_binding(
        &self,
        actor: &User,
        input: SetLibraryDriveBinding,
    ) -> AppResult<LibraryDriveBinding> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        if input.folder_id.is_some() == input.outside_drive
            || input.folder_id.as_deref().is_some_and(|id| !valid_id(id))
        {
            return Err(refused(refusal::EXEC_BINDING_TARGET));
        }
        if !valid_id(&input.root_id) {
            return Err(refused(refusal::EXEC_BINDING_ROOT_NOT_FOUND));
        }
        let drive = self.drive_connections()?;
        let store = &drive.intake_execution_review()?.store;
        let scope = store.archive_drive(&input.drive_id).await?;
        let binding = store.library_drive_binding(&scope, &input.root_id).await?;
        if input.expected_version != binding.version {
            return Err(refused(refusal::EXEC_VERSION_CHANGED));
        }
        let sample = store.binding_sample(&binding).await?;
        let reader = drive.review_reader(&scope.inventory).await?;
        let proved = prove_binding(
            &reader,
            &input.drive_id,
            input.folder_id.as_deref(),
            &sample,
        )
        .await?;
        let _dispatch = self.intake_dispatch_guard().await;
        store
            .save_library_drive_binding(scope, binding, proved)
            .await
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) async fn prove_binding(
    drive: &dyn ReviewDrive,
    drive_id: &str,
    folder: Option<&str>,
    sample: &[CatalogSample],
) -> AppResult<Option<ProvenFolder>> {
    if sample.len() < MINIMUM_SAMPLE {
        return Err(refusal::binding_proof(
            refusal::EXEC_BINDING_SAMPLE_INSUFFICIENT,
            sample.len(),
            0,
            MINIMUM_SAMPLE,
        ));
    }
    let mut reads = Reads::new(drive, drive_id);
    let chain = match folder {
        Some(id) => Some(reads.chain(id).await.map_err(|block| refused(block.0))?),
        None => {
            reads
                .chain(drive_id)
                .await
                .map_err(|block| refused(block.0))?;
            None
        }
    };
    let mut matched = 0;
    for file in sample {
        let components = file.path.split('/').collect::<Vec<_>>();
        if components.len() > super::MAX_DEPTH
            || components
                .iter()
                .any(|part| part.is_empty() || matches!(*part, "." | ".."))
        {
            return Err(refusal::binding_proof(
                refusal::EXEC_BINDING_SAMPLE_MISMATCH,
                sample.len(),
                matched,
                MINIMUM_SAMPLE,
            ));
        }
        let found = match chain.as_ref().and_then(|chain| chain.first()) {
            Some(anchor) => matches_under(&mut reads, anchor, &components, file.size).await?,
            None => matches_in_drive(drive, &mut reads, drive_id, &components, file.size).await?,
        };
        if found {
            matched += 1;
        }
    }
    let reason = if folder.is_some() && matched != sample.len() {
        Some(refusal::EXEC_BINDING_SAMPLE_MISMATCH)
    } else if folder.is_none() && matched > 0 {
        Some(refusal::EXEC_BINDING_PRESENT_ON_DRIVE)
    } else {
        None
    };
    match reason {
        Some(code) => Err(refusal::binding_proof(
            code,
            sample.len(),
            matched,
            MINIMUM_SAMPLE,
        )),
        None => Ok(chain.zip(folder).map(|(chain, id)| ProvenFolder {
            id: id.to_owned(),
            ancestry: folder_ancestry(&chain),
        })),
    }
}

fn folder_ancestry(chain: &[DriveItem]) -> String {
    let mut fingerprint = blake3::Hasher::new();
    for folder in chain {
        for part in [&folder.id, &folder.name] {
            fingerprint.update(&(part.len() as u64).to_le_bytes());
            fingerprint.update(part.as_bytes());
        }
    }
    fingerprint.finalize().to_hex().to_string()
}

pub(super) async fn verify_live_folders(
    drive: &dyn ReviewDrive,
    drive_id: &str,
    scope: &ArchiveScope,
) -> AppResult<()> {
    let mut reads = Reads::new(drive, drive_id);
    for (id, approved_ancestor) in &scope.protected_folders {
        let chain = reads.chain(id).await.map_err(|block| refused(block.0))?;
        if folder_ancestry(&chain) != *approved_ancestor {
            return Err(refused(refusal::EXEC_REVIEW_STALE));
        }
    }
    Ok(())
}

async fn matches_under(
    reads: &mut Reads<'_>,
    anchor: &scryer_google_drive::DriveItem,
    components: &[&str],
    size: u64,
) -> AppResult<bool> {
    let Some((basename, directories)) = components.split_last() else {
        return Ok(false);
    };
    let mut parent = anchor.clone();
    for &directory in directories {
        let Some(listed) = reads
            .child(&parent, directory)
            .await
            .map_err(|block| refused(block.0))?
        else {
            return Ok(false);
        };
        if listed.kind() != DriveItemKind::Folder {
            return Ok(false);
        }
        let current = reads
            .folder(&listed.id)
            .await
            .map_err(|block| refused(block.0))?;
        if current.name != directory || single_parent(&current) != Some(parent.id.as_str()) {
            return Ok(false);
        }
        parent = current;
    }
    let Some(listed) = reads
        .child(&parent, basename)
        .await
        .map_err(|block| refused(block.0))?
    else {
        return Ok(false);
    };
    if listed.kind() != DriveItemKind::File {
        return Ok(false);
    }
    let file = reads
        .file(&listed.id)
        .await
        .map_err(|block| refused(block.0))?;
    Ok(file.name == *basename
        && single_parent(&file) == Some(parent.id.as_str())
        && file.size == Some(size))
}

async fn matches_in_drive(
    drive: &dyn ReviewDrive,
    reads: &mut Reads<'_>,
    drive_id: &str,
    components: &[&str],
    size: u64,
) -> AppResult<bool> {
    let Some((basename, directories)) = components.split_last() else {
        return Ok(false);
    };
    let unreadable = || refused(refusal::EXEC_DRIVE_READ);
    let mut after = None;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..SEARCH_PAGES {
        let page = drive
            .named(drive_id, basename, after.as_deref())
            .await
            .map_err(|_| unreadable())?;
        if page.items.len() > super::INVENTORY_PAGE as usize {
            return Err(unreadable());
        }
        for listed in page.items {
            if listed.trashed
                || listed.name != *basename
                || listed.drive_id.as_deref() != Some(drive_id)
            {
                return Err(unreadable());
            }
            if listed.kind() != DriveItemKind::File {
                continue;
            }
            let file = reads.file(&listed.id).await.map_err(|_| unreadable())?;
            if file.name != *basename {
                return Err(unreadable());
            }
            if file.size != Some(size) {
                continue;
            }
            let parent = single_parent(&file).ok_or_else(unreadable)?;
            let chain = reads.chain(parent).await.map_err(|_| unreadable())?;
            if chain.len() > directories.len()
                && chain
                    .iter()
                    .zip(directories.iter().rev())
                    .all(|(item, name)| item.name == *name)
            {
                return Ok(true);
            }
        }
        let Some(token) = page.next_page_token else {
            return Ok(false);
        };
        if token.is_empty() || token.len() > super::MAX_TOKEN_BYTES || !seen.insert(token.clone()) {
            return Err(unreadable());
        }
        after = Some(token);
    }
    Err(unreadable())
}

fn refused(code: &'static str) -> AppError {
    refusal::execution_boundary(code)
}
