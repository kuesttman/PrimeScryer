use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::{
    FilterAction, FilterRule, FilterTarget, MAX_PATH_BYTES, MAX_TOKEN_BYTES, PAGE_BUDGET, SLOT,
    filter::Filter, preview_path, refusal, worker_failed,
};
use crate::drive_connections::{DriveConnections, refusal as drive_refusal};
use crate::{AppError, AppResult};

pub const INVENTORY_LIMIT: i64 = 250_000;
pub const INVENTORY_PAGE: u32 = 200;
pub const PROFILE_LIMIT: i64 = 100;
pub const MAX_FOLDER_RESTARTS: i64 = 2;
const ANCESTOR_TTL: chrono::Duration = chrono::Duration::minutes(5);
const ANCESTOR_LIMIT: usize = 256;

/// A folder whose kind, drive, and parent cardinality have been checked.
#[derive(Clone, Debug)]
pub struct IntakeAncestor {
    pub name: String,
    pub parent: Option<String>,
    pub can_list_children: bool,
}

/// Metadata belongs to one active worker revision. Entries never extend their
/// lifetime on a cache hit.
#[derive(Default)]
pub struct IntakeAncestorCache {
    entries: HashMap<String, (DateTime<Utc>, IntakeAncestor)>,
}

impl IntakeAncestorCache {
    pub fn get(&self, id: &str, now: DateTime<Utc>) -> Option<IntakeAncestor> {
        let (at, value) = self.entries.get(id)?;
        (now >= *at && now - *at < ANCESTOR_TTL).then(|| value.clone())
    }

    pub fn insert(&mut self, id: String, value: IntakeAncestor, at: DateTime<Utc>) {
        if self.entries.len() == ANCESTOR_LIMIT
            && !self.entries.contains_key(&id)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(id, (at, value));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

pub const PREVIEW_TTL: chrono::Duration = chrono::Duration::hours(24);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InventoryState {
    Scanning,
    Paused,
    Ready,
    Failed,
    Cancelled,
}

impl InventoryState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scanning => "SCANNING",
            Self::Paused => "PAUSED",
            Self::Ready => "READY",
            Self::Failed => "FAILED",
            Self::Cancelled => "CANCELLED",
        }
    }

    pub fn parse(value: &str) -> AppResult<Self> {
        match value {
            "SCANNING" => Ok(Self::Scanning),
            "PAUSED" => Ok(Self::Paused),
            "READY" => Ok(Self::Ready),
            "FAILED" => Ok(Self::Failed),
            "CANCELLED" => Ok(Self::Cancelled),
            _ => Err(AppError::Repository("invalid intake batch state".into())),
        }
    }

    pub fn can_change_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Scanning, Self::Paused | Self::Cancelled)
                | (Self::Paused, Self::Scanning | Self::Cancelled)
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InventoryDecision {
    Included,
    Excluded,
    Unusable,
}

impl InventoryDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Included => "INCLUDED",
            Self::Excluded => "EXCLUDED",
            Self::Unusable => "UNUSABLE",
        }
    }

    pub fn parse(value: &str) -> AppResult<Self> {
        match value {
            "INCLUDED" => Ok(Self::Included),
            "EXCLUDED" => Ok(Self::Excluded),
            "UNUSABLE" => Ok(Self::Unusable),
            _ => Err(AppError::Repository("invalid intake item decision".into())),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InventorySource {
    pub drive_id: String,
    pub root_id: String,
    pub folder_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_name: Option<String>,
    /// Drive-relative display text. Folder IDs alone determine what is scanned or moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_path: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InventorySnapshot {
    pub source: InventorySource,
    pub account_id: String,
    pub credential_revision: i64,
    pub rules: Vec<FilterRule>,
}

impl InventorySnapshot {
    /// Whether two requests describe the same scan, regardless of display metadata.
    pub fn same_scan(&self, other: &Self) -> bool {
        self.source.drive_id == other.source.drive_id
            && self.source.root_id == other.source.root_id
            && self.source.folder_id == other.source.folder_id
            && self.account_id == other.account_id
            && self.credential_revision == other.credential_revision
            && self.rules == other.rules
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct InventorySummary {
    pub rule_matches: Vec<u32>,
    pub default_matches: u32,
    pub pruned_directories: u32,
    pub admitted_bytes: i64,
    #[serde(default)]
    pub unusable: u32,
}

#[derive(Debug)]
pub struct InventoryBatch {
    pub id: String,
    pub state: InventoryState,
    pub revision: i64,
    pub observed: i64,
    pub summary: InventorySummary,
    pub reason: Option<String>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug)]
pub struct CurrentInventoryBatch {
    pub batch: InventoryBatch,
    pub source: InventorySource,
    pub rules: Vec<FilterRule>,
}

#[derive(Clone, Debug)]
pub struct InventoryWork {
    pub id: String,
    pub revision: i64,
    pub snapshot: InventorySnapshot,
}

#[derive(Clone, Debug)]
pub struct InventoryFolder {
    pub id: String,
    pub path: String,
    pub token: Option<String>,
    pub page_size: u32,
    pub restarts: i64,
}

#[derive(Clone, Debug)]
pub struct InventoryObservation {
    pub id: String,
    pub name: String,
    pub reason: Option<&'static str>,
    pub decision: InventoryDecision,
    pub rule_index: Option<usize>,
    pub path: Option<String>,
    pub target: FilterTarget,
    pub size_bytes: Option<i64>,
    pub md5: Option<String>,
    pub mime_type: Option<String>,
    pub version: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct InventoryPage {
    pub observed: usize,
    pub skipped_ids: Vec<String>,
    pub items: Vec<InventoryObservation>,
    pub next_token: Option<String>,
}

#[derive(Debug)]
pub struct InventoryItem {
    pub sequence: i64,
    pub drive_file_id: String,
    pub name: Option<String>,
    pub parent_path: Option<String>,
    pub reason: Option<String>,
    pub decision: InventoryDecision,
    pub rule_index: Option<i64>,
    pub path: Option<String>,
    pub target: Option<FilterTarget>,
    pub size_bytes: Option<i64>,
}

#[derive(Debug)]
pub struct InventoryProfile {
    pub id: String,
    pub name: String,
    pub source: InventorySource,
    pub rules: Vec<FilterRule>,
}

#[derive(Debug)]
pub struct InventoryList<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

#[async_trait]
pub trait InventoryRepository: Send + Sync {
    async fn start(
        &self,
        owner: &str,
        request: &str,
        snapshot: InventorySnapshot,
        now: DateTime<Utc>,
    ) -> AppResult<InventoryBatch>;
    async fn batch(&self, owner: &str, id: &str, now: DateTime<Utc>) -> AppResult<InventoryBatch>;
    async fn current(
        &self,
        owner: &str,
        now: DateTime<Utc>,
    ) -> AppResult<Option<CurrentInventoryBatch>>;
    async fn change(
        &self,
        owner: &str,
        id: &str,
        state: InventoryState,
        now: DateTime<Utc>,
    ) -> AppResult<InventoryBatch>;
    async fn work(&self, now: DateTime<Utc>) -> AppResult<Option<InventoryWork>>;
    async fn next_folder(
        &self,
        work: &InventoryWork,
        now: DateTime<Utc>,
    ) -> AppResult<Option<InventoryFolder>>;
    async fn accept(
        &self,
        work: &InventoryWork,
        folder: &InventoryFolder,
        page: InventoryPage,
        now: DateTime<Utc>,
    ) -> AppResult<()>;
    async fn recover_folder(
        &self,
        work: &InventoryWork,
        folder: &InventoryFolder,
        recovery: InventoryFolderRecovery,
        now: DateTime<Utc>,
    ) -> AppResult<()>;
    async fn finish(
        &self,
        work: &InventoryWork,
        state: InventoryState,
        reason: Option<&str>,
        now: DateTime<Utc>,
    ) -> AppResult<()>;
    async fn items(
        &self,
        owner: &str,
        id: &str,
        after: i64,
        first: u32,
        decision: Option<InventoryDecision>,
        now: DateTime<Utc>,
    ) -> AppResult<InventoryList<InventoryItem>>;
    async fn save_profile(
        &self,
        owner: &str,
        id: &str,
        revision: i64,
        name: &str,
        now: DateTime<Utc>,
    ) -> AppResult<InventoryProfile>;
    async fn profiles(
        &self,
        owner: &str,
        after: Option<(DateTime<Utc>, &str)>,
        first: u32,
    ) -> AppResult<InventoryList<InventoryProfile>>;
    async fn delete_profile(&self, owner: &str, id: &str) -> AppResult<()>;
    async fn prune_chunk(&self, now: DateTime<Utc>) -> AppResult<bool>;
}

#[derive(Clone, Copy)]
pub enum InventoryFolderRecovery {
    Restart,
    Unusable(&'static str),
}

pub struct Inventory {
    store: Arc<dyn InventoryRepository>,
    wake: Arc<Notify>,
    writes: TaskTracker,
}

impl Inventory {
    pub fn new(store: Arc<dyn InventoryRepository>) -> Self {
        Self {
            store,
            wake: Arc::new(Notify::new()),
            writes: TaskTracker::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        &self,
        drive: &DriveConnections,
        owner: &str,
        root: &str,
        folder: &str,
        folder_name: Option<String>,
        folder_path: Option<String>,
        rules: Vec<FilterRule>,
        request: &str,
    ) -> AppResult<InventoryBatch> {
        if request.is_empty() || request.len() > 128 || request.chars().any(char::is_control) {
            return Err(drive_refusal::refused(drive_refusal::REQUEST_INVALID));
        }
        if folder_name
            .as_ref()
            .is_some_and(|name| name.len() > 255 || name.chars().any(char::is_control))
        {
            return Err(drive_refusal::refused(drive_refusal::REQUEST_INVALID));
        }
        if folder_path.as_deref().is_some_and(|path| {
            path.len() > MAX_PATH_BYTES
                || path.chars().any(char::is_control)
                || (!path.is_empty() && path.split('/').any(|part| matches!(part, "" | "." | "..")))
        }) {
            return Err(drive_refusal::refused(drive_refusal::REQUEST_INVALID));
        }
        let permit = SLOT
            .clone()
            .try_acquire_owned()
            .map_err(|_| refusal::refused(refusal::FILTER_BUSY, None, None))?;
        let (rules, _) = compile(rules, permit).await?;
        let snapshot = drive
            .inventory_snapshot(
                root,
                folder,
                folder_name.filter(|name| !name.is_empty()),
                folder_path,
                rules,
            )
            .await?;
        let (store, wake) = (self.store.clone(), self.wake.clone());
        let (owner, request, now) = (owner.to_owned(), request.to_owned(), drive.intake_now());
        self.writes
            .spawn(async move {
                let batch = store.start(&owner, &request, snapshot, now).await?;
                wake.notify_one();
                Ok(batch)
            })
            .await
            .map_err(worker_failed)?
    }

    pub(crate) async fn finish_writes(&self) {
        self.writes.close();
        self.writes.wait().await;
    }

    pub async fn batch(&self, owner: &str, id: &str) -> AppResult<InventoryBatch> {
        check_id(id, refusal::BATCH_NOT_FOUND)?;
        self.store.batch(owner, id, Utc::now()).await
    }

    pub async fn current(&self, owner: &str) -> AppResult<Option<CurrentInventoryBatch>> {
        self.store.current(owner, Utc::now()).await
    }

    pub async fn change(
        &self,
        owner: &str,
        id: &str,
        state: InventoryState,
    ) -> AppResult<InventoryBatch> {
        check_id(id, refusal::BATCH_NOT_FOUND)?;
        let (store, wake) = (self.store.clone(), self.wake.clone());
        let (owner, id) = (owner.to_owned(), id.to_owned());
        self.writes
            .spawn(async move {
                let result = store.change(&owner, &id, state, Utc::now()).await?;
                wake.notify_one();
                Ok(result)
            })
            .await
            .map_err(worker_failed)?
    }

    pub async fn items(
        &self,
        owner: &str,
        id: &str,
        after: Option<&str>,
        first: u32,
        decision: Option<InventoryDecision>,
    ) -> AppResult<InventoryList<InventoryItem>> {
        check_first(first)?;
        check_id(id, refusal::BATCH_NOT_FOUND)?;
        let sequence = after.map(|cursor| {
            let (batch_id, value) = cursor.split_once(':')?;
            let (decision_key, value) = value.split_once(':')?;
            if batch_id != id || decision_key != decision.map_or("ALL", InventoryDecision::as_str) {
                return None;
            }
            value
                .parse::<i64>()
                .ok()
                .filter(|n| (1..=INVENTORY_LIMIT).contains(n))
        });
        let sequence = match sequence {
            None => 0,
            Some(Some(n)) => n,
            Some(None) => return Err(refusal::refused(refusal::CURSOR_INVALID, None, None)),
        };
        let mut page = self
            .store
            .items(owner, id, sequence, first, decision, Utc::now())
            .await?;
        page.next_cursor = page.next_cursor.map(|next| {
            format!(
                "{id}:{}:{next}",
                decision.map_or("ALL", InventoryDecision::as_str)
            )
        });
        Ok(page)
    }

    pub async fn save_profile(
        &self,
        owner: &str,
        id: &str,
        revision: i64,
        name: &str,
    ) -> AppResult<InventoryProfile> {
        check_id(id, refusal::BATCH_NOT_FOUND)?;
        let name = name.trim();
        if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
            return Err(refusal::refused(
                refusal::PROFILE_NAME,
                None,
                Some(("name", 128)),
            ));
        }
        self.store
            .save_profile(owner, id, revision, name, Utc::now())
            .await
    }

    pub async fn profiles(
        &self,
        owner: &str,
        after: Option<&str>,
        first: u32,
    ) -> AppResult<InventoryList<InventoryProfile>> {
        check_first(first)?;
        let after = after
            .map(|cursor| {
                let (at, id) = cursor.split_once('|')?;
                let at = DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc);
                uuid::Uuid::parse_str(id).ok()?;
                Some((at, id))
            })
            .map(|cursor| {
                cursor.ok_or_else(|| refusal::refused(refusal::CURSOR_INVALID, None, None))
            })
            .transpose()?;
        self.store.profiles(owner, after, first).await
    }

    pub async fn delete_profile(&self, owner: &str, id: &str) -> AppResult<()> {
        check_id(id, refusal::PROFILE_NOT_FOUND)?;
        self.store.delete_profile(owner, id).await
    }

    /// Bounded transactions and a bounded pass. Later housekeeping continues
    /// from the oldest expired batch if the backlog exceeds this pass.
    pub async fn prune(&self, stopped: impl Fn() -> bool) -> AppResult<()> {
        let now = Utc::now();
        for _ in 0..1_300 {
            if stopped() || !self.store.prune_chunk(now).await? {
                break;
            }
        }
        Ok(())
    }

    pub fn worker(&self) -> InventoryWorker<'_> {
        InventoryWorker {
            inventory: self,
            active: None,
        }
    }

    pub async fn run(&self, drive: &DriveConnections, shutdown: CancellationToken) {
        let mut worker = self.worker();
        loop {
            let wait = match tokio::select! {
                _ = shutdown.cancelled() => return,
                result = worker.step(drive) => result,
            } {
                Ok(true) => continue,
                Ok(false) => None,
                Err(error) => {
                    tracing::warn!(%error, "intake inventory worker could not advance");
                    Some(Duration::from_secs(30))
                }
            };
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = self.wake.notified() => {},
                _ = async {
                    if let Some(delay) = wait {
                        tokio::time::sleep(delay).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {},
            }
        }
    }
}

pub(super) fn check_first(first: u32) -> AppResult<()> {
    if !(1..=100).contains(&first) {
        return Err(refusal::refused(
            refusal::FILTER_LIMIT,
            None,
            Some(("first", 100)),
        ));
    }
    Ok(())
}

pub(super) fn check_id(id: &str, reason: &'static str) -> AppResult<()> {
    uuid::Uuid::parse_str(id)
        .map(|_| ())
        .map_err(|_| refusal::refused(reason, None, None))
}

async fn compile(
    rules: Vec<FilterRule>,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> AppResult<(Vec<FilterRule>, Arc<Filter>)> {
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let filter = Arc::new(Filter::compile(&rules)?);
        Ok((rules, filter))
    })
    .await
    .map_err(worker_failed)?
}

pub struct InventoryWorker<'a> {
    inventory: &'a Inventory,
    active: Option<(InventoryWork, Arc<Filter>, IntakeAncestorCache)>,
}

impl InventoryWorker<'_> {
    /// Processes one durable page. The process owns a single worker.
    pub async fn step(&mut self, drive: &DriveConnections) -> AppResult<bool> {
        let store = &self.inventory.store;
        if self.active.is_none() {
            let Some(work) = store.work(drive.intake_now()).await? else {
                return Ok(false);
            };
            let compiled =
                match tokio::time::timeout(PAGE_BUDGET, SLOT.clone().acquire_owned()).await {
                    Ok(Ok(permit)) => compile(work.snapshot.rules.clone(), permit).await,
                    Ok(Err(_)) => {
                        return Err(AppError::Repository(
                            "intake filter worker unavailable".into(),
                        ));
                    }
                    Err(_) => Err(refusal::refused(refusal::FILTER_BUSY, None, None)),
                };
            match compiled {
                Ok((_, filter)) => {
                    self.active = Some((work, filter, IntakeAncestorCache::default()));
                }
                Err(error) => {
                    let reason = error.validation_reason().unwrap_or(refusal::SCAN_FAILED);
                    store
                        .finish(
                            &work,
                            inventory_failure_state(reason),
                            Some(reason),
                            drive.intake_now(),
                        )
                        .await?;
                    return Ok(true);
                }
            }
        }
        let (work, filter, ancestors) = self.active.as_mut().expect("checked active inventory");
        let Some(folder) = store.next_folder(work, drive.intake_now()).await? else {
            store
                .finish(work, InventoryState::Ready, None, drive.intake_now())
                .await?;
            self.active = None;
            return Ok(true);
        };
        let result = match Self::read_page(drive, work, &folder, filter.clone(), ancestors).await {
            Ok(page) => store.accept(work, &folder, page, drive.intake_now()).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            // Repository failures retain the exact cursor for the worker's backoff.
            let Some(mut reason) = error.validation_reason() else {
                return Err(error);
            };
            let recovery = if reason == drive_refusal::PAGE_TOKEN_REJECTED
                && folder.token.is_some()
                && folder.restarts < MAX_FOLDER_RESTARTS
            {
                Some(InventoryFolderRecovery::Restart)
            } else if folder.id != work.snapshot.source.folder_id
                && folder.id != work.snapshot.source.root_id
                && matches!(
                    reason,
                    drive_refusal::FOLDER_NOT_LISTABLE
                        | drive_refusal::LISTING_INCOMPLETE
                        | refusal::FOLDER_OUTSIDE_ROOT
                        | drive_refusal::ITEM_NOT_FOUND
                        | drive_refusal::PAGE_TOKEN_REJECTED
                        | refusal::FILTER_LIMIT
                )
            {
                match drive.check_inventory_anchor(&work.snapshot).await {
                    Ok(()) => Some(InventoryFolderRecovery::Unusable(reason)),
                    Err(error) => {
                        let Some(anchor_reason) = error.validation_reason() else {
                            return Err(error);
                        };
                        reason = anchor_reason;
                        None
                    }
                }
            } else {
                None
            };
            if let Some(recovery) = recovery {
                store
                    .recover_folder(work, &folder, recovery, drive.intake_now())
                    .await?;
            } else {
                store
                    .finish(
                        work,
                        inventory_failure_state(reason),
                        Some(reason),
                        drive.intake_now(),
                    )
                    .await?;
                self.active = None;
            }
        }
        Ok(true)
    }

    async fn read_page(
        drive: &DriveConnections,
        work: &InventoryWork,
        folder: &InventoryFolder,
        filter: Arc<Filter>,
        ancestors: &mut IntakeAncestorCache,
    ) -> AppResult<InventoryPage> {
        let children = drive
            .inventory_page(&work.snapshot, folder, ancestors)
            .await?;
        if children.observed > folder.page_size as usize
            || children.items.len() + children.skipped_ids.len() != children.observed
            || children.next_page_token.as_ref().is_some_and(|token| {
                token.is_empty()
                    || token.len() > MAX_TOKEN_BYTES
                    || Some(token) == folder.token.as_ref()
            })
        {
            return Err(drive_refusal::refused(drive_refusal::LISTING_INCOMPLETE));
        }
        let parent = folder.path.clone();
        let permit = tokio::time::timeout(PAGE_BUDGET, SLOT.clone().acquire_owned())
            .await
            .map_err(|_| refusal::refused(refusal::FILTER_BUSY, None, None))?
            .map_err(|_| AppError::Repository("intake filter worker unavailable".into()))?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let items = children
                .items
                .into_iter()
                .map(|item| {
                    let mut result = InventoryObservation {
                        id: item.id,
                        name: item.name,
                        reason: None,
                        target: item.target,
                        decision: InventoryDecision::Unusable,
                        path: None,
                        rule_index: None,
                        size_bytes: None,
                        md5: None,
                        mime_type: item.mime_type,
                        version: item.version,
                    };
                    let directory = item.target == FilterTarget::Directory;
                    let name = match preview_path(&result.name, directory) {
                        Ok(name) if parent.len() + name.len() <= MAX_PATH_BYTES => name,
                        invalid => {
                            result.reason = Some(invalid.err().unwrap_or(refusal::FILTER_LIMIT));
                            return result;
                        }
                    };
                    let path = format!("{parent}{name}");
                    let matched = filter.evaluate(item.target, &path);
                    result.rule_index = matched.rule_index;
                    if matched.action == FilterAction::Exclude {
                        result.decision = InventoryDecision::Excluded;
                    } else if directory && !item.can_list_children {
                        result.reason = Some(drive_refusal::FOLDER_NOT_LISTABLE);
                    } else {
                        result.decision = InventoryDecision::Included;
                        result.path = Some(path);
                        result.size_bytes = item.size_bytes.filter(|_| !directory);
                        result.md5 = item
                            .md5
                            .filter(|md5| !directory && super::identification::valid_md5(md5))
                            .map(|md5| md5.to_ascii_lowercase());
                    }
                    result
                })
                .collect();
            Ok(InventoryPage {
                observed: children.observed,
                skipped_ids: children.skipped_ids,
                items,
                next_token: children.next_page_token,
            })
        })
        .await
        .map_err(worker_failed)?
    }
}

fn inventory_failure_state(reason: &str) -> InventoryState {
    if matches!(
        reason,
        drive_refusal::UNAVAILABLE
            | drive_refusal::RATE_LIMITED
            | drive_refusal::DAILY_LIMIT_EXCEEDED
            | refusal::FILTER_BUSY
    ) {
        InventoryState::Paused
    } else {
        InventoryState::Failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestor_cache_is_bounded_and_expires_from_observation() {
        let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let mut cache = IntakeAncestorCache::default();
        let ancestor = IntakeAncestor {
            name: "Folder".into(),
            parent: Some("root".into()),
            can_list_children: true,
        };
        cache.insert("early".into(), ancestor.clone(), now);
        assert!(
            cache
                .get("early", now + chrono::Duration::seconds(299))
                .is_some()
        );
        assert!(
            cache
                .get("early", now + chrono::Duration::minutes(5))
                .is_none()
        );
        for index in 0..257 {
            cache.insert(index.to_string(), ancestor.clone(), now);
        }
        assert_eq!(cache.len(), 256);
    }

    #[test]
    fn filter_slot_contention_and_temporary_drive_errors_pause() {
        for reason in [
            refusal::FILTER_BUSY,
            drive_refusal::DAILY_LIMIT_EXCEEDED,
            drive_refusal::UNAVAILABLE,
            drive_refusal::RATE_LIMITED,
        ] {
            assert_eq!(inventory_failure_state(reason), InventoryState::Paused);
        }
        assert_eq!(
            inventory_failure_state(drive_refusal::AUTH_FAILED),
            InventoryState::Failed
        );
    }
}
