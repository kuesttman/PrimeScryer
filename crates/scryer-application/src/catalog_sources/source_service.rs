//! The source service: create, edit, read, list, archive and unarchive
//! catalog sources, and read their snapshot history (DOMAIN-MODEL sections
//! 7, 8, 10, 13 and 14).
//!
//! It validates what an operator gives before anything is written: the URL
//! (`CATALOG_SOURCE_URL_*`), the name against the URL's sensitive components
//! (`CATALOG_SOURCE_NAME_*`), the interval, and the instance limit. The URL
//! is sealed through [`SourceUrlCipher`] before it reaches the store, and a
//! `CatalogSourceChanged` event goes out after the write committed.
//! Permissions are the caller's (the GraphQL layer); the service receives the
//! actor where the model stores one.

use std::fmt;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use super::accounts::{AccountInput, AccountKind, MAX_SOURCE_ACCOUNTS};
use super::comparison_service::{checked_id, checked_limit};
use super::domain::{
    CatalogSnapshot, CatalogSource, DEFAULT_SYNC_INTERVAL_SECONDS, MAX_SOURCE_NAME_CHARS,
    MAX_SOURCES, NetworkPolicy, SNAPSHOT_PAGE, SOURCE_PAGE, SourceAdapter, SourceOrigin,
    SyncInterval, check_text,
};
use super::file_analysis::FileReservations;
use super::ports::{
    CatalogSourceEdit, CatalogSourceReadRepository, CatalogSourceRepository, NewCatalogSource,
    SourceUrlChange, SourceWriteOutcome,
};
use super::refusal::{self, CatalogRefusal};
use super::runtime_ports::{
    CatalogClock, CatalogSourceEvent, CatalogSourceEvents, SourceChange, SourceUrlCipher,
};
use super::secrets::{SourceUrl, validate_source_name};
use crate::{AppError, AppResult};

#[path = "account_service.rs"]
mod accounts;
use accounts::{PreparedAccount, validate_label};

/// Where a new source reads its list from.
#[derive(Clone, PartialEq, Eq)]
pub enum NewSourceOrigin {
    /// A URL fetched on schedule or on demand.
    Url(String),
    /// The ordered accounts of a URL source.
    Accounts(Vec<AccountInput>),
    /// Lists the operator uploads.
    Upload,
}

/// Prints the kind only: the URL may carry credentials.
impl fmt::Debug for NewSourceOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(_) => f.write_str("Url(<redacted>)"),
            Self::Accounts(_) => f.write_str("Accounts(<redacted>)"),
            Self::Upload => f.write_str("Upload"),
        }
    }
}

/// What an operator gives to create a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSourceInput {
    /// The name.
    pub name: String,
    /// Where the list comes from.
    pub origin: NewSourceOrigin,
    /// Sync interval in seconds; the default when absent.
    pub sync_interval_seconds: Option<i64>,
    /// Whether the schedule syncs it. An uploaded source has no schedule and
    /// is always stored disabled.
    pub enabled: bool,
}

/// What an edit does to the URL.
#[derive(Clone, PartialEq, Eq)]
pub enum SourceUrlInput {
    /// Keep the stored URL.
    Keep,
    /// Replace it.
    Replace(String),
}

/// Prints the kind only: the URL may carry credentials.
impl fmt::Debug for SourceUrlInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Keep => f.write_str("Keep"),
            Self::Replace(_) => f.write_str("Replace(<redacted>)"),
        }
    }
}

/// What an operator gives to edit a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditSourceInput {
    /// The source.
    pub id: String,
    /// The name, checked again against the URL in force after the edit.
    pub name: String,
    /// The URL change.
    pub url: SourceUrlInput,
    /// Sync interval in seconds.
    pub sync_interval_seconds: i64,
    /// Whether the schedule syncs it; always off for an uploaded source.
    pub enabled: bool,
}

/// The source use cases.
#[derive(Clone)]
pub struct CatalogSourceService {
    sources: Arc<dyn CatalogSourceRepository>,
    reads: Arc<dyn CatalogSourceReadRepository>,
    pub(super) cipher: Arc<dyn SourceUrlCipher>,
    events: Arc<dyn CatalogSourceEvents>,
    pub(super) clock: Arc<dyn CatalogClock>,
    pub(super) files: Option<std::sync::Weak<super::file_analysis::FileAnalyses>>,
}

impl fmt::Debug for CatalogSourceService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogSourceService")
            .finish_non_exhaustive()
    }
}

fn not_found() -> AppError {
    AppError::not_found_reason(refusal::NOT_FOUND, refusal::describe(refusal::NOT_FOUND))
}

fn refused(reason: &'static str) -> AppError {
    CatalogRefusal::new(reason).into_app_error()
}

impl CatalogSourceService {
    /// Applies the history cutoff to closed catalog offer requests.
    pub(crate) async fn prune_closed_offer_downloads(
        &self,
        cutoff: DateTime<Utc>,
    ) -> AppResult<u32> {
        self.sources.prune_closed_offer_downloads(cutoff).await
    }

    /// The service over its ports.
    pub fn new(
        sources: Arc<dyn CatalogSourceRepository>,
        reads: Arc<dyn CatalogSourceReadRepository>,
        cipher: Arc<dyn SourceUrlCipher>,
        events: Arc<dyn CatalogSourceEvents>,
        clock: Arc<dyn CatalogClock>,
    ) -> Self {
        Self {
            files: None,
            sources,
            reads,
            cipher,
            events,
            clock,
        }
    }

    /// Creates a source. Refusals, before any write and in this order: the
    /// URL (`_URL_REQUIRED`, `_URL_INVALID`, `_URL_SCHEME_UNSUPPORTED`,
    /// `_URL_EMBEDDED_CREDENTIALS`), the name (`_NAME_REQUIRED`,
    /// `_NAME_INVALID`, `_NAME_CONTAINS_SECRET`), the interval
    /// (`_INTERVAL_INVALID`), the instance limit (`_LIMIT_REACHED`) and the
    /// key (`_ENCRYPTION_KEY_UNAVAILABLE`); the store then refuses a taken
    /// name (`_NAME_TAKEN`).
    pub async fn create(
        &self,
        input: NewSourceInput,
        created_by_user_id: Option<String>,
    ) -> AppResult<CatalogSource> {
        self.create_with_analyses(input, created_by_user_id, None)
            .await
    }

    /// Consume reserved analyses at the write boundary, before event delivery can be cancelled.
    pub async fn create_with_analyses(
        &self,
        input: NewSourceInput,
        created_by_user_id: Option<String>,
        analyses: Option<FileReservations<'_>>,
    ) -> AppResult<CatalogSource> {
        let (origin, accounts) = match input.origin {
            NewSourceOrigin::Url(raw) => (
                SourceOrigin::Url,
                vec![PreparedAccount {
                    file: None,
                    url: Some(SourceUrl::parse(&raw).map_err(CatalogRefusal::into_app_error)?),
                    input: AccountInput {
                        label: input.name.trim().to_owned(),
                        kind: AccountKind::M3uUrl,
                        address: None,
                        expires_at: None,
                        connections: 1,
                        enabled: true,
                    },
                }],
            ),
            NewSourceOrigin::Accounts(accounts) => {
                if accounts.is_empty() {
                    return Err(refused(refusal::URL_REQUIRED));
                }
                if accounts.len() > MAX_SOURCE_ACCOUNTS {
                    return Err(refused(refusal::ACCOUNT_LIMIT_REACHED));
                }
                let accounts = accounts
                    .into_iter()
                    .map(PreparedAccount::new)
                    .collect::<AppResult<Vec<_>>>()?;
                (SourceOrigin::Url, accounts)
            }
            NewSourceOrigin::Upload => (SourceOrigin::Upload, Vec::new()),
        };
        let name =
            validate_source_name(&input.name, None).map_err(CatalogRefusal::into_app_error)?;
        for account in &accounts {
            if account.file.is_some() {
                continue;
            }
            let url = account
                .url
                .as_ref()
                .ok_or_else(|| refused(refusal::URL_REQUIRED))?;
            validate_source_name(name.as_str(), Some(url.expose_raw()))
                .map_err(CatalogRefusal::into_app_error)?;
        }
        let interval = SyncInterval::new(
            input
                .sync_interval_seconds
                .unwrap_or(DEFAULT_SYNC_INTERVAL_SECONDS),
        )
        .map_err(CatalogRefusal::into_app_error)?;
        if self.sources.count_sources().await? >= MAX_SOURCES {
            return Err(refused(refusal::LIMIT_REACHED));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let now = self.clock.now();
        let accounts = accounts
            .into_iter()
            .enumerate()
            .map(|(position, account)| self.new_account(&id, account, position, now))
            .collect::<AppResult<Vec<_>>>()?;
        let activates_file = accounts
            .iter()
            .any(|account| account.kind == AccountKind::File);
        let source = self
            .sources
            .create_source(
                NewCatalogSource {
                    id,
                    name,
                    adapter: SourceAdapter::M3u,
                    origin,
                    accounts,
                    network_policy: NetworkPolicy::PublicOnly,
                    sync_interval: interval,
                    enabled: input.enabled && origin == SourceOrigin::Url,
                    next_sync_at: None,
                    created_by_user_id,
                },
                now,
            )
            .await?;
        if let Some(analyses) = analyses {
            analyses.commit();
        }
        if activates_file
            && source.enabled
            && let Some(files) = self.files.as_ref().and_then(std::sync::Weak::upgrade)
        {
            files.signal_sync();
        }
        self.changed(&source.id, SourceChange::Created).await;
        Ok(source)
    }

    /// Edits a source. An id outside the common domain is
    /// `CATALOG_SOURCE_ID_INVALID`, a missing source `_NOT_FOUND`, an
    /// archived one `_ARCHIVED`; a URL given to an uploaded source is
    /// `_UPLOAD_HAS_NO_URL`. The name is checked against the URL in force
    /// after the edit, as on creation, and the write happens only if the
    /// source is still on the URL revision that check read: an edit that
    /// moved it on in between wins, and this one is `_EDIT_CONFLICT`.
    pub async fn edit(&self, input: EditSourceInput) -> AppResult<CatalogSource> {
        checked_id(&input.id)?;
        let current = self
            .sources
            .get_source(&input.id)
            .await?
            .ok_or_else(not_found)?;
        if current.archived_at.is_some() {
            return Err(refused(refusal::ARCHIVED));
        }
        let replacement = match &input.url {
            SourceUrlInput::Replace(_) if current.origin == SourceOrigin::Upload => {
                return Err(refused(refusal::UPLOAD_HAS_NO_URL));
            }
            SourceUrlInput::Replace(raw) => {
                Some(SourceUrl::parse(raw).map_err(CatalogRefusal::into_app_error)?)
            }
            SourceUrlInput::Keep => None,
        };
        let name =
            validate_source_name(&input.name, replacement.as_ref().map(SourceUrl::expose_raw))
                .map_err(CatalogRefusal::into_app_error)?;
        if current.origin == SourceOrigin::Url {
            let accounts = self.accounts(std::slice::from_ref(&current.id)).await?;
            for (position, account) in accounts.iter().enumerate() {
                if position == 0 && replacement.is_some() {
                    if account.kind == AccountKind::File {
                        return Err(refused(refusal::ACCOUNT_INPUT_INVALID));
                    }
                    validate_label(&account.label, replacement.as_ref())?;
                } else if let Some(url) = self.open_account(account)? {
                    validate_source_name(name.as_str(), Some(url.expose_raw()))
                        .map_err(CatalogRefusal::into_app_error)?;
                }
            }
        }
        let interval = SyncInterval::new(input.sync_interval_seconds)
            .map_err(CatalogRefusal::into_app_error)?;
        let change = match replacement {
            Some(url) => SourceUrlChange::Replace(
                self.cipher
                    .encrypt(&url)
                    .map_err(CatalogRefusal::into_app_error)?,
            ),
            None => SourceUrlChange::Keep,
        };
        let outcome = self
            .sources
            .edit_source(
                CatalogSourceEdit {
                    id: input.id,
                    name,
                    url: change,
                    network_policy: current.network_policy,
                    sync_interval: interval,
                    enabled: input.enabled && current.origin == SourceOrigin::Url,
                    expected_url_revision: Some(current.url_revision),
                },
                self.clock.now(),
            )
            .await?;
        let source = written(outcome)?;
        self.changed(&source.id, SourceChange::Edited).await;
        Ok(source)
    }

    /// One source, `CATALOG_SOURCE_NOT_FOUND`, or `_ID_INVALID` for an id
    /// outside the common domain.
    pub async fn get(&self, id: &str) -> AppResult<CatalogSource> {
        checked_id(id)?;
        self.sources.get_source(id).await?.ok_or_else(not_found)
    }

    /// Sets the operator's authorization and simultaneous transfer limit.
    pub async fn configure_acquisition(
        &self,
        id: &str,
        enabled: bool,
        connections: i64,
    ) -> AppResult<CatalogSource> {
        checked_id(id)?;
        if !(1..=super::domain::MAX_SOURCE_ACQUISITION_CONNECTIONS).contains(&connections) {
            return Err(refused(refusal::ACQUISITION_CONNECTIONS_INVALID));
        }
        let source = written(
            self.sources
                .configure_source_acquisition(id, enabled, connections, self.clock.now())
                .await?,
        )?;
        self.changed(&source.id, SourceChange::Edited).await;
        Ok(source)
    }

    /// Sources by name, after the name `after_name`, archived ones only when
    /// `include_archived`. A page holds `limit` sources (1 to 100, every
    /// source by default); a size outside that is
    /// `CATALOG_SOURCE_PAGE_LIMIT_INVALID` and a name no source could have is
    /// `_PAGE_CURSOR_INVALID`.
    pub async fn list(
        &self,
        after_name: Option<String>,
        limit: Option<i64>,
        include_archived: bool,
    ) -> AppResult<Vec<CatalogSource>> {
        let limit = checked_limit(limit, SOURCE_PAGE)?;
        if let Some(name) = &after_name
            && check_text("after_name", name, 1, MAX_SOURCE_NAME_CHARS).is_err()
        {
            return Err(refused(refusal::PAGE_CURSOR_INVALID));
        }
        self.sources
            .list_sources(after_name, Some(SOURCE_PAGE.clamp(limit)), include_archived)
            .await
    }

    /// A source's snapshots, newest first, before the generation
    /// `before_generation`. A page holds `limit` snapshots (1 to 100, 20 by
    /// default); a size outside that is `CATALOG_SOURCE_PAGE_LIMIT_INVALID`
    /// and a generation below 1 `_PAGE_CURSOR_INVALID`. An unknown source is
    /// `_NOT_FOUND`, archived ones included.
    pub async fn snapshots(
        &self,
        source_id: &str,
        before_generation: Option<i64>,
        limit: Option<i64>,
    ) -> AppResult<Vec<CatalogSnapshot>> {
        let limit = checked_limit(limit, SNAPSHOT_PAGE)?;
        if before_generation.is_some_and(|generation| generation < 1) {
            return Err(refused(refusal::PAGE_CURSOR_INVALID));
        }
        self.get(source_id).await?;
        self.reads
            .snapshot_history(
                source_id,
                before_generation,
                Some(SNAPSHOT_PAGE.clamp(limit)),
            )
            .await
    }

    /// Archives a source: it leaves sync, comparison and plan at once, and
    /// its decisions stay. Archiving an archived source changes nothing and
    /// emits nothing.
    pub async fn archive(
        &self,
        id: &str,
        archived_by_user_id: Option<String>,
    ) -> AppResult<CatalogSource> {
        checked_id(id)?;
        let outcome = self
            .sources
            .archive_source(id, archived_by_user_id, self.clock.now())
            .await?;
        self.announce(outcome, SourceChange::Archived).await
    }

    /// Unarchives a source, in one write: a URL source comes back enabled
    /// with a sync due now, an uploaded source comes back disabled with no
    /// schedule. Unarchiving a source that is not archived changes nothing
    /// and emits nothing.
    pub async fn unarchive(&self, id: &str) -> AppResult<CatalogSource> {
        checked_id(id)?;
        let outcome = self.sources.unarchive_source(id, self.clock.now()).await?;
        self.announce(outcome, SourceChange::Unarchived).await
    }

    /// The source an archive or unarchive left, with the event only when it
    /// wrote something.
    async fn announce(
        &self,
        outcome: SourceWriteOutcome,
        change: SourceChange,
    ) -> AppResult<CatalogSource> {
        if let SourceWriteOutcome::Unchanged(source) = outcome {
            return Ok(*source);
        }
        let source = written(outcome)?;
        self.changed(&source.id, change).await;
        Ok(source)
    }

    async fn changed(&self, source_id: &str, change: SourceChange) {
        self.events
            .publish(CatalogSourceEvent::Changed {
                source_id: source_id.to_owned(),
                change,
            })
            .await;
    }
}

/// The source an edit wrote. An edit always writes; an outcome without a
/// write is its refusal.
fn written(outcome: SourceWriteOutcome) -> AppResult<CatalogSource> {
    match outcome {
        SourceWriteOutcome::Written(source) | SourceWriteOutcome::Unchanged(source) => Ok(*source),
        SourceWriteOutcome::NotFound => Err(not_found()),
        SourceWriteOutcome::Archived => Err(refused(refusal::ARCHIVED)),
        SourceWriteOutcome::Stale => Err(refused(refusal::EDIT_CONFLICT)),
    }
}
