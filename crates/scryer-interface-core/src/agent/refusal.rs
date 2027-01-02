/// No enabled agent engine is available.
pub const DISABLED: &str = "AGENT_DISABLED";
/// Invalid agent settings, message or context limit.
pub const INVALID: &str = "AGENT_INVALID";
/// No matching resource is available to this account.
pub const MISSING: &str = "AGENT_MISSING";
/// The conversation or instance is already busy.
pub const BUSY: &str = "AGENT_BUSY";
/// The agent service is unavailable.
pub const UNAVAILABLE: &str = "AGENT_UNAVAILABLE";
/// The requested generation exceeds a spending limit.
pub const BUDGET: &str = "AGENT_BUDGET";
/// The tool turn limit was reached.
pub const TURN_LIMIT: &str = "AGENT_TURN_LIMIT";
/// The engine omitted usage. The maximum charge remains reserved.
pub const UNKNOWN_COST: &str = "AGENT_UNKNOWN_COST";
/// The pending confirmation is missing, expired or already used.
pub const CONFIRMATION: &str = "AGENT_CONFIRMATION";
/// The targets changed after the operator reviewed them.
pub const CONFIRMATION_STALE: &str = "AGENT_CONFIRMATION_STALE";
/// Title tags can feed, directly or through a chain, a deleting lifecycle rule.
pub const TAGS_DESTRUCTIVE: &str = "AGENT_TAGS_DESTRUCTIVE";
/// The server could not rule out deletion driven by title tags.
pub const TAGS_UNVERIFIED: &str = "AGENT_TAGS_UNVERIFIED";
/// The operator declined this action.
pub const DENIED: &str = "AGENT_DENIED";
/// This tool is unavailable to the agent.
pub const TOOL_BLOCKED: &str = "AGENT_TOOL_BLOCKED";
/// The tool arguments are invalid.
pub const TOOL_INVALID: &str = "AGENT_TOOL_INVALID";
/// The operator cancelled generation.
pub const STOPPED: &str = "AGENT_STOPPED";
/// The engine refused the request.
pub const REFUSAL: &str = "AGENT_REFUSAL";
/// The engine reached its output limit.
pub const MAX_TOKENS: &str = "AGENT_MAX_TOKENS";
/// The engine could not enforce its schema.
pub const SCHEMA_FAILED: &str = "AGENT_SCHEMA_FAILED";
/// The engine returned an unknown stop reason.
pub const UNKNOWN_STOP: &str = "AGENT_UNKNOWN_STOP";
/// The provider rejected the credentials.
pub const ENGINE_UNAUTHORIZED: &str = "AGENT_ENGINE_UNAUTHORIZED";
/// The provider rate limited this request.
pub const ENGINE_RATE_LIMITED: &str = "AGENT_ENGINE_RATE_LIMITED";
/// The provider is temporarily unavailable.
pub const ENGINE_UNAVAILABLE: &str = "AGENT_ENGINE_UNAVAILABLE";
/// The provider response is incomplete or invalid.
pub const ENGINE_INVALID_RESPONSE: &str = "AGENT_ENGINE_INVALID_RESPONSE";
/// The provider rejected the request.
pub const ENGINE_REJECTED: &str = "AGENT_ENGINE_REJECTED";
/// An active panel session is required.
pub const SESSION: &str = "AGENT_SESSION";
pub const ALL: &[&str] = &[
    DISABLED,
    INVALID,
    MISSING,
    BUSY,
    UNAVAILABLE,
    BUDGET,
    TURN_LIMIT,
    UNKNOWN_COST,
    CONFIRMATION,
    CONFIRMATION_STALE,
    TAGS_DESTRUCTIVE,
    TAGS_UNVERIFIED,
    DENIED,
    TOOL_BLOCKED,
    TOOL_INVALID,
    STOPPED,
    REFUSAL,
    MAX_TOKENS,
    SCHEMA_FAILED,
    UNKNOWN_STOP,
    ENGINE_UNAUTHORIZED,
    ENGINE_RATE_LIMITED,
    ENGINE_UNAVAILABLE,
    ENGINE_INVALID_RESPONSE,
    ENGINE_REJECTED,
    SESSION,
];
#[test]
fn agent_reasons_are_stable_distinct_codes() {
    let mut seen = std::collections::HashSet::new();
    for reason in ALL {
        assert!(reason.starts_with("AGENT_"));
        assert!(reason.bytes().all(|c| c.is_ascii_uppercase() || c == b'_'));
        assert!(seen.insert(reason));
    }
}
