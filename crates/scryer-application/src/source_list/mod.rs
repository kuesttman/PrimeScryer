//! One list of everything content can come from, in the operator's order.
//!
//! Each source stays registered where it always was; this module reads what is
//! needed to show it and keeps only what nothing else knows: the position on
//! this list, and the external programs, which have no other record. The order
//! is informational. No search or download reads it, and moving a source never
//! touches the priority an indexer or a download client has on its own screen.

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use scryer_domain::{AppPermission, User};

use crate::{AppError, AppResult, AppUseCase};

pub mod refusal;
#[cfg(test)]
mod tests;

/// The most sources of one kind on the list.
pub const MAX_PER_KIND: usize = 200;
/// The most external programs an instance keeps.
pub const MAX_PROGRAMS: i64 = 50;
/// A source whose validity ends within this many days is about to expire, as
/// on the playlist screen.
pub const EXPIRING_DAYS: i32 = 3;
/// Silence after which a server no longer counts as running a program, as on
/// the servers screen.
const SERVER_SILENCE_MINUTES: i32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceListKind {
    Drive,
    Playlist,
    Indexer,
    Telegram,
    DownloadService,
    Program,
    DownloadClient,
}

impl SourceListKind {
    pub const ALL: [Self; 7] = [
        Self::Drive,
        Self::Playlist,
        Self::Indexer,
        Self::Telegram,
        Self::DownloadService,
        Self::Program,
        Self::DownloadClient,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Drive => "DRIVE",
            Self::DownloadService => "DOWNLOAD_SERVICE",
            Self::Playlist => "PLAYLIST",
            Self::Telegram => "TELEGRAM",
            Self::Program => "PROGRAM",
            Self::Indexer => "INDEXER",
            Self::DownloadClient => "DOWNLOAD_CLIENT",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    /// The permission that opens the screen the source is registered on.
    fn permission(self) -> AppPermission {
        match self {
            Self::DownloadService | Self::Playlist | Self::Telegram => {
                AppPermission::ManageCatalogSettings
            }
            Self::Drive | Self::Program | Self::Indexer | Self::DownloadClient => {
                AppPermission::ManageSystemSettings
            }
        }
    }
}

/// Identity of a source on the list: its kind and its own id there.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceKey {
    pub kind: SourceListKind,
    pub native_ref: String,
}

impl SourceKey {
    pub fn parse(value: &str) -> Option<Self> {
        let (kind, native_ref) = value.split_once(':')?;
        Some(Self {
            kind: SourceListKind::parse(kind)?,
            native_ref: native_ref.to_owned(),
        })
    }
}

impl std::fmt::Display for SourceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.kind.as_str(), self.native_ref)
    }
}

/// What is known about whether the source works, leaving validity aside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceHealth {
    /// Nothing on record stops it.
    Ready,
    /// The last attempt failed, or its settings are incomplete.
    Failing,
    /// It is registered, but nothing fetches from it.
    NoProgram,
}

/// One source as its own screen has it. Holds no address, login or key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredSource {
    pub key: SourceKey,
    /// The operator's name for it; none when the kind has no such name.
    pub name: Option<String>,
    /// Tells apart the accounts of one playlist.
    pub account: Option<String>,
    pub enabled: bool,
    pub valid_until: Option<DateTime<Utc>>,
    /// The provider says the account ended, whatever date is on record.
    pub ended: bool,
    pub health: SourceHealth,
    /// An indexer its manager says is public. One of unknown privacy is not.
    pub public_indexer: bool,
    /// The server an external program runs on.
    pub server_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceState {
    Ready,
    Expiring,
    Expired,
    NoProgram,
    Error,
}

impl RegisteredSource {
    /// Where the source starts, before anything is moved: what the operator
    /// already holds or pays for first, public indexers after every other
    /// source. Download clients only carry out what the others find.
    pub fn initial_place(&self) -> u8 {
        match self.key.kind {
            SourceListKind::Drive => 0,
            SourceListKind::Playlist => 1,
            SourceListKind::Indexer if !self.public_indexer => 2,
            SourceListKind::Telegram => 3,
            SourceListKind::DownloadService => 4,
            SourceListKind::Program => 5,
            SourceListKind::Indexer => 6,
            SourceListKind::DownloadClient => 7,
        }
    }

    /// Days until the validity ends, rounded up. Zero once it has ended.
    pub fn days_left(&self, now: DateTime<Utc>) -> Option<i32> {
        if self.ended {
            return Some(0);
        }
        let left = (self.valid_until? - now).max(TimeDelta::zero());
        let days = left.num_days() + i64::from(left > TimeDelta::days(left.num_days()));
        Some(i32::try_from(days).unwrap_or(i32::MAX))
    }

    /// The one state worth showing. The end of the validity explains a failure,
    /// so it comes first.
    pub fn state(&self, now: DateTime<Utc>) -> SourceState {
        match (self.days_left(now), self.health) {
            (Some(0), _) => SourceState::Expired,
            (_, SourceHealth::Failing) => SourceState::Error,
            (Some(days), _) if days <= EXPIRING_DAYS => SourceState::Expiring,
            (_, SourceHealth::NoProgram) => SourceState::NoProgram,
            (_, SourceHealth::Ready) => SourceState::Ready,
        }
    }
}

/// Sources of the requested kinds by [`RegisteredSource::initial_place`], and
/// in the order of their own screen within it.
#[derive(Debug, Default)]
pub struct RegisteredSources {
    pub sources: Vec<RegisteredSource>,
    /// A kind has more than [`MAX_PER_KIND`]; the rest is left out.
    pub truncated: bool,
}

#[derive(Clone, Debug)]
pub struct ListedSource {
    pub source: RegisteredSource,
    pub state: SourceState,
    pub days_left: Option<i32>,
}

pub struct SourceList {
    pub sources: Vec<ListedSource>,
    pub truncated: bool,
}

/// An external program. It has no credential: those stay with the program.
#[derive(Clone, Debug)]
pub struct SourceProgram {
    pub name: String,
    pub enabled: bool,
    pub valid_until: Option<DateTime<Utc>>,
    pub server_id: Option<String>,
}

impl SourceProgram {
    fn checked(mut self) -> AppResult<Self> {
        let valid = |text: &str, max: usize| {
            !text.is_empty()
                && text.chars().nth(max).is_none()
                && !text.chars().any(char::is_control)
        };
        self.name = self.name.trim().to_owned();
        if !valid(&self.name, 120)
            || self.name.contains("://")
            || self.server_id.as_deref().is_some_and(|id| !valid(id, 128))
        {
            return Err(refusal::program_invalid());
        }
        Ok(self)
    }
}

#[async_trait]
pub trait SourceListRepository: Send + Sync {
    /// One bounded query per kind. `now` decides whether a pause is still on.
    async fn registered(
        &self,
        kinds: &[SourceListKind],
        now: DateTime<Utc>,
    ) -> AppResult<RegisteredSources>;
    /// The stored order. It may name sources that no longer exist.
    async fn order(&self) -> AppResult<Vec<SourceKey>>;
    /// Gives `source` the place of `target`, starting from `listed`, the
    /// sources that exist now in their initial order. Writes nothing when the
    /// order stays the same.
    async fn move_source(
        &self,
        listed: Vec<SourceKey>,
        source: SourceKey,
        target: SourceKey,
    ) -> AppResult<()>;
    async fn create_program(&self, program: SourceProgram) -> AppResult<String>;
    async fn update_program(&self, id: &str, program: SourceProgram) -> AppResult<()>;
    async fn delete_program(&self, id: &str) -> AppResult<()>;
}

/// Puts the sources in the stored order. One that was never placed goes to the
/// end, in its initial order.
pub fn arrange<T>(
    mut items: Vec<T>,
    order: &[SourceKey],
    key: impl Fn(&T) -> &SourceKey,
) -> Vec<T> {
    let places: HashMap<&SourceKey, usize> = order
        .iter()
        .enumerate()
        .map(|(place, key)| (key, place))
        .collect();
    items.sort_by_key(|item| places.get(key(item)).copied().unwrap_or(usize::MAX));
    items
}

/// The order after `source` takes the place of `target`; none when either is
/// not on the list.
pub fn moved(
    mut order: Vec<SourceKey>,
    source: &SourceKey,
    target: &SourceKey,
) -> Option<Vec<SourceKey>> {
    let to = order.iter().position(|key| key == target)?;
    let from = order.iter().position(|key| key == source)?;
    let key = order.remove(from);
    order.insert(to, key);
    Some(order)
}

impl AppUseCase {
    async fn source_list_store(&self, actor: &User) -> AppResult<&dyn SourceListRepository> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        self.services
            .source_list
            .as_deref()
            .ok_or_else(|| AppError::Repository("source list store is unavailable".into()))
    }

    /// Every source on one list. Kinds registered on a screen the actor may
    /// not open are left out.
    pub async fn source_list(&self, actor: &User) -> AppResult<SourceList> {
        let store = self.source_list_store(actor).await?;
        let mut kinds = Vec::new();
        for kind in SourceListKind::ALL {
            if self.has_app_permission(actor, kind.permission()).await? {
                kinds.push(kind);
            }
        }
        let now = self.runtime.environment.now();
        let mut registered = store.registered(&kinds, now).await?;
        self.apply_program_signals(actor, &mut registered.sources)
            .await?;
        let order = store.order().await?;
        Ok(SourceList {
            sources: arrange(registered.sources, &order, |source| &source.key)
                .into_iter()
                .map(|source| ListedSource {
                    state: source.state(now),
                    days_left: source.days_left(now),
                    source,
                })
                .collect(),
            truncated: registered.truncated,
        })
    }

    /// An external program works while its server reports to Operations.
    async fn apply_program_signals(
        &self,
        actor: &User,
        sources: &mut [RegisteredSource],
    ) -> AppResult<()> {
        if sources.iter().all(|source| source.server_id.is_none()) {
            return Ok(());
        }
        let live: std::collections::HashSet<String> = self
            .external_servers(actor, false)
            .await?
            .into_iter()
            .filter(|server| {
                !self
                    .external_work_no_signal(server.snapshot.last_report_at, SERVER_SILENCE_MINUTES)
            })
            .map(|server| server.snapshot.health.id)
            .collect();
        for source in sources {
            if source
                .server_id
                .as_ref()
                .is_some_and(|id| live.contains(id))
            {
                source.health = SourceHealth::Ready;
            }
        }
        Ok(())
    }

    pub async fn move_listed_source(
        &self,
        actor: &User,
        source: &str,
        target: &str,
    ) -> AppResult<()> {
        let store = self.source_list_store(actor).await?;
        let (Some(source), Some(target)) = (SourceKey::parse(source), SourceKey::parse(target))
        else {
            return Err(refusal::not_found());
        };
        // Every kind counts, also those left out of this actor's list: their
        // places must survive the move.
        let listed = store
            .registered(&SourceListKind::ALL, self.runtime.environment.now())
            .await?
            .sources
            .into_iter()
            .map(|source| source.key)
            .collect();
        store.move_source(listed, source, target).await
    }

    pub async fn create_source_program(
        &self,
        actor: &User,
        program: SourceProgram,
    ) -> AppResult<String> {
        let store = self.source_list_store(actor).await?;
        let native_ref = store.create_program(program.checked()?).await?;
        Ok(SourceKey {
            kind: SourceListKind::Program,
            native_ref,
        }
        .to_string())
    }

    pub async fn update_source_program(
        &self,
        actor: &User,
        id: &str,
        program: SourceProgram,
    ) -> AppResult<()> {
        let store = self.source_list_store(actor).await?;
        store
            .update_program(&program_ref(id)?, program.checked()?)
            .await
    }

    /// Takes the program off the list. Nothing it fetched is touched.
    pub async fn delete_source_program(&self, actor: &User, id: &str) -> AppResult<()> {
        let store = self.source_list_store(actor).await?;
        store.delete_program(&program_ref(id)?).await
    }
}

fn program_ref(id: &str) -> AppResult<String> {
    SourceKey::parse(id)
        .filter(|key| key.kind == SourceListKind::Program)
        .map(|key| key.native_ref)
        .ok_or_else(refusal::not_found)
}
