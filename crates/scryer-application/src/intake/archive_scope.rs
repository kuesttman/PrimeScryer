//! Verified links between the catalog's roots and a connected shared drive.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use async_trait::async_trait;
use scryer_disk::stored_paths::path_to_stored_string;
use scryer_domain::{AppPermission, User};
use scryer_google_drive::{DriveItem, DriveItemKind};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use super::execution_review::{Block, Proof, Reads, ReviewDrive, single_parent};
use super::inventory::check_first;
use super::{InventoryList, InventorySnapshot, refusal};
use crate::{AppError, AppResult, AppUseCase};

pub const BINDING_SAMPLE_LIMIT: usize = 20;
pub(super) const DEFAULT_DISCARD_PATH: &str = "Downloads/Descartados";
const MINIMUM_SAMPLE: usize = 2;
const SEARCH_PAGES: usize = 10;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ArchiveScope {
    pub fingerprint: String,
    pub complete: bool,
    #[serde(default)]
    pub sparse_reproof_required: bool,
    pub protected_folders: BTreeMap<String, String>,
    /// Includes unproved roots so a path inside one cannot inherit a broader binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_roots: Option<BTreeMap<String, CatalogRoot>>,
    pub discard: DiscardPath,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CatalogRoot {
    pub library_id: String,
    /// Only a current FOLDER binding can locate a surviving catalog file.
    pub folder_id: Option<String>,
    pub outside_drive: bool,
}

impl ArchiveScope {
    pub(super) fn protects(&self, folder: &str) -> bool {
        self.protected_folders.contains_key(folder)
    }

    pub(super) fn catalog_root<'a>(&self, path: &'a Path) -> Option<(&'a Path, &CatalogRoot)> {
        let roots = self.catalog_roots.as_ref()?;
        path.ancestors().find_map(|ancestor| {
            roots
                .get(&path_to_stored_string(ancestor))
                .map(|root| (ancestor, root))
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveDrive {
    pub principal: String,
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
    pub sparse_count: Option<i64>,
    /// Number of sample files found during the current proof, when files were checked.
    pub matched_sample_count: Option<i64>,
}

/// Counts of library roots for one connected drive, across all pages.
#[derive(Debug)]
pub struct LibraryDriveBindingSummary {
    /// Number of library roots to account for.
    pub total: i64,
    /// Number of roots with current binding evidence.
    pub ready: i64,
    /// Number of roots without current binding evidence.
    pub pending: i64,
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
pub struct CatalogPathMatch {
    pub folder_id: Option<String>,
    pub relative_path: String,
}

pub(super) fn protect_catalog_source(
    matches: &[CatalogPathMatch],
    scope: Option<&ArchiveScope>,
    source_id: &str,
    survivor: &DriveItem,
    chain: &[DriveItem],
) -> Result<(), Block> {
    if matches.is_empty() {
        return Ok(());
    }
    let by_folder: HashMap<_, _> = chain
        .iter()
        .enumerate()
        .map(|(index, folder)| (folder.id.as_str(), index))
        .collect();
    let mut spellings = HashMap::new();
    let proved_survivor = source_id != survivor.id
        && matches.iter().all(|entry| {
            let Some(folder) = entry
                .folder_id
                .as_deref()
                .filter(|id| scope.is_some_and(|scope| scope.protects(id)))
            else {
                return false;
            };
            by_folder.get(folder).is_some_and(|&index| {
                let relative = chain[..index]
                    .iter()
                    .rev()
                    .map(|parent| parent.name.nfc().collect::<String>())
                    .chain([survivor.name.nfc().collect()])
                    .collect::<Vec<_>>()
                    .join("/");
                if !entry.relative_path.nfc().eq(relative.chars()) {
                    return false;
                }
                // Two catalog spellings may be different files on the mount.
                // A single survivor cannot prove which file the catalog means.
                spellings
                    .insert(folder, entry.relative_path.as_str())
                    .is_none_or(|prior| prior == entry.relative_path.as_str())
            })
        });
    if proved_survivor {
        Ok(())
    } else {
        Err(Block(refusal::EXEC_SOURCE_CATALOG_MATCH))
    }
}

#[derive(Clone, Debug)]
pub struct ProvenFolder {
    pub id: String,
    pub ancestry: String,
    pub sparse_count: Option<i64>,
    /// Number of sampled files found under this folder, when checked.
    pub matched_sample_count: Option<i64>,
}

#[derive(Clone, Debug)]
pub enum LibraryDriveProof {
    Folder(ProvenFolder),
    OutsideDrive,
    EmptyOutsideDrive,
    SingleFileOutsideDrive(CatalogSample),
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
    /// Counts current bindings for the drive without reading root pages.
    async fn binding_summary(&self, drive: &ArchiveDrive) -> AppResult<LibraryDriveBindingSummary>;
    async fn library_drive_binding(
        &self,
        drive: &ArchiveDrive,
        root: &str,
    ) -> AppResult<LibraryDriveBinding>;
    async fn binding_sample(&self, root: &LibraryDriveBinding) -> AppResult<Vec<CatalogSample>>;
    async fn catalog_path_matches(
        &self,
        drive_id: &str,
        inputs: &[(i64, &Proof)],
    ) -> AppResult<HashMap<i64, Vec<CatalogPathMatch>>>;
    async fn save_library_drive_binding(
        &self,
        drive: ArchiveDrive,
        binding: LibraryDriveBinding,
        proof: LibraryDriveProof,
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
    /// Lists roots and optionally counts readiness for the entire drive.
    pub async fn intake_library_drive_bindings(
        &self,
        actor: &User,
        drive_id: &str,
        after: Option<&str>,
        first: u32,
        with_page: bool,
        with_summary: bool,
    ) -> AppResult<(
        InventoryList<LibraryDriveBinding>,
        Option<LibraryDriveBindingSummary>,
    )> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        check_first(first)?;
        if after.is_some_and(|id| !valid_id(id)) {
            return Err(refused(refusal::CURSOR_INVALID));
        }
        let store = &self.drive_connections()?.intake_execution_review()?.store;
        let drive = store.archive_drive(drive_id).await?;
        let mut items = if with_page {
            store
                .binding_page(&drive, after.unwrap_or_default(), first + 1)
                .await?
        } else {
            Vec::new()
        };
        let summary = if with_summary {
            Some(store.binding_summary(&drive).await?)
        } else {
            None
        };
        let more = items.len() > first as usize;
        items.truncate(first as usize);
        let next_cursor = items.last().filter(|_| more).map(|row| row.root_id.clone());
        Ok((InventoryList { items, next_cursor }, summary))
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
) -> AppResult<LibraryDriveProof> {
    let sparse = sample.len() < MINIMUM_SAMPLE;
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
    if sparse && let Some((chain, id)) = chain.as_ref().zip(folder) {
        return Ok(LibraryDriveProof::Folder(ProvenFolder {
            id: id.to_owned(),
            ancestry: folder_ancestry(chain),
            sparse_count: Some(sample.len() as i64),
            matched_sample_count: None,
        }));
    }
    let minimum = if folder.is_some() {
        MINIMUM_SAMPLE
    } else {
        sample.len().min(MINIMUM_SAMPLE)
    };
    let mut matched = 0;
    for file in sample {
        let components = file.path.split('/').collect::<Vec<_>>();
        if file.size == 0
            || components.len() > super::MAX_DEPTH
            || components
                .iter()
                .any(|part| part.is_empty() || matches!(*part, "." | ".."))
        {
            return Err(refusal::binding_proof(
                refusal::EXEC_BINDING_SAMPLE_MISMATCH,
                sample.len(),
                matched,
                minimum,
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
        Some(if matched == sample.len() {
            refusal::EXEC_BINDING_PRESENT_ON_DRIVE
        } else {
            refusal::EXEC_BINDING_SAMPLE_MIXED
        })
    } else {
        None
    };
    match reason {
        Some(code) => Err(refusal::binding_proof(code, sample.len(), matched, minimum)),
        None => Ok(match chain.zip(folder) {
            Some((chain, id)) => LibraryDriveProof::Folder(ProvenFolder {
                id: id.to_owned(),
                ancestry: folder_ancestry(&chain),
                sparse_count: None,
                matched_sample_count: Some(matched as i64),
            }),
            None => match sample {
                [] => LibraryDriveProof::EmptyOutsideDrive,
                [file] => LibraryDriveProof::SingleFileOutsideDrive(file.clone()),
                _ => LibraryDriveProof::OutsideDrive,
            },
        }),
    }
}

pub(super) fn folder_ancestry(chain: &[DriveItem]) -> String {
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
    Ok(file_under(reads, anchor, components)
        .await
        .map_err(|block| refused(block.0))?
        .is_some_and(|file| file.size == Some(size)))
}

pub(super) async fn file_under(
    reads: &mut Reads<'_>,
    anchor: &DriveItem,
    components: &[&str],
) -> Result<Option<DriveItem>, Block> {
    let Some((basename, directories)) = components.split_last() else {
        return Ok(None);
    };
    let mut parent = anchor.clone();
    for &directory in directories {
        let Some(listed) = reads.child(&parent, directory).await? else {
            return Ok(None);
        };
        if listed.kind() != DriveItemKind::Folder {
            return Ok(None);
        }
        let current = reads.folder(&listed.id).await?;
        if current.name != directory || single_parent(&current) != Some(parent.id.as_str()) {
            return Ok(None);
        }
        parent = current;
    }
    let Some(listed) = reads.child(&parent, basename).await? else {
        return Ok(None);
    };
    if listed.kind() != DriveItemKind::File {
        return Ok(None);
    }
    let file = reads.file(&listed.id).await?;
    Ok(
        (file.name == *basename && single_parent(&file) == Some(parent.id.as_str()))
            .then_some(file),
    )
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
    let nfc: String = basename.nfc().collect();
    let nfd: String = basename.nfd().collect();
    let mut names = vec![*basename];
    for variant in [&nfc, &nfd] {
        if !names.contains(&variant.as_str()) {
            names.push(variant);
        }
    }
    let directories: Vec<String> = directories
        .iter()
        .map(|name| name.nfc().collect())
        .collect();
    let unreadable = || refused(refusal::EXEC_DRIVE_READ);
    let mut remaining = SEARCH_PAGES;
    for name in names {
        let mut after = None;
        let mut seen = std::collections::HashSet::new();
        loop {
            remaining = remaining.checked_sub(1).ok_or_else(unreadable)?;
            let page = drive
                .named(drive_id, name, after.as_deref())
                .await
                .map_err(|_| unreadable())?;
            if page.items.len() > super::INVENTORY_PAGE as usize {
                return Err(unreadable());
            }
            for listed in page.items {
                if listed.trashed
                    || listed.name != name
                    || listed.drive_id.as_deref() != Some(drive_id)
                {
                    return Err(unreadable());
                }
                if listed.kind() != DriveItemKind::File {
                    continue;
                }
                let file = reads.file(&listed.id).await.map_err(|_| unreadable())?;
                if file.name != name {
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
                        .all(|(item, directory)| item.name.nfc().eq(directory.chars()))
                {
                    return Ok(true);
                }
            }
            let Some(token) = page.next_page_token else {
                break;
            };
            if token.is_empty()
                || token.len() > super::MAX_TOKEN_BYTES
                || !seen.insert(token.clone())
            {
                return Err(unreadable());
            }
            after = Some(token);
        }
    }
    Ok(false)
}

fn refused(code: &'static str) -> AppError {
    refusal::execution_boundary(code)
}
