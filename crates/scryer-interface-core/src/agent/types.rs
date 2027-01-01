use async_graphql::{
    Enum, ID, InputObject, InputValueError, InputValueResult, Scalar, ScalarType, SimpleObject,
    Value,
};

/// A write-only API key for an agent engine.
pub struct AgentKey(pub String);

/// A write-only API key for an agent engine.
#[Scalar]
impl ScalarType for AgentKey {
    fn parse(value: Value) -> InputValueResult<Self> {
        match value {
            Value::String(s) => Ok(Self(s)),
            _ => Err(InputValueError::custom("Expected an API key string")),
        }
    }
    fn to_value(&self) -> Value {
        Value::Null
    }
}

/// Provider protocol used by the agent.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
pub enum AgentEngineKind {
    /// Anthropic Messages API.
    Anthropic,
    /// OpenAI-compatible chat completions API.
    OpenaiCompatible,
}

/// Registered engine without its credential.
#[derive(SimpleObject, Clone)]
pub struct AgentEngine {
    /// Engine identifier.
    pub id: ID,
    /// Operator-defined display name.
    pub name: String,
    /// Provider protocol.
    pub kind: AgentEngineKind,
    /// Base URL for compatible engines only.
    pub endpoint: Option<String>,
    /// Provider model identifier.
    pub model: String,
    /// USD per million uncached input tokens.
    pub input_price: f64,
    /// USD per million cache read tokens.
    pub cache_read_price: f64,
    /// USD per million cache write tokens.
    pub cache_write_price: f64,
    /// USD per million output tokens.
    pub output_price: f64,
    /// Whether this engine can receive requests.
    pub enabled: bool,
    /// Whether this engine is preferred.
    pub is_default: bool,
    /// Whether this engine may take over before any action.
    pub fallback: bool,
    /// Whether an encrypted credential exists.
    pub key_set: bool,
}

/// Settings for a new or existing engine.
#[derive(InputObject)]
pub struct AgentEngineInput {
    /// Existing engine identifier, omitted to create.
    pub id: Option<ID>,
    /// Operator-defined display name.
    pub name: String,
    /// Provider protocol.
    pub kind: AgentEngineKind,
    /// Base URL for compatible engines only.
    pub endpoint: Option<String>,
    /// Provider model identifier.
    pub model: String,
    /// USD per million uncached input tokens.
    pub input_price: f64,
    /// USD per million cache read tokens.
    pub cache_read_price: f64,
    /// USD per million cache write tokens.
    pub cache_write_price: f64,
    /// USD per million output tokens.
    pub output_price: f64,
    /// Whether this engine can receive requests.
    pub enabled: bool,
    /// Whether this engine is preferred.
    pub is_default: bool,
    /// Whether this engine may take over before any action.
    pub fallback: bool,
    /// Replacement credential. Omit to keep it for the same provider.
    #[graphql(secret)]
    pub key: Option<AgentKey>,
}

/// Active spending and execution limits.
#[derive(SimpleObject, Clone)]
pub struct AgentLimits {
    /// Instance limit per UTC month in USD, initially 10.
    pub monthly_usd: f64,
    /// Limit per user per UTC month in USD.
    pub user_usd: f64,
    /// Lifetime conversation limit in USD.
    pub conversation_usd: f64,
    /// Maximum tool rounds per user message.
    pub tool_turns: i32,
}

/// New spending and execution limits.
#[derive(InputObject)]
pub struct AgentLimitsInput {
    /// Instance limit per UTC month in USD, initially 10.
    pub monthly_usd: f64,
    /// Limit per user per UTC month in USD.
    pub user_usd: f64,
    /// Lifetime conversation limit in USD.
    pub conversation_usd: f64,
    /// Maximum tool rounds per user message.
    pub tool_turns: i32,
}

/// Connection check without provider response bodies.
#[derive(SimpleObject, Clone)]
pub struct AgentConnectionTest {
    /// Whether the engine accepted the connection.
    pub success: bool,
    /// Stable agent reason code, when applicable.
    pub reason: Option<String>,
    /// Provider retry delay in seconds, if known.
    pub retry_after_seconds: Option<i32>,
}

/// A conversation owned by the caller.
#[derive(SimpleObject, Clone)]
pub struct AgentConversation {
    /// Conversation identifier.
    pub id: ID,
    /// Current execution status.
    pub state: String,
    /// UTC timestamp of the latest change.
    pub updated_at: String,
    /// Spending including conservative reservations in USD.
    pub cost_usd: f64,
}

/// One visible message without private provider blocks.
#[derive(SimpleObject, Clone)]
pub struct AgentMessage {
    /// Message author.
    pub role: String,
    /// Visible message text.
    pub text: String,
    /// UTC creation timestamp.
    pub created_at: String,
}

/// History entry for an agent tool execution.
#[derive(SimpleObject, Clone)]
pub struct AgentAction {
    /// Action identifier.
    pub id: ID,
    /// Conversation identifier.
    pub conversation_id: ID,
    /// Acting user identifier.
    pub user_id: ID,
    /// Agent origin of the operation.
    pub origin: String,
    /// Catalog operation or tool name.
    pub operation: String,
    /// Current execution status.
    pub state: String,
    /// UTC creation timestamp.
    pub created_at: String,
}

/// A message and optional panel context.
#[derive(InputObject)]
pub struct AgentMessageInput {
    /// Omit to start a conversation.
    pub conversation_id: Option<ID>,
    /// Operator message.
    pub text: String,
    /// Current panel path without query or fragment.
    pub route: Option<String>,
    /// Title currently displayed.
    pub title_id: Option<ID>,
}

/// Provider usage, including estimates when exact counts are unavailable.
#[derive(SimpleObject, Clone)]
pub struct AgentUsage {
    /// Engine identifier.
    pub engine_id: ID,
    /// UTC month in YYYY-MM format.
    pub month: String,
    /// Decimal count of uncached input tokens.
    pub input: String,
    /// Decimal count of cache read tokens.
    pub cache_read: String,
    /// Decimal count of cache write tokens.
    pub cache_write: String,
    /// Decimal count of output tokens.
    pub output: String,
    /// Cost in USD, absent when usage is unknown.
    pub cost_usd: Option<f64>,
}

/// A live update scoped to the current user.
#[derive(SimpleObject, Clone, Default)]
pub struct AgentEvent {
    /// Conversation identifier.
    pub conversation_id: ID,
    /// TEXT, TOOL_STARTED, TOOL_FINISHED, CONFIRMATION, USAGE, RESET or END.
    pub kind: String,
    /// Incremental answer text.
    pub text: Option<String>,
    /// Tool or catalog operation.
    pub operation: Option<String>,
    /// Skill identifying the exact catalog variant.
    pub skill: Option<String>,
    /// Catalog description of the proposed operation.
    pub purpose: Option<String>,
    /// Single-use operator decision identifier.
    pub confirmation_id: Option<ID>,
    /// JSON preview of the exact non-secret arguments.
    pub variables: Option<String>,
    /// Number of targets resolved by the server.
    pub affected_count: Option<i32>,
    /// Up to twenty names from the reviewed set.
    pub affected_names: Option<Vec<String>>,
    /// UTC deadline for the decision.
    pub expires_at: Option<String>,
    /// Usage for one generation.
    pub usage: Option<AgentUsage>,
    /// Terminal or tool execution state.
    pub state: Option<String>,
    /// Stable agent reason code, when applicable.
    pub reason: Option<String>,
    /// Provider retry delay in seconds, if known.
    pub retry_after_seconds: Option<i32>,
}
