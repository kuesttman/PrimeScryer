//! Streaming transports only. The caller owns budgets, permissions, execution and persistence.
//! Only a complete, validated turn can contain executable calls.

use std::{collections::HashSet, time::Duration};

use anthropic::transport::HttpClient;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod claude;
mod http;
mod openai;
#[cfg(test)]
mod tests;

/// The provider library traces whole request and response bodies, which hold the
/// private conversation. Every log filter must end with this directive.
pub const PRIVATE_BODIES_OFF: &str = "anthropic::http::body=off";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Anthropic,
    OpenAiCompatible,
}

// Deliberately neither Debug nor Serialize. The key only belongs on the request header.
pub struct Engine {
    pub kind: Kind,
    pub address: Option<String>,
    pub model: String,
    pub key: String,
}

#[derive(Clone, Serialize)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Message {
    User(String),
    Assistant(Turn),
    Results(Vec<ToolResult>),
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub id: String,
    pub content: String,
    pub is_error: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub input: Value,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Excludes cache hits and writes.
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Stop {
    End,
    ToolUse,
    Refusal,
    MaxTokens,
    PauseTurn,
    SchemaEnforcementFailed,
    Unknown,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Turn {
    pub text: String,
    pub calls: Vec<Call>,
    pub usage: Option<Usage>,
    pub stop: Stop,
    // Serialized for continuation only. Never project signed blocks onto the public transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude: Option<Continuation>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Continuation {
    model: String,
    message: Value,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    InvalidEngine,
    Unauthorized,
    RateLimited,
    Unavailable,
    InvalidResponse,
    Rejected,
}

/// Never propagate third-party messages, raw URLs, headers, or provider request bodies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Error {
    pub kind: ErrorKind,
    pub retry_after: Option<Duration>,
    /// A provider error event can follow billable work even before any text.
    pub stream_error_event: bool,
}

impl Error {
    pub fn unbilled_rejection(self) -> bool {
        !self.stream_error_event
            && matches!(
                self.kind,
                ErrorKind::Unauthorized
                    | ErrorKind::RateLimited
                    | ErrorKind::Rejected
                    | ErrorKind::InvalidEngine
            )
    }
}

impl From<ErrorKind> for Error {
    fn from(kind: ErrorKind) -> Self {
        Self {
            kind,
            retry_after: None,
            stream_error_event: false,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub system: &'a str,
    pub tools: &'a [Tool],
    pub history: &'a [Message],
    pub max_tokens: u32,
}

pub type Delta<'a> = dyn Fn(&str) + Send + Sync + 'a;

#[async_trait]
pub trait Provider: Send + Sync {
    async fn stream(&self, request: Request<'_>, delta: &Delta<'_>) -> Result<Turn, Error>;
}

#[async_trait]
impl Provider for Engine {
    async fn stream(&self, request: Request<'_>, delta: &Delta<'_>) -> Result<Turn, Error> {
        self.stream_via(http::Outbound, request, delta).await
    }
}

impl Engine {
    pub fn validate(&self) -> Result<(), Error> {
        if self.kind == Kind::Anthropic && self.key.is_empty() {
            return Err(ErrorKind::InvalidEngine.into());
        }
        self.validate_configuration()
    }

    /// Validate a configuration before the credential store merges an omitted key.
    pub fn validate_configuration(&self) -> Result<(), Error> {
        if self.model.trim().is_empty()
            || self.model.len() > 256
            || self.model.chars().any(char::is_control)
            || self.key.len() > 4096
            || !self.key.bytes().all(|ch| ch.is_ascii_graphic())
        {
            return Err(ErrorKind::InvalidEngine.into());
        }
        match self.kind {
            Kind::Anthropic if self.address.is_some() => Err(ErrorKind::InvalidEngine.into()),
            Kind::Anthropic => Ok(()),
            Kind::OpenAiCompatible => openai::base_url(self).map(|_| ()),
        }
    }

    /// Authenticated metadata request with no billable generation.
    pub async fn test(&self) -> Result<(), Error> {
        self.test_via(http::Outbound).await
    }

    async fn test_via(&self, http: impl HttpClient) -> Result<(), Error> {
        self.validate()?;
        match self.kind {
            Kind::Anthropic => claude::test(self, http).await,
            Kind::OpenAiCompatible => openai::test(self, http).await,
        }
    }

    pub async fn stream(&self, request: Request<'_>, delta: &Delta<'_>) -> Result<Turn, Error> {
        Provider::stream(self, request, delta).await
    }

    async fn stream_via(
        &self,
        http: impl HttpClient,
        request: Request<'_>,
        delta: &Delta<'_>,
    ) -> Result<Turn, Error> {
        self.validate()?;
        let mut output = Output {
            delta,
            key: &self.key,
            pending: String::new(),
        };
        let turn = match self.kind {
            Kind::Anthropic => claude::stream(self, http, request, &mut output).await?,
            Kind::OpenAiCompatible => openai::stream(self, http, request, &mut output).await?,
        };
        if turn.stop == Stop::ToolUse {
            let mut ids = HashSet::new();
            if turn.calls.is_empty()
                || turn.calls.len() > MAX_CALLS
                || turn.calls.iter().any(|call| {
                    call.id.is_empty()
                        || !ids.insert(&call.id)
                        || call.name.is_empty()
                        || !call.input.is_object()
                })
            {
                return Err(ErrorKind::InvalidResponse.into());
            }
        }
        if !self.key.is_empty()
            && (turn.text.contains(&self.key)
                || turn.calls.iter().any(|call| {
                    call.name.contains(&self.key)
                        || call.id.contains(&self.key)
                        || reflects_key(&call.input, &self.key)
                })
                || turn
                    .claude
                    .as_ref()
                    .is_some_and(|c| reflects_key(&c.message, &self.key)))
        {
            return Err(ErrorKind::InvalidResponse.into());
        }
        if !output.pending.is_empty() {
            delta(&output.pending);
        }
        Ok(turn)
    }
}

const MAX_CALLS: usize = 64;

fn reflects_key(value: &Value, key: &str) -> bool {
    match value {
        Value::String(s) => s.contains(key),
        Value::Array(items) => items.iter().any(|item| reflects_key(item, key)),
        Value::Object(fields) => fields
            .iter()
            .any(|(name, value)| name.contains(key) || reflects_key(value, key)),
        _ => false,
    }
}

/// Hold a possible credential prefix across deltas so even a provider reflecting the
/// authorization header in split text events cannot put the key on the subscriber stream.
struct Output<'a> {
    delta: &'a Delta<'a>,
    key: &'a str,
    pending: String,
}

impl Output<'_> {
    fn push(&mut self, text: &str) -> Result<(), Error> {
        if self.key.is_empty() {
            (self.delta)(text);
            return Ok(());
        }
        self.pending.push_str(text);
        if self.pending.contains(self.key) {
            return Err(ErrorKind::InvalidResponse.into());
        }
        let keep = (1..self.key.len().min(self.pending.len() + 1))
            .rev()
            .find(|len| self.pending.ends_with(&self.key[..*len]))
            .unwrap_or(0);
        let end = self.pending.len() - keep;
        if end > 0 {
            (self.delta)(&self.pending[..end]);
            self.pending.drain(..end);
        }
        Ok(())
    }
}
