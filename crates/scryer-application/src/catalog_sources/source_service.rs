//! The source service: create, edit, read, list, archive and unarchive
//! catalog sources (DOMAIN-MODEL sections 8, 10, 13 and 14).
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

use super::domain::{
    CatalogSource, DEFAULT_SYNC_INTERVAL_SECONDS, MAX_SOURCES, NetworkPolicy, SourceAdapter,
    SourceOrigin, SyncInterval,
};
use super::ports::{
    CatalogSourceEdit, CatalogSourceRepository, EncryptedSourceUrl, NewCatalogSource,
    SourceUrlChange, SourceWriteOutcome,
};
use super::refusal::{self, CatalogRefusal};
use super::runtime_ports::{
    CatalogClock, CatalogSourceEvent, CatalogSourceEvents, SourceChange, SourceUrlCipher,
};
use super::secrets::{SourceUrl, validate_source_name};
use crate::{AppError, AppResult};

/// Where a new source reads its list from.
#[derive(Clone, PartialEq, Eq)]
pub enum NewSourceOrigin {
    /// A URL fetched on schedule or on demand.
    Url(String),
    /// Lists the operator uploads.
    Upload,
}

/// Prints the kind only: the URL may carry credentials.
impl fmt::Debug for NewSourceOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(_) => f.write_str("Url(<redacted>)"),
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
    cipher: Arc<dyn SourceUrlCipher>,
    events: Arc<dyn CatalogSourceEvents>,
    clock: Arc<dyn CatalogClock>,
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

/// The stored URL of a source, as the store's envelope.
fn stored_url(source: &CatalogSource) -> AppResult<Option<EncryptedSourceUrl>> {
    source
        .url_encrypted
        .clone()
        .map(|stored| {
            EncryptedSourceUrl::parse(stored).map_err(|_| {
                AppError::Repository("catalog sources: a stored URL is not sealed".to_owned())
            })
        })
        .transpose()
}

impl CatalogSourceService {
    /// The service over its ports.
    pub fn new(
        sources: Arc<dyn CatalogSourceRepository>,
        cipher: Arc<dyn SourceUrlCipher>,
        events: Arc<dyn CatalogSourceEvents>,
        clock: Arc<dyn CatalogClock>,
    ) -> Self {
        Self {
            sources,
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
        let url = match &input.origin {
            NewSourceOrigin::Url(raw) => {
                Some(SourceUrl::parse(raw).map_err(CatalogRefusal::into_app_error)?)
            }
            NewSourceOrigin::Upload => None,
        };
        let name = validate_source_name(&input.name, url.as_ref().map(SourceUrl::expose_raw))
            .map_err(CatalogRefusal::into_app_error)?;
        let interval = SyncInterval::new(
            input
                .sync_interval_seconds
                .unwrap_or(DEFAULT_SYNC_INTERVAL_SECONDS),
        )
        .map_err(CatalogRefusal::into_app_error)?;
        if self.sources.count_sources().await? >= MAX_SOURCES {
            return Err(refused(refusal::LIMIT_REACHED));
        }
        let sealed = url
            .as_ref()
            .map(|url| self.cipher.encrypt(url))
            .transpose()
            .map_err(CatalogRefusal::into_app_error)?;
        let origin = match input.origin {
            NewSourceOrigin::Url(_) => SourceOrigin::Url,
            NewSourceOrigin::Upload => SourceOrigin::Upload,
        };
        let source = self
            .sources
            .create_source(
                NewCatalogSource {
                    id: uuid::Uuid::new_v4().to_string(),
                    name,
                    adapter: SourceAdapter::M3u,
                    origin,
                    url: sealed,
                    network_policy: NetworkPolicy::PublicOnly,
                    sync_interval: interval,
                    enabled: input.enabled && origin == SourceOrigin::Url,
                    next_sync_at: None,
                    created_by_user_id,
                },
                self.clock.now(),
            )
            .await?;
        self.changed(&source.id, SourceChange::Created).await;
        Ok(source)
    }

    /// Edits a source. A missing source is `CATALOG_SOURCE_NOT_FOUND`, an
    /// archived one `_ARCHIVED`; a URL given to an uploaded source is
    /// `_UPLOAD_HAS_NO_URL`. The name is checked against the URL in force
    /// after the edit, as on creation.
    pub async fn edit(&self, input: EditSourceInput) -> AppResult<CatalogSource> {
        let current = self
            .sources
            .get_source(&input.id)
            .await?
            .ok_or_else(not_found)?;
        if current.archived_at.is_some() {
            return Err(refused(refusal::ARCHIVED));
        }
        let (url, change) = match &input.url {
            SourceUrlInput::Replace(_) if current.origin == SourceOrigin::Upload => {
                return Err(refused(refusal::UPLOAD_HAS_NO_URL));
            }
            SourceUrlInput::Replace(raw) => {
                let url = SourceUrl::parse(raw).map_err(CatalogRefusal::into_app_error)?;
                (Some(url), None)
            }
            SourceUrlInput::Keep => {
                let url = stored_url(&current)?
                    .map(|sealed| self.cipher.decrypt(&sealed))
                    .transpose()
                    .map_err(CatalogRefusal::into_app_error)?;
                (url, Some(SourceUrlChange::Keep))
            }
        };
        let name = validate_source_name(&input.name, url.as_ref().map(SourceUrl::expose_raw))
            .map_err(CatalogRefusal::into_app_error)?;
        let interval = SyncInterval::new(input.sync_interval_seconds)
            .map_err(CatalogRefusal::into_app_error)?;
        let change = match (change, &url) {
            (Some(keep), _) => keep,
            (None, Some(url)) => SourceUrlChange::Replace(
                self.cipher
                    .encrypt(url)
                    .map_err(CatalogRefusal::into_app_error)?,
            ),
            (None, None) => SourceUrlChange::Keep,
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
                },
                self.clock.now(),
            )
            .await?;
        let source = written(outcome)?;
        self.changed(&source.id, SourceChange::Edited).await;
        Ok(source)
    }

    /// One source, or `CATALOG_SOURCE_NOT_FOUND`.
    pub async fn get(&self, id: &str) -> AppResult<CatalogSource> {
        self.sources.get_source(id).await?.ok_or_else(not_found)
    }

    /// Sources by name, after `after_name`, at most `limit` (1 to 100).
    pub async fn list(
        &self,
        after_name: Option<String>,
        limit: Option<i64>,
    ) -> AppResult<Vec<CatalogSource>> {
        self.sources.list_sources(after_name, limit).await
    }

    /// Archives a source: it leaves sync, comparison and plan at once, and
    /// its decisions stay. Archiving an archived source changes nothing and
    /// emits nothing.
    pub async fn archive(
        &self,
        id: &str,
        archived_by_user_id: Option<String>,
    ) -> AppResult<CatalogSource> {
        let current = self.sources.get_source(id).await?.ok_or_else(not_found)?;
        if current.archived_at.is_some() {
            return Ok(current);
        }
        let outcome = self
            .sources
            .archive_source(id, archived_by_user_id, self.clock.now())
            .await?;
        let source = match outcome {
            SourceWriteOutcome::Written(source) => *source,
            SourceWriteOutcome::NotFound => return Err(not_found()),
            SourceWriteOutcome::Archived => return Err(refused(refusal::ARCHIVED)),
        };
        self.changed(&source.id, SourceChange::Archived).await;
        Ok(source)
    }

    /// Unarchives a source: enabled again (a URL source), with a sync
    /// scheduled now. Unarchiving a source that is not archived changes
    /// nothing and emits nothing.
    pub async fn unarchive(&self, id: &str) -> AppResult<CatalogSource> {
        let current = self.sources.get_source(id).await?.ok_or_else(not_found)?;
        if current.archived_at.is_none() {
            return Ok(current);
        }
        let outcome = self.sources.unarchive_source(id, self.clock.now()).await?;
        let mut source = written(outcome)?;
        if source.origin == SourceOrigin::Upload && source.enabled {
            // The store enables and schedules what it unarchives; an
            // uploaded source has no URL for the schedule to read, so it
            // goes back to disabled, which clears the schedule.
            let outcome = self
                .sources
                .edit_source(
                    CatalogSourceEdit {
                        id: source.id.clone(),
                        name: source.name.clone(),
                        url: SourceUrlChange::Keep,
                        network_policy: source.network_policy,
                        sync_interval: source.sync_interval,
                        enabled: false,
                    },
                    self.clock.now(),
                )
                .await?;
            source = written(outcome)?;
        }
        self.changed(&source.id, SourceChange::Unarchived).await;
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

fn written(outcome: SourceWriteOutcome) -> AppResult<CatalogSource> {
    match outcome {
        SourceWriteOutcome::Written(source) => Ok(*source),
        SourceWriteOutcome::NotFound => Err(not_found()),
        SourceWriteOutcome::Archived => Err(refused(refusal::ARCHIVED)),
    }
}
