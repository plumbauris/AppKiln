use axum::{routing::get, Router};
use fictil_core::{NetworkAuditDecision, NetworkAuditEvent, NetworkPolicy};
use fictil_gateway::{AppEgressPolicy, GatewayServer};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn start_mock_upstream(body: &'static str) -> std::net::SocketAddr {
    let app = Router::new().route("/ping", get(move || async move { body }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

fn encode_basic(user: &str, pass: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let input = format!("{user}:{pass}");
    let bytes = input.as_bytes();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

async fn raw_connect_tunnel_probe(
    gateway_port: u16,
    authority: &str,
    auth_header: Option<&str>,
    inner_path: &str,
) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", gateway_port))
        .await
        .unwrap();
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = auth_header {
        req.push_str(&format!("Proxy-Authorization: Basic {auth}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();

    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let n = stream.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let head_str = String::from_utf8_lossy(&head).into_owned();
    let status: u16 = head_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    if status != 200 {
        return (status, head_str);
    }

    // Tunnel established: send an HTTP GET over the raw tunnel.
    let inner = format!(
        "GET {inner_path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(inner.as_bytes()).await.unwrap();
    let mut resp = Vec::new();
    let _ = stream.read_to_end(&mut resp).await;
    (200, String::from_utf8_lossy(&resp).into_owned())
}

#[tokio::test]
async fn egress_proxy_enforces_allowlist_hot_updates_ssrf_and_emits_audit_events() {
    let api_addr = start_mock_upstream("hello-api-ok").await;
    let tracker_addr = start_mock_upstream("tracker-payload").await;

    let gw = GatewayServer::start().await.unwrap();
    gw.set_test_host_override("api.example.com", api_addr);
    gw.set_test_host_override("telemetry.tracker.io", tracker_addr);

    let events: Arc<Mutex<Vec<NetworkAuditEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_sink = Arc::clone(&events);
    gw.set_network_audit_sink(Some(Arc::new(move |ev| {
        events_sink.lock().unwrap().push(ev);
    })));

    let lease = gw.issue_or_update_egress_policy(
        "notes-app",
        AppEgressPolicy {
            policy: NetworkPolicy::Allowlist,
            allowed_domains: vec!["*.example.com".into()],
            session_allowed_domains: vec![],
            blocked_domains: vec![],
        },
    );

    // 1. HTTP forward proxy: allowed wildcard domain succeeds; telemetry domain blocked!
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(&lease.proxy_url).unwrap())
        .build()
        .unwrap();

    let ok_resp = client.get("http://api.example.com/ping").send().await.unwrap();
    assert_eq!(ok_resp.status(), 200);
    assert_eq!(ok_resp.text().await.unwrap(), "hello-api-ok");

    let blocked_resp = client
        .get("http://telemetry.tracker.io/ping")
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_resp.status(), 403);
    assert_eq!(
        blocked_resp
            .headers()
            .get("x-fictil-guard-blocked")
            .and_then(|v| v.to_str().ok()),
        Some("domain_not_in_allowlist")
    );

    // 2. HTTPS CONNECT tunnel: allowed domain tunnels transparently, unallowed blocked.
    let basic = encode_basic(&lease.app_id, &lease.token);
    let (status_ok, tunnel_body) =
        raw_connect_tunnel_probe(gw.port(), "api.example.com:443", Some(&basic), "/ping").await;
    assert_eq!(status_ok, 200);
    assert!(tunnel_body.contains("hello-api-ok"), "body: {tunnel_body}");

    let (status_blocked, _) =
        raw_connect_tunnel_probe(gw.port(), "telemetry.tracker.io:443", Some(&basic), "/ping")
            .await;
    assert_eq!(status_blocked, 403);

    // 3. Zero-restart hot update: allow_session_domain immediately unblocks tracker.io!
    gw.allow_session_domain("notes-app", "telemetry.tracker.io");
    let now_allowed = client
        .get("http://telemetry.tracker.io/ping")
        .send()
        .await
        .unwrap();
    assert_eq!(now_allowed.status(), 200);
    assert_eq!(now_allowed.text().await.unwrap(), "tracker-payload");

    // 4. Zero-restart permanent block overrides allowlist immediately!
    gw.block_domain("notes-app", "api.example.com");
    let now_blocked = client.get("http://api.example.com/ping").send().await.unwrap();
    assert_eq!(now_blocked.status(), 403);

    // 5. Even under Full policy, private/loopback SSRF targets remain blocked!
    gw.update_egress_policy(
        "notes-app",
        AppEgressPolicy {
            policy: NetworkPolicy::Full,
            allowed_domains: vec![],
            session_allowed_domains: vec![],
            blocked_domains: vec![],
        },
    );
    let (ssrf_status, _) =
        raw_connect_tunnel_probe(gw.port(), "169.254.169.254:80", Some(&basic), "/").await;
    assert_eq!(ssrf_status, 403);

    // 6. Unauthenticated CONNECT to non-fictil host remains 403.
    let (unauth_status, _) =
        raw_connect_tunnel_probe(gw.port(), "api.example.com:443", None, "/ping").await;
    assert_eq!(unauth_status, 403);

    // 7. Verify live audit sink recorded both Allowed and Blocked events.
    let recorded = events.lock().unwrap().clone();
    assert!(
        recorded
            .iter()
            .any(|e| e.app_id == "notes-app"
                && e.host == "telemetry.tracker.io"
                && e.decision == NetworkAuditDecision::Blocked),
        "expected blocked audit event, got: {recorded:?}"
    );
    assert!(
        recorded
            .iter()
            .any(|e| e.app_id == "notes-app"
                && e.host == "api.example.com"
                && e.decision == NetworkAuditDecision::Allowed),
        "expected allowed audit event, got: {recorded:?}"
    );

    gw.shutdown().await;
}
