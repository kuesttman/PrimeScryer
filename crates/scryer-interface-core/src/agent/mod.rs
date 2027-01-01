//! Typed boundary between resolvers and the panel agent runtime.
pub mod refusal;
mod types;
use crate::{require_app_permission, require_config_app_permission, to_gql_error};
use async_graphql::{Context, ID, Object, Result as GqlResult, futures_util::stream::BoxStream};
use scryer_domain::AppPermission;
use std::sync::Arc;
pub use types::*;

pub fn error(reason: &'static str) -> async_graphql::Error {
    to_gql_error(scryer_application::AppError::validation_refused(
        reason,
        "The agent could not complete this request.",
    ))
}

pub fn service(ctx: &Context<'_>) -> GqlResult<Arc<dyn AgentService>> {
    ctx.data_opt::<Arc<dyn AgentService>>()
        .cloned()
        .ok_or_else(|| error(refusal::DISABLED))
}
#[derive(Default)]
pub struct AgentQueries;
#[Object]
impl AgentQueries {
    /// List registered engines without credentials.
    async fn agent_engines(&self, ctx: &Context<'_>) -> GqlResult<Vec<AgentEngine>> {
        require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        service(ctx)?.agent_engines().await
    }
    /// Read current agent spending and tool limits.
    async fn agent_limits(&self, ctx: &Context<'_>) -> GqlResult<AgentLimits> {
        require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        service(ctx)?.agent_limits().await
    }
    /// Read aggregate usage per engine for a UTC month.
    async fn agent_usage(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "UTC month in YYYY-MM format.")] month: String,
    ) -> GqlResult<Vec<AgentUsage>> {
        require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        service(ctx)?.agent_usage(month).await
    }
    /// List your most recently updated conversations.
    async fn agent_conversations(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Number of entries to skip, initially zero.")] offset: Option<i32>,
        #[graphql(desc = "Page size, initially 30 and at most 100.")] limit: Option<i32>,
    ) -> GqlResult<Vec<AgentConversation>> {
        let actor = require_app_permission(ctx, AppPermission::UseAgent).await?;
        service(ctx)?
            .agent_conversations(actor.id, offset, limit)
            .await
    }
    /// Read your conversation messages, newest first.
    async fn agent_messages(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Conversation identifier.")] conversation_id: ID,
        #[graphql(desc = "Number of entries to skip, initially zero.")] offset: Option<i32>,
        #[graphql(desc = "Page size, initially 30 and at most 100.")] limit: Option<i32>,
    ) -> GqlResult<Vec<AgentMessage>> {
        let actor = require_app_permission(ctx, AppPermission::UseAgent).await?;
        service(ctx)?
            .agent_messages(actor.id, conversation_id, offset, limit)
            .await
    }
    /// Read actions from your conversation, newest first.
    async fn agent_actions(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Conversation identifier.")] conversation_id: ID,
        #[graphql(desc = "Number of entries to skip, initially zero.")] offset: Option<i32>,
        #[graphql(desc = "Page size, initially 30 and at most 100.")] limit: Option<i32>,
    ) -> GqlResult<Vec<AgentAction>> {
        let actor = require_app_permission(ctx, AppPermission::UseAgent).await?;
        service(ctx)?
            .agent_actions(actor.id, conversation_id, offset, limit)
            .await
    }
    /// Recover the current decision request after reconnecting.
    async fn agent_pending_confirmation(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Conversation identifier.")] conversation_id: ID,
    ) -> GqlResult<Option<AgentEvent>> {
        let actor = require_app_permission(ctx, AppPermission::UseAgent).await?;
        service(ctx)?
            .agent_pending_confirmation(actor.id, conversation_id)
            .await
    }
}
#[derive(Default)]
pub struct AgentMutations;
#[Object]
impl AgentMutations {
    /// Create or update an engine.
    async fn save_agent_engine(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Engine settings and optional write-only credential.")]
        input: AgentEngineInput,
    ) -> GqlResult<AgentEngine> {
        require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        service(ctx)?.save_agent_engine(input).await
    }
    /// Check a stored engine connection.
    async fn test_agent_engine(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Engine identifier.")] id: ID,
    ) -> GqlResult<AgentConnectionTest> {
        require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        service(ctx)?.test_agent_engine(id).await
    }
    /// Set agent spending and tool limits.
    async fn save_agent_limits(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Replacement limits.")] input: AgentLimitsInput,
    ) -> GqlResult<AgentLimits> {
        require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        service(ctx)?.save_agent_limits(input).await
    }
    /// Start one turn and return its conversation identifier.
    async fn send_agent_message(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Operator message and context.")] input: AgentMessageInput,
    ) -> GqlResult<ID> {
        let actor = require_app_permission(ctx, AppPermission::UseAgent).await?;
        service(ctx)?.send_agent_message(ctx, actor.id, input).await
    }
    /// Cancel your active turn and discard pending actions.
    async fn stop_agent(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Conversation identifier.")] conversation_id: ID,
    ) -> GqlResult<bool> {
        let actor = require_app_permission(ctx, AppPermission::UseAgent).await?;
        service(ctx)?.stop_agent(actor.id, conversation_id).await
    }
    /// Approve or decline an exact pending operation once.
    async fn confirm_agent_action(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Conversation identifier.")] conversation_id: ID,
        #[graphql(desc = "Identifier from the confirmation event.")] confirmation_id: ID,
        #[graphql(desc = "True to approve or false to decline.")] approve: bool,
    ) -> GqlResult<bool> {
        let actor = require_app_permission(ctx, AppPermission::UseAgent).await?;
        service(ctx)?
            .confirm_agent_action(ctx, actor.id, conversation_id, confirmation_id, approve)
            .await
    }
}
#[async_trait::async_trait]
pub trait AgentService: Send + Sync {
    fn events(&self, user: String) -> BoxStream<'static, AgentEvent>;
    async fn agent_engines(self: Arc<Self>) -> GqlResult<Vec<AgentEngine>>;
    async fn agent_limits(self: Arc<Self>) -> GqlResult<AgentLimits>;
    async fn agent_usage(self: Arc<Self>, month: String) -> GqlResult<Vec<AgentUsage>>;
    async fn agent_conversations(
        self: Arc<Self>,
        user: String,
        offset: Option<i32>,
        limit: Option<i32>,
    ) -> GqlResult<Vec<AgentConversation>>;
    async fn agent_messages(
        self: Arc<Self>,
        user: String,
        conversation_id: ID,
        offset: Option<i32>,
        limit: Option<i32>,
    ) -> GqlResult<Vec<AgentMessage>>;
    async fn agent_actions(
        self: Arc<Self>,
        user: String,
        conversation_id: ID,
        offset: Option<i32>,
        limit: Option<i32>,
    ) -> GqlResult<Vec<AgentAction>>;
    async fn agent_pending_confirmation(
        self: Arc<Self>,
        user: String,
        conversation_id: ID,
    ) -> GqlResult<Option<AgentEvent>>;
    async fn save_agent_engine(self: Arc<Self>, input: AgentEngineInput) -> GqlResult<AgentEngine>;
    async fn test_agent_engine(self: Arc<Self>, id: ID) -> GqlResult<AgentConnectionTest>;
    async fn save_agent_limits(self: Arc<Self>, input: AgentLimitsInput) -> GqlResult<AgentLimits>;
    async fn send_agent_message(
        self: Arc<Self>,
        ctx: &Context<'_>,
        user: String,
        input: AgentMessageInput,
    ) -> GqlResult<ID>;
    async fn stop_agent(self: Arc<Self>, user: String, conversation_id: ID) -> GqlResult<bool>;
    async fn confirm_agent_action(
        self: Arc<Self>,
        ctx: &Context<'_>,
        user: String,
        conversation_id: ID,
        confirmation_id: ID,
        approve: bool,
    ) -> GqlResult<bool>;
}
