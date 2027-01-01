use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::stream;
use fictil_agent::provider::sse::SseParser;
use fictil_agent::{
    build_provider, AgentBackend, AgentError, ChatMessage, ContentPart, LlmRequest, LlmStreamEvent,
    Role, StreamSink, TokenUsage, ToolCall, ToolDefinition, ToolResult,
};
use fictil_core::{AiConfig, AiProviderKind, REDACTED_PLACEHOLDER};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default)]
struct CapturedRequest {
    headers: HashMap<String, String>,
    query: HashMap<String, String>,
    path: String,
    body: Value,
}

#[derive(Clone)]
struct MockState {
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    chunks: Vec<Bytes>,
    chunk_delay: Duration,
    tail_hang: bool,
    status: StatusCode,
    error_body: String,
}

impl MockState {
    fn sse(chunks: Vec<Bytes>) -> Self {
        Self {
            captured: Arc::new(Mutex::new(Vec::new())),
            chunks,
            chunk_delay: Duration::ZERO,
            tail_hang: false,
            status: StatusCode::OK,
            error_body: String::new(),
        }
    }

    fn error(status: StatusCode, body: impl Into<String>) -> Self {
        Self {
            captured: Arc::new(Mutex::new(Vec::new())),
            chunks: Vec::new(),
            chunk_delay: Duration::ZERO,
            tail_hang: false,
            status,
            error_body: body.into(),
        }
    }
}

fn capture(
    state: &MockState,
    path: String,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    body: Value,
) {
    let mut hdrs = HashMap::new();
    for (k, v) in headers {
        if let Ok(s) = v.to_str() {
            hdrs.insert(k.as_str().to_ascii_lowercase(), s.to_string());
        }
    }
    state.captured.lock().unwrap().push(CapturedRequest {
        headers: hdrs,
        query: query.clone(),
        path,
        body,
    });
}

fn build_sse_response(state: MockState) -> Response {
    if state.status != StatusCode::OK {
        return Response::builder()
            .status(state.status)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(state.error_body))
            .unwrap();
    }

    let chunks = state.chunks;
    let delay = state.chunk_delay;
    let tail_hang = state.tail_hang;

    let s = stream::unfold((chunks.into_iter(), false), move |(mut iter, sent_any)| async move {
        if let Some(chunk) = iter.next() {
            if sent_any && !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Some((Ok::<Bytes, Infallible>(chunk), (iter, true)))
        } else if tail_hang {
            tokio::time::sleep(Duration::from_secs(10)).await;
            None
        } else {
            None
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(s))
        .unwrap()
}

async fn spawn_server(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

fn sample_request() -> LlmRequest {
    LlmRequest {
        system_prompt: Some("You are Fictil.".into()),
        messages: vec![
            ChatMessage {
                role: Role::User,
                parts: vec![
                    ContentPart::Text("Inspect this screen".into()),
                    ContentPart::ImagePngBase64 {
                        data: "iVBORw0KGgo=".into(),
                    },
                ],
            },
            ChatMessage {
                role: Role::Assistant,
                parts: vec![ContentPart::ToolCall(ToolCall {
                    id: "call_prev".into(),
                    name: "read_file".into(),
                    arguments: json!({"path": "package.json"}),
                })],
            },
            ChatMessage {
                role: Role::Tool,
                parts: vec![ContentPart::ToolResult(ToolResult {
                    call_id: "call_prev".into(),
                    name: "read_file".into(),
                    content: "{\"name\":\"demo\"}".into(),
                    is_error: false,
                })],
            },
        ],
        tools: vec![ToolDefinition {
            name: "patch_file".into(),
            description: "Patch a workspace file".into(),
            parameters_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
        }],
        max_tokens: Some(512),
        temperature: Some(0.0),
    }
}

fn collect_sink() -> (StreamSink, Arc<Mutex<Vec<LlmStreamEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_clone = Arc::clone(&events);
    let sink: StreamSink = Arc::new(move |ev| {
        events_clone.lock().unwrap().push(ev);
    });
    (sink, events)
}

#[tokio::test]
async fn openai_streams_multimodal_utf8_split_tool_calls_and_usage() {
    // Split a 3-byte UTF-8 CJK character "你" (E4 BD A0) across separate TCP chunks.
    let frame_cjk = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"你好\"},\"finish_reason\":null}]}\n\n";
    let raw = frame_cjk.as_bytes();
    let ni_pos = frame_cjk.find('你').unwrap();
    let part1 = Bytes::copy_from_slice(&raw[..ni_pos + 1]);
    let part2 = Bytes::copy_from_slice(&raw[ni_pos + 1..ni_pos + 2]);
    let part3 = Bytes::copy_from_slice(&raw[ni_pos + 2..]);

    let chunks = vec![
        part1,
        part2,
        part3,
        Bytes::from_static(
            b"data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"patch_file\",\"arguments\":\"{\\\"path\\\":\\\"a.py\\\"\"}}]},\"finish_reason\":null}]}\n\n",
        ),
        Bytes::from_static(
            b"data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\",\\\"content\\\":\\\"ok\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        ),
        Bytes::from_static(
            b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":45,\"prompt_tokens_details\":{\"cached_tokens\":30}}}\n\n",
        ),
        Bytes::from_static(b"data: [DONE]\n\n"),
    ];

    let state = MockState::sse(chunks);
    let captured = Arc::clone(&state.captured);
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |State(st): State<MockState>,
                 headers: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 Json(body): Json<Value>| async move {
                    capture(&st, "/v1/chat/completions".into(), &headers, &q, body);
                    build_sse_response(st)
                },
            ),
        )
        .with_state(state);

    let base = spawn_server(app).await;
    let secret = "sk-openai-test-secret-123456";
    let provider = build_provider(
        &AiConfig::from_legacy(
            AiProviderKind::OpenAiCompatible,
            "gpt-4o-mini",
            Some(format!("{base}/v1")),
        ),
        secret.into(),
    )
    .unwrap();

    assert_eq!(provider.provider_kind(), AiProviderKind::OpenAiCompatible);
    let (sink, events) = collect_sink();
    let resp = provider
        .stream_chat(sample_request(), sink, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(resp.text, "你好");
    assert_eq!(resp.stop_reason.as_deref(), Some("tool_calls"));
    assert_eq!(
        resp.usage,
        TokenUsage {
            input_tokens: 120,
            output_tokens: 45,
            cache_read_tokens: 30,
            cache_write_tokens: 0,
        }
    );
    assert_eq!(
        resp.tool_calls,
        vec![ToolCall {
            id: "call_1".into(),
            name: "patch_file".into(),
            arguments: json!({"path": "a.py", "content": "ok"}),
        }]
    );

    let evs = events.lock().unwrap();
    assert!(evs.iter().any(|e| matches!(e, LlmStreamEvent::TextDelta(t) if t == "你好")));
    assert!(evs.iter().any(|e| matches!(e, LlmStreamEvent::ToolCallReady(tc) if tc.id == "call_1")));
    assert!(evs.iter().any(|e| matches!(e, LlmStreamEvent::Usage(u) if u.input_tokens == 120)));
    assert!(matches!(evs.last(), Some(LlmStreamEvent::Done)));

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    assert_eq!(
        req.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-openai-test-secret-123456")
    );
    assert_eq!(req.body["model"], "gpt-4o-mini");
    assert_eq!(req.body["stream"], true);
    let user_content = req.body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(
        user_content[1]["image_url"]["url"],
        "data:image/png;base64,iVBORw0KGgo="
    );
}

#[tokio::test]
async fn openai_loopback_ollama_allows_empty_api_key_and_omits_auth_header() {
    let state = MockState::sse(vec![
        Bytes::from_static(
            b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"local ok\"},\"finish_reason\":\"stop\"}]}\n\n",
        ),
        Bytes::from_static(b"data: [DONE]\n\n"),
    ]);
    let captured = Arc::clone(&state.captured);
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |State(st): State<MockState>,
                 headers: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 Json(body): Json<Value>| async move {
                    capture(&st, "/v1/chat/completions".into(), &headers, &q, body);
                    build_sse_response(st)
                },
            ),
        )
        .with_state(state);

    let base = spawn_server(app).await;
    let provider = build_provider(
        &AiConfig::from_legacy(
            AiProviderKind::OpenAiCompatible,
            "qwen2.5-coder:7b",
            Some(format!("{base}/v1")),
        ),
        String::new(),
    )
    .unwrap();

    let (sink, _events) = collect_sink();
    let resp = provider
        .stream_chat(
            LlmRequest {
                system_prompt: None,
                messages: vec![ChatMessage {
                    role: Role::User,
                    parts: vec![ContentPart::Text("hi".into())],
                }],
                tools: Vec::new(),
                max_tokens: None,
                temperature: None,
            },
            sink,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(resp.text, "local ok");
    let reqs = captured.lock().unwrap();
    assert!(!reqs[0].headers.contains_key("authorization"));
}

#[test]
fn remote_openai_and_anthropic_and_gemini_require_api_key() {
    let remote_openai = build_provider(
        &AiConfig::from_legacy(
            AiProviderKind::OpenAiCompatible,
            "gpt-4o-mini",
            Some("https://api.openai.com/v1".into()),
        ),
        "   ".into(),
    );
    assert!(matches!(remote_openai, Err(AgentError::InvalidConfig(_))));

    let anthropic = build_provider(
        &AiConfig::from_legacy(AiProviderKind::Anthropic, "claude-sonnet-4-20250514", None),
        String::new(),
    );
    assert!(matches!(anthropic, Err(AgentError::InvalidConfig(_))));

    let gemini = build_provider(
        &AiConfig::from_legacy(AiProviderKind::Gemini, "gemini-2.5-flash", None),
        String::new(),
    );
    assert!(matches!(gemini, Err(AgentError::InvalidConfig(_))));
}

#[tokio::test]
async fn anthropic_streams_cache_control_images_and_input_json_delta_tool_calls() {
    let chunks = vec![
        Bytes::from_static(
            b"event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":200,\"output_tokens\":0,\"cache_read_input_tokens\":80,\"cache_creation_input_tokens\":10}}}\r\n\r\n",
        ),
        Bytes::from_static(
            b"event: content_block_start\r\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\r\n\r\n",
        ),
        Bytes::from_static(
            b"event: content_block_delta\r\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Patching \"}}\r\n\r\n",
        ),
        Bytes::from_static(
            b"event: content_block_delta\r\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"now\"}}\r\n\r\n",
        ),
        Bytes::from_static(
            b"event: content_block_stop\r\ndata: {\"type\":\"content_block_stop\",\"index\":0}\r\n\r\n",
        ),
        Bytes::from_static(
            b"event: content_block_start\r\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_01\",\"name\":\"patch_file\",\"input\":{}}}\r\n\r\n",
        ),
        Bytes::from_static(
            b"event: content_block_delta\r\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"main.py\\\"\"}}\r\n\r\n",
        ),
        Bytes::from_static(
            b"event: content_block_delta\r\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\",\\\"content\\\":\\\"print(1)\\\"}\"}}\r\n\r\n",
        ),
        Bytes::from_static(
            b"event: content_block_stop\r\ndata: {\"type\":\"content_block_stop\",\"index\":1}\r\n\r\n",
        ),
        Bytes::from_static(
            b"event: message_delta\r\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":64}}\r\n\r\n",
        ),
        Bytes::from_static(
            b"event: message_stop\r\ndata: {\"type\":\"message_stop\"}\r\n\r\n",
        ),
    ];

    let state = MockState::sse(chunks);
    let captured = Arc::clone(&state.captured);
    let app = Router::new()
        .route(
            "/v1/messages",
            post(
                |State(st): State<MockState>,
                 headers: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 Json(body): Json<Value>| async move {
                    capture(&st, "/v1/messages".into(), &headers, &q, body);
                    build_sse_response(st)
                },
            ),
        )
        .with_state(state);

    let base = spawn_server(app).await;
    let secret = "sk-ant-test-secret-abcdef";
    let provider = build_provider(
        &AiConfig::from_legacy(
            AiProviderKind::Anthropic,
            "claude-sonnet-4-20250514",
            Some(base),
        ),
        secret.into(),
    )
    .unwrap();

    assert_eq!(provider.provider_kind(), AiProviderKind::Anthropic);
    let (sink, events) = collect_sink();
    let resp = provider
        .stream_chat(sample_request(), sink, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(resp.text, "Patching now");
    assert_eq!(resp.stop_reason.as_deref(), Some("tool_use"));
    assert_eq!(
        resp.usage,
        TokenUsage {
            input_tokens: 200,
            output_tokens: 64,
            cache_read_tokens: 80,
            cache_write_tokens: 10,
        }
    );
    assert_eq!(
        resp.tool_calls,
        vec![ToolCall {
            id: "toolu_01".into(),
            name: "patch_file".into(),
            arguments: json!({"path": "main.py", "content": "print(1)"}),
        }]
    );

    let evs = events.lock().unwrap();
    assert!(evs.iter().any(|e| matches!(e, LlmStreamEvent::ToolCallReady(tc) if tc.id == "toolu_01")));
    assert!(matches!(evs.last(), Some(LlmStreamEvent::Done)));

    let reqs = captured.lock().unwrap();
    let req = &reqs[0];
    assert_eq!(req.headers.get("x-api-key").map(String::as_str), Some(secret));
    assert_eq!(
        req.headers.get("anthropic-version").map(String::as_str),
        Some("2023-06-01")
    );
    assert_eq!(
        req.body["system"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
    assert_eq!(req.body["messages"][0]["content"][1]["type"], "image");
    assert_eq!(
        req.body["messages"][0]["content"][1]["source"],
        json!({
            "type": "base64",
            "media_type": "image/png",
            "data": "iVBORw0KGgo="
        })
    );
}

#[tokio::test]
async fn gemini_uses_header_not_query_and_parses_inline_data_and_function_call() {
    let chunks = vec![
        Bytes::from_static(
            b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"thought\":true,\"text\":\"internal reasoning secret\"},{\"text\":\"Checking app\"}]}}]}\n\n",
        ),
        Bytes::from_static(
            b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"id\":\"fc-real-1\",\"name\":\"patch_file\",\"args\":{\"path\":\"app.py\",\"content\":\"fixed\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":90,\"candidatesTokenCount\":22,\"cachedContentTokenCount\":15}}\n\n",
        ),
    ];

    let state = MockState::sse(chunks);
    let captured = Arc::clone(&state.captured);
    let app = Router::new()
        .route(
            "/v1beta/models/{model_action}",
            post(
                |State(st): State<MockState>,
                 Path(model_action): Path<String>,
                 headers: HeaderMap,
                 Query(q): Query<HashMap<String, String>>,
                 Json(body): Json<Value>| async move {
                    capture(
                        &st,
                        format!("/v1beta/models/{model_action}"),
                        &headers,
                        &q,
                        body,
                    );
                    build_sse_response(st)
                },
            ),
        )
        .with_state(state);

    let base = spawn_server(app).await;
    let secret = "AIzaSyTestSecretKey987654";
    let provider = build_provider(
        &AiConfig::from_legacy(AiProviderKind::Gemini, "gemini-2.5-flash", Some(base)),
        secret.into(),
    )
    .unwrap();

    assert_eq!(provider.provider_kind(), AiProviderKind::Gemini);
    let (sink, events) = collect_sink();
    let resp = provider
        .stream_chat(sample_request(), sink, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(resp.text, "Checking app");
    assert!(!resp.text.contains("internal reasoning"));
    assert_eq!(resp.stop_reason.as_deref(), Some("STOP"));
    assert_eq!(
        resp.usage,
        TokenUsage {
            input_tokens: 90,
            output_tokens: 22,
            cache_read_tokens: 15,
            cache_write_tokens: 0,
        }
    );
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].id, "fc-real-1");
    assert_eq!(resp.tool_calls[0].name, "patch_file");
    assert_eq!(
        resp.tool_calls[0].arguments,
        json!({"path": "app.py", "content": "fixed"})
    );

    let evs = events.lock().unwrap();
    assert!(evs.iter().any(|e| matches!(e, LlmStreamEvent::TextDelta(t) if t == "Checking app")));
    assert!(!evs.iter().any(|e| matches!(e, LlmStreamEvent::TextDelta(t) if t.contains("internal reasoning"))));
    assert!(evs.iter().any(|e| matches!(e, LlmStreamEvent::ToolCallReady(tc) if tc.id == "fc-real-1" && tc.name == "patch_file")));
    assert!(matches!(evs.last(), Some(LlmStreamEvent::Done)));

    let reqs = captured.lock().unwrap();
    let req = &reqs[0];
    assert_eq!(req.path, "/v1beta/models/gemini-2.5-flash:streamGenerateContent");
    assert_eq!(req.query.get("alt").map(String::as_str), Some("sse"));
    assert!(!req.query.contains_key("key"));
    assert_eq!(
        req.headers.get("x-goog-api-key").map(String::as_str),
        Some(secret)
    );
    assert_eq!(
        req.body["contents"][0]["parts"][1]["inlineData"],
        json!({
            "mimeType": "image/png",
            "data": "iVBORw0KGgo="
        })
    );
    let decl = &req.body["tools"][0]["functionDeclarations"][0];
    assert!(decl.get("parameters").is_none(), "Gemini must use parametersJsonSchema, not parameters: {decl}");
    assert_eq!(decl["parametersJsonSchema"]["additionalProperties"], json!(false));
    assert_eq!(req.body["contents"][1]["parts"][0]["functionCall"]["id"], json!("call_prev"));
    assert_eq!(req.body["contents"][2]["parts"][0]["functionResponse"]["id"], json!("call_prev"));
}

#[test]
fn gemini_rejects_model_path_traversal_and_unsafe_chars() {
    for bad in [
        "",
        "../evil",
        "models/gemini-2.5-flash",
        "gemini\\evil",
        "gemini-2.5-flash?key=bad",
        "gemini-2.5-flash#frag",
        "gemini 2.5 flash",
    ] {
        let cfg = if bad.is_empty() {
            AiConfig {
                provider: AiProviderKind::Gemini,
                model: bad.into(),
                base_url: None,
                active_provider_id: String::new(),
                active_model_id: String::new(),
                active_reasoning_level: None,
                providers: Vec::new(),
            }
        } else {
            AiConfig::from_legacy(AiProviderKind::Gemini, bad, None)
        };
        let res = build_provider(&cfg, "AIzaSyValidTestKey123".into());
        assert!(
            matches!(res, Err(AgentError::InvalidConfig(_))),
            "expected InvalidConfig for model {bad:?}"
        );
    }
}

#[tokio::test]
async fn http_401_and_429_map_to_typed_errors_and_redact_api_key() {
    let secret = "sk-leak-check+secret/12345";
    let encoded_secret = "sk-leak-check%2Bsecret%2F12345";

    for (status, expected_auth) in [
        (StatusCode::UNAUTHORIZED, true),
        (StatusCode::TOO_MANY_REQUESTS, false),
    ] {
        let state = MockState::error(
            status,
            format!("{{\"error\":{{\"message\":\"bad key {secret} and {encoded_secret}\"}}}}"),
        );
        let app = Router::new()
            .route(
                "/v1/chat/completions",
                post(|State(st): State<MockState>| async move { build_sse_response(st) }),
            )
            .with_state(state);

        let base = spawn_server(app).await;
        let provider = build_provider(
            &AiConfig::from_legacy(
                AiProviderKind::OpenAiCompatible,
                "gpt-4o-mini",
                Some(format!("{base}/v1")),
            ),
            secret.into(),
        )
        .unwrap();

        let (sink, _events) = collect_sink();
        let err = provider
            .stream_chat(sample_request(), sink, CancellationToken::new())
            .await
            .unwrap_err();

        let rendered = err.to_string();
        assert!(!rendered.contains(secret), "raw secret leaked: {rendered}");
        assert!(
            !rendered.contains(encoded_secret),
            "encoded secret leaked: {rendered}"
        );
        assert!(
            rendered.contains(REDACTED_PLACEHOLDER),
            "expected placeholder in {rendered}"
        );
        if expected_auth {
            assert!(matches!(err, AgentError::Auth { .. }), "got {err:?}");
        } else {
            assert!(matches!(err, AgentError::RateLimited { .. }), "got {err:?}");
        }

        let dbg = format!("{provider:?}");
        assert!(!dbg.contains(secret), "secret leaked in Debug: {dbg}");
    }
}

#[tokio::test]
async fn cancelling_token_mid_stream_aborts_within_500ms() {
    let mut state = MockState::sse(vec![Bytes::from_static(
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"first\"},\"finish_reason\":null}]}\n\n",
    )]);
    state.tail_hang = true;

    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(st): State<MockState>| async move { build_sse_response(st) }),
        )
        .with_state(state);

    let base = spawn_server(app).await;
    let provider = build_provider(
        &AiConfig::from_legacy(
            AiProviderKind::OpenAiCompatible,
            "gpt-4o-mini",
            Some(format!("{base}/v1")),
        ),
        "sk-cancel-test-key-0001".into(),
    )
    .unwrap();

    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    let sink: StreamSink = Arc::new(move |ev| {
        if matches!(ev, LlmStreamEvent::TextDelta(_)) {
            cancel_trigger.cancel();
        }
    });

    let start = Instant::now();
    let err = provider
        .stream_chat(sample_request(), sink, cancel)
        .await
        .unwrap_err();
    let elapsed = start.elapsed();

    assert!(matches!(err, AgentError::Cancelled), "got {err:?}");
    assert!(
        elapsed < Duration::from_millis(500),
        "cancellation took too long: {elapsed:?}"
    );
}

#[tokio::test]
async fn cancelling_in_single_chunk_stops_remaining_events_and_done() {
    let single_chunk = Bytes::from_static(
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"first\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"second\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
    );
    let state = MockState::sse(vec![single_chunk]);

    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(st): State<MockState>| async move { build_sse_response(st) }),
        )
        .with_state(state);

    let base = spawn_server(app).await;
    let provider = build_provider(
        &AiConfig::from_legacy(
            AiProviderKind::OpenAiCompatible,
            "gpt-4o-mini",
            Some(format!("{base}/v1")),
        ),
        "sk-cancel-single-chunk-0001".into(),
    )
    .unwrap();

    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_clone = Arc::clone(&events);
    let sink: StreamSink = Arc::new(move |ev| {
        events_clone.lock().unwrap().push(ev.clone());
        if matches!(ev, LlmStreamEvent::TextDelta(_)) {
            cancel_trigger.cancel();
        }
    });

    let err = provider
        .stream_chat(sample_request(), sink, cancel)
        .await
        .unwrap_err();

    assert!(matches!(err, AgentError::Cancelled), "got {err:?}");
    let evs = events.lock().unwrap();
    assert_eq!(evs.len(), 1, "unexpected events after cancel: {evs:?}");
    assert!(matches!(&evs[0], LlmStreamEvent::TextDelta(t) if t == "first"));
}

#[tokio::test]
async fn cancelling_on_eof_flush_returns_cancelled_without_done() {
    let eof_chunk = Bytes::from_static(
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"final\"},\"finish_reason\":\"stop\"}]}",
    );
    let state = MockState::sse(vec![eof_chunk]);

    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(st): State<MockState>| async move { build_sse_response(st) }),
        )
        .with_state(state);

    let base = spawn_server(app).await;
    let provider = build_provider(
        &AiConfig::from_legacy(
            AiProviderKind::OpenAiCompatible,
            "gpt-4o-mini",
            Some(format!("{base}/v1")),
        ),
        "sk-cancel-eof-0001".into(),
    )
    .unwrap();

    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_clone = Arc::clone(&events);
    let sink: StreamSink = Arc::new(move |ev| {
        events_clone.lock().unwrap().push(ev.clone());
        if matches!(ev, LlmStreamEvent::TextDelta(_)) {
            cancel_trigger.cancel();
        }
    });

    let err = provider
        .stream_chat(sample_request(), sink, cancel)
        .await
        .unwrap_err();

    assert!(matches!(err, AgentError::Cancelled), "got {err:?}");
    let evs = events.lock().unwrap();
    assert_eq!(evs.len(), 1, "unexpected events after EOF cancel: {evs:?}");
    assert!(matches!(&evs[0], LlmStreamEvent::TextDelta(t) if t == "final"));
}

#[test]
fn sse_parser_flushes_eof_frame_without_trailing_blank_line() {
    let mut parser = SseParser::new();
    let first = parser.push(b"data: {\"msg\":\"\xe4\xb8").unwrap();
    assert!(first.is_empty());
    let second = parser.push(b"\xad\"}").unwrap();
    assert!(second.is_empty());
    let flushed = parser.finish().unwrap().expect("expected EOF flush event");
    assert_eq!(flushed.data, "{\"msg\":\"中\"}");
}

struct DummyBackend;

impl AgentBackend for DummyBackend {
    fn id(&self) -> &str {
        "dummy"
    }

    fn supports_policy_gate(&self) -> bool {
        true
    }
}

#[test]
fn agent_backend_trait_is_object_safe() {
    let backend: Arc<dyn AgentBackend> = Arc::new(DummyBackend);
    assert_eq!(backend.id(), "dummy");
    assert!(backend.supports_policy_gate());
}

#[tokio::test]
async fn gemini_preserves_thought_signature_on_multi_turn_tool_calls() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let captured = Arc::new(Mutex::new(Vec::<CapturedRequest>::new()));
    let captured_srv = Arc::clone(&captured);
    let step = Arc::new(AtomicUsize::new(0));
    let step_srv = Arc::clone(&step);

    let app = Router::new().route(
        "/v1beta/models/{model_action}",
        post(
            move |Path(model_action): Path<String>,
                  headers: HeaderMap,
                  Query(q): Query<HashMap<String, String>>,
                  Json(body): Json<Value>| {
                let captured_srv = Arc::clone(&captured_srv);
                let step_srv = Arc::clone(&step_srv);
                async move {
                    let mut hdrs = HashMap::new();
                    for (k, v) in &headers {
                        if let Ok(s) = v.to_str() {
                            hdrs.insert(k.as_str().to_ascii_lowercase(), s.to_string());
                        }
                    }
                    captured_srv.lock().unwrap().push(CapturedRequest {
                        headers: hdrs,
                        query: q,
                        path: format!("/v1beta/models/{model_action}"),
                        body,
                    });
                    let turn = step_srv.fetch_add(1, Ordering::SeqCst);
                    let chunks = if turn == 0 {
                        vec![
                            Bytes::from_static(
                                b"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"thought\":true,\"text\":\"Plan step 1\",\"thoughtSignature\":\"sig_thought_1\"}]}}]}\n\n",
                            ),
                            Bytes::from_static(
                                b"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"id\":\"fc-99\",\"name\":\"read_file\",\"args\":{\"path\":\"README.md\"}},\"thoughtSignature\":\"sig_fc_99\"}]},\"finishReason\":\"STOP\"}]}\n\n",
                            ),
                        ]
                    } else {
                        vec![Bytes::from_static(
                            b"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"All done.\"}]},\"finishReason\":\"STOP\"}]}\n\n",
                        )]
                    };
                    build_sse_response(MockState::sse(chunks))
                }
            },
        ),
    );

    let base = spawn_server(app).await;
    let provider = build_provider(
        &AiConfig::from_legacy(AiProviderKind::Gemini, "gemini-2.5-pro", Some(base)),
        "AIzaSySigTest123456".into(),
    )
    .unwrap();

    let (sink1, _) = collect_sink();
    let mut messages = vec![ChatMessage {
        role: Role::User,
        parts: vec![ContentPart::Text("Check README".into())],
    }];
    let resp1 = provider
        .stream_chat(
            LlmRequest {
                system_prompt: None,
                messages: messages.clone(),
                tools: sample_request().tools,
                max_tokens: None,
                temperature: None,
            },
            sink1,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(resp1.text, "");
    assert_eq!(resp1.tool_calls.len(), 1);
    let redactor = fictil_core::SecretRedactor::default();
    messages.push(ChatMessage {
        role: Role::Assistant,
        parts: resp1.to_assistant_parts(&redactor),
    });
    messages.push(ChatMessage {
        role: Role::Tool,
        parts: vec![ContentPart::ToolResult(ToolResult {
            call_id: "fc-99".into(),
            name: "read_file".into(),
            content: "# Hello".into(),
            is_error: false,
        })],
    });

    let (sink2, _) = collect_sink();
    let resp2 = provider
        .stream_chat(
            LlmRequest {
                system_prompt: None,
                messages,
                tools: sample_request().tools,
                max_tokens: None,
                temperature: None,
            },
            sink2,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.text, "All done.");

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let model_parts = reqs[1].body["contents"][1]["parts"].as_array().unwrap();
    assert_eq!(model_parts.len(), 2);
    assert_eq!(model_parts[0]["thought"], json!(true));
    assert_eq!(model_parts[0]["thoughtSignature"], json!("sig_thought_1"));
    assert_eq!(model_parts[1]["functionCall"]["name"], json!("read_file"));
    assert_eq!(model_parts[1]["thoughtSignature"], json!("sig_fc_99"));
}

#[tokio::test]
async fn anthropic_preserves_thinking_and_redacted_thinking_across_tool_turns() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let captured = Arc::new(Mutex::new(Vec::<CapturedRequest>::new()));
    let captured_srv = Arc::clone(&captured);
    let step = Arc::new(AtomicUsize::new(0));
    let step_srv = Arc::clone(&step);

    let app = Router::new().route(
        "/v1/messages",
        post(
            move |headers: HeaderMap,
                  Query(q): Query<HashMap<String, String>>,
                  Json(body): Json<Value>| {
                let captured_srv = Arc::clone(&captured_srv);
                let step_srv = Arc::clone(&step_srv);
                async move {
                    let mut hdrs = HashMap::new();
                    for (k, v) in &headers {
                        if let Ok(s) = v.to_str() {
                            hdrs.insert(k.as_str().to_ascii_lowercase(), s.to_string());
                        }
                    }
                    captured_srv.lock().unwrap().push(CapturedRequest {
                        headers: hdrs,
                        query: q,
                        path: "/v1/messages".into(),
                        body,
                    });
                    let turn = step_srv.fetch_add(1, Ordering::SeqCst);
                    let chunks = if turn == 0 {
                        vec![
                            Bytes::from_static(
                                b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
                            ),
                            Bytes::from_static(
                                b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Inspecting file...\"}}\n\n",
                            ),
                            Bytes::from_static(
                                b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"ant_sig_xyz\"}}\n\n",
                            ),
                            Bytes::from_static(
                                b"event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                            ),
                            Bytes::from_static(
                                b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"opaque_redacted_blob\"}}\n\n",
                            ),
                            Bytes::from_static(
                                b"event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
                            ),
                            Bytes::from_static(
                                b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"text\",\"text\":\"Reading file\"}}\n\n",
                            ),
                            Bytes::from_static(
                                b"event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
                            ),
                            Bytes::from_static(
                                b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_file\",\"input\":{}}}\n\n",
                            ),
                            Bytes::from_static(
                                b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"a.txt\\\"}\"}}\n\n",
                            ),
                            Bytes::from_static(
                                b"event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":3}\n\n",
                            ),
                            Bytes::from_static(
                                b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                            ),
                        ]
                    } else {
                        vec![
                            Bytes::from_static(
                                b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"Complete\"}}\n\n",
                            ),
                            Bytes::from_static(
                                b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                            ),
                        ]
                    };
                    build_sse_response(MockState::sse(chunks))
                }
            },
        ),
    );

    let base = spawn_server(app).await;
    let provider = build_provider(
        &AiConfig::from_legacy(AiProviderKind::Anthropic, "claude-sonnet-4-5", Some(base)),
        "sk-ant-think-test-123".into(),
    )
    .unwrap();

    let mut messages = vec![ChatMessage {
        role: Role::User,
        parts: vec![ContentPart::Text("Read a.txt".into())],
    }];
    let (sink1, _) = collect_sink();
    let resp1 = provider
        .stream_chat(
            LlmRequest {
                system_prompt: None,
                messages: messages.clone(),
                tools: sample_request().tools,
                max_tokens: Some(4096),
                temperature: None,
            },
            sink1,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(resp1.text, "Reading file");
    assert!(!resp1.text.contains("Inspecting file"));
    assert_eq!(resp1.tool_calls.len(), 1);

    let redactor = fictil_core::SecretRedactor::default();
    messages.push(ChatMessage {
        role: Role::Assistant,
        parts: resp1.to_assistant_parts(&redactor),
    });
    messages.push(ChatMessage {
        role: Role::Tool,
        parts: vec![ContentPart::ToolResult(ToolResult {
            call_id: "toolu_1".into(),
            name: "read_file".into(),
            content: "hello".into(),
            is_error: false,
        })],
    });

    let (sink2, _) = collect_sink();
    let resp2 = provider
        .stream_chat(
            LlmRequest {
                system_prompt: None,
                messages,
                tools: sample_request().tools,
                max_tokens: Some(4096),
                temperature: None,
            },
            sink2,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.text, "Complete");

    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let assistant_blocks = reqs[1].body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(assistant_blocks.len(), 4);
    assert_eq!(assistant_blocks[0]["type"], "thinking");
    assert_eq!(assistant_blocks[0]["thinking"], "Inspecting file...");
    assert_eq!(assistant_blocks[0]["signature"], "ant_sig_xyz");
    assert_eq!(assistant_blocks[1]["type"], "redacted_thinking");
    assert_eq!(assistant_blocks[1]["data"], "opaque_redacted_blob");
    assert_eq!(assistant_blocks[2]["type"], "text");
    assert_eq!(assistant_blocks[3]["type"], "tool_use");
}

#[tokio::test]
async fn openai_replays_reasoning_content_handles_unindexed_tools_stream_options_fallback_and_json_errors() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. Multi-turn reasoning_content + unindexed parallel tool calls + stream_options 400 fallback.
    let captured = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured_srv = Arc::clone(&captured);
    let step = Arc::new(AtomicUsize::new(0));
    let step_srv = Arc::clone(&step);

    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let captured_srv = Arc::clone(&captured_srv);
            let step_srv = Arc::clone(&step_srv);
            async move {
                captured_srv.lock().unwrap().push(body.clone());
                if body.get("stream_options").is_some() {
                    return Response::builder()
                        .status(StatusCode::BAD_REQUEST)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"error":{"message":"Unsupported parameter: stream_options"}}"#))
                        .unwrap();
                }
                let turn = step_srv.fetch_add(1, Ordering::SeqCst);
                let chunks = if turn == 0 {
                    vec![
                        Bytes::from_static(
                            b"data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Thinking about tools\"},\"finish_reason\":null}]}\n\n",
                        ),
                        Bytes::from_static(
                            b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"call_a\",\"type\":\"function\",\"function\":{\"name\":\"tool_one\",\"arguments\":\"{\\\"k\\\":1}\"}}]},\"finish_reason\":null}]}\n\n",
                        ),
                        Bytes::from_static(
                            b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"call_b\",\"type\":\"function\",\"function\":{\"name\":\"tool_two\",\"arguments\":\"{\\\"k\\\":2}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                        ),
                        Bytes::from_static(b"data: [DONE]\n\n"),
                    ]
                } else {
                    vec![
                        Bytes::from_static(
                            b"data: {\"choices\":[{\"delta\":{\"content\":\"Final answer\"},\"finish_reason\":\"stop\"}]}\n\n",
                        ),
                        Bytes::from_static(b"data: [DONE]\n\n"),
                    ]
                };
                build_sse_response(MockState::sse(chunks))
            }
        }),
    );

    let base = spawn_server(app).await;
    let provider = build_provider(
        &AiConfig::from_legacy(
            AiProviderKind::OpenAiCompatible,
            "deepseek-reasoner",
            Some(format!("{base}/v1")),
        ),
        "sk-ds-test-123".into(),
    )
    .unwrap();

    let mut messages = vec![ChatMessage {
        role: Role::User,
        parts: vec![ContentPart::Text("Run both tools".into())],
    }];
    let (sink1, _) = collect_sink();
    let resp1 = provider
        .stream_chat(
            LlmRequest {
                system_prompt: None,
                messages: messages.clone(),
                tools: sample_request().tools,
                max_tokens: None,
                temperature: None,
            },
            sink1,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(resp1.text, "");
    assert_eq!(resp1.tool_calls.len(), 2);
    assert_eq!(resp1.tool_calls[0].id, "call_a");
    assert_eq!(resp1.tool_calls[0].name, "tool_one");
    assert_eq!(resp1.tool_calls[1].id, "call_b");
    assert_eq!(resp1.tool_calls[1].name, "tool_two");

    let redactor = fictil_core::SecretRedactor::default();
    messages.push(ChatMessage {
        role: Role::Assistant,
        parts: resp1.to_assistant_parts(&redactor),
    });
    messages.push(ChatMessage {
        role: Role::Tool,
        parts: vec![
            ContentPart::ToolResult(ToolResult {
                call_id: "call_a".into(),
                name: "tool_one".into(),
                content: "ok1".into(),
                is_error: false,
            }),
            ContentPart::ToolResult(ToolResult {
                call_id: "call_b".into(),
                name: "tool_two".into(),
                content: "ok2".into(),
                is_error: false,
            }),
        ],
    });

    let (sink2, _) = collect_sink();
    let resp2 = provider
        .stream_chat(
            LlmRequest {
                system_prompt: None,
                messages,
                tools: sample_request().tools,
                max_tokens: None,
                temperature: None,
            },
            sink2,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.text, "Final answer");

    let reqs = captured.lock().unwrap();
    // Turn 1: rejected with stream_options, retried without; Turn 2: same.
    assert_eq!(reqs.len(), 4);
    assert!(reqs[1].get("stream_options").is_none());
    assert_eq!(
        reqs[3]["messages"][1]["reasoning_content"],
        json!("Thinking about tools")
    );

    // 2. HTTP 200 application/json embedded error must fail loudly instead of returning empty text.
    let err_app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"error":{"message":"insufficient_quota for relay"}}"#,
                ))
                .unwrap()
        }),
    );
    let err_base = spawn_server(err_app).await;
    let err_provider = build_provider(
        &AiConfig::from_legacy(
            AiProviderKind::OpenAiCompatible,
            "gpt-4o-mini",
            Some(format!("{err_base}/v1")),
        ),
        "sk-relay-err".into(),
    )
    .unwrap();
    let (sink3, _) = collect_sink();
    let err = err_provider
        .stream_chat(sample_request(), sink3, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(err, AgentError::Http { status: 200, ref message, .. } if message.contains("insufficient_quota")),
        "expected HTTP 200 embedded error, got {err:?}"
    );
}
