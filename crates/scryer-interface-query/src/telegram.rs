use async_graphql::{Context, ID, Object, Result as GqlResult, SimpleObject};
use chrono::{DateTime, Utc};
use scryer_application::telegram::{FileFilter, Filter, LeaveStatus, LoginPhase, refusal};
use scryer_domain::AppPermission;
use scryer_interface_core::{
    app_from_ctx, require_app_permission, require_config_app_permission, to_gql_error,
};
use scryer_interface_media::types::Long;

/// The instance Telegram connection without its credentials.
#[derive(SimpleObject)]
struct TelegramConnection {
    /// Whether API credentials have been stored.
    configured: bool,
    /// Whether a session is stored for use on demand.
    connected: bool,
    /// Whether the session is retained only to retry revocation.
    revocation_pending: bool,
    /// Public account username without the at sign, when available.
    public_name: Option<String>,
    /// Stable code of the last failed operation.
    last_error: Option<String>,
}

/// The pending Telegram login, held in memory for ten minutes.
#[derive(SimpleObject)]
struct TelegramLogin {
    /// QR, CODE, PASSWORD or IDLE.
    phase: String,
    /// Current login URI, visible only to the operator who started the login.
    qr_url: Option<String>,
    /// Expiration of the current QR token.
    qr_expires_at: Option<DateTime<Utc>>,
    /// Expiration of the whole login attempt.
    expires_at: Option<DateTime<Utc>>,
}

/// Progress of the latest discovery in this server process.
#[derive(SimpleObject)]
struct TelegramDiscovery {
    /// Whether a discovery is active, including a rate limit pause.
    running: bool,
    /// Number of completed dialog pages.
    pages: i32,
    /// Number of distinct channels and groups saved.
    processed: i32,
    /// Time at which Telegram permits the next read.
    wait_until: Option<DateTime<Utc>>,
    /// Stable failure or cancellation code, if any.
    error: Option<String>,
}

/// The latest request to leave dialogs in this server process.
#[derive(SimpleObject)]
struct TelegramDepartures {
    /// Whether dialogs are still being left, including a rate limit pause.
    running: bool,
    /// Start of the request, which also identifies it. Empty when there was none.
    started_at: Option<DateTime<Utc>>,
    /// Every requested dialog, in the requested order.
    channels: Vec<TelegramDeparture>,
}

/// The outcome for one dialog.
#[derive(SimpleObject)]
struct TelegramDeparture {
    /// Dialog identifier.
    id: ID,
    /// Name confirmed by the operator.
    name: String,
    /// PENDING, LEFT, LEFT_UNSAVED, ALREADY_ABSENT, REFUSED, UNKNOWN or POSTPONED. LEFT_UNSAVED is out of the dialog while the saved list still shows it. UNKNOWN lost the reply from Telegram.
    status: String,
    /// Stable code for LEFT_UNSAVED, REFUSED, UNKNOWN and POSTPONED.
    code: Option<String>,
    /// Seconds Telegram asked to wait before trying again, for UNKNOWN and POSTPONED.
    wait_seconds: Option<i32>,
}

/// One piece of evidence for a suggestion.
#[derive(SimpleObject)]
struct TelegramReason {
    /// Stable evidence code.
    code: String,
    /// Number of matches.
    count: Long,
    /// Sample size for proportional evidence.
    total: Option<Long>,
    /// Contribution to the score.
    points: i32,
}

/// A discovered Telegram channel or group and its operator settings.
#[derive(SimpleObject)]
struct TelegramChannel {
    /// Telegram dialog identifier.
    id: ID,
    /// CHANNEL or GROUP, including supergroups.
    kind: String,
    /// Current display name.
    name: String,
    /// Public handle without the at sign.
    username: Option<String>,
    /// Whether this dialog was last seen in the Telegram archive.
    archived: bool,
    /// Whether Telegram restricts forwarding.
    restricted: bool,
    /// Video count when available.
    videos: Option<Long>,
    /// Document count when available.
    documents: Option<Long>,
    /// Whether Telegram marked the counts as approximate.
    inexact: bool,
    /// SUGGESTED, MAYBE or NONE.
    level: String,
    /// MOVIES, SERIES, ANIME, NOVELAS, CARTOONS or MIXED.
    content: String,
    /// Combined suggestion score.
    score: i32,
    /// Coded evidence behind the suggestion.
    reasons: Vec<TelegramReason>,
    /// Whether the account still belongs to this dialog.
    present: bool,
    /// Whether the operator enabled this dialog.
    enabled: bool,
    /// Optional destination library.
    library_id: Option<ID>,
    /// Date of the latest message reported by Telegram.
    last_message_at: Option<DateTime<Utc>>,
    /// Last time this dialog appeared in discovery.
    seen_at: DateTime<Utc>,
    /// Saved progress and current read activity.
    history: TelegramHistory,
    /// Complete items missing from the library.
    missing: Long,
}

/// Counts for the current or last connected Telegram account, including absent dialogs.
#[derive(SimpleObject)]
struct TelegramChannelCounts {
    /// All matching channels and groups.
    total: i32,
    /// Dialogs with suggestion level SUGGESTED.
    suggested: i32,
    /// Dialogs with suggestion level MAYBE.
    maybe: i32,
    /// Dialogs with suggestion level NONE.
    none: i32,
    /// Dialogs enabled by the operator.
    enabled: i32,
    /// Dialogs no longer present in the account.
    absent: i32,
    /// Dialogs last seen in the Telegram archive.
    archived: i32,
}

/// A saved document or the newest available message of a multipart item.
#[derive(SimpleObject)]
struct TelegramFile {
    /// Message identifier within this dialog.
    message_id: i32,
    /// Publication time of the message.
    date: DateTime<Utc>,
    /// File name supplied by Telegram, empty when absent.
    name: String,
    /// Size of this file in bytes.
    size: Long,
    /// Reported MIME type.
    mime: String,
    /// Reported duration in seconds.
    duration: Option<f64>,
    /// Reported width in pixels.
    width: Option<i32>,
    /// Reported height in pixels.
    height: Option<i32>,
    /// Message caption limited to 4096 characters.
    caption: String,
    /// Telegram media group identifier.
    grouped_id: Option<ID>,
    /// Number of distinct parts present.
    parts: Long,
    /// COMPLETE, INCOMPLETE or DELETED.
    status: String,
    /// Title inferred from the release name or caption.
    title: Option<String>,
    /// Release year inferred from the name or caption.
    year: Option<i32>,
    /// Season inferred from the name or caption.
    season: Option<Long>,
    /// First episode inferred from the name or caption.
    episode: Option<Long>,
    /// Resolution inferred from the name or caption.
    resolution: Option<String>,
    /// First audio language inferred from the name or caption.
    language: Option<String>,
    /// Audio presentation, when marked DUAL, DUBBED or SUBTITLED.
    audio: Option<String>,
    /// Evidence code. FILENAME, CAPTION, BOTH, ALBUM, POSTER or CONFLICT.
    identification_source: Option<String>,
    /// Dialog identifier.
    channel_id: ID,
    /// Current dialog name.
    channel_name: String,
    /// Combined size of distinct parts in bytes.
    total_size: Long,
    /// MISSING, BETTER, OWNED, UNKNOWN, AMBIGUOUS, INCOMPLETE or DELETED.
    situation: String,
    /// MOVIE, SERIES, ANIME or UNKNOWN.
    kind: String,
    /// Stable comparison or availability reason.
    reason: String,
    /// Matched library title identifier.
    matched_title_id: Option<ID>,
    /// Matched library title name.
    matched_title: Option<String>,
    /// Matched library episode identifiers.
    episode_ids: Vec<ID>,
}

/// Item counts across matching Telegram dialogs.
#[derive(SimpleObject)]
struct TelegramFileCounts {
    /// Complete items including standalone files.
    complete: Long,
    /// Items with missing parts.
    incomplete: Long,
    /// Messages confirmed deleted by Telegram.
    deleted: Long,
    /// Missing items.
    missing: Long,
    /// Higher resolution items.
    better: Long,
    /// Items already held.
    owned: Long,
    /// Unidentified or pending items.
    unknown: Long,
    /// Items with conflicting candidates.
    ambiguous: Long,
}

/// Saved history progress for one Telegram dialog.
#[derive(SimpleObject)]
struct TelegramHistory {
    /// Distinct file messages saved, including deleted messages.
    files_read: Long,
    /// Highest fully processed message identifier.
    high_id: i32,
    /// Tentative upper bound of a gap being filled, or zero.
    pending_high: i32,
    /// Exclusive position inside the gap being filled, or zero.
    new_before: i32,
    /// Exclusive cursor for older messages, or zero. When highId is zero, the newest video covered by search.
    old_before: i32,
    /// Whether the beginning of the history has been reached.
    exhausted: bool,
    /// Time of the last committed page.
    last_read_at: Option<DateTime<Utc>>,
    /// Stable code explaining a pause or failure.
    stop_reason: Option<String>,
    /// Whether this dialog is in an active read.
    reading: bool,
}

impl From<scryer_application::telegram::HistoryProgress> for TelegramHistory {
    fn from(progress: scryer_application::telegram::HistoryProgress) -> Self {
        let cursor = progress.cursor;
        Self {
            reading: progress.reading,
            files_read: Long::from(progress.files_read),
            high_id: cursor.high,
            pending_high: cursor.pending_high,
            new_before: cursor.new_before,
            old_before: cursor.old_before,
            exhausted: cursor.exhausted,
            last_read_at: progress.last_read_at,
            stop_reason: progress.stop_reason,
        }
    }
}

/// Telegram settings and inventory.
#[derive(Default)]
pub struct TelegramQueries;

#[allow(clippy::too_many_arguments)]
#[Object]
impl TelegramQueries {
    /// Saved Telegram connection status without contacting Telegram.
    async fn telegram_connection(&self, ctx: &Context<'_>) -> GqlResult<TelegramConnection> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let state = app_from_ctx(ctx)?
            .telegram()
            .map_err(to_gql_error)?
            .connection()
            .await
            .map_err(to_gql_error)?;
        Ok(TelegramConnection {
            configured: state.revision > 0,
            connected: state.connected,
            revocation_pending: state.revocation_pending,
            public_name: state.public_name,
            last_error: state.last_error,
        })
    }

    /// Current login challenge for the signed-in operator.
    async fn telegram_login(&self, ctx: &Context<'_>) -> GqlResult<TelegramLogin> {
        let actor = require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let login = app_from_ctx(ctx)?
            .telegram()
            .map_err(to_gql_error)?
            .login(&actor.id);
        Ok(TelegramLogin {
            phase: match login.phase {
                None => "IDLE",
                Some(LoginPhase::Qr) => "QR",
                Some(LoginPhase::Code) => "CODE",
                Some(LoginPhase::Password) => "PASSWORD",
            }
            .into(),
            qr_url: login.qr_url.map(|url| url.expose().to_owned()),
            qr_expires_at: login.qr_expires_at,
            expires_at: login.expires_at,
        })
    }

    /// Telegram discovery progress and rate limit deadline.
    async fn telegram_discovery(&self, ctx: &Context<'_>) -> GqlResult<TelegramDiscovery> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let state = app_from_ctx(ctx)?
            .telegram()
            .map_err(to_gql_error)?
            .discovery_progress(ctx.look_ahead().field("waitUntil").exists())
            .await
            .map_err(to_gql_error)?;
        Ok(TelegramDiscovery {
            running: state.running,
            pages: state.pages,
            processed: state.processed,
            wait_until: state.wait_until,
            error: state.error.map(str::to_owned),
        })
    }

    /// Outcome of each dialog in the latest request to leave.
    async fn telegram_departures(&self, ctx: &Context<'_>) -> GqlResult<TelegramDepartures> {
        require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let batch = app_from_ctx(ctx)?
            .telegram()
            .map_err(to_gql_error)?
            .departures();
        Ok(TelegramDepartures {
            running: batch.running,
            started_at: batch.started_at,
            channels: batch
                .items
                .into_iter()
                .map(|item| TelegramDeparture {
                    id: ID(item.id.to_string()),
                    name: item.name,
                    status: match item.status {
                        LeaveStatus::Pending => "PENDING",
                        LeaveStatus::Left => "LEFT",
                        LeaveStatus::LeftUnsaved => "LEFT_UNSAVED",
                        LeaveStatus::AlreadyAbsent => "ALREADY_ABSENT",
                        LeaveStatus::Refused => "REFUSED",
                        LeaveStatus::Unknown => "UNKNOWN",
                        LeaveStatus::Postponed => "POSTPONED",
                    }
                    .into(),
                    code: item.code.map(str::to_owned),
                    wait_seconds: item
                        .wait_seconds
                        .map(|seconds| i32::try_from(seconds).unwrap_or(i32::MAX)),
                })
                .collect(),
        })
    }

    /// Channels and groups by name and ID, including those no longer present.
    async fn telegram_channels(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Suggestion level SUGGESTED, MAYBE or NONE.")] level: Option<String>,
        #[graphql(desc = "Dialog kind CHANNEL or GROUP.")] kind: Option<String>,
        #[graphql(desc = "Filter by operator activation.")] enabled: Option<bool>,
        #[graphql(desc = "Filter by Telegram archive status.")] archived: Option<bool>,
        #[graphql(desc = "Literal part of a name or handle.")] search: Option<String>,
        #[graphql(desc = "Page size from 1 through 200, default 50.")] limit: Option<i32>,
        #[graphql(desc = "Number of matching rows to skip, default zero.")] offset: Option<i32>,
    ) -> GqlResult<Vec<TelegramChannel>> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let rows = app_from_ctx(ctx)?
            .telegram()
            .map_err(to_gql_error)?
            .list(Filter {
                level,
                kind,
                enabled,
                archived,
                search,
                limit,
                offset,
                include_reasons: ctx.look_ahead().field("reasons").exists(),
            })
            .await
            .map_err(to_gql_error)?;
        let ids: Vec<_> = rows.iter().map(|c| c.id).collect();
        let mut stats = app_from_ctx(ctx)?
            .telegram()
            .map_err(to_gql_error)?
            .channel_stats(
                &ids,
                ctx.look_ahead().field("history").exists(),
                ctx.look_ahead().field("missing").exists(),
            )
            .await
            .map_err(to_gql_error)?;
        Ok(rows
            .into_iter()
            .map(|c| {
                let stats = stats.remove(&c.id).unwrap_or_default();
                TelegramChannel {
                    history: stats.progress.into(),
                    missing: Long::from(stats.missing),
                    id: ID(c.id.to_string()),
                    kind: c.kind,
                    name: c.name,
                    username: c.username,
                    archived: c.archived,
                    restricted: c.restricted,
                    videos: c.videos.map(Long::from),
                    documents: c.documents.map(Long::from),
                    inexact: c.inexact,
                    level: c.level,
                    content: c.content,
                    score: c.score,
                    reasons: c
                        .reasons
                        .into_iter()
                        .map(|r| TelegramReason {
                            code: r.code,
                            count: Long::from(i64::from(r.count)),
                            total: r.total.map(|v| Long::from(i64::from(v))),
                            points: r.points,
                        })
                        .collect(),
                    present: c.present,
                    enabled: c.enabled,
                    library_id: c.library_id.map(ID),
                    last_message_at: c.last_message_at,
                    seen_at: c.seen_at,
                }
            })
            .collect())
    }

    /// Count Telegram channels and groups matching the same literal search as telegramChannels.
    async fn telegram_channel_counts(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Dialog kind CHANNEL or GROUP.")] kind: Option<String>,
        #[graphql(desc = "Literal part of a name or handle.")] search: Option<String>,
    ) -> GqlResult<TelegramChannelCounts> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let counts = app_from_ctx(ctx)?
            .telegram()
            .map_err(to_gql_error)?
            .counts(kind, search)
            .await
            .map_err(to_gql_error)?;
        Ok(TelegramChannelCounts {
            total: counts.total,
            suggested: counts.suggested,
            maybe: counts.maybe,
            none: counts.none,
            enabled: counts.enabled,
            absent: counts.absent,
            archived: counts.archived,
        })
    }

    /// Saved Telegram items in descending message order.
    async fn telegram_files(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Dialog identifier.")] channel_id: Option<ID>,
        #[graphql(desc = "Filter by comparison or availability.")] situation: Option<String>,
        #[graphql(desc = "MOVIE, SERIES, ANIME or UNKNOWN.")] kind: Option<String>,
        #[graphql(desc = "Each word must prefix a word in the file name or matched title.")] search: Option<String>,
        #[graphql(desc = "Filter by COMPLETE, INCOMPLETE or DELETED.")] status: Option<String>,
        #[graphql(desc = "Page size from 1 through 200, default 50.")] limit: Option<i32>,
        #[graphql(desc = "Number of items to skip, default zero.")] offset: Option<i32>,
    ) -> GqlResult<Vec<TelegramFile>> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?.telegram().map_err(to_gql_error)?.clone();
        let channel = channel_id
            .map(|id| id.0.parse::<i64>())
            .transpose()
            .map_err(|_| to_gql_error(refusal::refused(refusal::INVALID_REQUEST)))?;
        let include_parsed = [
            "title",
            "year",
            "season",
            "episode",
            "resolution",
            "language",
            "audio",
            "identificationSource",
        ]
        .iter()
        .any(|name| ctx.look_ahead().field(name).exists());
        let rows = app
            .files(
                channel,
                FileFilter {
                    kind,
                    situation,
                    search,
                    include_channel_name: ctx.look_ahead().field("channelName").exists(),
                    include_matched_title: ctx.look_ahead().field("matchedTitle").exists(),
                    include_episodes: ctx.look_ahead().field("episodeIds").exists(),
                    status,
                    limit,
                    offset,
                    include_parsed,
                },
            )
            .await
            .map_err(to_gql_error)?;
        rows.into_iter()
            .map(|row| {
                let f = row.media;
                let parsed = row.parsed;
                Ok(TelegramFile {
                    channel_id: ID(row.channel_id.to_string()),
                    channel_name: row.channel_name,
                    total_size: Long::from(row.total_size),
                    situation: row.situation,
                    kind: row.kind,
                    reason: row.reason,
                    matched_title: row.matched_title,
                    matched_title_id: row.matched_title_id.map(ID),
                    episode_ids: row.episode_ids.into_iter().map(ID).collect(),
                    message_id: f.id,
                    date: DateTime::from_timestamp(i64::from(f.date), 0)
                        .ok_or_else(|| to_gql_error(refusal::refused(refusal::STORE)))?,
                    name: f.name,
                    size: Long::from(f.size),
                    mime: f.mime,
                    duration: f.duration,
                    width: f.width,
                    height: f.height,
                    caption: f.caption,
                    grouped_id: f.grouped_id.map(|id| ID(id.to_string())),
                    parts: Long::from(row.parts),
                    status: row.status,
                    year: parsed.as_ref().and_then(|p| p.year),
                    season: parsed
                        .as_ref()
                        .and_then(|p| p.season)
                        .map(|v| Long::from(i64::from(v))),
                    episode: parsed
                        .as_ref()
                        .and_then(|p| p.episode)
                        .map(|v| Long::from(i64::from(v))),
                    resolution: parsed.as_ref().and_then(|p| p.resolution.clone()),
                    language: parsed.as_ref().and_then(|p| p.language.clone()),
                    audio: parsed.as_ref().and_then(|p| p.audio.clone()),
                    identification_source: parsed
                        .as_ref()
                        .and_then(|p| p.identification_source)
                        .map(|s| s.code().to_owned()),
                    title: parsed.map(|p| p.title),
                })
            })
            .collect()
    }

    /// Count saved Telegram items by status.
    async fn telegram_file_counts(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Dialog identifier.")] channel_id: Option<ID>,
        #[graphql(desc = "MOVIE, SERIES, ANIME or UNKNOWN.")] kind: Option<String>,
        #[graphql(desc = "Each word must prefix a word in the file name or matched title.")] search: Option<String>,
    ) -> GqlResult<TelegramFileCounts> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?.telegram().map_err(to_gql_error)?.clone();
        let channel = channel_id
            .map(|id| id.0.parse::<i64>())
            .transpose()
            .map_err(|_| to_gql_error(refusal::refused(refusal::INVALID_REQUEST)))?;
        let counts = app
            .filtered_counts(
                channel,
                FileFilter {
                    kind,
                    search,
                    ..Default::default()
                },
            )
            .await
            .map_err(to_gql_error)?;
        Ok(TelegramFileCounts {
            missing: Long::from(counts.missing),
            better: Long::from(counts.better),
            owned: Long::from(counts.owned),
            unknown: Long::from(counts.unknown),
            ambiguous: Long::from(counts.ambiguous),
            complete: Long::from(counts.complete),
            incomplete: Long::from(counts.incomplete),
            deleted: Long::from(counts.deleted),
        })
    }

    /// Read the saved Telegram history progress.
    async fn telegram_history(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Dialog identifier.")] channel_id: ID,
    ) -> GqlResult<TelegramHistory> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?.telegram().map_err(to_gql_error)?.clone();
        let channel = channel_id
            .0
            .parse::<i64>()
            .map_err(|_| to_gql_error(refusal::refused(refusal::INVALID_REQUEST)))?;
        let progress = app.history_progress(channel).await.map_err(to_gql_error)?;
        Ok(progress.into())
    }
}
