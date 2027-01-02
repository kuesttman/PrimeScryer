use super::{Agent, PanelCaller, Reason, db, stored, valid};
use async_graphql::{Context, ID, Result as GqlResult};
use futures_util::stream::{self, BoxStream};
use scryer_agent::{Engine, ErrorKind, Kind};
use scryer_interface::agent::*;
use std::sync::Arc;

fn storage(e: db::StoreError) -> async_graphql::Error {
    error(stored(e))
}

pub(super) fn provider_reason(kind: ErrorKind) -> Reason {
    match kind {
        ErrorKind::InvalidEngine => refusal::INVALID,
        ErrorKind::Unauthorized => refusal::ENGINE_UNAUTHORIZED,
        ErrorKind::RateLimited => refusal::ENGINE_RATE_LIMITED,
        ErrorKind::Unavailable => refusal::ENGINE_UNAVAILABLE,
        ErrorKind::InvalidResponse => refusal::ENGINE_INVALID_RESPONSE,
        ErrorKind::Rejected => refusal::ENGINE_REJECTED,
    }
}

fn protocol(kind: &str) -> super::Result<AgentEngineKind> {
    match kind {
        "ANTHROPIC" => Ok(AgentEngineKind::Anthropic),
        "OPENAI_COMPATIBLE" => Ok(AgentEngineKind::OpenaiCompatible),
        _ => Err(refusal::INVALID),
    }
}

pub(super) fn provider(e: &db::Engine, key: String) -> super::Result<Engine> {
    let kind = match protocol(&e.kind)? {
        AgentEngineKind::Anthropic => Kind::Anthropic,
        AgentEngineKind::OpenaiCompatible => Kind::OpenAiCompatible,
    };
    Ok(Engine {
        kind,
        address: e.endpoint.clone(),
        model: e.model.clone(),
        key,
    })
}

fn public_engine(e: db::Engine) -> GqlResult<AgentEngine> {
    Ok(AgentEngine {
        kind: protocol(&e.kind).map_err(error)?,
        name: e.name,
        id: e.id.into(),
        endpoint: e.endpoint,
        model: e.model,
        key_set: e.key_set,
        enabled: e.enabled,
        is_default: e.is_default,
        fallback: e.fallback,
        input_price: e.input_price,
        output_price: e.output_price,
        cache_read_price: e.cache_read_price,
        cache_write_price: e.cache_write_price,
    })
}

fn limits(l: db::Limits) -> AgentLimits {
    AgentLimits {
        monthly_usd: l.monthly_usd,
        user_usd: l.user_usd,
        conversation_usd: l.conversation_usd,
        tool_turns: l.tool_turns,
    }
}

pub(super) fn usage(u: db::MonthlyUsage) -> AgentUsage {
    AgentUsage {
        engine_id: u.engine_id.into(),
        month: u.month,
        input: u.usage.input.to_string(),
        output: u.usage.output.to_string(),
        cache_read: u.usage.cache_read.to_string(),
        cache_write: u.usage.cache_write.to_string(),
        cost_usd: u.cost_usd,
    }
}

fn page(offset: Option<i32>, limit: Option<i32>) -> (i64, i64) {
    (
        offset.unwrap_or_default().max(0).into(),
        limit.unwrap_or(30).clamp(1, 100).into(),
    )
}

async fn panel(ctx: &Context<'_>, user: &str) -> GqlResult<PanelCaller> {
    let mut panel = ctx
        .data_opt::<PanelCaller>()
        .filter(|p| valid(p) && p.caller.user().id == user)
        .cloned()
        .ok_or_else(|| error(refusal::SESSION))?;
    if panel.authless {
        panel.session_version = super::current_version(&panel).await.map_err(error)?;
    } else {
        super::check_session(&panel).await.map_err(error)?;
    }
    Ok(panel)
}

#[async_trait::async_trait]
impl AgentService for Agent {
    fn events(&self, user: String) -> BoxStream<'static, AgentEvent> {
        // Slow consumers reconnect and reload durable messages and the pending decision.
        let feed = self.registry.feed(&user);
        let rx = feed.subscribe();
        Box::pin(stream::unfold((feed, rx), |(feed, mut rx)| async move {
            let event = rx.recv().await.ok()?;
            Some((event, (feed, rx)))
        }))
    }

    async fn agent_engines(self: Arc<Self>) -> GqlResult<Vec<AgentEngine>> {
        self.store
            .engines()
            .await
            .map_err(storage)?
            .into_iter()
            .map(public_engine)
            .collect()
    }

    async fn save_agent_engine(self: Arc<Self>, input: AgentEngineInput) -> GqlResult<AgentEngine> {
        let kind = match input.kind {
            AgentEngineKind::Anthropic => "ANTHROPIC",
            AgentEngineKind::OpenaiCompatible => "OPENAI_COMPATIBLE",
        };
        let settings = db::Engine {
            id: input.id.map(|id| id.0).unwrap_or_default(),
            kind: kind.into(),
            name: input.name,
            model: input.model,
            endpoint: input.endpoint,
            key_set: false,
            input_price: input.input_price,
            output_price: input.output_price,
            cache_read_price: input.cache_read_price,
            cache_write_price: input.cache_write_price,
            enabled: input.enabled,
            is_default: input.is_default,
            fallback: input.fallback,
        };
        let key = input.key.map(|k| k.0);
        // The store checks presence after merging an omitted key with the saved one.
        provider(&settings, key.clone().unwrap_or_default())
            .map_err(error)?
            .validate_configuration()
            .map_err(|_| error(refusal::INVALID))?;
        public_engine(
            self.store
                .save_engine(settings, key)
                .await
                .map_err(storage)?,
        )
    }

    async fn test_agent_engine(self: Arc<Self>, id: ID) -> GqlResult<AgentConnectionTest> {
        let (settings, key) = self.store.credentials(&id.0).await.map_err(storage)?;
        let result = provider(&settings, key).map_err(error)?.test().await;
        Ok(AgentConnectionTest {
            success: result.is_ok(),
            reason: result.err().map(|e| provider_reason(e.kind).into()),
            retry_after_seconds: result
                .err()
                .and_then(|e| e.retry_after)
                .map(|d| d.as_secs().min(i32::MAX as u64) as i32),
        })
    }

    async fn agent_limits(self: Arc<Self>) -> GqlResult<AgentLimits> {
        self.store.limits().await.map(limits).map_err(storage)
    }
    async fn save_agent_limits(self: Arc<Self>, input: AgentLimitsInput) -> GqlResult<AgentLimits> {
        self.store
            .save_limits(db::Limits {
                monthly_usd: input.monthly_usd,
                user_usd: input.user_usd,
                conversation_usd: input.conversation_usd,
                tool_turns: input.tool_turns,
            })
            .await
            .map(limits)
            .map_err(storage)
    }
    async fn agent_usage(self: Arc<Self>, month: String) -> GqlResult<Vec<AgentUsage>> {
        if month.len() != 7
            || chrono::NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d").is_err()
        {
            return Err(error(refusal::INVALID));
        }
        Ok(self
            .store
            .usage(&month)
            .await
            .map_err(storage)?
            .into_iter()
            .map(usage)
            .collect())
    }
    async fn agent_conversations(
        self: Arc<Self>,
        user: String,
        offset: Option<i32>,
        limit: Option<i32>,
    ) -> GqlResult<Vec<AgentConversation>> {
        let (offset, limit) = page(offset, limit);
        Ok(self
            .store
            .conversations(&user, offset, limit)
            .await
            .map_err(storage)?
            .into_iter()
            .map(|c| AgentConversation {
                id: c.id.into(),
                state: c.state,
                cost_usd: c.cost_usd,
                updated_at: c.updated_at,
            })
            .collect())
    }
    async fn agent_messages(
        self: Arc<Self>,
        user: String,
        conversation_id: ID,
        offset: Option<i32>,
        limit: Option<i32>,
    ) -> GqlResult<Vec<AgentMessage>> {
        let (offset, limit) = page(offset, limit);
        Ok(self
            .store
            .messages(&user, &conversation_id.0, offset, limit)
            .await
            .map_err(storage)?
            .into_iter()
            .map(|m| AgentMessage {
                role: m.role,
                text: m.text,
                created_at: m.created_at,
            })
            .collect())
    }
    async fn agent_actions(
        self: Arc<Self>,
        user: String,
        conversation_id: ID,
        offset: Option<i32>,
        limit: Option<i32>,
    ) -> GqlResult<Vec<AgentAction>> {
        let (offset, limit) = page(offset, limit);
        Ok(self
            .store
            .actions(&user, &conversation_id.0, offset, limit)
            .await
            .map_err(storage)?
            .into_iter()
            .map(|a| AgentAction {
                id: a.id.into(),
                user_id: a.user_id.into(),
                conversation_id: a.conversation_id.into(),
                operation: a.operation,
                origin: a.origin,
                state: a.state,
                created_at: a.created_at,
            })
            .collect())
    }
    async fn agent_pending_confirmation(
        self: Arc<Self>,
        user: String,
        conversation_id: ID,
    ) -> GqlResult<Option<AgentEvent>> {
        Ok(self.registry.preview(&user, &conversation_id.0))
    }

    async fn confirm_agent_action(
        self: Arc<Self>,
        ctx: &Context<'_>,
        user: String,
        conversation_id: ID,
        confirmation_id: ID,
        approve: bool,
    ) -> GqlResult<bool> {
        panel(ctx, &user).await?;
        self.registry
            .decide(&user, &conversation_id.0, &confirmation_id.0, approve)
            .map_err(error)
    }

    async fn stop_agent(self: Arc<Self>, user: String, conversation_id: ID) -> GqlResult<bool> {
        Ok(self.registry.stop(&user, &conversation_id.0))
    }

    async fn send_agent_message(
        self: Arc<Self>,
        ctx: &Context<'_>,
        user: String,
        input: AgentMessageInput,
    ) -> GqlResult<ID> {
        let panel = panel(ctx, &user).await?;
        self.start(panel, input).await.map(ID).map_err(error)
    }
}
