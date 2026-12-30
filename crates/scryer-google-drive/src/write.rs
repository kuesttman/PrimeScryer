//! Restricted metadata writes using persisted IDs and independently read proofs.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::{Method, header};
use serde_json::json;
use unicode_normalization::UnicodeNormalization;

use super::{
    Attempt, DriveClient, DriveClientConfig, DriveReadBudget, DriveScope, Environment,
    MAX_PAGE_SIZE, REQUEST_TIMEOUT, checked_id,
};
use crate::ServiceAccountCredential;
use crate::error::{DriveError, Failure, Source, codes, write_codes};
use crate::model::{DriveItem, DriveItemKind, FOLDER_MIME_TYPE};
use crate::proof::ProofReads;

const MAX_DEPTH: usize = 128;
const MAX_NAME_PAGES: usize = 10;
const MIN_WRITE_INTERVAL: Duration = Duration::from_millis(250);
const PROOF_BUDGET: Duration = Duration::from_secs(60);
const PROOF_FIELDS: &str = "id,name,mimeType,size,md5Checksum,parents,trashed,driveId,version,\
capabilities(canCopy,canRename,canMoveItemWithinDrive)";
const MOVE_RECEIPT_LIFETIME: Duration = Duration::from_secs(15);
const DESTINATION_FIELDS: &str = "id,name,mimeType,parents,trashed,driveId,\
capabilities(canAddChildren,canListChildren)";
const ANCESTOR_FIELDS: &str = "id,name,mimeType,parents,trashed,driveId";

/// A shared-drive folder authorized by the connection configuration.
pub struct DriveWriteRoot {
    pub drive_id: String,
    pub folder_id: String,
}

/// Evidence persisted with the intent. Only the configured root may be
/// used without a known parent. Binary files require both size and MD5.
pub struct DriveWriteSnapshot {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub drive_id: String,
    pub mime_type: String,
    pub size: Option<u64>,
    pub md5: Option<String>,
    pub version: u64,
}

/// Identity of the destination folder, independent of changes to its children.
pub struct DriveWriteParent {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub drive_id: String,
}

pub struct DriveWriteDestination {
    pub parent: DriveWriteParent,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveWriteOutcome {
    AppliedAndConfirmed,
    AlreadyInDesiredState,
    /// The effect was proved. Pause because another item shares the name.
    AppliedWithDuplicateName {
        code: &'static str,
    },
    /// The request was sent and its effect is unproved. Keep the intent pending.
    AwaitingConfirmation {
        code: &'static str,
    },
    /// The caller must pause. A side effect may have happened.
    Diverged {
        reason: Option<&'static str>,
    },
    /// This call did not dispatch a mutation or Drive definitively rejected it.
    /// This call left the previous state intact.
    Refused {
        code: &'static str,
        retry_after: Option<Duration>,
    },
}

impl DriveWriteOutcome {
    pub(crate) fn refused(code: &'static str) -> Self {
        Self::Refused {
            code,
            retry_after: None,
        }
    }

    fn confirmed(occupied: bool, success: Self) -> Self {
        if occupied {
            Self::AppliedWithDuplicateName {
                code: write_codes::DRIVE_WRITE_APPLIED_NAME_DUPLICATE,
            }
        } else {
            success
        }
    }
}

impl From<DriveError> for DriveWriteOutcome {
    fn from(error: DriveError) -> Self {
        if matches!(error, DriveError::RateLimited { .. }) {
            return Self::Refused {
                code: error.code(),
                retry_after: Some(Duration::from_secs(1)),
            };
        }
        Self::refused(error.code())
    }
}

type Outcome = DriveWriteOutcome;
type Proof<T> = Result<T, Outcome>;
const DIVERGED: Outcome = Outcome::Diverged { reason: None };

/// The journal caller supplies already generated IDs and the last verified
/// metadata. A new intent must be persisted before calling this port.
/// `AwaitingConfirmation` permits only replaying the same intent with the same
/// IDs. Keep it pending: cancellation and replanning require a resolved effect.
/// A refusal on a later call leaves any earlier unproved dispatch pending.
/// Drive v3 has no atomic precondition between the last source read and dispatch,
/// so the post-write proof reports detectable source changes as `Diverged`.
#[async_trait::async_trait]
pub trait DriveWrite: Send + Sync {
    async fn create_folder(
        &self,
        generated_id: &str,
        destination: &DriveWriteDestination,
    ) -> DriveWriteOutcome;
    async fn copy_file(
        &self,
        source: &DriveWriteSnapshot,
        generated_id: &str,
        destination: &DriveWriteDestination,
    ) -> DriveWriteOutcome;
    async fn move_and_rename(
        &self,
        source: &DriveWriteSnapshot,
        destination: &DriveWriteDestination,
    ) -> DriveWriteOutcome;
}

#[derive(Clone, Copy)]
enum Change<'a> {
    Create(&'a str),
    Copy(&'a DriveWriteSnapshot, &'a str),
    Move(&'a DriveWriteSnapshot),
}

impl<'a> Change<'a> {
    fn id(self) -> &'a str {
        match self {
            Self::Create(id) | Self::Copy(_, id) => id,
            Self::Move(source) => &source.id,
        }
    }

    fn source(self) -> Option<&'a DriveWriteSnapshot> {
        match self {
            Self::Create(_) => None,
            Self::Copy(source, _) | Self::Move(source) => Some(source),
        }
    }

    fn desired(self, item: &DriveItem, destination: &DriveWriteDestination) -> bool {
        self.desired_state(item, destination)
            && item.version.is_some_and(|version| match self {
                // A combined move and rename adds one version, and Drive advances
                // it again on its own seconds later. Any later version is this
                // move: `desired_state` already pins the ID, parent and content.
                Self::Move(source) => version > source.version,
                // Drive can advance a new copy's version from 1 to 2 or 3.
                // Its generated ID and metadata prove it across those revisions.
                _ => version > 0,
            })
    }

    fn desired_state(self, item: &DriveItem, destination: &DriveWriteDestination) -> bool {
        item.id == self.id()
            && !item.trashed
            && item.name == destination.name
            && item.drive_id.as_deref() == Some(destination.parent.drive_id.as_str())
            && sole_parent(item) == Some(destination.parent.id.as_str())
            && match self.source() {
                Some(source) => source.same_content(item),
                None => {
                    item.kind() == DriveItemKind::Folder
                        && item.size.is_none()
                        && item.md5.is_none()
                }
            }
    }

    fn previous(self, target: Option<&DriveItem>) -> bool {
        match self {
            Self::Move(source) => target.is_some_and(|item| source.matches(item)),
            _ => target.is_none(),
        }
    }
}

impl DriveWriteSnapshot {
    fn matches(&self, item: &DriveItem) -> bool {
        item.version == Some(self.version)
            && !item.trashed
            && item.id == self.id
            && item.name == self.name
            && item.drive_id.as_deref() == Some(self.drive_id.as_str())
            && item.parents.len() <= 1
            && sole_parent(item) == self.parent_id.as_deref()
            && self.same_content(item)
    }

    fn same_content(&self, item: &DriveItem) -> bool {
        item.mime_type == self.mime_type && item.size == self.size && item.md5 == self.md5
    }
}

impl DriveWriteParent {
    fn matches(&self, item: &DriveItem) -> bool {
        !item.trashed
            && item.kind() == DriveItemKind::Folder
            && item.id == self.id
            && item.name == self.name
            && item.drive_id.as_deref() == Some(self.drive_id.as_str())
            && item.parents.len() <= 1
            && sole_parent(item) == self.parent_id.as_deref()
    }
}

/// Holds separate clients for proof reads and mutations. Service accounts
/// use distinct scopes; OAuth clients use the scope of their consent.
/// Pacing and serialization are per instance. Use one writer per account.
pub struct DriveWriter {
    reader: DriveClient,
    writer: DriveClient,
    roots: Vec<DriveWriteRoot>,
    pace: tokio::sync::Mutex<Pace>,
}

#[derive(Default)]
struct FolderProof<'a> {
    destination: Option<&'a str>,
    items: ProofReads<String, DriveItem, DriveError>,
}

impl<'a> FolderProof<'a> {
    fn new(destination: &'a str) -> Self {
        Self {
            destination: Some(destination),
            items: ProofReads::default(),
        }
    }

    async fn read(&self, reader: &DriveClient, id: &str) -> Proof<Option<DriveItem>> {
        let fields = if Some(id) == self.destination {
            DESTINATION_FIELDS
        } else {
            ANCESTOR_FIELDS
        };
        match self
            .items
            .read(id.to_owned(), reader.item_with_fields(id, fields, None))
            .await
        {
            Ok(item) => Ok(Some(item)),
            Err(DriveError::ItemNotFound) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

#[derive(Default)]
struct Pace {
    last: Option<Instant>,
    delay: Duration,
    failures: u32,
}

enum Reply {
    Confirm,
    ExistingId,
    Uncertain,
}

enum Prepared {
    Request(reqwest::RequestBuilder),
    Complete(Outcome),
}

/// Single-use proof with reserved HTTP capacity. No mutex spans preflight,
/// the durable checkpoint or the response.
pub struct PreparedDriveMove<'a> {
    writer: &'a DriveWriter,
    slot: super::RequestSlot<'a>,
    request: reqwest::RequestBuilder,
    expires_at: tokio::time::Instant,
    create_folder: bool,
}

/// The transport's disposition of a single attempt, before a proof read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveMoveDispatch {
    NotSent,
    Expired,
    Accepted,
    Rejected(DriveWriteOutcome),
    Uncertain,
}

/// A successful metadata read against the two states of a move intent.
#[derive(Debug)]
pub enum DriveMoveInspection {
    Before(DriveItem),
    After(DriveItem),
    Diverged(DriveItem),
}

impl PreparedDriveMove<'_> {
    /// Reserve the last third of the receipt for the journal and dispatch.
    pub fn recheck_deadline(&self) -> tokio::time::Instant {
        self.expires_at - MOVE_RECEIPT_LIFETIME / 3
    }

    /// Sends once after the caller commits its checkpoint. The receipt is
    /// single-use. A successful response still requires independent proof.
    pub async fn dispatch(self) -> DriveMoveDispatch {
        self.dispatch_guarded(()).await
    }

    /// Consume the control guard only after handing the mutation to HTTP.
    pub async fn dispatch_guarded(self, guard: impl Send) -> DriveMoveDispatch {
        let Self {
            writer,
            slot,
            request,
            expires_at,
            create_folder,
        } = self;
        if tokio::time::Instant::now() >= expires_at {
            return DriveMoveDispatch::Expired;
        }
        if let Some(delay) = writer.quota_remaining() {
            return DriveMoveDispatch::Rejected(limited(delay));
        }
        slot.sent();
        let client = &writer.writer;
        let attempt = client
            .send_guarded::<serde::de::IgnoredAny>(
                request,
                REQUEST_TIMEOUT,
                Source::Mutation,
                guard,
            )
            .await;
        if matches!(attempt, Err(Attempt::Answered { status: 401, .. })) {
            client.token.lock().await.current = None;
        }
        if matches!(attempt, Err(Attempt::Retired)) {
            return DriveMoveDispatch::NotSent;
        }
        let mut pace = Pace {
            failures: client.read_budget.traffic().quota_failures,
            ..Default::default()
        };
        let reply = writer.interpret(attempt, &mut pace);
        if let Err(Outcome::Refused {
            code: codes::DRIVE_RATE_LIMITED,
            ..
        }) = reply
        {
            client.read_budget.throttle(&client.environment, pace.delay);
            client.read_budget.traffic().quota_failures = pace.failures;
        } else {
            let mut traffic = client.read_budget.traffic();
            if traffic.remaining().is_zero() {
                traffic.quota_failures = 0;
            }
        }
        match reply {
            Ok(Reply::Confirm) => DriveMoveDispatch::Accepted,
            Ok(Reply::ExistingId) if create_folder => DriveMoveDispatch::Accepted,
            Ok(Reply::Uncertain | Reply::ExistingId) => DriveMoveDispatch::Uncertain,
            Err(outcome) => DriveMoveDispatch::Rejected(outcome),
        }
    }
}

impl DriveClient {
    /// Reads only the moved file by ID. An error leaves the outcome unproved.
    /// An exact after state is attributable only after a possible dispatch.
    pub async fn inspect_move(
        &self,
        source: &DriveWriteSnapshot,
        to: &DriveWriteDestination,
    ) -> Result<DriveMoveInspection, DriveError> {
        if source.drive_id != to.parent.drive_id || source.parent_id.is_none() {
            return Err(DriveError::RequestInvalid);
        }
        let item = self
            .item_with_fields(&source.id, PROOF_FIELDS, None)
            .await?;
        Ok(if source.matches(&item) {
            DriveMoveInspection::Before(item)
        } else if Change::Move(source).desired(&item, to) {
            DriveMoveInspection::After(item)
        } else {
            DriveMoveInspection::Diverged(item)
        })
    }
}

impl DriveWriter {
    /// Share the account's slots even if no regular reader is cached. Keep the
    /// writer's proof client independent so it can confirm a submitted write.
    pub fn with_read_budget(mut self, budget: Arc<DriveReadBudget>) -> Self {
        self.reader = self.reader.with_read_budget(budget.clone());
        self.writer = self.writer.with_read_budget(budget);
        self
    }

    /// Builds a writer only from a stored OAuth credential that granted full Drive access.
    pub fn for_oauth(
        credential: crate::OAuthClient,
        roots: Vec<DriveWriteRoot>,
    ) -> Result<Self, DriveError> {
        if credential.scope() != crate::OAuthScope::Write {
            return Err(DriveError::OAuthScopeMismatch);
        }
        Self::check_roots(&roots)?;
        let reader = DriveClient::for_oauth(credential.clone());
        let mut writer = DriveClient::for_oauth(credential);
        writer.share_read_limit(&reader);
        Ok(Self {
            reader,
            writer,
            roots,
            pace: tokio::sync::Mutex::default(),
        })
    }

    /// Builds a writer for an explicitly authorized service account and roots.
    pub fn for_service_account(
        credential: ServiceAccountCredential,
        roots: Vec<DriveWriteRoot>,
    ) -> Result<Self, DriveError> {
        Self::service_account_in(credential, roots, Environment::official())
    }

    /// Builds the restricted writer against a local Drive test fixture.
    #[cfg(feature = "test-endpoints")]
    pub fn for_service_account_with_endpoints(
        credential: ServiceAccountCredential,
        roots: Vec<DriveWriteRoot>,
        token_url: String,
        api_base_url: String,
    ) -> Result<Self, DriveError> {
        Self::service_account_in(
            credential,
            roots,
            Environment::local(token_url, api_base_url),
        )
    }

    pub(crate) fn service_account_in(
        credential: ServiceAccountCredential,
        roots: Vec<DriveWriteRoot>,
        environment: Environment,
    ) -> Result<Self, DriveError> {
        Self::check_roots(&roots)?;
        let reader_environment = Environment {
            #[cfg(test)]
            before_dispatch: None,
            ..environment.clone()
        };
        let reader = DriveClient::with_environment(
            credential.clone(),
            DriveClientConfig {
                scopes: vec![DriveScope::Readonly],
            },
            reader_environment,
        )?;
        let mut writer = DriveClient::with_environment(
            credential,
            DriveClientConfig {
                scopes: vec![DriveScope::Full],
            },
            environment,
        )?;
        writer.share_read_limit(&reader);
        Ok(Self {
            reader,
            writer,
            roots,
            pace: tokio::sync::Mutex::default(),
        })
    }

    fn check_roots(roots: &[DriveWriteRoot]) -> Result<(), DriveError> {
        if roots.is_empty() {
            return Err(DriveError::RequestInvalid);
        }
        let mut drives = HashSet::new();
        for root in roots {
            checked_id(&root.folder_id)?;
            checked_id(&root.drive_id)?;
            if !drives.insert(&root.drive_id) {
                return Err(DriveError::RequestInvalid);
            }
        }
        Ok(())
    }

    /// Stops further write dispatch. A request handed to the transport may
    /// still settle at Drive. Its confirmation uses the read-only client.
    pub fn retire(&self) {
        self.writer.retire();
    }

    #[cfg(test)]
    pub(crate) async fn authenticate_for_test(&self) -> Result<(), DriveError> {
        self.writer.authenticate().await
    }

    /// Checks one move and obtains a dispatch receipt. Every error here is a
    /// pre-dispatch observation or refusal, even if the destination matched.
    pub async fn prepare_move(
        &self,
        source: &DriveWriteSnapshot,
        to: &DriveWriteDestination,
    ) -> Proof<PreparedDriveMove<'_>> {
        self.prepare_dispatch(Change::Move(source), to).await
    }

    /// Allocates a Drive ID without creating a resource.
    pub async fn generate_folder_id(&self) -> Result<String, DriveError> {
        #[derive(serde::Deserialize)]
        struct GeneratedIds {
            ids: [String; 1],
        }
        let url = self
            .writer
            .url("files/generateIds", &[("count", "1"), ("space", "drive")])?;
        let deadline = self.writer.environment.clock.now() + PROOF_BUDGET;
        let GeneratedIds { ids: [id] } = self.writer.get_json_until(url, Some(deadline)).await?;
        checked_id(&id)?;
        Ok(id)
    }

    /// Prepares a single folder POST. Persist the generated ID before dispatch.
    /// A conflict response requires the caller to prove the same ID by reading it.
    pub async fn prepare_create_folder(
        &self,
        generated_id: &str,
        to: &DriveWriteDestination,
    ) -> Proof<PreparedDriveMove<'_>> {
        self.prepare_dispatch(Change::Create(generated_id), to)
            .await
    }

    pub fn is_retired(&self) -> bool {
        self.writer.is_retired()
    }

    /// For a newly loaded page, observe any outstanding cooldown (including
    /// one set by a reader). Do not hold the dispatch fence during the wait.
    pub async fn wait_for_quota(&self) -> Result<(), DriveWriteOutcome> {
        let pending = {
            let traffic = self.writer.read_budget.traffic();
            traffic
                .quota
                .as_ref()
                .map(|(clock, ..)| (clock.clone(), traffic.remaining()))
        };
        if let Some((clock, delay)) = pending
            && !delay.is_zero()
        {
            if delay > super::MAX_BACKOFF {
                return Err(limited(delay));
            }
            self.writer
                .while_in_use(clock.sleep(delay))
                .await
                .ok_or(DriveError::CredentialInvalid)?;
        }
        Ok(())
    }

    /// A concurrent success never shortens another request's quota delay.
    pub fn quota_remaining(&self) -> Option<Duration> {
        let remaining = self.writer.read_budget.traffic().remaining();
        (!remaining.is_zero()).then_some(remaining)
    }

    async fn prepare_dispatch(
        &self,
        change: Change<'_>,
        to: &DriveWriteDestination,
    ) -> Proof<PreparedDriveMove<'_>> {
        self.validate_change(change, to)?;
        if let Some(remaining) = self.quota_remaining() {
            return Err(limited(remaining));
        }
        match self.prepare_with_budget(change, to).await? {
            Prepared::Request(request) => {
                let expires_at = tokio::time::Instant::now() + MOVE_RECEIPT_LIFETIME;
                let slot = tokio::time::timeout_at(
                    expires_at - MOVE_RECEIPT_LIFETIME / 3,
                    self.writer.read_budget.slot(),
                )
                .await
                .map_err(|_| limited(MIN_WRITE_INTERVAL))?;
                Ok(PreparedDriveMove {
                    writer: self,
                    slot,
                    request,
                    expires_at,
                    create_folder: matches!(change, Change::Create(_)),
                })
            }
            Prepared::Complete(outcome) => Err(outcome),
        }
    }

    fn validate_change(&self, change: Change<'_>, to: &DriveWriteDestination) -> Proof<()> {
        self.writer.refuse_if_retired()?;
        checked_id(change.id())?;
        if to.name.trim().is_empty()
            || matches!(change, Change::Copy(source, id) if source.id == id)
        {
            return Err(DriveError::RequestInvalid.into());
        }
        Ok(())
    }

    async fn write_turn(
        &self,
        change: Change<'_>,
        to: &DriveWriteDestination,
    ) -> Proof<tokio::sync::MutexGuard<'_, Pace>> {
        self.validate_change(change, to)?;
        let clock = &self.writer.environment.clock;
        // Queueing and cooldown share the request timeout. The holder keeps
        // its turn through confirmation so the next intent reads settled proof.
        let deadline = tokio::time::Instant::now() + REQUEST_TIMEOUT;
        let queue_expired = limited(MIN_WRITE_INTERVAL);
        let waiting = self.writer.while_in_use(self.pace.lock());
        let pace = tokio::time::timeout_at(deadline, waiting)
            .await
            .map_err(|_| queue_expired)?
            .ok_or(DriveError::CredentialInvalid)?;
        if let Some(last) = pace.last {
            let remaining = pace.delay.saturating_sub(clock.now() - last);
            if remaining > deadline.saturating_duration_since(tokio::time::Instant::now()) {
                return Err(limited(remaining));
            }
            if !remaining.is_zero() {
                let cooldown = self.writer.while_in_use(clock.sleep(remaining));
                tokio::time::timeout_at(deadline, cooldown)
                    .await
                    .map_err(|_| queue_expired)?
                    .ok_or(DriveError::CredentialInvalid)?;
            }
        }

        Ok(pace)
    }

    async fn prepare_with_budget(
        &self,
        change: Change<'_>,
        to: &DriveWriteDestination,
    ) -> Proof<Prepared> {
        tokio::time::timeout(PROOF_BUDGET, self.prepare(change, to))
            .await
            .map_err(|_| DriveError::Unavailable { attempts: 0 })?
    }

    async fn send_prepared(
        &self,
        request: reqwest::RequestBuilder,
        pace: &mut Pace,
    ) -> Result<serde::de::IgnoredAny, Attempt> {
        self.writer.read_budget.slot().await.sent();
        let attempt = self
            .writer
            .send::<serde::de::IgnoredAny>(request, REQUEST_TIMEOUT, Source::Mutation)
            .await;
        if matches!(attempt, Err(Attempt::Answered { status: 401, .. })) {
            self.writer.token.lock().await.current = None;
        }
        pace.last = Some(self.writer.environment.clock.now());
        attempt
    }

    async fn apply(&self, change: Change<'_>, to: &DriveWriteDestination) -> Proof<Outcome> {
        let mut pace = self.write_turn(change, to).await?;
        let request = match self.prepare_with_budget(change, to).await? {
            Prepared::Request(request) => request,
            Prepared::Complete(outcome) => return Ok(outcome),
        };
        let attempt = self.send_prepared(request, &mut pace).await;
        let reply = self.interpret(attempt, &mut pace)?;
        match tokio::time::timeout(PROOF_BUDGET, self.confirm(change, to, reply)).await {
            Ok(result) => Ok(result),
            Err(_) => Ok(Outcome::AwaitingConfirmation {
                code: write_codes::DRIVE_WRITE_CONFIRMATION_TIMEOUT,
            }),
        }
    }

    async fn prepare(&self, change: Change<'_>, to: &DriveWriteDestination) -> Proof<Prepared> {
        let folders = FolderProof::new(&to.parent.id);
        let ((parent, destination_ancestors), move_source_parent) = match change {
            Change::Move(source) => tokio::try_join!(
                self.destination(change, to, &folders),
                // The legacy proof reports a destination refusal first and
                // applies the source-parent outcome only after the final GET.
                async { Ok(self.source_parent_chain(source, &folders).await) },
            )?,
            _ => (self.destination(change, to, &folders).await?, Ok(())),
        };
        if !matches!(change, Change::Move(_)) {
            let target = self.read(change.id(), PROOF_FIELDS).await?;
            if target.as_ref().is_some_and(|item| change.desired(item, to)) {
                let occupied = self.name_occupied(&parent, &to.name, change.id()).await?;
                self.check_copy_source(change).await?;
                return Ok(Prepared::Complete(Outcome::confirmed(
                    occupied,
                    Outcome::AlreadyInDesiredState,
                )));
            }
            if !change.previous(target.as_ref()) {
                return Err(DIVERGED);
            }
        }
        // Prove the journaled source parent first. The final read checks that
        // the source still has that parent and all the journaled metadata.
        let source_parent = match change.source() {
            Some(source) => {
                match self.source_parent_in_destination(source, to, &destination_ancestors) {
                    Some(result) => result,
                    None if matches!(change, Change::Move(_)) => move_source_parent,
                    None => self.source_parent_chain(source, &folders).await,
                }
            }
            None => Ok(()),
        };
        let occupied = self.name_occupied(&parent, &to.name, change.id()).await?;
        let name_refused = Outcome::refused(write_codes::DRIVE_WRITE_NAME_OCCUPIED);
        let token = if occupied {
            if !matches!(change, Change::Move(_)) {
                return Err(name_refused);
            }
            // A replay can prove that the move already took effect. Read its
            // target without getting a write token for an occupied name.
            Err(name_refused)
        } else {
            self.writer.access_token(None).await.map_err(Outcome::from)
        };
        if let Some(source) = change.source() {
            let item = self.read(&source.id, PROOF_FIELDS).await?.ok_or(DIVERGED)?;
            if matches!(change, Change::Move(_)) && change.desired(&item, to) {
                return Ok(Prepared::Complete(Outcome::confirmed(
                    occupied,
                    Outcome::AlreadyInDesiredState,
                )));
            }
            if occupied {
                return Err(name_refused);
            }
            if matches!(change, Change::Move(_))
                && source.matches(&item)
                && change.desired_state(&item, to)
            {
                return Ok(Prepared::Complete(Outcome::AlreadyInDesiredState));
            }
            self.check_source(change, source, &item, to)?;
            source_parent?;
        }
        let rename_only = matches!(change, Change::Move(source)
            if source.parent_id.as_deref() == Some(parent.id.as_str()));
        if !parent.capabilities.can_add_children && !rename_only {
            return Err(Outcome::refused(
                write_codes::DRIVE_WRITE_CAPABILITY_MISSING,
            ));
        }
        Ok(Prepared::Request(self.request(change, to, token?.0)?))
    }

    async fn destination(
        &self,
        change: Change<'_>,
        to: &DriveWriteDestination,
        folders: &FolderProof<'_>,
    ) -> Proof<(DriveItem, HashSet<String>)> {
        let outside = Outcome::refused(write_codes::DRIVE_WRITE_OUTSIDE_ROOT);
        let folder = folders
            .read(&self.reader, &to.parent.id)
            .await?
            .ok_or(outside)?;
        if folder.id != to.parent.id || folder.kind() == DriveItemKind::File {
            return Err(outside);
        }
        let forbidden = matches!(change, Change::Move(_)).then_some(change.id());
        let ancestors = self
            .check_root(folder.clone(), &to.parent.drive_id, forbidden, folders)
            .await?;
        if !to.parent.matches(&folder) {
            return Err(DIVERGED);
        }
        Ok((folder, ancestors))
    }

    fn source_parent_in_destination(
        &self,
        source: &DriveWriteSnapshot,
        to: &DriveWriteDestination,
        destination_ancestors: &HashSet<String>,
    ) -> Option<Proof<()>> {
        let outside = Outcome::refused(write_codes::DRIVE_WRITE_OUTSIDE_ROOT);
        let Some(parent_id) = source.parent_id.as_deref() else {
            return Some(Err(outside));
        };
        if source.drive_id == to.parent.drive_id && destination_ancestors.contains(parent_id) {
            // The source adds one level below its parent.
            return Some(
                (parent_id != to.parent.id || destination_ancestors.len() <= MAX_DEPTH)
                    .then_some(())
                    .ok_or(outside),
            );
        }
        None
    }

    async fn source_parent_chain(
        &self,
        source: &DriveWriteSnapshot,
        folders: &FolderProof<'_>,
    ) -> Proof<()> {
        let outside = Outcome::refused(write_codes::DRIVE_WRITE_OUTSIDE_ROOT);
        let parent_id = source.parent_id.as_deref().ok_or(outside)?;
        let parent = folders
            .read(&self.reader, parent_id)
            .await?
            .filter(|item| item.id == parent_id && item.kind() != DriveItemKind::File)
            .ok_or(outside)?;
        let ancestors = self
            .check_root(parent, &source.drive_id, Some(&source.id), folders)
            .await?;
        (ancestors.len() <= MAX_DEPTH).then_some(()).ok_or(outside)
    }

    fn check_source(
        &self,
        change: Change<'_>,
        source: &DriveWriteSnapshot,
        item: &DriveItem,
        to: &DriveWriteDestination,
    ) -> Proof<()> {
        if item.kind() == DriveItemKind::Shortcut {
            return Err(Outcome::refused(codes::DRIVE_SHORTCUT_NOT_FOLLOWED));
        }
        if !source.matches(item) {
            return Err(DIVERGED);
        }
        let capable = match change {
            Change::Move(_) => {
                if source.drive_id != to.parent.drive_id
                    || self.roots.iter().any(|root| root.folder_id == source.id)
                {
                    return Err(Outcome::refused(write_codes::DRIVE_WRITE_OUTSIDE_ROOT));
                }
                let renamed = source.name != to.name;
                let moved = source.parent_id.as_deref() != Some(to.parent.id.as_str());
                (!renamed || item.capabilities.can_rename)
                    && (!moved || item.capabilities.can_move_item_within_drive)
            }
            Change::Copy(_, id) => {
                id != source.id && item.kind() == DriveItemKind::File && item.capabilities.can_copy
            }
            Change::Create(_) => false,
        };
        let has_evidence = item.kind() == DriveItemKind::Folder
            || (source.size.is_some()
                && source.md5.as_deref().is_some_and(|md5| {
                    md5.len() == 32 && md5.bytes().all(|byte| byte.is_ascii_hexdigit())
                }));
        if !capable || !has_evidence {
            return Err(Outcome::refused(
                write_codes::DRIVE_WRITE_CAPABILITY_MISSING,
            ));
        }
        Ok(())
    }

    async fn check_root(
        &self,
        mut item: DriveItem,
        drive: &str,
        forbidden: Option<&str>,
        folders: &FolderProof<'_>,
    ) -> Proof<HashSet<String>> {
        let outside = Outcome::refused(write_codes::DRIVE_WRITE_OUTSIDE_ROOT);
        let root = self
            .roots
            .iter()
            .find(|root| root.drive_id == drive)
            .ok_or(outside)?;
        let mut visited = HashSet::new();
        for depth in 0..=MAX_DEPTH {
            if item.kind() == DriveItemKind::Shortcut {
                return Err(Outcome::refused(codes::DRIVE_SHORTCUT_NOT_FOLLOWED));
            }
            if item.trashed
                || item.drive_id.as_deref() != Some(drive)
                || forbidden == Some(item.id.as_str())
                || (depth > 0 && item.kind() != DriveItemKind::Folder)
                || !visited.insert(item.id.clone())
            {
                return Err(outside);
            }
            if item.id == root.folder_id {
                return (item.kind() == DriveItemKind::Folder)
                    .then_some(visited)
                    .ok_or(outside);
            }
            let parent = sole_parent(&item).ok_or(outside)?;
            item = folders
                .read(&self.reader, parent)
                .await?
                .filter(|item| item.id == parent)
                .ok_or(outside)?;
        }
        Err(outside)
    }

    async fn read(&self, id: &str, fields: &str) -> Proof<Option<DriveItem>> {
        match self.reader.item_with_fields(id, fields, None).await {
            Ok(item) => Ok(Some(item)),
            Err(DriveError::ItemNotFound) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn name_occupied(&self, parent: &DriveItem, name: &str, id: &str) -> Proof<bool> {
        if !parent.capabilities.can_list_children {
            return Err(DriveError::FolderNotListable.into());
        }
        let composed: String = name.nfc().collect();
        // Exact server-side name filters cannot prove absence across all
        // canonically equivalent Unicode spellings of a name.
        let query = format!("'{}' in parents and trashed = false", parent.id);
        let mut token = None;
        for _ in 0..MAX_NAME_PAGES {
            let page = self
                .reader
                .search_page_ordered(
                    &query,
                    parent.drive_id.as_deref(),
                    token.as_deref(),
                    MAX_PAGE_SIZE,
                    None,
                    "id,name,mimeType,trashed",
                )
                .await?;
            if page.items.iter().any(|other| {
                other.id != id && !other.trashed && other.name.nfc().eq(composed.chars())
            }) {
                return Ok(true);
            }
            token = page.next_page_token;
            if token.is_none() {
                return Ok(false);
            }
        }
        Err(DriveError::ListingIncomplete.into())
    }

    fn request(
        &self,
        change: Change<'_>,
        to: &DriveWriteDestination,
        token: String,
    ) -> Result<reqwest::RequestBuilder, DriveError> {
        let mut query = vec![("supportsAllDrives", "true"), ("fields", "id")];
        let parent = to.parent.id.as_str();
        let (method, path, body) = match change {
            Change::Create(id) => (
                Method::POST,
                "files".to_owned(),
                json!({"id":id,"name":to.name,"parents":[parent],"mimeType":FOLDER_MIME_TYPE}),
            ),
            Change::Copy(source, id) => (
                Method::POST,
                format!("files/{}/copy", source.id),
                json!({"id":id,"name":to.name,"parents":[parent]}),
            ),
            Change::Move(source) => {
                let previous = source
                    .parent_id
                    .as_deref()
                    .ok_or(DriveError::RequestInvalid)?;
                if previous != parent {
                    query.extend([("addParents", parent), ("removeParents", previous)]);
                }
                (
                    Method::PATCH,
                    format!("files/{}", source.id),
                    json!({"name":to.name}),
                )
            }
        };
        Ok(self
            .writer
            .environment
            .http
            .request(method, self.writer.url(&path, &query)?)
            .bearer_auth(token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string()))
    }

    fn interpret(
        &self,
        attempt: Result<serde::de::IgnoredAny, Attempt>,
        pace: &mut Pace,
    ) -> Proof<Reply> {
        let retry_after = match &attempt {
            Err(Attempt::Answered { retry_after, .. }) => *retry_after,
            _ => None,
        };
        let failure = match attempt {
            Ok(_) => return reset_pace(pace, Ok(Reply::Confirm)),
            Err(Attempt::Answered { status: 409, .. }) => {
                return reset_pace(pace, Ok(Reply::ExistingId));
            }
            Err(
                attempt @ (Attempt::Answered {
                    status: 400..=499, ..
                }
                | Attempt::Retired),
            ) => self.writer.judge(Source::Mutation, attempt),
            Err(_) => Failure::Transient,
        };
        match failure {
            Failure::Quota | Failure::Transient | Failure::Final(DriveError::ResponseInvalid) => {
                pace.failures = pace.failures.saturating_add(1);
                pace.delay = self
                    .writer
                    .environment
                    .backoff(pace.failures)
                    .max(retry_after.unwrap_or_default());
                if matches!(failure, Failure::Quota) {
                    Err(limited(pace.delay))
                } else {
                    Ok(Reply::Uncertain)
                }
            }
            Failure::TokenRefused => reset_pace(pace, Err(DriveError::AuthFailed.into())),
            Failure::Final(error) => reset_pace(pace, Err(error.into())),
        }
    }

    async fn check_copy_source(&self, change: Change<'_>) -> Proof<()> {
        if let Change::Copy(source, _) = change {
            // files.copy leaves the source version unchanged. A retry with
            // the same generated copy ID returns 409 and is proved by reading it.
            let item = self.read(&source.id, PROOF_FIELDS).await?.ok_or(DIVERGED)?;
            if !source.matches(&item) {
                return Err(DIVERGED);
            }
            self.check_root(item, &source.drive_id, None, &FolderProof::default())
                .await?;
        }
        Ok(())
    }

    async fn confirm(
        &self,
        change: Change<'_>,
        to: &DriveWriteDestination,
        reply: Reply,
    ) -> Outcome {
        let proof = async {
            let target = self.read(change.id(), PROOF_FIELDS).await?;
            let (parent, _) = self
                .destination(change, to, &FolderProof::new(&to.parent.id))
                .await?;
            // Drive permits a homonym to appear between the preflight listing
            // and a successful write. Reconcile the name for every reply here.
            let occupied = self.name_occupied(&parent, &to.name, change.id()).await?;
            self.check_copy_source(change).await?;
            if target.as_ref().is_some_and(|item| change.desired(item, to)) {
                let success = match reply {
                    Reply::ExistingId => Outcome::AlreadyInDesiredState,
                    Reply::Confirm | Reply::Uncertain => Outcome::AppliedAndConfirmed,
                };
                return Ok(Outcome::confirmed(occupied, success));
            }
            if !change.previous(target.as_ref()) {
                return Ok(DIVERGED);
            }
            if let Some(item) = target {
                self.check_root(item, &to.parent.drive_id, None, &FolderProof::default())
                    .await?;
            }
            Ok(Outcome::AwaitingConfirmation {
                code: write_codes::DRIVE_WRITE_NOT_YET_CONFIRMED,
            })
        };
        proof.await.unwrap_or_else(|error| Outcome::Diverged {
            reason: match error {
                Outcome::Refused { code, .. } => Some(code),
                _ => None,
            },
        })
    }
}

#[async_trait::async_trait]
impl DriveWrite for DriveWriter {
    async fn create_folder(&self, id: &str, to: &DriveWriteDestination) -> Outcome {
        self.apply(Change::Create(id), to)
            .await
            .unwrap_or_else(|outcome| outcome)
    }

    async fn copy_file(
        &self,
        source: &DriveWriteSnapshot,
        id: &str,
        to: &DriveWriteDestination,
    ) -> Outcome {
        self.apply(Change::Copy(source, id), to)
            .await
            .unwrap_or_else(|outcome| outcome)
    }

    async fn move_and_rename(
        &self,
        source: &DriveWriteSnapshot,
        to: &DriveWriteDestination,
    ) -> Outcome {
        self.apply(Change::Move(source), to)
            .await
            .unwrap_or_else(|outcome| outcome)
    }
}

fn sole_parent(item: &DriveItem) -> Option<&str> {
    match item.parents.as_slice() {
        [parent] => Some(parent),
        _ => None,
    }
}

fn limited(delay: Duration) -> Outcome {
    Outcome::Refused {
        code: codes::DRIVE_RATE_LIMITED,
        retry_after: Some(delay),
    }
}

fn reset_pace(pace: &mut Pace, reply: Proof<Reply>) -> Proof<Reply> {
    pace.delay = MIN_WRITE_INTERVAL;
    pace.failures = 0;
    reply
}
