use super::{refusal, suggest};
use crate::AppResult;
use crate::drive_connections::{SealedSecret, SecretText};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

pub const MAX_CHANNELS: usize = 10_000;

#[async_trait]
pub trait TelegramClock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
    async fn until(&self, end: DateTime<Utc>);
}

pub struct SystemClock;

#[async_trait]
impl TelegramClock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    async fn until(&self, end: DateTime<Utc>) {
        tokio::time::sleep((end - self.now()).to_std().unwrap_or_default()).await;
    }
}

pub struct Failure {
    pub code: &'static str,
    pub seconds: Option<u32>,
}

impl Failure {
    pub fn new(code: &'static str) -> Self {
        Self {
            code,
            seconds: None,
        }
    }

    pub fn flood(seconds: u32) -> Self {
        Self {
            code: refusal::FLOOD_WAIT,
            seconds: Some(seconds.max(1)),
        }
    }
}

pub type Remote<T> = Result<T, Failure>;

pub enum Step {
    Qr,
    Advance,
    Phone(SecretText),
    Code(SecretText),
    Password(SecretText),
}

pub enum Challenge {
    Qr(SecretText, i32),
    Code,
    Password,
    Authorized(i64),
}

pub struct Peer {
    pub id: i64,
    pub kind: suggest::ChannelKind,
    pub name: String,
    pub username: Option<String>,
    pub description: Option<String>,
    pub restricted: bool,
    pub archived: bool,
    pub last_message_at: Option<DateTime<Utc>>,
}

pub struct Page {
    pub channels: Vec<Peer>,
    pub more: bool,
    pub truncated: bool,
}

pub struct Counts {
    pub videos: u32,
    pub documents: u32,
    pub inexact: bool,
}

pub trait Gateway: Send + Sync {
    /// Drop all dialog handles and continuations when a session ends.
    fn forget_dialogs(&self);
    fn open(
        &self,
        revision: i64,
        owner: Option<i64>,
        id: i32,
        hash: SecretText,
        session: Option<SecretText>,
    ) -> Remote<Box<dyn Client>>;
}

/// Where the account stands in a dialog right now, not when it was listed.
pub enum Membership {
    Member {
        name: String,
        owned: bool,
    },
    /// The basic group became a supergroup with another identifier.
    Migrated,
    Gone,
}

/// Only peers obtained from the connected account can be read or left.
#[async_trait]
pub trait Client: Send + Sync {
    async fn login(&mut self, step: Step, cancel: &CancellationToken) -> Remote<Challenge>;
    fn session(&mut self) -> Remote<SecretText>;
    async fn close(&mut self) -> Remote<()>;
    async fn public_name(&mut self, cancel: &CancellationToken) -> Remote<Option<String>>;
    /// Discovery starts a fresh inventory. History resumes any unfinished walk.
    fn resume_history(&mut self);
    fn has_peer(&self, id: i64) -> bool;
    fn invalidate_peer(&mut self, id: i64);
    async fn page(&mut self, cancel: &CancellationToken) -> Remote<Page>;
    async fn counts(&mut self, id: i64, cancel: &CancellationToken) -> Remote<Counts>;
    async fn sample(&mut self, id: i64, cancel: &CancellationToken)
    -> Remote<Vec<suggest::Sample>>;
    async fn history(
        &mut self,
        id: i64,
        request: HistoryRequest,
        cancel: &CancellationToken,
    ) -> Remote<HistoryPage>;
    async fn membership(&mut self, id: i64, cancel: &CancellationToken) -> Remote<Membership>;
    /// Remove only this account and never any history. Not cancellable, since
    /// an abandoned request would leave its outcome unknown.
    async fn leave(&mut self, id: i64) -> Remote<()>;
}

#[derive(Default)]
pub struct Connection {
    pub revision: i64,
    pub connected: bool,
    pub revocation_pending: bool,
    pub public_name: Option<String>,
    pub last_error: Option<String>,
}

pub struct Credentials {
    pub owner: Option<i64>,
    pub revision: i64,
    pub api: SealedSecret,
    pub revocation_pending: bool,
    pub wait_until: Option<DateTime<Utc>>,
    pub session: Option<SealedSecret>,
}

#[derive(Default, Clone)]
pub struct Login {
    pub phase: Option<LoginPhase>,
    pub qr_url: Option<SecretText>,
    pub qr_expires_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoginPhase {
    Qr,
    Code,
    Password,
}

#[derive(Default, Clone)]
pub struct Progress {
    pub running: bool,
    pub pages: i32,
    pub processed: i32,
    pub wait_until: Option<DateTime<Utc>>,
    pub error: Option<&'static str>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Evidence {
    pub code: String,
    pub count: u32,
    pub total: Option<u32>,
    pub points: i32,
}

#[derive(Clone)]
pub struct Channel {
    pub id: i64,
    pub kind: String,
    pub name: String,
    pub username: Option<String>,
    pub restricted: bool,
    pub archived: bool,
    pub videos: Option<i64>,
    pub documents: Option<i64>,
    pub inexact: bool,
    pub level: String,
    pub content: String,
    pub score: i32,
    pub reasons: Vec<Evidence>,
    pub present: bool,
    pub enabled: bool,
    pub library_id: Option<String>,
    pub last_message_at: Option<DateTime<Utc>>,
    pub seen_at: DateTime<Utc>,
}

#[derive(Default)]
pub struct ChannelCounts {
    pub total: i32,
    pub suggested: i32,
    pub maybe: i32,
    pub none: i32,
    pub enabled: i32,
    pub absent: i32,
    pub archived: i32,
}

#[derive(Default)]
pub struct Filter {
    pub include_reasons: bool,
    pub level: Option<String>,
    pub kind: Option<String>,
    pub enabled: Option<bool>,
    pub archived: Option<bool>,
    pub search: Option<String>,
    pub limit: Option<i32>,
    pub offset: Option<i32>,
}

#[async_trait]
pub trait Repository: Send + Sync + HistoryRepository {
    async fn connection(&self) -> AppResult<Connection>;
    async fn credentials(&self) -> AppResult<Option<Credentials>>;
    async fn wait_until(&self) -> AppResult<Option<DateTime<Utc>>>;
    async fn configure(
        &self,
        revision: i64,
        api: SealedSecret,
        wait_until: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> AppResult<()>;
    async fn connect(
        &self,
        revision: i64,
        account_id: i64,
        session: SealedSecret,
        now: DateTime<Utc>,
    ) -> AppResult<()>;
    async fn pending_revocation(
        &self,
        revision: i64,
        session: SealedSecret,
        now: DateTime<Utc>,
    ) -> AppResult<()>;
    async fn disconnect(&self, revision: i64, now: DateTime<Utc>) -> AppResult<()>;
    async fn set_wait_until(
        &self,
        revision: i64,
        until: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> AppResult<()>;
    async fn record_error(
        &self,
        revision: i64,
        code: &'static str,
        now: DateTime<Utc>,
    ) -> AppResult<()>;
    async fn save_page(
        &self,
        revision: i64,
        generation: &str,
        channels: Vec<Channel>,
    ) -> AppResult<()>;
    async fn public_name(
        &self,
        revision: i64,
        name: Option<String>,
        now: DateTime<Utc>,
    ) -> AppResult<()>;
    async fn finish(&self, revision: i64, generation: &str, now: DateTime<Utc>) -> AppResult<()>;
    async fn counts(
        &self,
        kind: Option<String>,
        search: Option<String>,
    ) -> AppResult<ChannelCounts>;
    async fn list(&self, filter: Filter) -> AppResult<Vec<Channel>>;
    async fn enable(&self, ids: Vec<i64>, enabled: bool, suggested_only: bool) -> AppResult<i32>;
    async fn destination(&self, id: i64, library: Option<String>) -> AppResult<()>;
    /// What is saved about the listed dialogs among `ids`.
    async fn leave_targets(
        &self,
        ids: &[i64],
    ) -> AppResult<std::collections::HashMap<i64, LeaveTarget>>;
    /// Mark one dialog absent and disabled, and audit a departure with it.
    async fn mark_left(
        &self,
        revision: i64,
        id: i64,
        event: Option<scryer_domain::NewDomainEvent>,
    ) -> AppResult<()>;
}

pub struct LeaveTarget {
    pub present: bool,
    /// Monitored now, or again as soon as an absent dialog comes back.
    pub monitored: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryRequest {
    Window { before: i32, above: i32 },
    Videos { before: i32 },
    Documents { before: i32 },
    Album(Vec<i32>),
    Revisit(Vec<i32>),
}

#[derive(Default)]
pub struct HistoryPage {
    pub newest: i32,
    pub oldest: i32,
    pub files: Vec<super::MessageFile>,
    pub deleted: Vec<i32>,
    /// Photo message id, album id and caption. Never part of the file window.
    pub photos: Vec<(i32, i64, String)>,
}

/// `high == 0` with any other field set is a dialog read only by media search,
/// because its history window came back empty. It stays on search. Each index advances on
/// its own: `old_before` (videos) and `document_before` hold the newest message
/// whose index is covered down to the beginning. A descent from the top keeps
/// its head in `pending_high` and its position in `new_before`, and the head
/// replaces the covered mark only after the descent reaches that mark.
#[derive(Clone, Default, PartialEq)]
pub struct HistoryCursor {
    pub high: i32,
    pub pending_high: i32,
    pub new_before: i32,
    pub old_before: i32,
    pub document_before: i32,
    pub videos_done: bool,
    pub exhausted: bool,
}

#[derive(Clone)]
pub struct HistoryTarget {
    pub owner: i64,
    pub channel: i64,
    pub cursor: HistoryCursor,
    pub stop_reason: Option<String>,
    /// Videos and documents counted by the latest discovery.
    pub counted: i64,
}

#[derive(Default)]
pub struct HistoryProgress {
    pub reading: bool,
    pub cursor: HistoryCursor,
    pub files_read: i64,
    pub last_read_at: Option<DateTime<Utc>>,
    pub stop_reason: Option<String>,
}

#[derive(Default)]
pub struct ChannelStats {
    pub progress: HistoryProgress,
    pub missing: i64,
}

#[derive(Default)]
pub struct FileCounts {
    pub missing: i64,
    pub better: i64,
    pub owned: i64,
    pub unknown: i64,
    pub ambiguous: i64,
    pub complete: i64,
    pub incomplete: i64,
    pub deleted: i64,
}

#[derive(Default)]
pub struct FileFilter {
    pub situation: Option<String>,
    pub kind: Option<String>,
    pub search: Option<String>,
    pub include_channel_name: bool,
    pub include_matched_title: bool,
    pub include_episodes: bool,
    pub status: Option<String>,
    pub limit: Option<i32>,
    pub offset: Option<i32>,
    pub include_parsed: bool,
}

#[async_trait]
pub trait HistoryRepository: Send + Sync {
    async fn history_targets(
        &self,
        channel: Option<i64>,
        after: Option<i64>,
    ) -> AppResult<Vec<HistoryTarget>>;
    async fn history_progress(&self, channel: i64) -> AppResult<HistoryProgress>;
    async fn channel_stats(
        &self,
        ids: &[i64],
        history: bool,
        missing: bool,
    ) -> AppResult<std::collections::HashMap<i64, ChannelStats>>;
    async fn compare_page(
        &self,
        cursor: &mut super::ComparisonCursor,
        disabled: &[scryer_domain::MediaFacet],
    ) -> AppResult<bool>;
    async fn file_counts(&self, channel: Option<i64>, filter: FileFilter) -> AppResult<FileCounts>;
    async fn files(
        &self,
        channel: Option<i64>,
        filter: FileFilter,
    ) -> AppResult<Vec<super::FileItem>>;
    /// Overlapping document search hits are not edits. Only revisits update known files.
    async fn known_messages(
        &self,
        target: &HistoryTarget,
        ids: &[i32],
    ) -> AppResult<std::collections::HashSet<i32>>;
    async fn revisit_files(
        &self,
        target: &HistoryTarget,
        before: Option<i32>,
    ) -> AppResult<Vec<super::MessageFile>>;
    async fn save_history(
        &self,
        revision: i64,
        target: HistoryTarget,
        files: Vec<super::HistoryFile>,
        deleted: Vec<i32>,
        at: DateTime<Utc>,
    ) -> AppResult<()>;
    async fn stop_history(
        &self,
        revision: i64,
        targets: &[HistoryTarget],
        reason: &'static str,
    ) -> AppResult<()>;
}
