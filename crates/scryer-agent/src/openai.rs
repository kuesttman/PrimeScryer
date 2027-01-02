use std::collections::BTreeMap;

use anthropic::{
    streaming::ServerSentEvents,
    transport::{
        AttemptOptions, Body, HttpClient,
        http::{
            self, HeaderValue, Method,
            header::{AUTHORIZATION, CONTENT_TYPE},
        },
    },
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::http::{MAX_EVENT_BYTES, failure};
use crate::{
    Call, Engine, Error, ErrorKind, MAX_CALLS, Message, Output, Request, Stop, Turn, Usage,
};

pub(super) fn base_url(engine: &Engine) -> Result<reqwest::Url, Error> {
    let raw = engine.address.as_deref().ok_or(ErrorKind::InvalidEngine)?;
    let url = scryer_outbound_http::validate_operator_http_url(raw, "agent")
        .map_err(|_| ErrorKind::InvalidEngine)?;
    if url.query().is_some() || url.fragment().is_some() || url.cannot_be_a_base() {
        return Err(ErrorKind::InvalidEngine.into());
    }
    Ok(url)
}

async fn send(
    engine: &Engine,
    transport: impl HttpClient,
    payload: Option<Value>,
) -> Result<Body, Error> {
    let mut url = base_url(engine)?;
    let mut request = http::Request::builder();
    let body = if let Some(payload) = payload {
        url.path_segments_mut()
            .map_err(|_| ErrorKind::InvalidEngine)?
            .pop_if_empty()
            .push("chat")
            .push("completions");
        request = request
            .method(Method::POST)
            .header(CONTENT_TYPE, "application/json")
            .header("accept", "text/event-stream");
        Body::from(payload)
    } else {
        url.path_segments_mut()
            .map_err(|_| ErrorKind::InvalidEngine)?
            .pop_if_empty()
            .push("models");
        Body::empty()
    };
    if !engine.key.is_empty() {
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", engine.key))
            .map_err(|_| ErrorKind::InvalidEngine)?;
        auth.set_sensitive(true);
        request = request.header(AUTHORIZATION, auth);
    }
    let request = request
        .uri(url.as_str())
        .body(body)
        .map_err(|_| ErrorKind::InvalidEngine)?;
    let response = transport
        .send(request, AttemptOptions::default())
        .await
        .map_err(|_| ErrorKind::Unavailable)?;
    if !response.status().is_success() {
        return Err(failure(response.status(), response.headers()));
    }
    Ok(response.into_body())
}

pub(super) async fn test(engine: &Engine, transport: impl HttpClient) -> Result<(), Error> {
    let bytes = send(engine, transport, None)
        .await?
        .bytes()
        .await
        .map_err(|_| ErrorKind::Unavailable)?;
    #[derive(Deserialize)]
    struct Models {
        data: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        id: String,
    }
    let models: Models = serde_json::from_slice(&bytes).map_err(|_| ErrorKind::InvalidResponse)?;
    if !models.data.iter().any(|model| model.id == engine.model) {
        return Err(ErrorKind::Rejected.into());
    }
    Ok(())
}

fn payload(engine: &Engine, request: Request<'_>) -> Value {
    let mut messages = vec![json!({"role":"system","content":request.system})];
    for message in request.history {
        match message {
            Message::User(text) => messages.push(json!({"role":"user","content":text})),
            Message::Assistant(turn) => {
                if turn.text.is_empty() && turn.calls.is_empty() {
                    continue;
                }
                let mut msg = json!({"role":"assistant","content":turn.text});
                if !turn.calls.is_empty() {
                    msg["tool_calls"] = Value::Array(
                        turn.calls
                            .iter()
                            .map(|call| {
                                json!({
                                    "type":"function","id":call.id,
                                    "function":{"name":call.name,"arguments":call.input.to_string()}
                                })
                            })
                            .collect(),
                    );
                }
                messages.push(msg);
            }
            Message::Results(results) => messages.extend(results.iter().map(|result| {
                json!({
                    "role":"tool","tool_call_id":result.id,"content":result.content
                })
            })),
        }
    }
    let tools: Vec<_> = request.tools.iter().map(|tool| json!({"type":"function",
        "function":{"name":tool.name,"description":tool.description,"parameters":tool.schema}
    })).collect();
    json!({
        "model":engine.model,"messages":messages,"max_tokens":request.max_tokens,
        "stream":true,"stream_options":{"include_usage":true},"tools":tools
    })
}

#[derive(Deserialize)]
struct Chunk {
    choices: Vec<Choice>,
    usage: Option<Counts>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct Counts {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    prompt_tokens_details: Option<Details>,
}

#[derive(Deserialize)]
struct Details {
    cached_tokens: Option<u64>,
}

impl Counts {
    fn usage(&self) -> Option<Usage> {
        let cache_read = self
            .prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens)
            .unwrap_or_default();
        Some(Usage {
            input: self.prompt_tokens?.checked_sub(cache_read)?,
            output: self.completion_tokens?,
            cache_read,
            cache_write: 0,
        })
    }
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    index: usize,
    delta: Option<Delta>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
    refusal: Option<String>,
    tool_calls: Option<Vec<Fragment>>,
}

#[derive(Deserialize)]
struct Fragment {
    index: usize,
    id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    function: Option<Function>,
}

#[derive(Deserialize)]
struct Function {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Default)]
struct Pending {
    id: String,
    name: String,
    arguments: String,
}

impl Pending {
    fn append(&mut self, fragment: Fragment) -> Result<(), Error> {
        if fragment
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "function")
        {
            return Err(ErrorKind::InvalidResponse.into());
        }
        if let Some(id) = fragment.id {
            self.id.push_str(&id);
        }
        if let Some(f) = fragment.function {
            if let Some(name) = f.name {
                self.name.push_str(&name);
            }
            if let Some(args) = f.arguments {
                self.arguments.push_str(&args);
            }
        }
        Ok(())
    }
}

pub(super) async fn stream(
    engine: &Engine,
    transport: impl HttpClient,
    request: Request<'_>,
    output: &mut Output<'_>,
) -> Result<Turn, Error> {
    let body = send(engine, transport, Some(payload(engine, request))).await?;
    let mut events = ServerSentEvents::from_body(body).max_event_bytes(MAX_EVENT_BYTES);
    let mut text = String::new();
    let mut pending = BTreeMap::<usize, Pending>::new();
    let mut stop = None;
    let mut refused = false;
    let mut usage = None;
    loop {
        let event = events
            .try_next()
            .await
            .map_err(|_| ErrorKind::InvalidResponse)?
            .ok_or(ErrorKind::InvalidResponse)?;
        if event.data().is_empty() {
            continue;
        }
        if event.data().trim() == "[DONE]" {
            break;
        }
        let chunk: Chunk =
            serde_json::from_str(event.data()).map_err(|_| ErrorKind::InvalidResponse)?;
        if chunk.error.is_some() || chunk.choices.len() > 1 {
            return Err(ErrorKind::InvalidResponse.into());
        }
        if let Some(counts) = chunk.usage {
            usage = counts.usage();
        }
        let Some(choice) = chunk.choices.into_iter().next() else {
            continue;
        };
        if choice.index != 0 || stop.is_some() {
            return Err(ErrorKind::InvalidResponse.into());
        }
        if let Some(delta) = choice.delta {
            refused |= delta.refusal.is_some_and(|s| !s.is_empty());
            if let Some(part) = delta.content {
                output.push(&part)?;
                text.push_str(&part);
            }
            for fragment in delta.tool_calls.unwrap_or_default() {
                if fragment.index >= MAX_CALLS {
                    return Err(ErrorKind::InvalidResponse.into());
                }
                pending
                    .entry(fragment.index)
                    .or_default()
                    .append(fragment)?;
            }
        }
        stop = choice.finish_reason.as_deref().map(|reason| match reason {
            "stop" => Stop::End,
            "length" => Stop::MaxTokens,
            "content_filter" | "refusal" => Stop::Refusal,
            "tool_calls" => Stop::ToolUse,
            _ => Stop::Unknown,
        });
    }
    let stop = if refused {
        Stop::Refusal
    } else {
        stop.ok_or(ErrorKind::InvalidResponse)?
    };
    let mut calls = Vec::new();
    if stop == Stop::ToolUse {
        for (index, call) in pending {
            if index != calls.len() {
                return Err(ErrorKind::InvalidResponse.into());
            }
            calls.push(Call {
                id: call.id,
                name: call.name,
                input: serde_json::from_str(&call.arguments)
                    .map_err(|_| ErrorKind::InvalidResponse)?,
            });
        }
    }
    Ok(Turn {
        text,
        calls,
        usage,
        stop,
        claude: None,
    })
}
