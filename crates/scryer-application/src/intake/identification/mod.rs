//! Identifies an observed Drive inventory using the local catalog. This workflow
//! persists proposals only. Its worker has no Drive gateway or disk service.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_domain::{AppPermission, LibraryPermission, MediaFacet, User};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::catalog_sources::LocalFactsCollector;
pub use crate::library::rename::{IntakeEpisodeNaming, IntakeNaming};
use crate::{AppError, AppResult, AppUseCase};

use super::{InventoryList, InventorySource, refusal};

mod classify;
use classify::classify_page;
#[cfg(test)]
use classify::parse_name;
pub(super) use classify::valid_md5;
pub use classify::{ByteComparison, compare_bytes};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PlanDecision {
    NewTitle,
    NewSeason,
    NewEpisode,
    AdditionalVersion,
    Identical,
    AlreadyPresent,
    Keep,
}

impl PlanDecision {
    pub const ALL: [Self; 7] = [
        Self::NewTitle,
        Self::NewSeason,
        Self::NewEpisode,
        Self::AdditionalVersion,
        Self::Identical,
        Self::AlreadyPresent,
        Self::Keep,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NewTitle => "NEW_TITLE",
            Self::NewSeason => "NEW_SEASON",
            Self::NewEpisode => "NEW_EPISODE",
            Self::AdditionalVersion => "ADDITIONAL_VERSION",
            Self::Identical => "IDENTICAL",
            Self::AlreadyPresent => "ALREADY_PRESENT",
            Self::Keep => "KEEP",
        }
    }

    pub fn parse(value: &str) -> AppResult<Self> {
        serde_json::from_value(serde_json::Value::String(value.to_owned()))
            .map_err(|_| AppError::Repository("invalid intake plan decision".into()))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum IntakeKind {
    Movie,
    Series,
    Anime,
    Cartoon,
}

impl IntakeKind {
    pub fn facet(self) -> MediaFacet {
        match self {
            Self::Movie => MediaFacet::Movie,
            Self::Series | Self::Cartoon => MediaFacet::Series,
            Self::Anime => MediaFacet::Anime,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RouteSelection {
    pub kind: IntakeKind,
    pub library_id: String,
    pub root_id: String,
    pub drive_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlanRoute {
    pub selection: RouteSelection,
    pub root_path: String,
    pub drive_folder_id: String,
    pub naming: IntakeNaming,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanState {
    Resolving,
    Ready,
    Failed,
}

#[derive(Debug)]
pub struct PlanStatus {
    pub state: PlanState,
    pub routes: Vec<PlanRoute>,
    pub reason: Option<String>,
    pub version: i64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct GroupResolution {
    pub title_id: Option<String>,
    pub season: Option<u32>,
    pub keep: bool,
    pub kind: Option<IntakeKind>,
}

#[derive(Clone, Debug)]
pub struct PlanGroup {
    pub id: String,
    pub sequence: i64,
    pub label: String,
    pub title_id: Option<String>,
    pub version: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanPhase {
    Classify,
    Reset,
    Discover,
    Replay,
}

#[derive(Clone, Debug)]
pub struct PlanWork {
    pub batch_id: String,
    pub owner_id: String,
    pub cursor: i64,
    pub version: i64,
    pub phase: PlanPhase,
    pub source: InventorySource,
    pub routes: Vec<PlanRoute>,
    pub group: Option<PlanGroup>,
    pub resolution: GroupResolution,
}

#[derive(Clone, Debug)]
pub struct ObservedFile {
    pub sequence: i64,
    pub drive_file_id: String,
    pub name: String,
    pub path: String,
    pub size: Option<i64>,
    pub md5: Option<String>,
}

impl ObservedFile {
    pub fn fingerprint(&self) -> Option<(&str, i64)> {
        let md5 = self.md5.as_deref().filter(|md5| valid_md5(md5))?;
        let size = self.size.filter(|size| *size > 0)?;
        Some((md5, size))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlanDestination {
    pub library_id: String,
    pub root_id: String,
    pub drive_id: String,
    pub drive_folder_id: String,
    pub relative_path: String,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ExistingPair {
    pub media_file_id: Option<String>,
    pub drive_file_id: Option<String>,
    pub path: String,
}

/// The review tries at most four same-size catalog files, in file ID order.
pub const MAX_CATALOG_ARCHIVE_PAIRS: usize = 4;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CatalogArchivePairs {
    pub pairs: Vec<ExistingPair>,
    /// Exact file coverage, empty for a movie.
    pub episode_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct PlanDetails {
    pub title_id: Option<String>,
    pub title: Option<String>,
    pub year: Option<i32>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub episode_id: Option<String>,
    pub pair: Option<ExistingPair>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_pairs: Option<CatalogArchivePairs>,
    pub destination: Option<PlanDestination>,
}

#[derive(Clone, Debug)]
pub struct PlannedItem {
    pub file: ObservedFile,
    pub group: PlanGroup,
    pub decision: PlanDecision,
    pub reason: String,
    pub details: PlanDetails,
    pub coverage_key: Option<String>,
    pub alternative: Option<PlanDestination>,
    pub catalog_pair: Option<CatalogPair>,
}

impl PlannedItem {
    pub fn compare_existing(
        mut self,
        pair: ExistingPair,
        md5: Option<&str>,
        size: Option<i64>,
        same_source: bool,
    ) -> Self {
        self.details.pair = Some(pair);
        let comparison = compare_bytes(self.file.md5.as_deref(), self.file.size, md5, size);
        if same_source && comparison == ByteComparison::Identical {
            self.decision = PlanDecision::AlreadyPresent;
            self.reason = refusal::PLAN_CATALOG_PATH.into();
        } else {
            match comparison {
                ByteComparison::Identical => {
                    self.decision = PlanDecision::Identical;
                    self.reason = refusal::PLAN_EQUAL_BYTES.into();
                }
                ByteComparison::Different if !same_source => {
                    self.decision = PlanDecision::AdditionalVersion;
                    self.reason = refusal::PLAN_DIFFERENT_BYTES.into();
                    return self;
                }
                ByteComparison::Conflict => return self.keep(refusal::PLAN_EVIDENCE_CONFLICT),
                _ => return self.keep(refusal::EVIDENCE_MISSING),
            }
        }
        self.details.destination = None;
        self.coverage_key = None;
        self
    }

    pub fn keep_for_catalog_archive(mut self, archive: Option<CatalogArchivePairs>) -> Self {
        if let Some(archive) = archive {
            self.details.pair = archive.pairs.first().cloned();
            self.details.archive_pairs = Some(archive);
        }
        self.keep(refusal::EVIDENCE_MISSING)
    }

    pub fn keep(mut self, reason: &'static str) -> Self {
        self.decision = PlanDecision::Keep;
        self.reason = reason.to_owned();
        self.details.destination = None;
        self.alternative = None;
        self.coverage_key = None;
        self
    }
}

#[derive(Debug)]
pub struct CatalogTarget {
    pub sequence: i64,
    pub title_id: String,
    pub season: Option<u32>,
    pub episode_id: Option<String>,
    pub size: Option<i64>,
    pub additional_episode_ids: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CatalogPair {
    pub id: String,
    pub path: String,
    pub size: Option<i64>,
}

#[derive(Debug)]
pub struct TargetFacts {
    pub sequence: i64,
    pub season_exists: bool,
    pub episode_still_exists: bool,
    pub pair: Option<CatalogPair>,
    pub multiple_files: bool,
    pub archive_pairs: Option<CatalogArchivePairs>,
    pub naming: IntakeEpisodeNaming,
}

#[async_trait]
pub trait IdentificationRepository: Send + Sync {
    async fn start(
        &self,
        owner: &str,
        batch: &str,
        revision: i64,
        expected_plan_version: Option<i64>,
        routes: Vec<PlanRoute>,
    ) -> AppResult<()>;
    async fn status(&self, owner: &str, batch: &str) -> AppResult<Option<PlanStatus>>;
    async fn resume(&self, owner: &str, batch: &str, version: i64) -> AppResult<()>;
    async fn resolve(
        &self,
        owner: &str,
        batch: &str,
        group: &str,
        version: i64,
        resolution: GroupResolution,
    ) -> AppResult<()>;
    async fn work(&self, deferred: &[String]) -> AppResult<Option<PlanWork>>;
    async fn reset_page(&self, work: &PlanWork) -> AppResult<()>;
    async fn discover_page(&self, work: &PlanWork) -> AppResult<()>;
    async fn replay_page(&self, work: &PlanWork, disabled: &[MediaFacet]) -> AppResult<()>;
    async fn observed(&self, work: &PlanWork) -> AppResult<Vec<ObservedFile>>;
    async fn catalog_targets(&self, targets: &[CatalogTarget]) -> AppResult<Vec<TargetFacts>>;
    async fn save(&self, work: &PlanWork, items: Vec<PlannedItem>) -> AppResult<()>;
    async fn fail(&self, work: &PlanWork, reason: &'static str) -> AppResult<()>;
    async fn counts(&self, batch: &str) -> AppResult<Vec<(PlanDecision, i64)>>;
    async fn groups(&self, batch: &str, after: i64, first: u32) -> AppResult<Vec<PlanGroup>>;
    async fn items(
        &self,
        batch: &str,
        group: &str,
        after: i64,
        first: u32,
    ) -> AppResult<Vec<PlannedItem>>;
}

pub struct Identification {
    store: Arc<dyn IdentificationRepository>,
    catalog: Arc<dyn LocalFactsCollector>,
    wake: Notify,
}

impl Identification {
    pub fn new(
        store: Arc<dyn IdentificationRepository>,
        catalog: Arc<dyn LocalFactsCollector>,
    ) -> Self {
        Self {
            store,
            catalog,
            wake: Notify::new(),
        }
    }

    pub async fn start(
        &self,
        app: &AppUseCase,
        actor: &User,
        batch: &str,
        revision: i64,
        expected_plan_version: Option<i64>,
        selections: Vec<RouteSelection>,
    ) -> AppResult<()> {
        super::inventory::check_id(batch, refusal::BATCH_NOT_FOUND)?;
        if selections.is_empty()
            || selections.len() > 4
            || selections.iter().any(|route| {
                [&route.library_id, &route.root_id, &route.drive_id]
                    .iter()
                    .any(|id| id.is_empty() || id.len() > 255 || id.chars().any(char::is_control))
            })
        {
            return Err(refused(refusal::PLAN_ROUTE));
        }
        for selection in &selections {
            app.ensure_facet_enabled(&selection.kind.facet(), "Intake identification")
                .await?;
        }
        let libraries = manageable_libraries(app, actor).await?;
        let drive_roots = app.drive_connections()?.roots().await?;
        let mut routes = Vec::with_capacity(selections.len());
        for selection in selections {
            let facet = selection.kind.facet();
            let library = libraries
                .iter()
                .find(|lib| lib.id == selection.library_id && lib.facet == facet)
                .ok_or_else(|| refused(refusal::PLAN_ROUTE))?;
            let root = library
                .roots
                .iter()
                .find(|root| root.id == selection.root_id)
                .ok_or_else(|| refused(refusal::PLAN_ROUTE))?;
            let drive_root = drive_roots
                .iter()
                .find(|root| root.drive_id == selection.drive_id)
                .ok_or_else(|| refused(refusal::PLAN_ROUTE))?;
            if routes
                .iter()
                .any(|route: &PlanRoute| route.selection.kind == selection.kind)
            {
                return Err(refused(refusal::PLAN_ROUTE));
            }
            routes.push(PlanRoute {
                selection,
                root_path: root.path.clone(),
                drive_folder_id: drive_root.folder_id.clone(),
                naming: app.intake_naming(&facet).await?,
            });
        }
        self.store
            .start(&actor.id, batch, revision, expected_plan_version, routes)
            .await?;
        self.wake.notify_one();
        Ok(())
    }

    pub async fn status(
        &self,
        app: &AppUseCase,
        actor: &User,
        batch: &str,
    ) -> AppResult<Option<PlanStatus>> {
        super::inventory::check_id(batch, refusal::BATCH_NOT_FOUND)?;
        let status = self.store.status(&actor.id, batch).await?;
        if let Some(status) = &status {
            check_library_access(app, actor, &status.routes).await?;
        }
        Ok(status)
    }

    pub async fn resume(
        &self,
        app: &AppUseCase,
        actor: &User,
        batch: &str,
        expected_version: i64,
    ) -> AppResult<()> {
        self.status(app, actor, batch)
            .await?
            .ok_or_else(|| refused(refusal::PLAN_STATE))?;
        self.store
            .resume(&actor.id, batch, expected_version)
            .await?;
        self.wake.notify_one();
        Ok(())
    }

    pub async fn resolve(
        &self,
        app: &AppUseCase,
        actor: &User,
        batch: &str,
        group: &str,
        version: i64,
        resolution: GroupResolution,
    ) -> AppResult<()> {
        let has_correction = resolution.season.is_some()
            || resolution.title_id.is_some()
            || resolution.kind.is_some();
        if resolution.keep == has_correction {
            return Err(refused(refusal::GROUP_RESOLUTION));
        }
        check_group_id(group)?;
        let status = self
            .status(app, actor, batch)
            .await?
            .ok_or_else(|| refused(refusal::PLAN_STATE))?;
        if let Some(kind) = resolution.kind {
            if !status
                .routes
                .iter()
                .any(|route| route.selection.kind == kind)
            {
                return Err(refused(refusal::GROUP_RESOLUTION));
            }
            app.ensure_facet_enabled(&kind.facet(), "Intake identification")
                .await?;
        }
        if let Some(id) = &resolution.title_id {
            if id.len() > 255 || id.is_empty() {
                return Err(refused(refusal::GROUP_RESOLUTION));
            }
            let titles = app
                .services
                .catalog
                .titles
                .get_by_ids(std::slice::from_ref(id))
                .await?;
            if !titles.iter().any(|title| {
                status.routes.iter().any(|route| {
                    title.library_id == route.selection.library_id
                        && title.root_folder_id == route.selection.root_id
                        && title.facet == route.selection.kind.facet()
                        && resolution
                            .kind
                            .is_none_or(|kind| kind == route.selection.kind)
                })
            }) {
                return Err(refused(refusal::GROUP_RESOLUTION));
            }
        }
        self.store
            .resolve(&actor.id, batch, group, version, resolution)
            .await?;
        self.wake.notify_one();
        Ok(())
    }

    async fn ready(&self, app: &AppUseCase, actor: &User, batch: &str) -> AppResult<PlanStatus> {
        let status = self
            .status(app, actor, batch)
            .await?
            .ok_or_else(|| refused(refusal::PLAN_STATE))?;
        if status.state != PlanState::Ready {
            return Err(refused(refusal::PLAN_STATE));
        }
        Ok(status)
    }

    pub async fn counts(
        &self,
        app: &AppUseCase,
        actor: &User,
        batch: &str,
    ) -> AppResult<Vec<(PlanDecision, i64)>> {
        self.ready(app, actor, batch).await?;
        let mut counts: std::collections::HashMap<_, _> =
            self.store.counts(batch).await?.into_iter().collect();
        Ok(PlanDecision::ALL
            .into_iter()
            .map(|decision| (decision, counts.remove(&decision).unwrap_or(0)))
            .collect())
    }

    pub async fn groups(
        &self,
        app: &AppUseCase,
        actor: &User,
        batch: &str,
        after: Option<&str>,
        first: u32,
    ) -> AppResult<InventoryList<PlanGroup>> {
        let status = self.ready(app, actor, batch).await?;
        let scope = format!("{batch}:{}:groups:", status.version);
        let sequence = page_after(&scope, after, first)?;
        let groups = self.store.groups(batch, sequence, first + 1).await?;
        Ok(page(groups, first, &scope, |group| group.sequence))
    }

    pub async fn items(
        &self,
        app: &AppUseCase,
        actor: &User,
        batch: &str,
        group: &str,
        after: Option<&str>,
        first: u32,
    ) -> AppResult<InventoryList<PlannedItem>> {
        let status = self.ready(app, actor, batch).await?;
        check_group_id(group)?;
        let scope = format!("{batch}:{}:items:{group}:", status.version);
        let sequence = page_after(&scope, after, first)?;
        let items = self.store.items(batch, group, sequence, first + 1).await?;
        Ok(page(items, first, &scope, |item| item.file.sequence))
    }

    pub async fn run(&self, app: &AppUseCase, shutdown: CancellationToken) {
        run_worker(
            &self.wake,
            shutdown,
            &PlanSteps {
                identification: self,
                app,
            },
        )
        .await;
    }

    async fn process(&self, app: &AppUseCase, work: &PlanWork) -> AppResult<()> {
        let actor = app
            .services
            .identity
            .users
            .get_by_id(&work.owner_id)
            .await?
            .ok_or_else(|| refused(refusal::PLAN_ROUTE))?;
        if !actor.login_status().is_enabled() {
            return Err(refused(refusal::PLAN_ROUTE));
        }
        let actor = app.attach_user_authorization(actor).await?;
        app.require_app_permission(&actor, AppPermission::ManageSystemSettings)
            .await?;
        check_library_access(app, &actor, &work.routes).await?;
        match work.phase {
            PlanPhase::Reset => self.store.reset_page(work).await,
            PlanPhase::Discover => self.store.discover_page(work).await,
            PlanPhase::Replay => {
                let disabled = app.disabled_facets().await?;
                self.store.replay_page(work, &disabled).await
            }
            PlanPhase::Classify => {
                let disabled = app.disabled_facets().await?;
                let files = self.store.observed(work).await?;
                let plan = classify_page(app, self, work, &disabled, files).await?;
                self.store.save(work, plan).await
            }
        }
    }
}

const MAX_CHECKPOINT_FAILURES: u8 = 8;

/// What the worker loop drives. A trait rather than async closures, whose
/// futures cannot be shown to be `Send` for the spawned worker.
#[async_trait]
trait WorkerSteps: Sync {
    async fn next_work(&self, deferred: &[String]) -> AppResult<Option<PlanWork>>;
    async fn process(&self, work: &PlanWork) -> AppResult<()>;
    async fn fail(&self, work: &PlanWork, reason: &'static str) -> AppResult<()>;
}

struct PlanSteps<'a> {
    identification: &'a Identification,
    app: &'a AppUseCase,
}

#[async_trait]
impl WorkerSteps for PlanSteps<'_> {
    async fn next_work(&self, deferred: &[String]) -> AppResult<Option<PlanWork>> {
        self.identification.store.work(deferred).await
    }

    async fn process(&self, work: &PlanWork) -> AppResult<()> {
        self.identification.process(self.app, work).await
    }

    async fn fail(&self, work: &PlanWork, reason: &'static str) -> AppResult<()> {
        self.identification.store.fail(work, reason).await
    }
}

async fn run_worker(wake: &Notify, shutdown: CancellationToken, steps: &impl WorkerSteps) {
    let mut retrying: HashMap<String, CheckpointRetry> = HashMap::new();
    let mut queue_retry = RetryDelay::default();
    loop {
        let now = Instant::now();
        let deferred: Vec<_> = retrying
            .iter()
            .filter(|(_, retry)| retry.at > now)
            .map(|(batch, _)| batch.clone())
            .collect();
        let result = tokio::select! {
            _ = shutdown.cancelled() => return,
            result = steps.next_work(&deferred) => result,
        };
        let work = match result {
            Ok(work) => {
                queue_retry = RetryDelay::default();
                work
            }
            Err(_) => {
                let delay = queue_retry.next();
                tracing::warn!(
                    ?delay,
                    "intake identification could not read the pending queue"
                );
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = tokio::time::sleep(delay) => {},
                }
                continue;
            }
        };
        let Some(work) = work else {
            // A due checkpoint with no eligible plan has disappeared or expired.
            retrying.retain(|_, retry| retry.at > now);
            let next_retry = retrying.values().map(|retry| retry.at).min();
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = wake.notified() => {},
                _ = async {
                    match next_retry {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {},
            }
            continue;
        };
        let checkpoint = (work.version, work.phase, work.cursor);
        let mut retry = retrying
            .remove(&work.batch_id)
            .filter(|retry| retry.checkpoint == checkpoint)
            .unwrap_or_else(|| CheckpointRetry::new(checkpoint));
        if retry.terminal.is_none() {
            let result = tokio::select! {
                _ = shutdown.cancelled() => return,
                result = steps.process(&work) => result,
            };
            let Err(error) = result else {
                continue;
            };
            retry.failures += 1;
            retry.terminal = definitive_refusal(&error).or_else(|| {
                (retry.failures >= MAX_CHECKPOINT_FAILURES).then_some(refusal::PLAN_FAILED)
            });
        }
        if let Some(reason) = retry.terminal {
            let result = tokio::select! {
                _ = shutdown.cancelled() => return,
                result = steps.fail(&work, reason) => result,
            };
            if result.is_ok() {
                tracing::warn!(reason, batch = %work.batch_id, "intake identification stopped");
                continue;
            }
        }
        let delay = retry.delay.next();
        retry.at = Instant::now() + delay;
        tracing::warn!(
            ?delay, batch = %work.batch_id, failures = retry.failures,
            "intake identification will retry its current checkpoint"
        );
        retrying.insert(work.batch_id, retry);
    }
}

struct CheckpointRetry {
    checkpoint: (i64, PlanPhase, i64),
    failures: u8,
    terminal: Option<&'static str>,
    delay: RetryDelay,
    at: Instant,
}

impl CheckpointRetry {
    fn new(checkpoint: (i64, PlanPhase, i64)) -> Self {
        Self {
            checkpoint,
            failures: 0,
            terminal: None,
            delay: RetryDelay::default(),
            at: Instant::now(),
        }
    }
}

#[derive(Default)]
struct RetryDelay(Duration);

impl RetryDelay {
    fn next(&mut self) -> Duration {
        self.0 = (self.0 * 2).clamp(Duration::from_secs(1), Duration::from_secs(30));
        self.0
    }
}

fn definitive_refusal(error: &AppError) -> Option<&'static str> {
    match error {
        // Lost access stops the plan under the one reason that can be resumed
        // once the owner's permission is back.
        AppError::Unauthorized(_) | AppError::UnauthorizedReason { .. } => {
            Some(refusal::PLAN_ROUTE)
        }
        AppError::ValidationRefused { reason, .. } if *reason == refusal::PLAN_ROUTE => {
            Some(refusal::PLAN_ROUTE)
        }
        _ => None,
    }
}

async fn manageable_libraries(
    app: &AppUseCase,
    actor: &User,
) -> AppResult<Vec<scryer_domain::Library>> {
    app.list_libraries_for_permission(actor, None, LibraryPermission::ManageLibrary)
        .await
}

pub(super) async fn check_library_access(
    app: &AppUseCase,
    actor: &User,
    routes: &[PlanRoute],
) -> AppResult<()> {
    let ids = app
        .authorized_library_ids(actor, None, LibraryPermission::ManageLibrary)
        .await?;
    if routes
        .iter()
        .all(|route| ids.contains(&route.selection.library_id))
    {
        return Ok(());
    }
    Err(refused(refusal::PLAN_ROUTE))
}

fn refused(reason: &'static str) -> AppError {
    refusal::refused(reason, None, None)
}

pub(super) fn check_group_id(id: &str) -> AppResult<()> {
    if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(refused(refusal::GROUP_NOT_FOUND))
    }
}

pub(super) fn page_after(scope: &str, after: Option<&str>, first: u32) -> AppResult<i64> {
    super::inventory::check_first(first)?;
    after.map_or(Ok(0), |cursor| {
        cursor
            .strip_prefix(scope)
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|n| (1..=super::INVENTORY_LIMIT).contains(n))
            .ok_or_else(|| refused(refusal::CURSOR_INVALID))
    })
}

pub(super) fn page<T>(
    mut items: Vec<T>,
    first: u32,
    scope: &str,
    sequence: impl Fn(&T) -> i64,
) -> InventoryList<T> {
    let more = items.len() > first as usize;
    items.truncate(first as usize);
    InventoryList {
        next_cursor: items
            .last()
            .filter(|_| more)
            .map(|last| format!("{scope}{}", sequence(last))),
        items,
    }
}

#[cfg(test)]
mod tests;
