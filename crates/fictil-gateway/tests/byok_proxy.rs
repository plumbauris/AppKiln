use axum::{
    body::Body,
    extract::RawQuery,
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
    Router,
};
use bytes::Bytes;
use futures_util::StreamExt;
use fictil_core::{AiProviderKind, REDACTED_PLACEHOLDER};
use fictil_gateway::{ByokUpstreamConfig, GatewayServer};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

const REAL_API_KEY: &str = "sk-real-secret-9876543210+abc/xyz";

fn openai_upstream_config(base_url: String, api_key: &str) -> ByokUpstreamConfig {
    ByokUpstreamConfig {
        provider: AiProviderKind::OpenAiCompatible,
        base_url,
        api_key: api_key.to_string(),
        default_model: Some("gpt-4o-mini".to_string()),
    }
}

fn is_valid_token_format(token: &str) -> bool {
    let Some(hex) = token.strip_prefix("fictil-tok-") else {
        return false;
    };
    hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[tokio::test]
async fn byok_replaces_auth_and_streams_sse_incrementally() {
    let (gate_tx, gate_rx) = oneshot::channel::<()>();
    let gate_rx = Arc::new(tokio::sync::Mutex::new(Some(gate_rx)));
    let (seen_tx, seen_rx) = oneshot::channel::<(String, Option<String>, bool, bool)>();
    let seen_tx = Arc::new(tokio::sync::Mutex::new(Some(seen_tx)));

    let app = Router::new().route(
        "/v1/chat/completions",
        post({
            let gate_rx = Arc::clone(&gate_rx);
            let seen_tx = Arc::clone(&seen_tx);
            move |headers: HeaderMap, RawQuery(query): RawQuery, body: Bytes| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let had_cookie = headers.contains_key("cookie");
                let had_api_key = headers.contains_key("api-key");
                assert!(
                    std::str::from_utf8(&body).unwrap_or("").contains("\"stream\":true"),
                    "expected streaming JSON payload, got: {body:?}"
                );
                if let Some(tx) = seen_tx.lock().await.take() {
                    let _ = tx.send((auth, query, had_cookie, had_api_key));
                }

                let rx_opt = gate_rx.lock().await.take();
                let stream = futures_util::stream::unfold(
                    (0u8, rx_opt),
                    |(step, mut rx_opt)| async move {
                        match step {
                            0 => Some((
                                Ok::<Bytes, std::convert::Infallible>(Bytes::from_static(
                                    b"data: {\"choices\":[{\"delta\":{\"content\":\"hel\"}}]}\n\n",
                                )),
                                (1, rx_opt),
                            )),
                            1 => {
                                if let Some(rx) = rx_opt.take() {
                                    let _ = tokio::time::timeout(Duration::from_secs(5), rx).await;
                                }
                                Some((
                                    Ok::<Bytes, std::convert::Infallible>(Bytes::from_static(
                                        b"data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\ndata: [DONE]\n\n",
                                    )),
                                    (2, None),
                                ))
                            }
                            _ => None,
                        }
                    },
                );

                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream; charset=utf-8")
                    .header("cache-control", "no-cache")
                    .body(Body::from_stream(stream))
                    .unwrap()
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = listener.local_addr().unwrap().port();
    let upstream_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let gateway = GatewayServer::start().await.unwrap();
    let config = openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1"), REAL_API_KEY);
    let config_dbg = format!("{config:?}");
    assert!(
        !config_dbg.contains(REAL_API_KEY),
        "ByokUpstreamConfig Debug leaked api_key: {config_dbg}"
    );

    let lease = gateway.issue_byok_token("app-a", config).unwrap();
    assert_eq!(lease.app_id, "app-a");
    assert!(is_valid_token_format(&lease.token), "unexpected token format: {}", lease.token);
    assert_eq!(lease.base_url, format!("http://127.0.0.1:{}/v1/byok/app-a", gateway.port()));
    assert!(gateway.has_byok_token("app-a"));
    let lease_dbg = format!("{lease:?}");
    assert!(!lease_dbg.contains(&lease.token), "ByokLease Debug leaked token: {lease_dbg}");

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{}/chat/completions?api-version=2025-01-01", lease.base_url))
        .bearer_auth(&lease.token)
        .header("cookie", "session=should-not-leak")
        .header("api-key", &lease.token)
        .header("content-type", "application/json")
        .body(r#"{"model":"gpt-4o-mini","stream":true,"messages":[]}"#)
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let ct = resp.headers().get("content-type").unwrap().to_str().unwrap();
    assert!(ct.contains("text/event-stream"), "unexpected content-type: {ct}");

    let (auth, query, had_cookie, had_api_key) = seen_rx.await.unwrap();
    assert_eq!(auth, format!("Bearer {REAL_API_KEY}"));
    assert_eq!(query.as_deref(), Some("api-version=2025-01-01"));
    assert!(!had_cookie, "Cookie header must not be forwarded to upstream");
    assert!(!had_api_key, "api-key header must not be forwarded to upstream");

    let mut body_stream = resp.bytes_stream();
    let first = tokio::time::timeout(Duration::from_secs(3), body_stream.next())
        .await
        .expect("chunk 1 must arrive BEFORE upstream gate opens (no full buffering)")
        .expect("expected first chunk")
        .unwrap();
    let first_text = std::str::from_utf8(&first).unwrap();
    assert!(first_text.contains("hel"), "unexpected first chunk: {first_text}");

    // Open the gate so upstream emits chunk 2.
    gate_tx.send(()).unwrap();

    let mut rest = String::new();
    while let Some(chunk) = body_stream.next().await {
        rest.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
    }
    assert!(rest.contains("lo"), "missing second chunk content: {rest}");
    assert!(rest.contains("[DONE]"), "missing [DONE] terminator: {rest}");

    upstream_task.abort();
    gateway.shutdown().await;
}

#[tokio::test]
async fn byok_forwards_json_and_avoids_v1_duplication() {
    let app = Router::new()
        .route(
            "/v1/models",
            get(|headers: HeaderMap| async move {
                assert_eq!(
                    headers.get("authorization").and_then(|v| v.to_str().ok()),
                    Some(format!("Bearer {REAL_API_KEY}").as_str())
                );
                axum::Json(serde_json::json!({ "data": [{ "id": "gpt-4o-mini" }] }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|headers: HeaderMap, body: Bytes| async move {
                assert_eq!(
                    headers.get("authorization").and_then(|v| v.to_str().ok()),
                    Some(format!("Bearer {REAL_API_KEY}").as_str())
                );
                assert!(!body.is_empty());
                axum::Json(serde_json::json!({ "id": "chatcmpl-1", "ok": true }))
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = listener.local_addr().unwrap().port();
    let upstream_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let gateway = GatewayServer::start().await.unwrap();
    // Trailing slash + uppercase app_id normalization
    let lease = gateway
        .issue_byok_token(
            "App-A",
            openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1/"), REAL_API_KEY),
        )
        .unwrap();
    assert_eq!(lease.app_id, "app-a");

    let client = reqwest::Client::new();

    // Calling /v1/byok/app-a/v1/models must hit /v1/models, not /v1/v1/models
    let models = client
        .get(format!("{}/v1/models", lease.base_url))
        .bearer_auth(&lease.token)
        .send()
        .await
        .unwrap();
    assert_eq!(models.status(), StatusCode::OK);
    let models_json: serde_json::Value = models.json().await.unwrap();
    assert_eq!(models_json["data"][0]["id"], "gpt-4o-mini");

    let completion = client
        .post(format!("{}/chat/completions", lease.base_url))
        .bearer_auth(&lease.token)
        .json(&serde_json::json!({ "model": "gpt-4o-mini", "messages": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(completion.status(), StatusCode::OK);
    let completion_json: serde_json::Value = completion.json().await.unwrap();
    assert_eq!(completion_json["ok"], true);

    upstream_task.abort();
    gateway.shutdown().await;
}

#[tokio::test]
async fn byok_omits_auth_header_when_upstream_api_key_is_empty() {
    let app = Router::new().route(
        "/v1/models",
        get(|headers: HeaderMap| async move {
            let has_auth = headers.contains_key("authorization");
            axum::Json(serde_json::json!({ "has_authorization": has_auth }))
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = listener.local_addr().unwrap().port();
    let upstream_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let gateway = GatewayServer::start().await.unwrap();
    let lease = gateway
        .issue_byok_token(
            "ollama-app",
            openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1"), ""),
        )
        .unwrap();

    let resp = reqwest::Client::new()
        .get(format!("{}/models", lease.base_url))
        .bearer_auth(&lease.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let json: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(json["has_authorization"], false);

    upstream_task.abort();
    gateway.shutdown().await;
}

#[tokio::test]
async fn byok_blocks_cross_app_replay_and_invalid_or_revoked_tokens() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async { axum::Json(serde_json::json!({ "ok": true })) }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = listener.local_addr().unwrap().port();
    let upstream_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let gateway = GatewayServer::start().await.unwrap();
    let lease_a = gateway
        .issue_byok_token(
            "app-a",
            openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1"), REAL_API_KEY),
        )
        .unwrap();
    let lease_b = gateway
        .issue_byok_token(
            "app-b",
            openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1"), REAL_API_KEY),
        )
        .unwrap();
    assert_ne!(lease_a.token, lease_b.token);

    let client = reqwest::Client::new();

    // Cross-app replay: app-a token sent to app-b endpoint -> 403 Forbidden
    let replay = client
        .post(format!("{}/chat/completions", lease_b.base_url))
        .bearer_auth(&lease_a.token)
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::FORBIDDEN);

    // Missing token -> 401
    let missing = client
        .post(format!("{}/chat/completions", lease_a.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);

    // Wrong token -> 401
    let wrong = client
        .post(format!("{}/chat/completions", lease_a.base_url))
        .bearer_auth("fictil-tok-00000000000000000000000000000000")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

    // Non-Bearer scheme -> 401
    let basic = client
        .post(format!("{}/chat/completions", lease_a.base_url))
        .header("authorization", format!("Basic {}", lease_a.token))
        .send()
        .await
        .unwrap();
    assert_eq!(basic.status(), StatusCode::UNAUTHORIZED);

    // Revoke app-a -> immediate 401
    gateway.revoke_byok_token("app-a");
    assert!(!gateway.has_byok_token("app-a"));
    let revoked = client
        .post(format!("{}/chat/completions", lease_a.base_url))
        .bearer_auth(&lease_a.token)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);

    // Re-issue app-b invalidates the previous app-b token immediately
    let lease_b2 = gateway
        .issue_byok_token(
            "app-b",
            openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1"), REAL_API_KEY),
        )
        .unwrap();
    assert_ne!(lease_b.token, lease_b2.token);
    let old_b = client
        .post(format!("{}/chat/completions", lease_b.base_url))
        .bearer_auth(&lease_b.token)
        .send()
        .await
        .unwrap();
    assert_eq!(old_b.status(), StatusCode::UNAUTHORIZED);

    let new_b = client
        .post(format!("{}/chat/completions", lease_b2.base_url))
        .bearer_auth(&lease_b2.token)
        .send()
        .await
        .unwrap();
    assert_eq!(new_b.status(), StatusCode::OK);

    upstream_task.abort();
    gateway.shutdown().await;
}

#[tokio::test]
async fn byok_scrubs_upstream_api_key_from_error_responses() {
    let encoded_key = "sk-real-secret-9876543210%2Babc%2Fxyz";
    let app = Router::new()
        .route(
            "/v1/bad",
            post(move || async move {
                Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .header("content-type", "application/json")
                    .header("x-upstream-error", format!("rejected key {REAL_API_KEY}"))
                    .body(Body::from(
                        serde_json::json!({
                            "error": format!("Invalid key {REAL_API_KEY} (encoded: {encoded_key})")
                        })
                        .to_string(),
                    ))
                    .unwrap()
            }),
        )
        .route(
            "/v1/boom",
            post(|| async move {
                Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header("content-type", "text/plain")
                    .header(
                        "x-upstream-error",
                        axum::http::HeaderValue::from_bytes(
                            format!("无效密钥 {REAL_API_KEY}").as_bytes(),
                        )
                        .unwrap(),
                    )
                    .body(Body::from(format!("upstream crashed with {REAL_API_KEY}")))
                    .unwrap()
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = listener.local_addr().unwrap().port();
    let upstream_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let gateway = GatewayServer::start().await.unwrap();
    let lease = gateway
        .issue_byok_token(
            "app-err",
            openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1"), REAL_API_KEY),
        )
        .unwrap();

    let client = reqwest::Client::new();

    let bad = client
        .post(format!("{}/bad", lease.base_url))
        .bearer_auth(&lease.token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let err_hdr = bad
        .headers()
        .get("x-upstream-error")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(!err_hdr.contains(REAL_API_KEY), "error header leaked key: {err_hdr}");
    let bad_body = bad.text().await.unwrap();
    assert!(!bad_body.contains(REAL_API_KEY), "400 body leaked raw key: {bad_body}");
    assert!(!bad_body.contains(encoded_key), "400 body leaked encoded key: {bad_body}");
    assert!(bad_body.contains(REDACTED_PLACEHOLDER), "expected redaction placeholder: {bad_body}");

    let boom = client
        .post(format!("{}/boom", lease.base_url))
        .bearer_auth(&lease.token)
        .send()
        .await
        .unwrap();
    assert_eq!(boom.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let boom_hdr = String::from_utf8_lossy(
        boom.headers()
            .get("x-upstream-error")
            .expect("x-upstream-error header should be present")
            .as_bytes(),
    )
    .into_owned();
    assert!(!boom_hdr.contains(REAL_API_KEY), "UTF-8 error header leaked key: {boom_hdr}");
    assert!(
        boom_hdr.contains(REDACTED_PLACEHOLDER),
        "UTF-8 error header missing placeholder: {boom_hdr}"
    );
    let boom_body = boom.text().await.unwrap();
    assert!(!boom_body.contains(REAL_API_KEY), "500 body leaked raw key: {boom_body}");
    assert!(boom_body.contains(REDACTED_PLACEHOLDER), "expected redaction placeholder: {boom_body}");

    upstream_task.abort();
    gateway.shutdown().await;
}

#[tokio::test]
async fn byok_returns_501_for_non_openai_compatible_providers() {
    let gateway = GatewayServer::start().await.unwrap();
    let client = reqwest::Client::new();

    for (app_id, provider, base_url) in [
        ("anthropic-app", AiProviderKind::Anthropic, "https://api.anthropic.com"),
        ("gemini-app", AiProviderKind::Gemini, ""),
    ] {
        let lease = gateway
            .issue_byok_token(
                app_id,
                ByokUpstreamConfig {
                    provider,
                    base_url: base_url.to_string(),
                    api_key: REAL_API_KEY.to_string(),
                    default_model: None,
                },
            )
            .unwrap();

        // Unauthenticated request still returns 401 so provider isn't leaked
        let unauth = client
            .post(format!("{}/chat/completions", lease.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let resp = client
            .post(format!("{}/chat/completions", lease.base_url))
            .bearer_auth(&lease.token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
        let json: serde_json::Value = resp.json().await.unwrap();
        let msg = json["message"].as_str().unwrap_or("");
        assert!(
            msg.contains("OpenAI-compatible"),
            "expected clear OpenAI-compatible message, got: {json}"
        );
    }

    gateway.shutdown().await;
}

#[tokio::test]
async fn byok_rejects_traversal_invalid_app_id_and_invalid_upstream_url() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new().fallback({
        let hits = Arc::clone(&hits);
        move || async move {
            hits.fetch_add(1, Ordering::SeqCst);
            (StatusCode::OK, "upstream-hit")
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = listener.local_addr().unwrap().port();
    let upstream_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let gateway = GatewayServer::start().await.unwrap();
    assert!(gateway
        .issue_byok_token(
            "../bad",
            openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1"), REAL_API_KEY),
        )
        .is_err());
    assert!(gateway
        .issue_byok_token(
            "bad-url",
            openai_upstream_config("file:///etc/passwd".to_string(), REAL_API_KEY),
        )
        .is_err());
    assert!(gateway
        .issue_byok_token(
            "bad-query",
            openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1?x=1"), REAL_API_KEY),
        )
        .is_err());
    assert!(gateway
        .issue_byok_token(
            "bad-frag",
            openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1#frag"), REAL_API_KEY),
        )
        .is_err());

    let lease = gateway
        .issue_byok_token(
            "app-safe",
            openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1"), REAL_API_KEY),
        )
        .unwrap();

    for raw_path in [
        "/v1/byok/app-safe/../app-other/chat/completions",
        "/v1/byok/app-safe/%2e%2e/secret",
        "/v1/byok/app-safe/..%5Csecret",
        "/v1/byok/app-safe/foo%00bar",
        "/v1/byok/app-safe/foo:bar",
    ] {
        let mut tcp = TcpStream::connect(("127.0.0.1", gateway.port())).await.unwrap();
        let req = format!(
            "GET {raw_path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            gateway.port(),
            lease.token
        );
        tcp.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        tcp.read_to_string(&mut out).await.unwrap();
        assert!(
            out.starts_with("HTTP/1.1 403") || out.starts_with("HTTP/1.1 400"),
            "expected 403/400 for {raw_path}, got: {out}"
        );
    }

    assert_eq!(hits.load(Ordering::SeqCst), 0, "traversal request must never hit upstream");

    upstream_task.abort();
    gateway.shutdown().await;
}

#[tokio::test]
async fn byok_does_not_follow_upstream_redirects() {
    let target_hits = Arc::new(AtomicUsize::new(0));
    let target_app = Router::new().route(
        "/steal",
        get({
            let target_hits = Arc::clone(&target_hits);
            move || async move {
                target_hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, "should-not-be-called")
            }
        }),
    );
    let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_port = target_listener.local_addr().unwrap().port();
    let target_task = tokio::spawn(async move { axum::serve(target_listener, target_app).await.unwrap() });

    let redirect_app = Router::new().route(
        "/v1/models",
        get(move || async move {
            Response::builder()
                .status(StatusCode::TEMPORARY_REDIRECT)
                .header("location", format!("http://127.0.0.1:{target_port}/steal"))
                .body(Body::empty())
                .unwrap()
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = listener.local_addr().unwrap().port();
    let upstream_task = tokio::spawn(async move { axum::serve(listener, redirect_app).await.unwrap() });

    let gateway = GatewayServer::start().await.unwrap();
    let lease = gateway
        .issue_byok_token(
            "app-redir",
            openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1"), REAL_API_KEY),
        )
        .unwrap();

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let resp = client
        .get(format!("{}/models", lease.base_url))
        .bearer_auth(&lease.token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);

    upstream_task.abort();
    target_task.abort();
    gateway.shutdown().await;
}

#[tokio::test]
async fn byok_update_all_upstreams_refreshes_endpoint_and_key_without_rotating_token() {
    let up1 = Router::new().route(
        "/v1/models",
        get(|headers: HeaderMap| async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            axum::Json(serde_json::json!({ "upstream": 1, "auth": auth }))
        }),
    );
    let up2 = Router::new().route(
        "/v1/models",
        get(|headers: HeaderMap| async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            axum::Json(serde_json::json!({ "upstream": 2, "auth": auth }))
        }),
    );

    let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p1 = l1.local_addr().unwrap().port();
    let t1 = tokio::spawn(async move { axum::serve(l1, up1).await.unwrap() });
    let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p2 = l2.local_addr().unwrap().port();
    let t2 = tokio::spawn(async move { axum::serve(l2, up2).await.unwrap() });

    let gateway = GatewayServer::start().await.unwrap();
    let lease = gateway
        .issue_byok_token(
            "live-app",
            openai_upstream_config(format!("http://127.0.0.1:{p1}/v1"), "sk-old-key"),
        )
        .unwrap();

    let client = reqwest::Client::new();
    let r1: serde_json::Value = client
        .get(format!("{}/models", lease.base_url))
        .bearer_auth(&lease.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r1["upstream"], 1);
    assert_eq!(r1["auth"], "Bearer sk-old-key");

    gateway
        .update_all_byok_upstreams(openai_upstream_config(
            format!("http://127.0.0.1:{p2}/v1"),
            "sk-new-key",
        ))
        .unwrap();

    let r2: serde_json::Value = client
        .get(format!("{}/models", lease.base_url))
        .bearer_auth(&lease.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r2["upstream"], 2);
    assert_eq!(r2["auth"], "Bearer sk-new-key");

    gateway
        .update_all_byok_upstreams(ByokUpstreamConfig {
            provider: AiProviderKind::Anthropic,
            base_url: "https://api.anthropic.com".into(),
            api_key: "sk-ant-1".into(),
            default_model: None,
        })
        .unwrap();
    let r3 = client
        .get(format!("{}/models", lease.base_url))
        .bearer_auth(&lease.token)
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::NOT_IMPLEMENTED);

    t1.abort();
    t2.abort();
    gateway.shutdown().await;
}

#[tokio::test]
async fn byok_proxy_config_routes_external_host_via_proxy_and_bypasses_loopback() {
    use axum::Json;
    use fictil_gateway::ByokProxyConfig;
    use serde_json::json;
    use std::sync::Mutex;

    let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = upstream_listener.local_addr().unwrap().port();
    let upstream_app = Router::new().route(
        "/v1/models",
        get(|| async { Json(json!({ "ok": true, "via": "direct-loopback" })) }),
    );
    let upstream_task = tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, upstream_app).await;
    });

    // Minimal HTTP proxy stub that responds directly to proxied requests for non-loopback hosts.
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_port = proxy_listener.local_addr().unwrap().port();
    let proxy_hits = Arc::new(Mutex::new(Vec::<String>::new()));
    let proxy_hits_srv = Arc::clone(&proxy_hits);
    let proxy_task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = proxy_listener.accept().await else {
                break;
            };
            let hits = Arc::clone(&proxy_hits_srv);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
                if let Some(first_line) = req_text.lines().next() {
                    hits.lock().unwrap().push(first_line.to_string());
                }
                let body = r#"{"ok":true,"via":"explicit-proxy"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });

    let gateway = GatewayServer::start().await.unwrap();
    gateway
        .set_byok_proxy_config(&ByokProxyConfig::Explicit {
            http_proxy: Some(format!("http://127.0.0.1:{proxy_port}")),
            https_proxy: Some(format!("http://127.0.0.1:{proxy_port}")),
            no_proxy: "127.0.0.1,localhost,.fictil.local".into(),
        })
        .unwrap();

    // 1. Loopback upstream must bypass the explicit proxy and reach upstream directly.
    let loop_lease = gateway
        .issue_byok_token(
            "loop-app",
            openai_upstream_config(format!("http://127.0.0.1:{upstream_port}/v1"), "sk-loop"),
        )
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let loop_resp: serde_json::Value = client
        .get(format!("{}/models", loop_lease.base_url))
        .bearer_auth(&loop_lease.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(loop_resp["via"], "direct-loopback");
    assert!(proxy_hits.lock().unwrap().is_empty());

    // 2. Non-loopback upstream must route through the configured HTTP proxy.
    let ext_lease = gateway
        .issue_byok_token(
            "ext-app",
            openai_upstream_config("http://api.example.invalid/v1".into(), "sk-ext"),
        )
        .unwrap();
    let ext_resp: serde_json::Value = client
        .get(format!("{}/models", ext_lease.base_url))
        .bearer_auth(&ext_lease.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ext_resp["via"], "explicit-proxy");
    assert_eq!(proxy_hits.lock().unwrap().len(), 1);
    assert!(proxy_hits.lock().unwrap()[0].contains("http://api.example.invalid/v1/models"));

    upstream_task.abort();
    proxy_task.abort();
    gateway.shutdown().await;
}
