use std::sync::{Arc, Mutex};

use anthropic::transport::{
    AttemptOptions, Body, HttpClient, TransportError,
    http::{Request as HttpRequest, Response},
};
use futures_util::stream;
use serde_json::{Value, json};

use super::{
    Engine, Error, ErrorKind, Kind, Message, Request, Stop, Tool, ToolResult, Turn, Usage,
};

const SECRET: &str = "synthetic-fixture-key";
const KINDS: [Kind; 2] = [Kind::Anthropic, Kind::OpenAiCompatible];

fn engine(kind: Kind) -> Engine {
    Engine {
        kind,
        address: (kind == Kind::OpenAiCompatible).then(|| "https://example.invalid/api/v1/".into()),
        model: "model-a".into(),
        key: SECRET.into(),
    }
}

// An in-process server at the HTTP boundary. Every UTF-8 code point and
// JSON token longer than one byte crosses a body-chunk boundary.
struct Server {
    body: String,
    status: u16,
    captured: Arc<Mutex<Option<Value>>>,
}

impl HttpClient for Server {
    async fn send(
        &self,
        req: HttpRequest<Body>,
        options: AttemptOptions,
    ) -> Result<Response<Body>, TransportError> {
        assert_eq!(options.max_retries, 0);
        assert_eq!(options.retries_taken, 0);
        assert!(
            req.headers()
                .values()
                .any(|h| h.is_sensitive() && h.to_str().is_ok_and(|s| s.ends_with(SECRET)))
        );
        let metadata = req.method() == "GET";
        if metadata {
            assert!(matches!(
                req.uri().path(),
                "/v1/models/model-a" | "/api/v1/models"
            ));
        } else {
            assert_eq!(req.method(), "POST");
            assert!(matches!(
                req.uri().path(),
                "/v1/messages" | "/api/v1/chat/completions"
            ));
            let bytes = req.into_body().try_into_bytes().unwrap();
            let payload: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(!payload.to_string().contains(SECRET));
            assert!(self.captured.lock().unwrap().replace(payload).is_none());
        }
        let bytes = self
            .body
            .clone()
            .into_bytes()
            .into_iter()
            .map(|b| Ok::<_, TransportError>(vec![b]));
        let mut response = Response::builder().status(self.status).header(
            "content-type",
            if metadata || self.status != 200 {
                "application/json"
            } else {
                "text/event-stream"
            },
        );
        if self.status == 429 {
            response = response.header("retry-after", "13");
        }
        Ok(response
            .body(Body::from_stream(stream::iter(bytes)))
            .unwrap())
    }
}

async fn bounded<T>(task: impl Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(30), task)
        .await
        .unwrap()
}

async fn run(
    engine: &Engine,
    history: &[Message],
    status: u16,
    body: String,
) -> (Result<Turn, Error>, String, Value) {
    let tools = [Tool {
        name: "inspect".into(),
        description: "Inspect one title".into(),
        schema: json!({
            "type":"object", "required":["name"], "properties":{"name":{"type":"string"}}
        }),
    }];
    let request = Request {
        system: "Use tools.",
        history,
        tools: &tools,
        max_tokens: 200,
    };
    let captured = Arc::new(Mutex::new(None));
    let http = Server {
        body,
        status,
        captured: captured.clone(),
    };
    let text = Mutex::new(String::new());
    let turn =
        bounded(engine.stream_via(http, request, &|s| text.lock().unwrap().push_str(s))).await;
    let sent = captured
        .lock()
        .unwrap()
        .take()
        .expect("exactly one HTTP request");
    (turn, text.into_inner().unwrap(), sent)
}

fn question() -> [Message; 1] {
    [Message::User("Olá".into())]
}

fn claude(reason: &str, tail: &str) -> String {
    let events = [
        json!({"type":"message_start","message":{"id":"m","type":"message","role":"assistant",
            "content":[],"model":"model-a","stop_reason":null,"stop_sequence":null,
            "usage":{"input_tokens":7,"cache_creation_input_tokens":2,"cache_read_input_tokens":4,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"opaque"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"signed"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Ação"}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","name":"inspect","id":"t","input":{}}}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"name\":"}}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":tail}}),
        json!({"type":"content_block_stop","index":2}),
        json!({"type":"message_delta","delta":{"stop_reason":reason,"stop_sequence":null},"usage":{"output_tokens":9}}),
        json!({"type":"message_stop"}),
    ];
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect()
}

fn compatible(reason: &str, tail: &str, usage: bool) -> String {
    let mut frames = vec![
        json!({"choices":[{"delta":{"content":"Ação","tool_calls":[
            {"index":0,"type":"function","id":"one","function":{"name":"ins","arguments":"{\"name\":"}},
            {"index":1,"type":"function","id":"two","function":{"name":"inspect","arguments":"{\"name\":\"á"}}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[
            {"index":1,"function":{"arguments":"b\"}"}},
            {"index":0,"function":{"name":"pect","arguments":tail}}]}}]}),
        json!({"choices":[{"delta":{},"finish_reason":reason}]}),
    ];
    if usage {
        frames.push(
            json!({"choices":[],"usage":{"prompt_tokens":11,"completion_tokens":9,
            "prompt_tokens_details":{"cached_tokens":4}}}),
        );
    }
    let data: String = frames
        .iter()
        .map(|value| format!("data: {value}\r\n\r\n"))
        .collect();
    format!(": ping\r\n\r\n{data}data: [DONE]\r\n\r\n")
}

const TAIL: &str = "\"á\"}";

#[tokio::test]
async fn anthropic_stream_preserves_signed_blocks_only_on_same_model() {
    let mut provider = engine(Kind::Anthropic);
    let (response, delta, sent) = run(&provider, &question(), 200, claude("tool_use", TAIL)).await;
    assert_eq!(delta, "Ação");
    let turn = response.unwrap();
    assert_eq!(turn.stop, Stop::ToolUse);
    assert_eq!(turn.text, delta);
    assert_eq!(turn.calls.len(), 1);
    assert_eq!(turn.calls[0].input, json!({"name":"á"}));
    assert_eq!(
        turn.usage,
        Some(Usage {
            input: 7,
            cache_read: 4,
            cache_write: 2,
            output: 9
        })
    );
    assert_eq!(sent["stream"], true);
    assert_eq!(sent["thinking"]["type"], "adaptive");
    assert_eq!(sent["output_config"]["effort"], "medium");
    assert_eq!(sent["tools"][0]["eager_input_streaming"], true);
    assert_eq!(sent["system"][0]["cache_control"]["type"], "ephemeral");

    let stored = serde_json::to_vec(&Message::Assistant(turn)).unwrap();
    let history = [
        Message::User("Olá".into()),
        serde_json::from_slice(&stored).unwrap(),
        Message::Results(vec![ToolResult {
            id: "t".into(),
            content: "Denied.".into(),
            is_error: true,
        }]),
    ];
    let (_, _, continued) = run(&provider, &history, 200, claude("tool_use", TAIL)).await;
    assert_eq!(sent["system"], continued["system"]);
    assert_eq!(sent["tools"], continued["tools"]);
    assert_eq!(sent["messages"][0], continued["messages"][0]);
    let prior = &continued["messages"][1]["content"][0];
    assert_eq!(prior["thinking"], "opaque");
    assert_eq!(prior["signature"], "signed");
    assert_eq!(continued["messages"][2]["content"][0]["is_error"], true);
    assert_eq!(continued["messages"][2]["content"][0]["tool_use_id"], "t");
    provider.model = "model-b".into();
    let (_, _, switched) = run(&provider, &history, 200, claude("tool_use", TAIL)).await;
    assert!(!switched.to_string().contains("signed"));
    assert_eq!(switched["messages"][1]["content"][1]["type"], "tool_use");
    let (_, _, other) = run(
        &engine(Kind::OpenAiCompatible),
        &history,
        200,
        compatible("stop", TAIL, false),
    )
    .await;
    assert!(!other.to_string().contains("signed"));
    assert_eq!(other["messages"][3]["role"], "tool");
}

#[tokio::test]
async fn all_tool_results_are_one_user_message_even_after_changing_engine() {
    let (turn, _, _) = run(
        &engine(Kind::OpenAiCompatible),
        &question(),
        200,
        compatible("tool_calls", TAIL, false),
    )
    .await;
    let turn = turn.unwrap();
    let results = turn
        .calls
        .iter()
        .map(|call| ToolResult {
            id: call.id.clone(),
            content: "fixture".into(),
            is_error: false,
        })
        .collect();
    let history = [
        Message::User("Olá".into()),
        Message::Assistant(turn),
        Message::Results(results),
    ];
    let (_, _, payload) = run(
        &engine(Kind::Anthropic),
        &history,
        200,
        claude("tool_use", TAIL),
    )
    .await;
    let messages = payload["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[2]["role"], "user");
    assert_eq!(messages[2]["content"][0]["tool_use_id"], "one");
    assert_eq!(messages[2]["content"][1]["tool_use_id"], "two");
}

#[tokio::test]
async fn compatible_interleaves_calls_and_distinguishes_unknown_usage() {
    for has_usage in [true, false] {
        let (response, delta, sent) = run(
            &engine(Kind::OpenAiCompatible),
            &question(),
            200,
            compatible("tool_calls", TAIL, has_usage),
        )
        .await;
        assert_eq!(sent["stream"], true);
        assert_eq!(sent["stream_options"]["include_usage"], true);
        assert_eq!(sent["tools"][0]["function"]["name"], "inspect");
        let turn = response.unwrap();
        assert_eq!(turn.text, "Ação");
        assert_eq!(turn.text, delta);
        assert_eq!(turn.stop, Stop::ToolUse);
        assert_eq!(turn.calls.len(), 2);
        assert_eq!(turn.calls[0].name, "inspect");
        assert_eq!(turn.calls[0].input, json!({"name":"á"}));
        assert_eq!(turn.calls[1].input, json!({"name":"áb"}));
        assert_eq!(
            turn.usage,
            has_usage.then_some(Usage {
                input: 7,
                cache_read: 4,
                cache_write: 0,
                output: 9
            })
        );
    }
}

#[tokio::test]
async fn non_tool_stops_never_authorize_a_call() {
    for (reason, stop) in [
        ("refusal", Stop::Refusal),
        ("max_tokens", Stop::MaxTokens),
        ("pause_turn", Stop::PauseTurn),
        ("schema_enforcement_failed", Stop::SchemaEnforcementFailed),
        ("future_reason", Stop::Unknown),
    ] {
        let (result, _, _) = run(
            &engine(Kind::Anthropic),
            &question(),
            200,
            claude(reason, TAIL),
        )
        .await;
        let turn = result.unwrap();
        assert_eq!(turn.stop, stop);
        assert!(turn.calls.is_empty());
    }
    for reason in ["length", "future_reason", "stop", "content_filter"] {
        let (result, _, _) = run(
            &engine(Kind::OpenAiCompatible),
            &question(),
            200,
            compatible(reason, TAIL, false),
        )
        .await;
        assert!(result.unwrap().calls.is_empty());
    }
}

#[tokio::test]
async fn a_second_message_or_late_block_cannot_change_an_authorized_turn() {
    let valid = claude("tool_use", TAIL);
    let (start, _) = valid.split_once("\n\n").unwrap();
    let (blocks, end) = valid.split_once("event: message_delta").unwrap();
    let (delta, stop) = end.split_once("event: message_stop").unwrap();
    for body in [
        format!("{start}\n\n{valid}"),
        format!(
            "{blocks}event: message_delta{delta}event: message_delta{delta}event: message_stop{stop}"
        ),
        valid.replace(
            "event: content_block_start",
            &format!("event: message_delta{delta}event: content_block_start"),
        ),
    ] {
        let (result, _, _) = run(&engine(Kind::Anthropic), &question(), 200, body).await;
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn incomplete_stream_or_invalid_json_discards_all_calls() {
    for (kind, mut body, invalid) in [
        (
            Kind::Anthropic,
            claude("tool_use", TAIL),
            claude("tool_use", "broken"),
        ),
        (
            Kind::OpenAiCompatible,
            compatible("tool_calls", TAIL, false),
            compatible("tool_calls", "broken", false),
        ),
    ] {
        body.truncate(body.len() - 7);
        for stream in [body, invalid] {
            assert!(
                run(&engine(kind), &question(), 200, stream)
                    .await
                    .0
                    .is_err()
            );
        }
    }
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn providers_return_only_safe_typed_errors_and_retry_delays() {
    let logs = Log::default();
    let writer = logs.clone();
    // The directive wins even over an operator who asks for the bodies.
    let filter = tracing_subscriber::EnvFilter::new("trace,anthropic::http::body=trace")
        .add_directive(crate::PRIVATE_BODIES_OFF.parse().unwrap());
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(move || writer.clone())
            .finish(),
    );
    for kind in KINDS {
        for (status, expected) in [
            (401, ErrorKind::Unauthorized),
            (429, ErrorKind::RateLimited),
            (500, ErrorKind::Unavailable),
        ] {
            let body = json!({"type":"error","error":{"message":SECRET}}).to_string();
            let (result, delta, _) = run(&engine(kind), &question(), status, body.clone()).await;
            let error = result.err().unwrap();
            tracing::info!(?error, "fixture failure");
            assert_eq!(error.kind, expected);
            assert_eq!(
                error.retry_after.map(|d| d.as_secs()),
                (status == 429).then_some(13)
            );
            assert!(!format!("{error:?}").contains(SECRET));
            assert!(delta.is_empty());
            let server = Server {
                body,
                status,
                captured: Arc::default(),
            };
            assert_eq!(bounded(engine(kind).test_via(server)).await, Err(error));
        }
    }
    let bytes = logs.0.lock().unwrap();
    let logs = String::from_utf8_lossy(&bytes);
    assert!(logs.contains("fixture failure"));
    assert!(!logs.contains(SECRET));
}

#[tokio::test]
async fn connection_test_only_checks_model_metadata() {
    for (kind, body) in [
        (Kind::OpenAiCompatible, json!({"data":[{"id":"model-a"}]})),
        (
            Kind::Anthropic,
            json!({"type":"model","id":"model-a","display_name":"Fixture","lifecycle":"active","created_at":"2001-01-01T00:00:00Z"}),
        ),
    ] {
        let captured = Arc::new(Mutex::new(None));
        let server = Server {
            body: body.to_string(),
            status: 200,
            captured: captured.clone(),
        };
        bounded(engine(kind).test_via(server)).await.unwrap();
        assert!(captured.lock().unwrap().is_none());
    }
}

#[tokio::test]
async fn reflected_key_never_reaches_a_delta() {
    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"synthetic-\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"fixture-key\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let (result, delta, _) = run(
        &engine(Kind::OpenAiCompatible),
        &question(),
        200,
        body.into(),
    )
    .await;
    assert_eq!(result.err().unwrap().kind, ErrorKind::InvalidResponse);
    assert!(delta.is_empty());
}

#[tokio::test]
async fn cancelling_drops_the_live_response_body() {
    for kind in KINDS {
        let polled = Arc::new(tokio::sync::Notify::new());
        let ownership = Arc::new(());
        let server = anthropic::transport::client_fn({
            let polled = polled.clone();
            let ownership = ownership.clone();
            move |_, _| async move {
                let body = Body::from_stream(stream::poll_fn(move |_| {
                    // Retain a handle only while the transport or the HTTP body lives.
                    let _guard = &ownership;
                    polled.notify_one();
                    std::task::Poll::<Option<Result<Vec<u8>, TransportError>>>::Pending
                }));
                Ok(Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(body)
                    .unwrap())
            }
        });
        let provider = engine(kind);
        let history = question();
        let request = Request {
            system: "Fixture",
            history: &history,
            tools: &[],
            max_tokens: 1,
        };
        {
            let ignore = |_: &str| {};
            let mut response = Box::pin(provider.stream_via(server, request, &ignore));
            bounded(async {
                tokio::select! {
                    () = polled.notified() => {},
                    _ = &mut response => panic!("stream should still be open"),
                }
            })
            .await;
            assert!(Arc::strong_count(&ownership) > 1);
        }
        assert_eq!(Arc::strong_count(&ownership), 1);
    }
}

#[test]
fn endpoint_is_operator_http_without_credentials_or_query() {
    let mut provider = engine(Kind::OpenAiCompatible);
    for address in [
        "file:///invalid",
        "https://user@example.invalid/",
        "https://example.invalid/?token=x",
        "https://example.invalid/#x",
    ] {
        provider.address = Some(address.into());
        assert_eq!(
            provider.validate().unwrap_err().kind,
            ErrorKind::InvalidEngine
        );
    }
    provider.address = Some("https://example.invalid/".into());
    provider.kind = Kind::Anthropic;
    assert_eq!(
        provider.validate().unwrap_err().kind,
        ErrorKind::InvalidEngine
    );
}

#[tokio::test]
async fn rate_limit_after_message_start_is_not_a_free_rejection() {
    let prefix = claude("end_turn", "null}");
    let (start, _) = prefix.split_once("\n\n").unwrap();
    let event = json!({"type":"error","error":{"type":"rate_limit_error","message":"fixture"}});
    let body = format!("{start}\n\nevent: error\ndata: {event}\n\n");
    let (result, text, _) = run(&engine(Kind::Anthropic), &question(), 200, body).await;
    assert!(text.is_empty());
    let error = result.err().unwrap();
    assert_eq!(error.kind, ErrorKind::RateLimited);
    assert!(!error.unbilled_rejection());
    let (result, _, _) = run(
        &engine(Kind::Anthropic),
        &question(),
        429,
        event.to_string(),
    )
    .await;
    assert!(result.err().unwrap().unbilled_rejection());
}
