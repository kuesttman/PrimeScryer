//! Materializes operator review pages. The Drive boundary only exposes reads.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_domain::User;
use scryer_google_drive::{DriveItem, DriveItemKind, FolderPage};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use unicode_normalization::UnicodeNormalization;

use super::identification::{
    ExistingPair, PlanDecision, PlanDestination, PlanDetails, PlanGroup, PlanRoute, check_group_id,
    check_library_access, page, page_after, valid_md5,
};
use super::{INVENTORY_PAGE, InventoryList, InventorySnapshot, MAX_DEPTH, refusal};
use crate::drive_connections::{DriveConnections, ports::DriveResult, refusal as drive_refusal};
use crate::{AppError, AppResult, AppUseCase};

pub const DOWNLOADS: &str = "Downloads";
pub const DISCARDS: &str = "Descartados";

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
    Stale,
    Failed,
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
}

#[derive(Clone)]
pub struct Work {
    pub review: Review,
    pub cursor: i64,
    pub context: ReviewContext,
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
    pub survivor_stays: bool,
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
    fn from_item(item: &DriveItem, path: String) -> Self {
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

    fn matches(&self, item: &DriveItem) -> bool {
        let actual = Self::from_item(item, String::new());
        self.id == actual.id
            && self.name == actual.name
            && self.parent_id.is_some()
            && self.parent_id == actual.parent_id
            && self.mime_type.as_ref().is_some_and(|mime| !mime.is_empty())
            && self.mime_type == actual.mime_type
            && item.version.is_some_and(|v| v > 0 && v < u64::MAX)
            && self.version == actual.version
            && self.fingerprint().is_some()
            && self.fingerprint() == actual.fingerprint()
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

#[async_trait]
pub trait ReviewRepository: Send + Sync {
    async fn start(&self, request: Request, now: DateTime<Utc>) -> AppResult<Review>;
    async fn get(&self, owner: &str, id: &str, now: DateTime<Utc>) -> AppResult<Work>;
    async fn next(&self, now: DateTime<Utc>) -> AppResult<Option<Work>>;
    async fn candidates(&self, work: &Work) -> AppResult<Vec<Candidate>>;
    async fn save(
        &self,
        work: Work,
        items: Vec<(PlanGroup, Item, Option<String>)>,
        now: DateTime<Utc>,
    ) -> AppResult<()>;
    async fn groups(&self, id: &str, after: i64, first: u32) -> AppResult<Vec<Group>>;
    async fn items(&self, id: &str, group: &str, after: i64, first: u32) -> AppResult<Vec<Item>>;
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
}

pub struct ExecutionReview {
    store: std::sync::Arc<dyn ReviewRepository>,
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
        self.wake.notify_one();
        Ok(review)
    }

    pub async fn get(&self, app: &AppUseCase, actor: &User, id: &str) -> AppResult<Review> {
        super::inventory::check_id(id, refusal::EXEC_REVIEW_NOT_FOUND)?;
        let work = self
            .store
            .get(&actor.id, id, app.drive_connections()?.intake_now())
            .await?;
        check_library_access(app, actor, &work.context.routes).await?;
        Ok(work.review)
    }

    async fn ready(&self, app: &AppUseCase, actor: &User, id: &str) -> AppResult<()> {
        match self.get(app, actor, id).await?.state {
            State::Ready => Ok(()),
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
        let Some(mut work) = self.store.next(drive.intake_now()).await? else {
            return Ok(false);
        };
        let candidates = if work.review.state == State::Stale {
            vec![]
        } else {
            self.store.candidates(&work).await?
        };
        let reader = if candidates
            .iter()
            .any(|row| row.decision == PlanDecision::Identical)
        {
            match drive.review_reader(&work.context.inventory).await {
                Ok(reader) => Some(reader),
                Err(error) => match error.validation_reason() {
                    Some(drive_refusal::CREDENTIAL_CHANGED | refusal::ANCHOR_UNUSABLE) => {
                        work.review.state = State::Stale;
                        self.store.save(work, vec![], drive.intake_now()).await?;
                        return Ok(true);
                    }
                    Some(_) => None,
                    None => return Err(error),
                },
            }
        } else {
            None
        };
        let mut reads = reader
            .as_ref()
            .map(|reader| Reads::new(reader, &work.context));
        let mut items = Vec::with_capacity(candidates.len());
        let page_started = tokio::time::Instant::now();
        for candidate in candidates {
            if !items.is_empty() && page_started.elapsed() >= super::PAGE_BUDGET / 2 {
                break;
            }
            items.push(materialize(&work.context, reads.as_mut(), candidate).await);
        }
        drop(reads);
        if reader.is_some()
            && let Err(error) = drive.check_inventory_binding(&work.context.inventory).await
        {
            match error.validation_reason() {
                Some(drive_refusal::CREDENTIAL_CHANGED | refusal::ANCHOR_UNUSABLE) => {
                    work.review.state = State::Stale;
                }
                _ => return Err(error),
            }
        }
        self.store.save(work, items, drive.intake_now()).await?;
        Ok(true)
    }

    pub async fn run(&self, drive: &DriveConnections, shutdown: CancellationToken) {
        loop {
            match tokio::select! {
                _ = shutdown.cancelled() => return,
                result = self.step(drive) => result,
            } {
                Ok(true) => {}
                Ok(false) => tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = self.wake.notified() => {},
                },
                Err(error) => {
                    tracing::warn!(%error, "intake execution review checkpoint failed");
                    tokio::select! {
                        _ = shutdown.cancelled() => return,
                        _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {},
                    }
                }
            }
        }
    }
}

fn refused(code: &'static str) -> AppError {
    refusal::refused(code, None, None)
}

#[derive(Debug)]
struct Block(&'static str);

struct Reads<'a> {
    drive: &'a dyn ReviewDrive,
    context: &'a ReviewContext,
    folders: HashMap<String, DriveItem>,
    listings: HashMap<String, HashMap<String, Vec<DriveItem>>>,
}

fn single_parent(item: &DriveItem) -> Option<&str> {
    match item.parents.as_slice() {
        [parent] => Some(parent),
        _ => None,
    }
}

impl<'a> Reads<'a> {
    fn new(drive: &'a dyn ReviewDrive, context: &'a ReviewContext) -> Self {
        Self {
            drive,
            context,
            folders: HashMap::new(),
            listings: HashMap::new(),
        }
    }

    async fn get(&self, id: &str, kind: DriveItemKind) -> Result<DriveItem, Block> {
        let item = self
            .drive
            .item(id)
            .await
            .map_err(|_| Block(refusal::EXEC_DRIVE_READ))?;
        let drive = &self.context.inventory.source.drive_id;
        if item.id != id
            || item.trashed
            || item.kind() != kind
            || (item.drive_id.as_ref() != Some(drive)
                && !(id == drive.as_str() && item.drive_id.is_none()))
        {
            return Err(Block(refusal::EVIDENCE_MISSING));
        }
        Ok(item)
    }

    async fn folder(&mut self, id: &str) -> Result<DriveItem, Block> {
        if let Some(folder) = self.folders.get(id) {
            return Ok(folder.clone());
        }
        let folder = self.get(id, DriveItemKind::Folder).await?;
        if self.folders.len() == 256 {
            self.folders.clear();
        }
        self.folders.insert(id.into(), folder.clone());
        Ok(folder)
    }

    async fn chain(&mut self, id: &str) -> Result<Vec<DriveItem>, Block> {
        let mut folders = Vec::new();
        let mut seen = HashSet::new();
        let mut next = id.to_owned();
        for _ in 0..=MAX_DEPTH {
            if !seen.insert(next.clone()) {
                break;
            }
            let folder = self.folder(&next).await?;
            let root = folder.id == self.context.inventory.source.drive_id;
            let parent = single_parent(&folder).map(str::to_owned);
            folders.push(folder);
            if root {
                return Ok(folders);
            }
            next = parent.ok_or(Block(refusal::EVIDENCE_MISSING))?;
        }
        Err(Block(refusal::EVIDENCE_MISSING))
    }

    async fn child(&mut self, parent: &DriveItem, name: &str) -> Result<Option<DriveItem>, Block> {
        if !self.listings.contains_key(&parent.id) {
            let mut names = HashMap::<String, Vec<DriveItem>>::new();
            let mut seen = HashSet::new();
            let mut after = None;
            for _ in 0..10 {
                let page = self
                    .drive
                    .children(parent, after.as_deref())
                    .await
                    .map_err(|_| Block(refusal::EXEC_DRIVE_READ))?;
                if page.items.len() > INVENTORY_PAGE as usize {
                    return Err(Block(refusal::EXEC_DRIVE_READ));
                }
                for item in page.items {
                    if item.trashed
                        || item.drive_id.as_ref() != Some(&self.context.inventory.source.drive_id)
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
                    if self.listings.len() == 8 {
                        self.listings.clear();
                    }
                    self.listings.insert(parent.id.clone(), names);
                    break;
                };
                if token.is_empty()
                    || token.len() > super::MAX_TOKEN_BYTES
                    || !seen.insert(token.clone())
                {
                    break;
                }
                after = Some(token);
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

fn archive_segments(candidate: &Candidate) -> Option<[String; 4]> {
    let title: String = candidate.details.title.as_ref()?.nfc().collect();
    let valid =
        |name: &str| !name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\0']);
    if !valid(&title) || !valid(&candidate.before.name) {
        return None;
    }
    let season = candidate
        .details
        .season
        .map_or_else(|| "Filme".into(), |n| format!("Temporada {n}"));
    Some([DOWNLOADS.into(), DISCARDS.into(), title, season])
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

async fn inspect(
    reads: &mut Reads<'_>,
    candidate: &Candidate,
    snapshot: &mut Snapshot,
    segments: &[String],
) -> Result<(), Block> {
    let source = &reads.context.inventory.source;
    if source.folder_id == source.drive_id {
        return Err(Block(refusal::EXEC_AREA_OVERLAP));
    }
    let survivor_id = candidate
        .details
        .pair
        .as_ref()
        .and_then(|pair| pair.drive_file_id.as_deref())
        .filter(|id| *id != candidate.before.id.as_str())
        .ok_or(Block(refusal::EXEC_SURVIVOR_UNSAFE))?;
    // Never substitute a current version for the inventory's evidence.
    let live = reads.get(&candidate.before.id, DriveItemKind::File).await?;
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
        || source_chain.iter().any(|folder| {
            reads.context.routes.iter().any(|route| {
                route.selection.drive_id == source.drive_id && route.drive_folder_id == folder.id
            })
        })
    {
        return Err(Block(refusal::EXEC_AREA_OVERLAP));
    }
    let survivor = reads
        .get(survivor_id, DriveItemKind::File)
        .await
        .map_err(|_| Block(refusal::EXEC_SURVIVOR_UNSAFE))?;
    let survivor_chain = reads
        .chain(single_parent(&survivor).ok_or(Block(refusal::EXEC_SURVIVOR_UNSAFE))?)
        .await
        .map_err(|_| Block(refusal::EXEC_SURVIVOR_UNSAFE))?;
    let survivor_path = survivor_chain
        .iter()
        .rev()
        .skip(1)
        .map(|folder| folder.name.as_str())
        .chain([survivor.name.as_str()])
        .collect::<Vec<_>>()
        .join("/");
    let proof = Proof::from_item(&survivor, survivor_path);
    if proof.fingerprint() != candidate.before.fingerprint()
        || survivor.version.is_none_or(|v| v == 0)
        || (!candidate.survivor_stays
            && survivor_chain
                .iter()
                .any(|folder| folder.id == source.folder_id))
    {
        return Err(Block(refusal::EXEC_SURVIVOR_UNSAFE));
    }
    snapshot.survivor = Some(proof);

    let drive_root = reads.folder(&source.drive_id).await?;
    snapshot.destination_anchor_id = Some(drive_root.id.clone());
    let mut parent = Some(drive_root);
    let mut inside_root = source.root_id == source.drive_id;
    for (index, name) in segments.iter().enumerate() {
        let child = if let Some(parent) = &parent {
            reads.child(parent, name).await?
        } else {
            None
        };
        parent = if let Some(child) = child {
            if child.kind() != DriveItemKind::Folder {
                return Err(Block(refusal::PLAN_DESTINATION_CONFLICT));
            }
            let folder = reads.folder(&child.id).await?;
            if folder.name != child.name || folder.parents != child.parents {
                return Err(Block(refusal::PLAN_DESTINATION_CONFLICT));
            }
            inside_root |= folder.id == source.root_id;
            if folder.id == source.folder_id
                || (index >= 1 && source_chain.iter().any(|ancestor| ancestor.id == folder.id))
                || reads.context.routes.iter().any(|route| {
                    route.selection.drive_id == source.drive_id
                        && route.drive_folder_id == folder.id
                })
            {
                return Err(Block(refusal::EXEC_AREA_OVERLAP));
            }
            Some(folder)
        } else {
            if !inside_root {
                return Err(Block(refusal::EXEC_DESTINATION_MISSING));
            }
            None
        };
        snapshot.folders.push(Segment {
            name: name.clone(),
            id: parent.as_ref().map(|folder| folder.id.clone()),
        });
    }
    if !inside_root {
        return Err(Block(refusal::EXEC_DESTINATION_MISSING));
    }
    if let Some(parent) = parent
        && reads
            .child(&parent, &candidate.before.name)
            .await?
            .is_some()
    {
        return Err(Block(refusal::PLAN_DESTINATION_CONFLICT));
    }
    Ok(())
}

async fn materialize(
    context: &ReviewContext,
    reads: Option<&mut Reads<'_>>,
    candidate: Candidate,
) -> (PlanGroup, Item, Option<String>) {
    let mut snapshot = Snapshot::new(&candidate);
    let mut destination_key = None;
    let (action, reason) = match candidate.decision {
        PlanDecision::Keep | PlanDecision::AlreadyPresent => (Action::Keep, Some(candidate.reason)),
        PlanDecision::Identical => {
            let outcome = match archive_segments(&candidate) {
                None => Err(Block(refusal::EVIDENCE_MISSING)),
                Some(segments) => {
                    let path = format!("{}/{}", segments.join("/"), candidate.before.name);
                    snapshot.destination_path = Some(path.clone());
                    match reads {
                        Some(reads) => {
                            let result = inspect(reads, &candidate, &mut snapshot, &segments).await;
                            if result.is_ok() {
                                destination_key = Some(path.nfc().collect());
                            }
                            result
                        }
                        None => Err(Block(refusal::EXEC_DRIVE_READ)),
                    }
                }
            };
            (
                Action::ArchiveIdentical,
                outcome.err().map(|block| block.0.into()),
            )
        }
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
    (
        candidate.group,
        Item {
            sequence: candidate.sequence,
            action,
            snapshot,
            reason,
        },
        destination_key,
    )
}

#[cfg(test)]
mod tests;
