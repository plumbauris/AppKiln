//! Opt-in live LLM end-to-end smoke tests across OpenAI-compatible, Anthropic, and Gemini APIs.
//!
//! All tests are marked `#[ignore]` so `cargo test --workspace` stays 100% offline.
//! Run with real credentials whenever verifying upstream provider compatibility:
//!
//! ```powershell
//! $env:OPENAI_API_KEY = "sk-..."
//! # Optional overrides:
//! # $env:APPKILN_LIVE_OPENAI_BASE_URL = "https://api.deepseek.com/v1"
//! # $env:APPKILN_LIVE_OPENAI_MODEL = "deepseek-reasoner"
//! # $env:APPKILN_LIVE_OPENAI_REASONING = "medium"
//! # $env:APPKILN_LIVE_SKIP_VISION = "1"
//! cargo test -p kiln-agent --test live_ai_smoke live_openai_e2e -- --ignored --nocapture
//!
//! $env:ANTHROPIC_API_KEY = "sk-ant-..."
//! # Optional: APPKILN_LIVE_ANTHROPIC_BASE_URL / APPKILN_LIVE_ANTHROPIC_MODEL / APPKILN_LIVE_ANTHROPIC_REASONING
//! cargo test -p kiln-agent --test live_ai_smoke live_anthropic_e2e -- --ignored --nocapture
//!
//! $env:GEMINI_API_KEY = "AIza..."
//! # Optional: APPKILN_LIVE_GEMINI_BASE_URL / APPKILN_LIVE_GEMINI_MODEL / APPKILN_LIVE_GEMINI_REASONING
//! cargo test -p kiln-agent --test live_ai_smoke live_gemini_e2e -- --ignored --nocapture
//! ```

use kiln_agent::provider::{build_provider_for_target, fetch_provider_models};
use kiln_agent::{
    ChatMessage, ContentPart, LlmProvider, LlmRequest, LlmStreamEvent, Role, StreamSink,
    ToolDefinition, ToolResult,
};
use kiln_core::{AiModelInputs, AiProviderKind, AiRetryPolicy, ResolvedAiTarget, SecretRedactor};
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// Minimal valid 1x1 solid red PNG (68 bytes, base64-encoded).
const TINY_RED_PNG_BASE64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

fn env_opt(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn collect_sink() -> (StreamSink, Arc<Mutex<Vec<LlmStreamEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let cloned = Arc::clone(&events);
    let sink: StreamSink = Arc::new(move |ev| {
        cloned.lock().unwrap().push(ev);
    });
    (sink, events)
}

async fn run_provider_live_matrix(
    protocol: AiProviderKind,
    base_url: Option<String>,
    model_id: String,
    api_key: String,
    reasoning_param: Option<String>,
    run_vision: bool,
) {
    println!(
        "[live_ai_smoke] protocol={protocol:?} model={model_id} base_url={:?} reasoning={:?}",
        base_url, reasoning_param
    );

    // 1. Live /models discovery (verifies auth headers, pagination, and parsing).
    let models = fetch_provider_models(protocol, base_url.as_deref(), api_key.clone(), true)
        .await
        .expect("fetch_provider_models failed");
    println!("[live_ai_smoke] fetched {} models", models.len());
    assert!(
        !models.is_empty(),
        "expected non-empty model list from live provider"
    );

    let target = ResolvedAiTarget {
        provider_id: format!("live-{protocol:?}"),
        protocol,
        base_url,
        cli_path: None,
        secret_key_name: protocol.secret_key_name().into(),
        retry_policy: AiRetryPolicy::DefaultTransient,
        model_id,
        context_window: None,
        max_output_tokens: Some(1024),
        inputs: AiModelInputs {
            text: true,
            image: run_vision,
        },
        reasoning_enabled: reasoning_param.is_some(),
        active_reasoning_level: reasoning_param.clone(),
        resolved_reasoning_param: reasoning_param,
    };

    let provider: Arc<dyn LlmProvider> =
        build_provider_for_target(&target, api_key, true).expect("build_provider_for_target");
    let redactor = SecretRedactor::default();

    // 2. Streaming text round-trip.
    let (sink, events) = collect_sink();
    let text_resp = provider
        .stream_chat(
            LlmRequest {
                system_prompt: Some("Reply concisely.".into()),
                messages: vec![ChatMessage {
                    role: Role::User,
                    parts: vec![ContentPart::Text(
                        "Reply with the single word APPKILN_OK.".into(),
                    )],
                }],
                tools: Vec::new(),
                max_tokens: Some(256),
                temperature: Some(0.0),
            },
            sink,
            CancellationToken::new(),
        )
        .await
        .expect("streaming text call failed");
    println!(
        "[live_ai_smoke] text reply: {:?} usage={:?}",
        text_resp.text, text_resp.usage
    );
    assert!(
        !text_resp.text.trim().is_empty(),
        "expected non-empty streamed text"
    );
    assert!(
        matches!(events.lock().unwrap().last(), Some(LlmStreamEvent::Done)),
        "expected Done event at end of stream"
    );

    // 3. Multi-turn tool calling (also validates thinking/thoughtSignature/reasoning_content replay).
    let tools = vec![ToolDefinition {
        name: "get_kiln_code".into(),
        description: "Returns a secret verification code for a given project name.".into(),
        parameters_schema: json!({
            "type": "object",
            "properties": {
                "project": { "type": "string" }
            },
            "required": ["project"],
            "additionalProperties": false
        }),
    }];
    let mut messages = vec![ChatMessage {
        role: Role::User,
        parts: vec![ContentPart::Text(
            "Call get_kiln_code with project=\"appkiln\", then reply with the returned code only."
                .into(),
        )],
    }];
    let (sink1, _) = collect_sink();
    let turn1 = provider
        .stream_chat(
            LlmRequest {
                system_prompt: Some(
                    "Always call the provided tool before answering the user.".into(),
                ),
                messages: messages.clone(),
                tools: tools.clone(),
                max_tokens: Some(512),
                temperature: Some(0.0),
            },
            sink1,
            CancellationToken::new(),
        )
        .await
        .expect("tool turn 1 failed");
    println!(
        "[live_ai_smoke] turn1 tool_calls={:?} replay_parts={}",
        turn1.tool_calls,
        turn1.replay_parts.len()
    );
    assert!(
        !turn1.tool_calls.is_empty(),
        "expected model to emit at least one tool call"
    );

    messages.push(ChatMessage {
        role: Role::Assistant,
        parts: turn1.to_assistant_parts(&redactor),
    });
    let tool_results = turn1
        .tool_calls
        .iter()
        .map(|call| {
            ContentPart::ToolResult(ToolResult {
                call_id: call.id.clone(),
                name: call.name.clone(),
                content: r#"{"code":"KILN-7391"}"#.into(),
                is_error: false,
            })
        })
        .collect();
    messages.push(ChatMessage {
        role: Role::Tool,
        parts: tool_results,
    });

    let (sink2, _) = collect_sink();
    let turn2 = provider
        .stream_chat(
            LlmRequest {
                system_prompt: Some("Reply concisely with the tool result.".into()),
                messages,
                tools,
                max_tokens: Some(512),
                temperature: Some(0.0),
            },
            sink2,
            CancellationToken::new(),
        )
        .await
        .expect("tool turn 2 (replay) failed");
    println!("[live_ai_smoke] turn2 reply: {:?}", turn2.text);
    assert!(
        turn2.text.contains("7391"),
        "expected turn2 reply to include tool code KILN-7391, got {:?}",
        turn2.text
    );

    // 4. Multimodal PNG input check (optional for text-only endpoints via APPKILN_LIVE_SKIP_VISION=1).
    if run_vision {
        let (sink_v, _) = collect_sink();
        let vision_resp = provider
            .stream_chat(
                LlmRequest {
                    system_prompt: None,
                    messages: vec![ChatMessage {
                        role: Role::User,
                        parts: vec![
                            ContentPart::Text(
                                "Confirm you received this 1x1 PNG image and state its dominant color in one word."
                                    .into(),
                            ),
                            ContentPart::ImagePngBase64 {
                                data: TINY_RED_PNG_BASE64.into(),
                            },
                        ],
                    }],
                    tools: Vec::new(),
                    max_tokens: Some(256),
                    temperature: Some(0.0),
                },
                sink_v,
                CancellationToken::new(),
            )
            .await
            .expect("multimodal vision request failed");
        println!("[live_ai_smoke] vision reply: {:?}", vision_resp.text);
        assert!(
            !vision_resp.text.trim().is_empty(),
            "expected non-empty vision reply"
        );
    }
}

#[tokio::test]
#[ignore = "requires real OpenAI-compatible API key (OPENAI_API_KEY) or loopback base_url"]
async fn live_openai_e2e() {
    let base_url = env_opt("APPKILN_LIVE_OPENAI_BASE_URL");
    let api_key = env_opt("OPENAI_API_KEY").unwrap_or_default();
    if api_key.is_empty() && base_url.is_none() {
        eprintln!("Skipping live_openai_e2e: set OPENAI_API_KEY or APPKILN_LIVE_OPENAI_BASE_URL");
        return;
    }
    let model = env_opt("APPKILN_LIVE_OPENAI_MODEL").unwrap_or_else(|| "gpt-4o-mini".into());
    let reasoning = env_opt("APPKILN_LIVE_OPENAI_REASONING");
    let run_vision = env_opt("APPKILN_LIVE_SKIP_VISION").is_none();
    run_provider_live_matrix(
        AiProviderKind::OpenAiCompatible,
        base_url,
        model,
        api_key,
        reasoning,
        run_vision,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires real Anthropic API key (ANTHROPIC_API_KEY)"]
async fn live_anthropic_e2e() {
    let Some(api_key) = env_opt("ANTHROPIC_API_KEY") else {
        eprintln!("Skipping live_anthropic_e2e: set ANTHROPIC_API_KEY");
        return;
    };
    let base_url = env_opt("APPKILN_LIVE_ANTHROPIC_BASE_URL");
    let model = env_opt("APPKILN_LIVE_ANTHROPIC_MODEL")
        .unwrap_or_else(|| "claude-sonnet-4-5".into());
    let reasoning = env_opt("APPKILN_LIVE_ANTHROPIC_REASONING");
    let run_vision = env_opt("APPKILN_LIVE_SKIP_VISION").is_none();
    run_provider_live_matrix(
        AiProviderKind::Anthropic,
        base_url,
        model,
        api_key,
        reasoning,
        run_vision,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires real Gemini API key (GEMINI_API_KEY)"]
async fn live_gemini_e2e() {
    let Some(api_key) = env_opt("GEMINI_API_KEY") else {
        eprintln!("Skipping live_gemini_e2e: set GEMINI_API_KEY");
        return;
    };
    let base_url = env_opt("APPKILN_LIVE_GEMINI_BASE_URL");
    let model =
        env_opt("APPKILN_LIVE_GEMINI_MODEL").unwrap_or_else(|| "gemini-2.5-flash".into());
    let reasoning = env_opt("APPKILN_LIVE_GEMINI_REASONING");
    let run_vision = env_opt("APPKILN_LIVE_SKIP_VISION").is_none();
    run_provider_live_matrix(
        AiProviderKind::Gemini,
        base_url,
        model,
        api_key,
        reasoning,
        run_vision,
    )
    .await;
}
