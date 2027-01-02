use anthropic::{
    ApiErrorKind, CallError, Client, StreamError,
    transport::HttpClient,
    types::messages::{
        CacheControl, ContentBlock, ContentBlockParam, EffortLevel, MessageCreateParams,
        MessageParam, MessageStreamEvent, OutputConfig, StopReason, TextBlockParam,
        ThinkingConfigAdaptive, Tool, ToolInputSchema, ToolResultBlockParam, ToolUseBlockParam,
    },
};
use serde_json::Value;

use crate::{
    Call, Continuation, Engine, Error, ErrorKind, Message, Output, Request, Stop, Turn, Usage, http,
};

fn client(engine: &Engine, transport: impl HttpClient) -> Result<Client, Error> {
    Client::builder()
        .http_client(transport)
        .api_key(&engine.key)
        .max_retries(0)
        .max_redirects(0)
        .max_event_bytes(http::MAX_EVENT_BYTES)
        .max_response_bytes(http::MAX_BYTES)
        .build()
        .map_err(|_| ErrorKind::InvalidEngine.into())
}

fn call_failure(error: CallError) -> Error {
    match error {
        CallError::Api(api) => {
            let mut failure = http::failure(api.status(), api.headers());
            failure.retry_after = api.retry_after().or(failure.retry_after);
            failure
        }
        CallError::Request(_) => ErrorKind::Rejected.into(),
        CallError::Decode(_) => ErrorKind::InvalidResponse.into(),
        _ => ErrorKind::Unavailable.into(),
    }
}

fn stream_failure(error: StreamError) -> Error {
    match error {
        StreamError::Event(event) => {
            let kind = match event.kind() {
                ApiErrorKind::RateLimit => ErrorKind::RateLimited,
                ApiErrorKind::Authentication | ApiErrorKind::PermissionDenied => {
                    ErrorKind::Unauthorized
                }
                _ if event.is_client_error() => ErrorKind::Rejected,
                _ => ErrorKind::Unavailable,
            };
            return Error {
                kind,
                retry_after: event.retry_after(),
                stream_error_event: true,
            };
        }
        StreamError::Timeout(_) | StreamError::Connection(_) => ErrorKind::Unavailable,
        _ => ErrorKind::InvalidResponse,
    }
    .into()
}

pub(super) async fn test(engine: &Engine, transport: impl HttpClient) -> Result<(), Error> {
    let model = client(engine, transport)?
        .models()
        .retrieve(engine.model.as_str())
        .await
        .map_err(call_failure)?;
    if model.id.is_empty() {
        return Err(ErrorKind::InvalidResponse.into());
    }
    if matches!(
        model.lifecycle,
        anthropic::types::models::ModelInfoLifecycle::Retired
    ) {
        return Err(ErrorKind::Rejected.into());
    }
    Ok(())
}

fn history(message: &Message, model: &str) -> Option<MessageParam> {
    match message {
        Message::User(text) => Some(MessageParam::user(text)),
        Message::Results(results) => Some(MessageParam::user(
            results
                .iter()
                .map(|result| {
                    ToolResultBlockParam::new(&result.id)
                        .content(result.content.as_str())
                        .is_error(result.is_error)
                })
                .collect::<Vec<_>>(),
        )),
        Message::Assistant(turn) => {
            if let Some(previous) = &turn.claude
                && previous.model == model
            {
                return Some(MessageParam::from_raw(previous.message.clone()));
            }
            // A different model gets portable content, never another model's signed thinking.
            let mut blocks: Vec<ContentBlockParam> = Vec::new();
            if !turn.text.is_empty() {
                blocks.push(TextBlockParam::new(&turn.text).into());
            }
            for call in &turn.calls {
                blocks.push(
                    ToolUseBlockParam::builder()
                        .id(&call.id)
                        .name(&call.name)
                        .input(call.input.clone())
                        .build()
                        .into(),
                );
            }
            (!blocks.is_empty()).then(|| MessageParam::assistant(blocks))
        }
    }
}

pub(super) async fn stream(
    engine: &Engine,
    transport: impl HttpClient,
    request: Request<'_>,
    output: &mut Output<'_>,
) -> Result<Turn, Error> {
    // Tools precede system on the wire; this one breakpoint covers the entire stable prefix.
    let system = TextBlockParam::new(request.system).cache_control(CacheControl::ephemeral());
    let mut params = MessageCreateParams::new(
        engine.model.as_str(),
        request
            .history
            .iter()
            .filter_map(|msg| history(msg, &engine.model)),
        i64::from(request.max_tokens),
    )
    .system([system])
    .thinking(ThinkingConfigAdaptive::new())
    .output_config(OutputConfig::new().effort(EffortLevel::Medium));
    for tool in request.tools {
        let schema =
            ToolInputSchema::try_from(tool.schema.clone()).map_err(|_| ErrorKind::Rejected)?;
        params = params.add_tool(
            Tool::new(&tool.name, schema)
                .description(tool.description.as_str())
                .eager_input_streaming(true),
        );
    }

    let mut stream = client(engine, transport)?
        .messages()
        .create_stream(params)
        .accumulate()
        .await
        .map_err(call_failure)?;
    let mut next_index = 0;
    let mut started = false;
    let mut open = false;
    let mut stopped = false;
    let mut finished = false;
    while let Some(event) = stream.try_next().await.map_err(stream_failure)? {
        // The SDK can accumulate a partial block for max_tokens. Even a complete
        // JSON prefix is insufficient to run a call without its block boundary.
        if finished || (stopped && !matches!(event, MessageStreamEvent::MessageStop(_))) {
            return Err(ErrorKind::InvalidResponse.into());
        }
        match &event {
            MessageStreamEvent::MessageStart(start)
                if !started
                    && start.message.stop_reason.is_none()
                    && start.message.content.is_empty() =>
            {
                started = true;
            }
            MessageStreamEvent::MessageStart(_) => return Err(ErrorKind::InvalidResponse.into()),
            _ if !started => return Err(ErrorKind::InvalidResponse.into()),
            MessageStreamEvent::MessageDelta(update) => {
                stopped = update.delta.stop_reason.is_some()
            }
            MessageStreamEvent::ContentBlockStart(start) if !open && start.index == next_index => {
                open = true
            }
            MessageStreamEvent::ContentBlockStop(end) if open && end.index == next_index => {
                open = false;
                next_index += 1;
            }
            MessageStreamEvent::ContentBlockDelta(delta) if open && delta.index == next_index => {}
            MessageStreamEvent::ContentBlockStart(_)
            | MessageStreamEvent::ContentBlockStop(_)
            | MessageStreamEvent::ContentBlockDelta(_) => {
                return Err(ErrorKind::InvalidResponse.into());
            }
            MessageStreamEvent::MessageStop(_) => finished = true,
            _ => {}
        }
        if let Some(text) = event.text_delta() {
            output.push(text)?;
        }
    }
    let mut message = stream.final_message().await.map_err(stream_failure)?;
    let stop = match message.stop_reason.as_ref() {
        Some(StopReason::EndTurn | StopReason::StopSequence) => Stop::End,
        Some(StopReason::ToolUse) => Stop::ToolUse,
        Some(StopReason::Refusal) => Stop::Refusal,
        Some(StopReason::MaxTokens | StopReason::ModelContextWindowExceeded) => Stop::MaxTokens,
        Some(StopReason::PauseTurn) => Stop::PauseTurn,
        Some(StopReason::SchemaEnforcementFailed) => Stop::SchemaEnforcementFailed,
        _ => Stop::Unknown,
    };
    let tokens = |count: i64| u64::try_from(count).map_err(|_| ErrorKind::InvalidResponse);
    let usage = Some(Usage {
        input: tokens(message.usage.input_tokens)?,
        output: tokens(message.usage.output_tokens)?,
        cache_read: tokens(message.usage.cache_read_input_tokens.unwrap_or_default())?,
        cache_write: tokens(
            message
                .usage
                .cache_creation_input_tokens
                .unwrap_or_default(),
        )?,
    });
    let text = message.text();
    let mut calls = Vec::new();
    if stop == Stop::ToolUse {
        if !stopped || !finished || open || next_index as usize != message.content.len() {
            return Err(ErrorKind::InvalidResponse.into());
        }
        for tool in message.tool_uses() {
            calls.push(Call {
                id: tool.id.clone(),
                name: tool.name.clone(),
                // The SDK marks incomplete eager JSON even when it can produce a Value.
                input: tool
                    .parse_input::<Value>()
                    .map_err(|_| ErrorKind::InvalidResponse)?,
            });
        }
    }
    let claude = if matches!(stop, Stop::ToolUse | Stop::PauseTurn | Stop::End) {
        // A non-tool stop must never leave a client tool call without a result
        // in the next request. Keep signed thinking blocks unchanged.
        message.content.retain(|block| match block {
            ContentBlock::Text(t) => !t.text.is_empty(),
            ContentBlock::ToolUse(_) => stop == Stop::ToolUse,
            _ => true,
        });
        if message.content.is_empty() {
            None
        } else {
            Some(Continuation {
                model: engine.model.clone(),
                message: serde_json::to_value(MessageParam::from(message))
                    .map_err(|_| ErrorKind::InvalidResponse)?,
            })
        }
    } else {
        None
    };
    Ok(Turn {
        text,
        calls,
        usage,
        stop,
        claude,
    })
}
