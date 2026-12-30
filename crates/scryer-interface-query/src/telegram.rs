use async_graphql::{Context, ID, Object, Result as GqlResult, SimpleObject};
use chrono::{DateTime, Utc};
use scryer_application::telegram::{Filter, LoginPhase};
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

    /// Channels and groups by name and ID, including those no longer present.
    async fn telegram_channels(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Suggestion level SUGGESTED, MAYBE or NONE.")] level: Option<String>,
        #[graphql(desc = "Dialog kind CHANNEL or GROUP.")] kind: Option<String>,
        #[graphql(desc = "Filter by operator activation.")] enabled: Option<bool>,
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
                search,
                limit,
                offset,
                include_reasons: ctx.look_ahead().field("reasons").exists(),
            })
            .await
            .map_err(to_gql_error)?;
        Ok(rows
            .into_iter()
            .map(|c| TelegramChannel {
                id: ID(c.id.to_string()),
                kind: c.kind,
                name: c.name,
                username: c.username,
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
        })
    }
}
