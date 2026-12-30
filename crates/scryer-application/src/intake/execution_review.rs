//! Materializes operator review pages. The Drive boundary only exposes reads.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::{StreamExt, stream};
use scryer_disk::stored_paths::stored_path_to_path_buf;
use scryer_domain::User;
use scryer_google_drive::{
    DriveItem, DriveItemKind, FolderPage, MAX_CONCURRENT_READS_PER_ACCOUNT, ProofReads,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use unicode_normalization::UnicodeNormalization;

use super::archive_scope::{
    CatalogPathMatch, DEFAULT_DISCARD_PATH, file_under, folder_ancestry, protect_catalog_source,
};
use super::discard_path::{extend_folder_path, parse_discard_path, resolve_discard_path};
use super::identification::{
    ByteComparison, ExistingPair, PlanDecision, PlanDestination, PlanDetails, PlanGroup, PlanRoute,
    check_group_id, check_library_access, compare_bytes, page, page_after, valid_md5,
};
use super::{INVENTORY_PAGE, InventoryList, InventorySnapshot, MAX_DEPTH, refusal};
use crate::drive_connections::{DriveConnections, ports::DriveResult, refusal as drive_refusal};
use crate::{AppError, AppResult, AppUseCase};

pub const DOWNLOADS: &str = "Downloads";
pub const DISCARDS: &str = "Descartados";
const MAX_ITEM_ATTEMPTS: i64 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Action {
    Keep,
    ArchiveIdentical,
    Publish,
}

impl Action {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "KEEP",
            Self::ArchiveIdentical => "ARCHIVE_IDENTICAL",
            Self::Publish => "PUBLISH",
        }
    }

    pub fn parse(value: &str) -> AppResult<Self> {
        match value {
            "KEEP" => Ok(Self::Keep),
            "ARCHIVE_IDENTICAL" => Ok(Self::ArchiveIdentical),
            "PUBLISH" => Ok(Self::Publish),
            _ => Err(AppError::Repository(
                "invalid intake execution action".into(),
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Building,
    Ready,
    Sealed,
    Stale,
    Failed,
}

/// Totals for archiveable files in the selected eligible groups.
#[derive(Debug)]
pub struct SelectionTotals {
    /// Number of selected files that can be archived.
    pub file_count: i64,
    /// Distinct new folders planned for the selected files, when requested.
    pub folder_count: Option<i64>,
    /// Total bytes when all selected files have a recorded size.
    pub total_bytes: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct Request {
    pub owner: String,
    pub batch: String,
    pub request_id: String,
    pub inventory_revision: i64,
    pub plan_version: i64,
}

#[derive(Clone, Debug)]
pub struct Review {
    pub id: String,
    pub batch: String,
    pub inventory_revision: i64,
    pub plan_version: i64,
    pub state: State,
    pub selection_version: i64,
    pub reason: Option<String>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewContext {
    pub format: u32,
    pub inventory: InventorySnapshot,
    pub routes: Vec<PlanRoute>,
    #[serde(default)]
    pub archive_scope: Option<super::archive_scope::ArchiveScope>,
}

#[derive(Clone, Debug)]
pub struct Work {
    pub review: Review,
    pub cursor: i64,
    pub context: Option<ReviewContext>,
    /// Transient read failures for the first candidate after `cursor`.
    pub attempts: i64,
    pub available_at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub id: String,
    pub sequence: i64,
    pub label: String,
    pub source_version: i64,
    pub selected: bool,
    pub eligible: bool,
}

pub struct Candidate {
    pub group: PlanGroup,
    pub sequence: i64,
    pub decision: PlanDecision,
    pub reason: String,
    pub details: PlanDetails,
    pub before: Proof,
    pub retained: Option<Proof>,
    pub title_folder_path: Option<String>,
    pub current_catalog_pairs: Vec<ExistingPair>,
}

impl Candidate {
    pub fn needs_catalog_survivor(&self) -> bool {
        self.decision == PlanDecision::Keep
            && self.reason == refusal::EVIDENCE_MISSING
            && self
                .details
                .pair
                .as_ref()
                .is_some_and(|pair| pair.media_file_id.is_some() && pair.drive_file_id.is_none())
    }

    /// Bound Drive folders whose inventory paths can identify a catalog pair.
    pub fn catalog_folder_ids<'a>(
        &'a self,
        context: &'a ReviewContext,
    ) -> impl Iterator<Item = &'a str> {
        self.current_catalog_pairs
            .iter()
            .filter_map(move |pair| Some(catalog_target(context, self, pair).ok()?.folder_id))
    }

    /// Attach the source ID to a current pair when the bound folder and the
    /// file's inventory path already establish that they are the same file.
    pub fn mark_catalog_source(
        &mut self,
        context: &ReviewContext,
        folder_paths: &HashMap<String, String>,
    ) {
        let source_folder = context.inventory.source.folder_id.as_str();
        let own_pair = self.current_catalog_pairs.iter().position(|pair| {
            let Ok(target) = catalog_target(context, self, pair) else {
                return false;
            };
            let folder_path = if target.folder_id == source_folder {
                ""
            } else if let Some(path) = folder_paths.get(target.folder_id) {
                path.as_str()
            } else {
                return false;
            };
            self.before
                .path
                .strip_prefix(folder_path)
                .is_some_and(|relative| {
                    target
                        .components
                        .iter()
                        .map(|part| part.nfc().collect::<String>())
                        .eq(relative.split('/'))
                })
        });
        if let Some(index) = own_pair {
            self.current_catalog_pairs[index].drive_file_id = Some(self.before.id.clone());
        }
    }

    fn has_catalog_source(&self) -> bool {
        self.current_catalog_pairs
            .iter()
            .any(|pair| pair.drive_file_id.as_deref() == Some(self.before.id.as_str()))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Proof {
    pub id: String,
    pub name: String,
    pub path: String,
    pub parent_id: Option<String>,
    pub mime_type: Option<String>,
    pub version: Option<String>,
    pub md5: Option<String>,
    pub size: Option<i64>,
}

impl Proof {
    pub(super) fn from_item(item: &DriveItem, path: String) -> Self {
        Self {
            id: item.id.clone(),
            name: item.name.clone(),
            path,
            parent_id: single_parent(item).map(str::to_owned),
            mime_type: Some(item.mime_type.clone()),
            version: item.version.map(|v| v.to_string()),
            md5: item.md5.as_ref().map(|md5| md5.to_ascii_lowercase()),
            size: item.size.and_then(|size| i64::try_from(size).ok()),
        }
    }

    fn fingerprint(&self) -> Option<(&str, i64)> {
        Some((
            self.md5.as_deref().filter(|md5| valid_md5(md5))?,
            self.size.filter(|size| *size > 0)?,
        ))
    }

    fn is_complete(&self) -> bool {
        self.parent_id.is_some()
            && self.mime_type.as_ref().is_some_and(|mime| !mime.is_empty())
            && self.revision().is_some_and(|v| v > 0 && v < u64::MAX)
            && self.fingerprint().is_some()
    }

    pub(super) fn matches(&self, item: &DriveItem) -> bool {
        self.revision() == item.version && self.matches_since(item)
    }

    /// Accepts a later version of the same file in the same place. Drive
    /// advances a moved file again on its own, after the move was proved, so
    /// this is only for files this journal already moved. A file about to be
    /// moved for the first time must match exactly.
    pub(super) fn matches_since(&self, item: &DriveItem) -> bool {
        let actual = Self::from_item(item, String::new());
        self.id == actual.id
            && self.name == actual.name
            && self.parent_id == actual.parent_id
            && self.mime_type == actual.mime_type
            && self.is_complete()
            && self.revision() <= item.version
            && self.fingerprint() == actual.fingerprint()
    }

    fn revision(&self) -> Option<u64> {
        self.version.as_deref()?.parse().ok()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Segment {
    pub name: String,
    /// Absent when this segment would be created.
    pub id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Snapshot {
    pub format: u32,
    pub before: Proof,
    pub destination_path: Option<String>,
    pub proposed: Option<PlanDestination>,
    pub destination_anchor_id: Option<String>,
    pub folders: Vec<Segment>,
    pub survivor: Option<Proof>,
    pub proposed_survivor: Option<ExistingPair>,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub sequence: i64,
    pub action: Action,
    pub snapshot: Snapshot,
    pub reason: Option<String>,
}

#[derive(Clone)]
pub enum Selection {
    Groups(Vec<String>),
    AllEligible,
}

pub type ReviewPage = Vec<(PlanGroup, Item, Option<String>)>;

#[derive(Clone)]
pub enum Checkpoint {
    Progress {
        items: ReviewPage,
        retry: Option<ReviewRetry>,
    },
    Stale,
    Failed(&'static str),
}

#[derive(Clone, Copy)]
pub struct ReviewRetry {
    pub reason: &'static str,
    pub item_attempt: bool,
}

impl Checkpoint {
    fn defer(reason: &'static str) -> Self {
        Self::Progress {
            items: Vec::new(),
            retry: Some(ReviewRetry {
                reason,
                item_attempt: false,
            }),
        }
    }
}

#[async_trait]
pub trait ReviewRepository: super::archive_scope::ArchiveRepository {
    async fn start(&self, request: Request, now: DateTime<Utc>) -> AppResult<Review>;
    async fn get(&self, owner: &str, id: &str, now: DateTime<Utc>) -> AppResult<Work>;
    async fn next(&self, now: DateTime<Utc>) -> AppResult<Option<Work>>;
    async fn binding_current(&self, context: &ReviewContext) -> AppResult<bool>;
    /// Advances one due approval checkpoint on the same worker as review preparation.
    async fn resume_approval(&self, now: DateTime<Utc>) -> AppResult<bool>;
    /// The next time either a review or an approval can advance.
    async fn next_due(&self, now: DateTime<Utc>) -> AppResult<Option<DateTime<Utc>>>;
    async fn candidates(&self, work: &Work) -> AppResult<Vec<Candidate>>;
    async fn save(&self, work: Work, checkpoint: Checkpoint, now: DateTime<Utc>) -> AppResult<()>;
    async fn groups(&self, id: &str, after: i64, first: u32) -> AppResult<Vec<Group>>;
    async fn items(&self, id: &str, group: &str, after: i64, first: u32) -> AppResult<Vec<Item>>;
    async fn prune_chunk(&self, now: DateTime<Utc>) -> AppResult<bool>;
    /// Reads totals only if the requested selection version still exists.
    async fn selection_totals(
        &self,
        id: &str,
        version: i64,
        with_bytes: bool,
        with_folders: bool,
    ) -> AppResult<Option<SelectionTotals>>;
    async fn counts(&self, id: &str) -> AppResult<Vec<(Action, i64)>>;
    async fn select(
        &self,
        owner: &str,
        id: &str,
        version: i64,
        selection: Selection,
        selected: bool,
        now: DateTime<Utc>,
    ) -> AppResult<Review>;
}

#[async_trait]
pub(crate) trait ReviewDrive: Send + Sync {
    async fn item(&self, id: &str) -> DriveResult<DriveItem>;
    async fn children(&self, parent: &DriveItem, after: Option<&str>) -> DriveResult<FolderPage>;
    async fn named(
        &self,
        _drive: &str,
        _name: &str,
        _after: Option<&str>,
    ) -> DriveResult<FolderPage> {
        Err(drive_refusal::UNAVAILABLE)
    }
}

pub struct ExecutionReview {
    pub(super) store: std::sync::Arc<dyn ReviewRepository>,
    wake: Notify,
}

impl ExecutionReview {
    pub fn new(store: std::sync::Arc<dyn ReviewRepository>) -> Self {
        Self {
            store,
            wake: Notify::new(),
        }
    }

    pub async fn start(
        &self,
        app: &AppUseCase,
        actor: &User,
        request: Request,
    ) -> AppResult<Review> {
        let drive = app.drive_connections()?;
        super::inventory::check_id(&request.batch, refusal::BATCH_NOT_FOUND)?;
        if request.request_id.is_empty()
            || request.request_id.len() > 128
            || request.request_id.chars().any(char::is_control)
        {
            return Err(drive_refusal::refused(drive_refusal::REQUEST_INVALID));
        }
        drive
            .intake_identification()?
            .status(app, actor, &request.batch)
            .await?
            .ok_or_else(|| refused(refusal::PLAN_STATE))?;
        let review = self
            .store
            .start(
                Request {
                    owner: actor.id.clone(),
                    ..request
                },
                drive.intake_now(),
            )
            .await?;
        self.wake();
        Ok(review)
    }

    pub(super) fn wake(&self) {
        self.wake.notify_one();
    }

    pub(super) async fn binding_current(&self, context: &ReviewContext) -> AppResult<bool> {
        self.store.binding_current(context).await
    }

    pub async fn get(&self, app: &AppUseCase, actor: &User, id: &str) -> AppResult<Review> {
        super::inventory::check_id(id, refusal::EXEC_REVIEW_NOT_FOUND)?;
        let work = self
            .store
            .get(&actor.id, id, app.drive_connections()?.intake_now())
            .await?;
        if let Some(context) = &work.context {
            check_library_access(app, actor, &context.routes).await?;
        }
        // An unreadable context exposes only the owner's failure status.
        debug_assert!(work.context.is_some() || work.review.state == State::Failed);
        Ok(work.review)
    }

    async fn ready(&self, app: &AppUseCase, actor: &User, id: &str) -> AppResult<()> {
        match self.get(app, actor, id).await?.state {
            State::Ready | State::Sealed => Ok(()),
            State::Stale => Err(refused(refusal::EXEC_REVIEW_STALE)),
            _ => Err(refused(refusal::EXEC_REVIEW_STATE)),
        }
    }

    pub async fn groups(
        &self,
        app: &AppUseCase,
        actor: &User,
        id: &str,
        after: Option<&str>,
        first: u32,
    ) -> AppResult<InventoryList<Group>> {
        self.ready(app, actor, id).await?;
        let scope = format!("{id}:groups:");
        let rows = self
            .store
            .groups(id, page_after(&scope, after, first)?, first + 1)
            .await?;
        Ok(page(rows, first, &scope, |group| group.sequence))
    }

    pub async fn items(
        &self,
        app: &AppUseCase,
        actor: &User,
        id: &str,
        group: &str,
        after: Option<&str>,
        first: u32,
    ) -> AppResult<InventoryList<Item>> {
        self.ready(app, actor, id).await?;
        check_group_id(group)?;
        let scope = format!("{id}:items:{group}:");
        let rows = self
            .store
            .items(id, group, page_after(&scope, after, first)?, first + 1)
            .await?;
        Ok(page(rows, first, &scope, |item| item.sequence))
    }

    /// Reads totals for an already authorized review and selection version.
    pub async fn selection_totals(
        &self,
        review: &Review,
        with_bytes: bool,
        with_folders: bool,
    ) -> AppResult<Option<SelectionTotals>> {
        if !matches!(review.state, State::Ready | State::Sealed) {
            return Ok(None);
        }
        self.store
            .selection_totals(
                &review.id,
                review.selection_version,
                with_bytes,
                with_folders,
            )
            .await
    }

    pub async fn counts(
        &self,
        app: &AppUseCase,
        actor: &User,
        id: &str,
    ) -> AppResult<Vec<(Action, i64)>> {
        self.ready(app, actor, id).await?;
        self.store.counts(id).await
    }

    pub async fn select(
        &self,
        app: &AppUseCase,
        actor: &User,
        id: &str,
        version: i64,
        selection: Selection,
        selected: bool,
    ) -> AppResult<Review> {
        self.ready(app, actor, id).await?;
        if let Selection::Groups(ids) = &selection {
            if ids.is_empty() || ids.len() > 100 {
                return Err(refusal::refused(
                    refusal::FILTER_LIMIT,
                    None,
                    Some(("groupIds", 100)),
                ));
            }
            for id in ids {
                check_group_id(id)?;
            }
        }
        self.store
            .select(
                &actor.id,
                id,
                version,
                selection,
                selected,
                app.drive_connections()?.intake_now(),
            )
            .await
    }

    pub async fn step(&self, drive: &DriveConnections) -> AppResult<bool> {
        let copied = self.store.resume_approval(drive.intake_now()).await?;
        let Some(work) = self.store.next(drive.intake_now()).await? else {
            return Ok(copied);
        };
        let checkpoint = match self.prepare(drive, &work).await {
            Ok(checkpoint) => checkpoint,
            Err(error) => {
                tracing::warn!(review_id = %work.review.id, "intake execution review page preparation failed");
                match error.validation_reason() {
                    Some(code) if binding_changed(code) => Checkpoint::Stale,
                    Some(code) if retryable(code) => Checkpoint::defer(code),
                    Some(drive_refusal::AUTH_FAILED) => {
                        Checkpoint::Failed(drive_refusal::AUTH_FAILED)
                    }
                    Some(_) => Checkpoint::Failed(refusal::EXEC_REVIEW_FAILED),
                    // Storage errors can be transient. Decode errors in a
                    // stored candidate carry a permanent, review-specific code.
                    None => Checkpoint::defer(refusal::EXEC_REVIEW_RETRY),
                }
            }
        };
        let now = drive.intake_now();
        if let Err(error) = self.store.save(work.clone(), checkpoint, now).await {
            tracing::warn!(review_id = %work.review.id, "intake execution review checkpoint deferred");
            self.store
                .save(work, Checkpoint::defer(refusal::EXEC_REVIEW_RETRY), now)
                .await
                .map_err(|_| error)?;
        }
        Ok(true)
    }

    async fn prepare(&self, drive: &DriveConnections, work: &Work) -> AppResult<Checkpoint> {
        if work.review.state == State::Stale {
            return Ok(Checkpoint::Stale);
        }
        let Some(context) = &work.context else {
            return Ok(Checkpoint::Failed(refusal::EXEC_REVIEW_FAILED));
        };
        if !self.store.binding_current(context).await? {
            return Ok(Checkpoint::Stale);
        }
        let candidates = self.store.candidates(work).await?;
        let inputs: Vec<_> = candidates
            .iter()
            .filter(|candidate| needs_drive(context, candidate))
            .map(|candidate| (candidate.sequence, &candidate.before))
            .collect();
        let catalog = self
            .store
            .catalog_path_matches(&context.inventory.source.drive_id, &inputs)
            .await?;
        let reader = if !inputs.is_empty() {
            Some(drive.review_reader(&context.inventory).await?)
        } else {
            None
        };
        let mut reads = reader
            .as_ref()
            .map(|reader| Reads::new(reader, &context.inventory.source.drive_id));
        let mut items = Vec::with_capacity(candidates.len());
        let page_started = tokio::time::Instant::now();
        for candidate in candidates {
            if !items.is_empty() && page_started.elapsed() >= super::PAGE_BUDGET / 2 {
                break;
            }
            // Once the first item is resolved, later items start with a fresh budget.
            let attempts = if items.is_empty() { work.attempts } else { 0 };
            let retry_unavailable = attempts < MAX_ITEM_ATTEMPTS - 1;
            let catalog_matches = catalog
                .get(&candidate.sequence)
                .map(Vec::as_slice)
                .unwrap_or_default();
            match materialize(
                context,
                reads.as_mut(),
                candidate,
                catalog_matches,
                retry_unavailable,
            )
            .await
            {
                Ok(item) => items.push(item),
                Err(Block(code)) if binding_changed(code) => return Ok(Checkpoint::Stale),
                Err(Block(drive_refusal::AUTH_FAILED)) => {
                    return Ok(Checkpoint::Failed(drive_refusal::AUTH_FAILED));
                }
                Err(Block(reason)) => {
                    // An outage is not the file's fault: spend one of its
                    // attempts only while the drive root still answers.
                    let item_attempt = match &reader {
                        Some(reader) if reason == drive_refusal::UNAVAILABLE => {
                            reader.item(&context.inventory.source.root_id).await.is_ok()
                        }
                        _ => false,
                    };
                    return Ok(Checkpoint::Progress {
                        items,
                        retry: Some(ReviewRetry {
                            reason,
                            item_attempt,
                        }),
                    });
                }
            }
        }
        Ok(Checkpoint::Progress { items, retry: None })
    }

    pub async fn prune(&self, stopped: impl Fn() -> bool) -> AppResult<()> {
        let now = Utc::now();
        // A review can have one group per item. This covers a full review
        // (250,000 items plus 250,000 groups) in 200-row transactions.
        for _ in 0..2_600 {
            if stopped() || !self.store.prune_chunk(now).await? {
                break;
            }
        }
        Ok(())
    }

    async fn wait_for_work(&self, drive: &DriveConnections) -> AppResult<()> {
        let now = drive.intake_now();
        if let Some(due) = self.store.next_due(now).await? {
            let delay = (due - now).to_std().unwrap_or_default();
            tokio::select! {
                _ = self.wake.notified() => {},
                _ = tokio::time::sleep(delay) => {},
            }
        } else {
            self.wake.notified().await;
        }
        Ok(())
    }

    pub async fn run(&self, drive: &DriveConnections, shutdown: CancellationToken) {
        loop {
            match tokio::select! {
                _ = shutdown.cancelled() => return,
                result = async {
                    if !self.step(drive).await? {
                        self.wait_for_work(drive).await?;
                    }
                    Ok::<(), AppError>(())
                } => result,
            } {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(%error, "intake execution review checkpoint failed");
                    tokio::select! {
                        _ = shutdown.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_secs(5)) => {},
                    }
                }
            }
        }
    }
}

fn refused(code: &'static str) -> AppError {
    refusal::refused(code, None, None)
}

fn binding_changed(code: &str) -> bool {
    matches!(
        code,
        drive_refusal::CREDENTIAL_CHANGED
            | drive_refusal::NO_PRIMARY_ACCOUNT
            | drive_refusal::OAUTH_REVOKED
            | refusal::ANCHOR_UNUSABLE
    )
}

pub(super) fn retryable(code: &str) -> bool {
    matches!(
        code,
        drive_refusal::UNAVAILABLE
            | drive_refusal::RATE_LIMITED
            | drive_refusal::DAILY_LIMIT_EXCEEDED
    )
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Block(pub(super) &'static str);

impl Block {
    fn interrupts_page(code: &str) -> bool {
        retryable(code) || binding_changed(code) || code == drive_refusal::AUTH_FAILED
    }

    fn drive(code: &'static str) -> Self {
        if Self::interrupts_page(code) || code == drive_refusal::ITEM_NOT_FOUND {
            Self(code)
        } else {
            Self(refusal::EXEC_DRIVE_READ)
        }
    }

    pub(super) fn for_execution(self, missing: &'static str) -> &'static str {
        if matches!(
            self.0,
            refusal::EVIDENCE_MISSING | drive_refusal::ITEM_NOT_FOUND
        ) {
            missing
        } else {
            self.0
        }
    }

    fn for_survivor(self) -> Self {
        if Self::interrupts_page(self.0) {
            self
        } else {
            Self(refusal::EXEC_SURVIVOR_UNSAFE)
        }
    }
}

// Page-local LRU. Protected entries are outside the eviction budget.
struct Cache<T> {
    entries: HashMap<String, (u64, T)>,
    pinned: HashSet<String>,
    clock: u64,
    limit: usize,
}

impl<T> Cache<T> {
    fn new(limit: usize, root: &str) -> Self {
        Self {
            entries: HashMap::new(),
            pinned: HashSet::from([root.to_owned()]),
            clock: 0,
            limit,
        }
    }

    fn get(&mut self, id: &str) -> Option<&T> {
        let (used, value) = self.entries.get_mut(id)?;
        self.clock += 1;
        *used = self.clock;
        Some(value)
    }

    fn insert(&mut self, id: String, value: T) {
        if !self.pinned.contains(&id)
            && !self.entries.contains_key(&id)
            && self
                .entries
                .keys()
                .filter(|key| !self.pinned.contains(*key))
                .count()
                >= self.limit
        {
            let oldest = self
                .entries
                .iter()
                .filter(|(key, _)| !self.pinned.contains(*key))
                .min_by_key(|(_, (used, _))| *used)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                self.entries.remove(&oldest);
            }
        }
        self.clock += 1;
        self.entries.insert(id, (self.clock, value));
    }
}

type Listing = HashMap<String, Vec<DriveItem>>;

pub(super) struct Reads<'a> {
    drive: &'a dyn ReviewDrive,
    drive_id: &'a str,
    folders: Cache<DriveItem>,
    files: Cache<DriveItem>,
    listings: Cache<Listing>,
    // A definitive listing failure applies to the whole page, even if the
    // corresponding successful listing would have fallen out of the LRU.
    listing_failures: HashMap<String, Block>,
}

pub(super) fn single_parent(item: &DriveItem) -> Option<&str> {
    match item.parents.as_slice() {
        [parent] => Some(parent),
        _ => None,
    }
}

impl<'a> Reads<'a> {
    pub(super) fn new(drive: &'a dyn ReviewDrive, drive_id: &'a str) -> Self {
        Self {
            drive,
            drive_id,
            folders: Cache::new(256, drive_id),
            files: Cache::new(256, drive_id),
            listings: Cache::new(8, drive_id),
            listing_failures: HashMap::new(),
        }
    }

    async fn get(&self, id: &str, kind: DriveItemKind) -> Result<DriveItem, Block> {
        let item = self.drive.item(id).await.map_err(Block::drive)?;
        let drive = self.drive_id;
        if item.id != id
            || item.trashed
            || item.kind() != kind
            || (item.drive_id.as_deref() != Some(drive)
                && !(id == drive && item.drive_id.is_none()))
        {
            return Err(Block(refusal::EVIDENCE_MISSING));
        }
        Ok(item)
    }

    pub(super) async fn folder(&mut self, id: &str) -> Result<DriveItem, Block> {
        if let Some(folder) = self.folders.get(id) {
            return Ok(folder.clone());
        }
        let folder = self.get(id, DriveItemKind::Folder).await?;
        self.folders.insert(id.into(), folder.clone());
        Ok(folder)
    }

    pub(super) async fn file(&mut self, id: &str) -> Result<DriveItem, Block> {
        if let Some(file) = self.files.get(id) {
            return Ok(file.clone());
        }
        let file = self.get(id, DriveItemKind::File).await?;
        self.files.insert(id.into(), file.clone());
        Ok(file)
    }

    fn pin(&mut self, id: &str) {
        self.folders.pinned.insert(id.to_owned());
        self.listings.pinned.insert(id.to_owned());
    }

    pub(super) async fn chain(&mut self, id: &str) -> Result<Vec<DriveItem>, Block> {
        let mut folders = Vec::new();
        let mut seen = HashSet::new();
        let mut next = id.to_owned();
        for _ in 0..=MAX_DEPTH {
            if !seen.insert(next.clone()) {
                break;
            }
            let folder = self.folder(&next).await?;
            let root = folder.id == self.drive_id;
            let parent = single_parent(&folder).map(str::to_owned);
            folders.push(folder);
            if root {
                return Ok(folders);
            }
            next = parent.ok_or(Block(refusal::EVIDENCE_MISSING))?;
        }
        Err(Block(refusal::EVIDENCE_MISSING))
    }

    async fn list(&self, parent: &DriveItem) -> Result<Listing, Block> {
        let mut names = Listing::new();
        let mut seen = HashSet::new();
        let mut after = None;
        for _ in 0..10 {
            let page = self
                .drive
                .children(parent, after.as_deref())
                .await
                .map_err(Block::drive)?;
            if page.items.len() > INVENTORY_PAGE as usize {
                break;
            }
            for item in page.items {
                if item.trashed
                    || item.drive_id.as_deref() != Some(self.drive_id)
                    || single_parent(&item) != Some(parent.id.as_str())
                {
                    return Err(Block(refusal::EXEC_DRIVE_READ));
                }
                let matches = names.entry(item.name.nfc().collect()).or_default();
                if matches.len() < 2 && matches.iter().all(|other| other.id != item.id) {
                    matches.push(item);
                }
            }
            let Some(token) = page.next_page_token else {
                return Ok(names);
            };
            if token.is_empty()
                || token.len() > super::MAX_TOKEN_BYTES
                || !seen.insert(token.clone())
            {
                break;
            }
            after = Some(token);
        }
        Err(Block(refusal::EXEC_DRIVE_READ))
    }

    async fn ensure_name_available(
        &self,
        parent: &DriveItem,
        name: &str,
        permitted_id: &str,
    ) -> Result<(), &'static str> {
        let names = self.list(parent).await.map_err(|block| block.0)?;
        let normal: String = name.nfc().collect();
        if names
            .get(&normal)
            .is_some_and(|items| items.iter().any(|item| item.id != permitted_id))
        {
            return Err(scryer_google_drive::write_codes::DRIVE_WRITE_APPLIED_NAME_DUPLICATE);
        }
        Ok(())
    }

    pub(super) async fn child(
        &mut self,
        parent: &DriveItem,
        name: &str,
    ) -> Result<Option<DriveItem>, Block> {
        if let Some(block) = self.listing_failures.get(&parent.id) {
            return Err(*block);
        }
        if !self.listings.entries.contains_key(&parent.id) {
            match self.list(parent).await {
                Ok(names) => self.listings.insert(parent.id.clone(), names),
                Err(block) => {
                    if !Block::interrupts_page(block.0) {
                        self.listing_failures.insert(parent.id.clone(), block);
                    }
                    return Err(block);
                }
            }
        }
        let names = self
            .listings
            .get(&parent.id)
            .ok_or(Block(refusal::EXEC_DRIVE_READ))?;
        match names
            .get(&name.nfc().collect::<String>())
            .map(Vec::as_slice)
        {
            None => Ok(None),
            Some([item]) => Ok(Some(item.clone())),
            _ => Err(Block(refusal::PLAN_DESTINATION_CONFLICT)),
        }
    }
}

fn discard_segments(context: &ReviewContext) -> Result<Vec<String>, Block> {
    let path = context
        .archive_scope
        .as_ref()
        .map_or(DEFAULT_DISCARD_PATH, |scope| scope.discard.path.as_str());
    parse_discard_path(path).map_err(|_| Block(refusal::EXEC_DISCARD_PATH_INVALID))
}

fn archive_segments(context: &ReviewContext, candidate: &Candidate) -> Result<Vec<String>, Block> {
    let title = candidate
        .details
        .title
        .as_ref()
        .ok_or(Block(refusal::EVIDENCE_MISSING))?;
    let title: String = title.nfc().collect();
    if !valid_archive_name(&title)
        || !valid_archive_name(&candidate.before.name)
        || title.eq_ignore_ascii_case(crate::library::recycle_bin::RECYCLE_DIR_NAME)
    {
        return Err(Block(refusal::EVIDENCE_MISSING));
    }
    let season = candidate
        .details
        .season
        .map_or_else(|| "Filme".into(), |n| format!("Temporada {n}"));
    let title = catalog_title_folder(context, candidate)
        .as_deref()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .filter(|name| valid_catalog_folder_name(name))
        .map(|name| name.nfc().collect())
        .unwrap_or(title);
    let mut segments = discard_segments(context)?;
    segments.extend([title, season]);
    Ok(segments)
}

fn valid_archive_name(name: &str) -> bool {
    !name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\0'])
}

fn valid_catalog_folder_name(name: &str) -> bool {
    valid_archive_name(name)
        && !name.chars().any(char::is_control)
        && !name.eq_ignore_ascii_case(crate::library::recycle_bin::RECYCLE_DIR_NAME)
}

fn catalog_title_folder(context: &ReviewContext, candidate: &Candidate) -> Option<PathBuf> {
    let folder = stored_path_to_path_buf(candidate.title_folder_path.as_deref()?);
    let (base, root) = context.archive_scope.as_ref()?.catalog_root(&folder)?;
    let dedicated = folder.as_path() != base
        && context
            .routes
            .iter()
            .any(|route| route.selection.library_id == root.library_id);
    dedicated.then_some(folder)
}

impl Snapshot {
    fn new(candidate: &Candidate) -> Self {
        Self {
            format: 1,
            before: candidate.before.clone(),
            folders: vec![],
            survivor: None,
            destination_path: candidate.details.destination.as_ref().map(|dest| {
                if dest.relative_path.is_empty() {
                    dest.name.clone()
                } else {
                    format!("{}/{}", dest.relative_path, dest.name)
                }
            }),
            proposed: candidate.details.destination.clone(),
            destination_anchor_id: None,
            proposed_survivor: candidate.details.pair.clone(),
        }
    }
}

fn survivor_id(candidate: &Candidate) -> Result<&str, Block> {
    let pair = candidate
        .details
        .pair
        .as_ref()
        .ok_or(Block(refusal::EXEC_SURVIVOR_UNSAFE))?;
    let Some(id) = pair.drive_file_id.as_deref() else {
        let reason = if pair.media_file_id.is_some() {
            refusal::EXEC_CATALOG_SURVIVOR_UNPROVED
        } else {
            refusal::EXEC_SURVIVOR_UNSAFE
        };
        return Err(Block(reason));
    };
    if id == candidate.before.id {
        return Err(Block(refusal::EXEC_SURVIVOR_UNSAFE));
    }
    match &candidate.retained {
        Some(retained)
            if retained.is_complete()
                && retained.id == id
                && retained.fingerprint() == candidate.before.fingerprint() => {}
        None if pair.media_file_id.is_some() => {}
        _ => return Err(Block(refusal::EXEC_SURVIVOR_UNSAFE)),
    }
    Ok(id)
}

fn protected_discard(chain: &[DriveItem], archive_id: Option<&str>) -> bool {
    chain.iter().any(|folder| {
        Some(folder.id.as_str()) == archive_id
            || folder
                .name
                .eq_ignore_ascii_case(crate::library::recycle_bin::RECYCLE_DIR_NAME)
    })
}

fn published(context: &ReviewContext, folder: &DriveItem) -> bool {
    context
        .archive_scope
        .as_ref()
        .is_some_and(|scope| scope.protects(&folder.id))
}

fn archive_inputs<'a>(
    context: &ReviewContext,
    candidate: &'a Candidate,
) -> Result<(Vec<String>, &'a str), Block> {
    let survivor = survivor_id(candidate)?;
    let segments = archive_segments(context, candidate)?;
    if !candidate.before.is_complete() {
        return Err(Block(refusal::EVIDENCE_MISSING));
    }
    Ok((segments, survivor))
}

fn needs_drive(context: &ReviewContext, candidate: &Candidate) -> bool {
    if candidate.needs_catalog_survivor() {
        return !candidate.has_catalog_source()
            && candidate.catalog_folder_ids(context).next().is_some();
    }
    candidate.decision == PlanDecision::Identical && archive_inputs(context, candidate).is_ok()
}

struct CatalogTarget<'a> {
    folder_id: &'a str,
    ancestry: &'a str,
    components: Vec<String>,
    season: Option<String>,
}

fn catalog_target<'a>(
    context: &'a ReviewContext,
    candidate: &Candidate,
    pair: &ExistingPair,
) -> Result<CatalogTarget<'a>, Block> {
    let unproved = Block(refusal::EXEC_CATALOG_SURVIVOR_UNPROVED);
    if !candidate.before.is_complete() {
        return Err(unproved);
    }
    let binding_required = Block(refusal::EXEC_ROOT_BINDING_REQUIRED);
    let scope = context.archive_scope.as_ref().ok_or(binding_required)?;
    let path = stored_path_to_path_buf(&pair.path);
    let (base, root) = scope.catalog_root(&path).ok_or(binding_required)?;
    if root.outside_drive {
        return Err(Block(refusal::EXEC_CROSS_DRIVE));
    }
    if !context
        .routes
        .iter()
        .any(|route| route.selection.library_id == root.library_id)
    {
        return Err(binding_required);
    }
    let folder_id = root.folder_id.as_deref().ok_or(binding_required)?;
    let ancestry = scope
        .protected_folders
        .get(folder_id)
        .ok_or(binding_required)?;
    let relative = path.strip_prefix(base).map_err(|_| unproved)?;
    let components: Option<Vec<_>> = relative
        .components()
        .map(|component| match component {
            Component::Normal(name) => name
                .to_str()
                .filter(|name| valid_archive_name(name))
                .map(str::to_owned),
            _ => None,
        })
        .collect();
    let components = components
        .filter(|parts| !parts.is_empty() && parts.len() <= MAX_DEPTH)
        .ok_or(unproved)?;
    let season = candidate.details.season.and_then(|_| {
        let title = catalog_title_folder(context, candidate)?;
        let mut inner = path.strip_prefix(title).ok()?.components();
        let Component::Normal(name) = inner.next()? else {
            return None;
        };
        inner.next()?;
        name.to_str()
            .filter(|name| valid_catalog_folder_name(name))
            .map(|name| name.nfc().collect())
    });
    Ok(CatalogTarget {
        folder_id,
        ancestry,
        components,
        season,
    })
}

async fn catalog_survivor(
    reads: &mut Reads<'_>,
    target: &CatalogTarget<'_>,
    before: &Proof,
) -> Result<String, Block> {
    let unproved = Block(refusal::EXEC_CATALOG_SURVIVOR_UNPROVED);
    let chain = reads.chain(target.folder_id).await.map_err(|block| {
        if Block::interrupts_page(block.0) {
            block
        } else {
            Block(refusal::EXEC_ROOT_BINDING_REQUIRED)
        }
    })?;
    if folder_ancestry(&chain) != target.ancestry {
        return Err(Block(refusal::EXEC_ROOT_BINDING_REQUIRED));
    }
    let root = chain.first().ok_or(unproved)?;
    let components: Vec<_> = target.components.iter().map(String::as_str).collect();
    let file = file_under(reads, root, &components)
        .await
        .map_err(|block| {
            if block.0 == refusal::PLAN_DESTINATION_CONFLICT {
                unproved
            } else {
                Block(block.for_execution(unproved.0))
            }
        })?
        .ok_or(unproved)?;
    let proof = Proof::from_item(&file, String::new());
    if proof.id == before.id {
        return Err(Block(refusal::PLAN_CATALOG_PATH));
    }
    match compare_bytes(
        before.md5.as_deref(),
        before.size,
        proof.md5.as_deref(),
        proof.size,
    ) {
        ByteComparison::Identical if proof.is_complete() => Ok(file.id),
        ByteComparison::Different | ByteComparison::Conflict => {
            Err(Block(refusal::PLAN_DIFFERENT_BYTES))
        }
        _ => Err(unproved),
    }
}

async fn inspect_catalog_archive(
    context: &ReviewContext,
    mut reads: Option<&mut Reads<'_>>,
    candidate: &Candidate,
    snapshot: &mut Snapshot,
    action: &mut Action,
    catalog_matches: &[CatalogPathMatch],
) -> Result<bool, Block> {
    if candidate.has_catalog_source() {
        return Err(Block(refusal::PLAN_CATALOG_PATH));
    }
    let mut first_failure = None;
    for pair in &candidate.current_catalog_pairs {
        let survivor = async {
            let target = catalog_target(context, candidate, pair)?;
            let reads = reads
                .as_deref_mut()
                .ok_or(Block(refusal::EXEC_DRIVE_READ))?;
            let id = catalog_survivor(reads, &target, &candidate.before).await?;
            Ok((id, target.season))
        }
        .await;
        let (id, season) = match survivor {
            Ok(survivor) => survivor,
            Err(Block(code)) if code == refusal::PLAN_CATALOG_PATH => {
                *action = Action::Keep;
                return Err(Block(code));
            }
            Err(Block(code)) if Block::interrupts_page(code) => return Err(Block(code)),
            Err(block) => {
                first_failure.get_or_insert(block);
                continue;
            }
        };
        snapshot.proposed_survivor = Some(pair.clone());
        let result = inspect_archive(
            context,
            reads.as_deref_mut(),
            candidate,
            snapshot,
            Ok(&id),
            season,
            catalog_matches,
        )
        .await;
        let earlier_verified_candidate = *action == Action::ArchiveIdentical;
        *action = Action::ArchiveIdentical;
        match result {
            Err(
                block @ Block(refusal::EXEC_SURVIVOR_UNSAFE | refusal::EXEC_SOURCE_CATALOG_MATCH),
            ) => {
                if !earlier_verified_candidate {
                    first_failure = Some(block);
                }
            }
            other => return other,
        }
    }
    Err(first_failure.unwrap_or(Block(refusal::EXEC_CATALOG_SURVIVOR_UNPROVED)))
}

async fn inspect_archive(
    context: &ReviewContext,
    reads: Option<&mut Reads<'_>>,
    candidate: &Candidate,
    snapshot: &mut Snapshot,
    survivor: Result<&str, Block>,
    season: Option<String>,
    catalog_matches: &[CatalogPathMatch],
) -> Result<bool, Block> {
    let segments = archive_segments(context, candidate).map(|mut segments| {
        if let Some(season) = season
            && let Some(last) = segments.last_mut()
        {
            *last = season;
        }
        snapshot.destination_path =
            Some(format!("{}/{}", segments.join("/"), candidate.before.name));
        segments
    });
    let survivor = survivor?;
    let segments = segments?;
    if !candidate.before.is_complete() {
        return Err(Block(refusal::EVIDENCE_MISSING));
    }
    let reads = reads.ok_or(Block(refusal::EXEC_DRIVE_READ))?;
    inspect(
        reads,
        context,
        candidate,
        snapshot,
        &segments,
        survivor,
        catalog_matches,
    )
    .await
}

/// Validates the frozen evidence and returns whether the destination name is free.
async fn inspect(
    reads: &mut Reads<'_>,
    context: &ReviewContext,
    candidate: &Candidate,
    snapshot: &mut Snapshot,
    segments: &[String],
    survivor_id: &str,
    catalog_matches: &[CatalogPathMatch],
) -> Result<bool, Block> {
    let source = &context.inventory.source;
    if source.folder_id == source.drive_id {
        return Err(Block(refusal::EXEC_ENTRY_ARCHIVE_ANCESTOR));
    }
    let base_len = segments.len() - 2;
    let mut destination =
        resolve_discard_path(reads, &source.drive_id, &segments[..base_len]).await?;
    if destination
        .iter()
        .any(|folder| folder.id == source.folder_id)
    {
        return Err(Block(refusal::EXEC_ENTRY_ARCHIVE_ANCESTOR));
    }
    let archive_id = destination.get(base_len).map(|folder| folder.id.as_str());
    // Confirm the current metadata against the frozen inventory snapshot.
    let live = reads.file(&candidate.before.id).await?;
    if !candidate.before.matches(&live) {
        return Err(Block(refusal::EVIDENCE_MISSING));
    }
    let source_chain = reads
        .chain(single_parent(&live).ok_or(Block(refusal::EVIDENCE_MISSING))?)
        .await?;
    let entry = source_chain
        .iter()
        .position(|folder| folder.id == source.folder_id)
        .ok_or(Block(refusal::EXEC_AREA_OVERLAP))?;
    let path = source_chain[..entry]
        .iter()
        .rev()
        .map(|folder| folder.name.as_str())
        .chain([live.name.as_str()])
        .map(|name| name.nfc().collect::<String>())
        .collect::<Vec<_>>()
        .join("/");
    if path != candidate.before.path
        || !source_chain
            .iter()
            .any(|folder| folder.id == source.root_id)
        || protected_discard(&source_chain, archive_id)
        || source_chain.iter().any(|folder| published(context, folder))
    {
        return Err(Block(refusal::EXEC_AREA_OVERLAP));
    }
    let survivor = reads.file(survivor_id).await.map_err(Block::for_survivor)?;
    let survivor_chain = reads
        .chain(single_parent(&survivor).ok_or(Block(refusal::EXEC_SURVIVOR_UNSAFE))?)
        .await
        .map_err(Block::for_survivor)?;
    let survivor_path = survivor_chain
        .iter()
        .rev()
        .skip(1)
        .map(|folder| folder.name.as_str())
        .chain([survivor.name.as_str()])
        .collect::<Vec<_>>()
        .join("/");
    let proof = Proof::from_item(&survivor, survivor_path);
    let located = match &candidate.retained {
        Some(retained) => {
            retained.matches(&survivor)
                && survivor_chain
                    .iter()
                    .any(|folder| folder.id == source.folder_id)
                && survivor_chain
                    .iter()
                    .any(|folder| folder.id == source.root_id)
        }
        None => survivor_chain
            .iter()
            .any(|folder| published(context, folder)),
    };
    if !located
        || protected_discard(&survivor_chain, archive_id)
        || !proof.is_complete()
        || proof.fingerprint() != candidate.before.fingerprint()
    {
        return Err(Block(refusal::EXEC_SURVIVOR_UNSAFE));
    }
    protect_catalog_source(
        catalog_matches,
        context.archive_scope.as_ref(),
        &live.id,
        &survivor,
        &survivor_chain,
    )?;
    snapshot.survivor = Some(proof);

    if destination.len() == base_len + 1 {
        extend_folder_path(reads, &mut destination, &segments[base_len..]).await?;
    }
    if !destination.iter().any(|folder| folder.id == source.root_id) {
        return Err(Block(refusal::EXEC_DESTINATION_MISSING));
    }
    for (index, folder) in destination.iter().enumerate() {
        if folder.id == source.folder_id
            || (index >= base_len && source_chain.iter().any(|ancestor| ancestor.id == folder.id))
            || published(context, folder)
        {
            return Err(Block(refusal::EXEC_AREA_OVERLAP));
        }
        if index <= base_len {
            reads.pin(&folder.id);
        }
    }
    snapshot.destination_anchor_id = Some(source.drive_id.clone());
    snapshot.folders = segments
        .iter()
        .enumerate()
        .map(|(index, name)| Segment {
            name: name.clone(),
            id: destination.get(index + 1).map(|folder| folder.id.clone()),
        })
        .collect();
    if let Some(parent) = destination.get(segments.len()) {
        return match reads.child(parent, &candidate.before.name).await {
            Ok(None) => Ok(true),
            Ok(Some(_)) | Err(Block(refusal::PLAN_DESTINATION_CONFLICT)) => Ok(false),
            Err(block) => Err(block),
        };
    }
    Ok(true)
}

/// An execution proof may ask for the same folder from different branches.
/// Review pages retain their own LRU and failure policy.
struct DispatchReads<'a> {
    drive: &'a dyn ReviewDrive,
    items: ProofReads<String, DriveItem, &'static str>,
    listings: ProofReads<(String, Option<String>), FolderPage, &'static str>,
}

impl<'a> DispatchReads<'a> {
    fn new(drive: &'a dyn ReviewDrive) -> Self {
        Self {
            drive,
            items: ProofReads::default(),
            listings: ProofReads::default(),
        }
    }
}

#[async_trait]
impl ReviewDrive for DispatchReads<'_> {
    async fn item(&self, id: &str) -> DriveResult<DriveItem> {
        self.items.read(id.to_owned(), self.drive.item(id)).await
    }

    async fn children(&self, parent: &DriveItem, after: Option<&str>) -> DriveResult<FolderPage> {
        self.listings
            .read(
                (parent.id.clone(), after.map(str::to_owned)),
                self.drive.children(parent, after),
            )
            .await
    }

    async fn named(&self, drive: &str, name: &str, after: Option<&str>) -> DriveResult<FolderPage> {
        self.drive.named(drive, name, after).await
    }
}

/// Re-read the approved identities and ancestry without reusing evidence from
/// another effect. The writer independently verifies the final file and name.
pub(super) async fn archive_preflight(
    drive: &dyn ReviewDrive,
    context: &ReviewContext,
    snapshot: &Snapshot,
    protected: &[String],
    created_parents: &[String],
    catalog_matches: &[CatalogPathMatch],
) -> Result<
    (
        scryer_google_drive::DriveWriteSnapshot,
        scryer_google_drive::DriveWriteDestination,
    ),
    &'static str,
> {
    use scryer_google_drive::{DriveWriteDestination, DriveWriteSnapshot};

    let source = &context.inventory.source;
    let base = discard_segments(context).map_err(|block| block.0)?;
    if snapshot.destination_anchor_id.as_ref() != Some(&source.drive_id)
        || snapshot.folders.len() != base.len() + 2
        || snapshot
            .folders
            .iter()
            .zip(&base)
            .any(|(segment, name)| segment.name != *name)
    {
        return Err(refusal::EXEC_DESTINATION_MISSING);
    }
    let archive_id = snapshot.folders[base.len() - 1]
        .id
        .as_deref()
        .ok_or(refusal::EXEC_DESTINATION_MISSING)?;
    let before = &snapshot.before;
    let survivor = snapshot
        .survivor
        .as_ref()
        .ok_or(refusal::EXEC_SURVIVOR_UNPROVED)?;
    if snapshot.format != 1
        || survivor.id == before.id
        || before.fingerprint() != survivor.fingerprint()
        || !before.is_complete()
    {
        return Err(refusal::EXEC_SURVIVOR_UNPROVED);
    }
    let phase = DispatchReads::new(drive);
    let ((item, chain), retained) = tokio::try_join!(
        archive_source(&phase, context, before, protected, archive_id),
        // The survivor's ancestry is a separate observation, even when the
        // two copies have the same parent. Keep that proof off the source cache.
        async { Ok(archive_survivor(drive, context, survivor, protected, archive_id).await) },
    )?;
    let (retained, retained_chain) = retained?;
    protect_catalog_source(
        catalog_matches,
        context.archive_scope.as_ref(),
        &item.id,
        &retained,
        &retained_chain,
    )
    .map_err(|block| block.0)?;
    let destination = archive_parent(&phase, context, snapshot, protected, created_parents).await?;
    if chain.iter().any(|folder| folder.id == destination.id) {
        return Err(refusal::EXEC_AREA_OVERLAP);
    }
    Ok((
        DriveWriteSnapshot {
            id: before.id.clone(),
            parent_id: before.parent_id.clone(),
            name: before.name.clone(),
            drive_id: source.drive_id.clone(),
            mime_type: item.mime_type,
            size: item.size,
            md5: item.md5,
            version: item.version.ok_or(refusal::EXEC_SOURCE_CHANGED)?,
        },
        DriveWriteDestination {
            name: before.name.clone(),
            parent: destination,
        },
    ))
}

async fn archive_source(
    drive: &dyn ReviewDrive,
    context: &ReviewContext,
    before: &Proof,
    protected: &[String],
    archive_id: &str,
) -> Result<(DriveItem, Vec<DriveItem>), &'static str> {
    let source = &context.inventory.source;
    let mut reads = Reads::new(drive, &source.drive_id);
    let item = reads
        .file(&before.id)
        .await
        .map_err(|block| block.for_execution(refusal::EXEC_SOURCE_CHANGED))?;
    if !before.matches(&item) {
        return Err(refusal::EXEC_SOURCE_CHANGED);
    }
    let parent = before
        .parent_id
        .as_deref()
        .ok_or(refusal::EXEC_SOURCE_CHANGED)?;
    let chain = reads
        .chain(parent)
        .await
        .map_err(|block| block.for_execution(refusal::EXEC_SOURCE_CHANGED))?;
    let entry = chain
        .iter()
        .position(|folder| folder.id == source.folder_id)
        .ok_or(refusal::EXEC_SOURCE_CHANGED)?;
    if chain.iter().any(|folder| protected.contains(&folder.id)) {
        return Err(refusal::EXEC_SOURCE_PUBLISHED);
    }
    if !chain.iter().any(|folder| folder.id == source.root_id)
        || protected_discard(&chain, Some(archive_id))
    {
        return Err(refusal::EXEC_AREA_OVERLAP);
    }
    let filter = super::filter::Filter::compile(&context.inventory.rules)
        .map_err(|_| refusal::EXEC_REVIEW_STALE)?;
    let mut components = Vec::with_capacity(entry + 1);
    for folder in chain[..entry].iter().rev() {
        components.push(folder.name.nfc().collect::<String>());
        let path = format!("{}/", components.join("/"));
        if filter
            .evaluate(super::FilterTarget::Directory, &path)
            .action
            == super::FilterAction::Exclude
        {
            return Err(refusal::EXEC_SOURCE_CHANGED);
        }
    }
    components.push(item.name.nfc().collect());
    let path = components.join("/");
    if path != before.path
        || filter.evaluate(super::FilterTarget::File, &path).action == super::FilterAction::Exclude
    {
        return Err(refusal::EXEC_SOURCE_CHANGED);
    }
    Ok((item, chain))
}

async fn surviving_file(
    reads: &mut Reads<'_>,
    survivor: &Proof,
) -> Result<DriveItem, &'static str> {
    let retained = reads
        .file(&survivor.id)
        .await
        .map_err(|block| block.for_execution(refusal::EXEC_SURVIVOR_UNPROVED))?;
    if !survivor.matches(&retained) {
        return Err(refusal::EXEC_SURVIVOR_UNPROVED);
    }
    Ok(retained)
}

async fn archive_survivor(
    drive: &dyn ReviewDrive,
    context: &ReviewContext,
    survivor: &Proof,
    protected: &[String],
    archive_id: &str,
) -> Result<(DriveItem, Vec<DriveItem>), &'static str> {
    let source = &context.inventory.source;
    let mut reads = Reads::new(drive, &source.drive_id);
    let retained = surviving_file(&mut reads, survivor).await?;
    let retained_parent = survivor
        .parent_id
        .as_deref()
        .ok_or(refusal::EXEC_SURVIVOR_UNPROVED)?;
    let retained_chain = reads
        .chain(retained_parent)
        .await
        .map_err(|block| block.for_execution(refusal::EXEC_SURVIVOR_UNPROVED))?;
    let retained_path = retained_chain
        .iter()
        .rev()
        .skip(1)
        .map(|folder| folder.name.as_str())
        .chain([retained.name.as_str()])
        .collect::<Vec<_>>()
        .join("/");
    if retained_path != survivor.path
        || protected_discard(&retained_chain, Some(archive_id))
        || !(retained_chain
            .iter()
            .any(|folder| folder.id == source.folder_id)
            && retained_chain
                .iter()
                .any(|folder| folder.id == source.root_id)
            || retained_chain
                .iter()
                .any(|folder| protected.contains(&folder.id)))
    {
        return Err(refusal::EXEC_SURVIVOR_UNPROVED);
    }

    Ok((retained, retained_chain))
}

pub(super) async fn recheck_archive_survivor(
    drive: &dyn ReviewDrive,
    context: &ReviewContext,
    snapshot: &Snapshot,
) -> Result<(), &'static str> {
    let survivor = snapshot
        .survivor
        .as_ref()
        .ok_or(refusal::EXEC_SURVIVOR_UNPROVED)?;
    let mut reads = Reads::new(drive, &context.inventory.source.drive_id);
    surviving_file(&mut reads, survivor).await.map(|_| ())
}

pub(super) async fn folder_preflight(
    drive: &dyn ReviewDrive,
    context: &ReviewContext,
    snapshot: &Snapshot,
    protected: &[String],
    created_parents: &[String],
) -> Result<scryer_google_drive::DriveWriteDestination, &'static str> {
    let source = &context.inventory.source;
    let base = discard_segments(context).map_err(|block| block.0)?;
    let name = &snapshot.before.name;
    let depth = snapshot.folders.len();
    if snapshot.format != 1
        || snapshot.destination_anchor_id.as_ref() != Some(&source.drive_id)
        || depth >= base.len() + 2
        || name.trim().is_empty()
        || matches!(name.as_str(), "." | "..")
        || name.contains(['/', '\0'])
        || name.eq_ignore_ascii_case(crate::library::recycle_bin::RECYCLE_DIR_NAME)
        || snapshot
            .folders
            .iter()
            .zip(&base)
            .any(|(segment, expected)| segment.name != *expected)
        || base.get(depth).is_some_and(|expected| name != expected)
    {
        return Err(refusal::EXEC_DESTINATION_MISSING);
    }
    let phase = DispatchReads::new(drive);
    let parent = archive_parent(&phase, context, snapshot, protected, created_parents).await?;
    Ok(scryer_google_drive::DriveWriteDestination {
        name: name.clone(),
        parent,
    })
}

async fn archive_parent(
    drive: &dyn ReviewDrive,
    context: &ReviewContext,
    snapshot: &Snapshot,
    protected: &[String],
    created_parents: &[String],
) -> Result<scryer_google_drive::DriveWriteParent, &'static str> {
    let source = &context.inventory.source;
    let reads = &Reads::new(drive, &source.drive_id);
    // IDs are already in the plan. Fetch the folder records concurrently and
    // finish all GETs before any LIST. Keep errors in their original positions.
    let ids = std::iter::once(Some(source.drive_id.as_str()))
        .chain(snapshot.folders.iter().map(|segment| segment.id.as_deref()));
    // Building the futures first keeps the borrowing closure out of the await,
    // so the worker's future stays `Send`. None starts before it is polled.
    let gets: Vec<_> = ids
        .map(|id| async move {
            let id = id.ok_or(Block(refusal::EXEC_DESTINATION_MISSING))?;
            reads.get(id, DriveItemKind::Folder).await
        })
        .collect();
    let mut folders = stream::iter(gets)
        .buffered(MAX_CONCURRENT_READS_PER_ACCOUNT)
        .collect::<Vec<_>>()
        .await
        .into_iter();
    let mut destination = folders
        .next()
        .ok_or(refusal::EXEC_DESTINATION_MISSING)?
        .map_err(|block| block.0)?;
    let mut inside_root = destination.id == source.root_id;
    if destination.id == source.folder_id || protected.contains(&destination.id) {
        return Err(refusal::EXEC_AREA_OVERLAP);
    }
    for segment in &snapshot.folders {
        let folder = folders
            .next()
            .ok_or(refusal::EXEC_DESTINATION_MISSING)?
            .map_err(|block| block.for_execution(refusal::EXEC_DESTINATION_MISSING))?;
        if folder.name.nfc().ne(segment.name.nfc())
            || single_parent(&folder) != Some(destination.id.as_str())
        {
            return Err(refusal::EXEC_DESTINATION_MISSING);
        }
        if folder.id == source.folder_id || protected.contains(&folder.id) {
            return Err(refusal::EXEC_AREA_OVERLAP);
        }
        if created_parents.contains(&folder.id) {
            reads
                .ensure_name_available(&destination, &folder.name, &folder.id)
                .await?;
        }
        inside_root |= folder.id == source.root_id;
        destination = folder;
    }
    if !inside_root {
        return Err(refusal::EXEC_AREA_OVERLAP);
    }
    Ok(scryer_google_drive::DriveWriteParent {
        parent_id: single_parent(&destination).map(str::to_owned),
        id: destination.id,
        name: destination.name,
        drive_id: source.drive_id.clone(),
    })
}

/// A failure to list names after proving the file does not discard the proof.
pub(super) async fn archive_collision(
    drive: &dyn ReviewDrive,
    context: &ReviewContext,
    after: &Proof,
    parent_name: &str,
    parent_parent_id: Option<&str>,
) -> Result<(), &'static str> {
    let mut reads = Reads::new(drive, &context.inventory.source.drive_id);
    let parent = reads
        .folder(
            after
                .parent_id
                .as_deref()
                .ok_or(refusal::EXEC_DESTINATION_MISSING)?,
        )
        .await
        .map_err(|block| block.0)?;
    if parent.name != parent_name || single_parent(&parent) != parent_parent_id {
        return Err(refusal::EXEC_AREA_OVERLAP);
    }
    reads
        .ensure_name_available(&parent, &after.name, &after.id)
        .await
}

async fn materialize(
    context: &ReviewContext,
    reads: Option<&mut Reads<'_>>,
    candidate: Candidate,
    catalog_matches: &[CatalogPathMatch],
    retry_unavailable: bool,
) -> Result<(PlanGroup, Item, Option<String>), Block> {
    let mut snapshot = Snapshot::new(&candidate);
    let mut destination_key = None;
    let (action, reason) = match candidate.decision {
        decision if decision == PlanDecision::Identical || candidate.needs_catalog_survivor() => {
            let mut action = Action::Keep;
            let result = if decision == PlanDecision::Keep {
                inspect_catalog_archive(
                    context,
                    reads,
                    &candidate,
                    &mut snapshot,
                    &mut action,
                    catalog_matches,
                )
                .await
            } else {
                action = Action::ArchiveIdentical;
                inspect_archive(
                    context,
                    reads,
                    &candidate,
                    &mut snapshot,
                    survivor_id(&candidate),
                    None,
                    catalog_matches,
                )
                .await
            };
            let reason = match result {
                Ok(true) => {
                    destination_key = snapshot
                        .destination_path
                        .as_ref()
                        .map(|path| path.nfc().collect());
                    None
                }
                Ok(false) => {
                    action = Action::Keep;
                    Some(refusal::PLAN_DESTINATION_CONFLICT.into())
                }
                Err(Block(drive_refusal::UNAVAILABLE)) if !retry_unavailable => {
                    Some(refusal::EXEC_DRIVE_READ.into())
                }
                Err(block) if Block::interrupts_page(block.0) => return Err(block),
                Err(Block(code)) => Some(code.into()),
            };
            (action, reason)
        }
        PlanDecision::Keep | PlanDecision::AlreadyPresent => (Action::Keep, Some(candidate.reason)),
        _ => {
            let reason = match &snapshot.proposed {
                Some(dest) if dest.drive_id != context.inventory.source.drive_id => {
                    refusal::EXEC_CROSS_DRIVE
                }
                Some(_) => refusal::EXEC_ROOT_BINDING_REQUIRED,
                None => refusal::EXEC_DESTINATION_MISSING,
            };
            (Action::Publish, Some(reason.into()))
        }
    };
    Ok((
        candidate.group,
        Item {
            sequence: candidate.sequence,
            action,
            snapshot,
            reason,
        },
        destination_key,
    ))
}

#[cfg(test)]
mod tests;
