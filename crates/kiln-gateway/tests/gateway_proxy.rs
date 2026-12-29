use axum::{
    extract::ws::{Message, WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    routing::get,
    Router,
};
use futures_util::{SinkExt, StreamExt};
use kiln_gateway::{GatewayServer, UpstreamTarget};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

async fn spawn_strict_host_backend() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let expected_host = format!("127.0.0.1:{port}");
    let app = Router::new()
        .route(
            "/hello",
            get({
                let expected = expected_host.clone();
                move |headers: HeaderMap| async move {
                    let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
                    if host != expected {
                        return (StatusCode::FORBIDDEN, format!("blocked host: {host}"));
                    }
                    (StatusCode::OK, "from-backend".to_string())
                }
            }),
        )
        .route(
            "/ws",
            get({
                let expected = expected_host.clone();
                move |headers: HeaderMap, ws: WebSocketUpgrade| async move {
                    let host = headers
                        .get("host")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    if host != expected {
                        return Err((StatusCode::FORBIDDEN, format!("blocked ws host: {host}")));
                    }
                    Ok(ws.on_upgrade(|mut socket| async move {
                        while let Some(Ok(Message::Text(txt))) = socket.next().await {
                            let _ = socket.send(Message::Text(format!("echo:{txt}").into())).await;
                        }
                    }))
                }
            }),
        );
    let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (port, handle)
}

#[tokio::test]
async fn pac_host_rewrite_websocket_and_live_static_to_dev_swap() {
    let gateway = GatewayServer::start().await.unwrap();
    let client = reqwest::Client::new();

    // 1. PAC routes *.kiln.local to proxy and everything else DIRECT
    let pac = client.get(gateway.pac_url()).send().await.unwrap().text().await.unwrap();
    assert!(pac.contains(".kiln.local"));
    assert!(pac.contains(&format!("PROXY 127.0.0.1:{}", gateway.port())));
    assert!(pac.contains("DIRECT"));

    // 2. Serve StaticDir first
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("index.html"), "<h1>static-build</h1>").unwrap();
    gateway.set_route("a1b2c3d4", UpstreamTarget::StaticDir { path: tmp.path().to_path_buf() });

    let proxied_client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(format!("http://127.0.0.1:{}", gateway.port())).unwrap())
        .build()
        .unwrap();
    let static_body = proxied_client
        .get("http://a1b2c3d4.kiln.local/")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(static_body.contains("static-build"));

    // 3. Hot-swap route to strict-Host HttpBackend (simulating Vite 6 allowedHosts)
    let (backend_port, backend_task) = spawn_strict_host_backend().await;
    gateway.set_route("a1b2c3d4", UpstreamTarget::HttpBackend { port: backend_port });

    let dev_resp = proxied_client
        .get("http://a1b2c3d4.kiln.local/hello")
        .send()
        .await
        .unwrap();
    assert_eq!(dev_resp.status(), StatusCode::OK);
    assert_eq!(dev_resp.text().await.unwrap(), "from-backend");

    // 4. WebSocket upgrade round-trip through gateway with Host: a1b2c3d4.kiln.local
    let mut ws_req = format!("ws://127.0.0.1:{}/ws", gateway.port())
        .into_client_request()
        .unwrap();
    ws_req.headers_mut().insert("Host", "a1b2c3d4.kiln.local".parse().unwrap());
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(ws_req).await.unwrap();
    ws_stream.send(tokio_tungstenite::tungstenite::Message::Text("hmr".into())).await.unwrap();
    let reply = ws_stream.next().await.unwrap().unwrap();
    assert_eq!(reply.into_text().unwrap(), "echo:hmr");

    backend_task.abort();
    gateway.shutdown().await;
}

#[tokio::test]
async fn connect_tunnel_rewrites_host_and_tunnels_websocket() {
    let gateway = GatewayServer::start().await.unwrap();
    let (backend_port, backend_task) = spawn_strict_host_backend().await;
    gateway.set_route("app42", UpstreamTarget::HttpBackend { port: backend_port });

    let mut stream = TcpStream::connect(("127.0.0.1", gateway.port())).await.unwrap();
    stream
        .write_all(
            b"CONNECT app42.kiln.local:80 HTTP/1.1\r\nHost: app42.kiln.local:80\r\nProxy-Connection: keep-alive\r\n\r\n",
        )
        .await
        .unwrap();

    let mut resp_buf = vec![0u8; 1024];
    let n = stream.read(&mut resp_buf).await.unwrap();
    let resp_str = std::str::from_utf8(&resp_buf[..n]).unwrap();
    assert!(resp_str.starts_with("HTTP/1.1 200"), "unexpected CONNECT response: {resp_str}");

    let mut ws_req = "ws://app42.kiln.local/ws".into_client_request().unwrap();
    ws_req.headers_mut().insert("Host", "app42.kiln.local".parse().unwrap());
    let (mut ws_stream, _) = tokio_tungstenite::client_async(ws_req, stream).await.unwrap();
    ws_stream
        .send(tokio_tungstenite::tungstenite::Message::Text("via-connect".into()))
        .await
        .unwrap();
    let reply = ws_stream.next().await.unwrap().unwrap();
    assert_eq!(reply.into_text().unwrap(), "echo:via-connect");

    backend_task.abort();
    gateway.shutdown().await;
}

#[tokio::test]
async fn static_dir_mime_spa_fallback_and_traversal_protection() {
    let gateway = GatewayServer::start().await.unwrap();
    let parent = tempfile::tempdir().unwrap();
    let site_dir = parent.path().join("dist");
    std::fs::create_dir_all(site_dir.join("assets")).unwrap();
    std::fs::write(parent.path().join("secret.txt"), "top-secret").unwrap();
    std::fs::write(site_dir.join("index.html"), "<html>spa-shell</html>").unwrap();
    std::fs::write(site_dir.join("assets").join("app.js"), "console.log('ok');").unwrap();

    gateway.set_route("static1", UpstreamTarget::StaticDir { path: site_dir });
    assert_eq!(GatewayServer::app_origin("static1"), "http://static1.kiln.local/");

    let proxied = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(format!("http://127.0.0.1:{}", gateway.port())).unwrap())
        .build()
        .unwrap();

    // SPA fallback for extensionless route
    let spa = proxied.get("http://static1.kiln.local/dashboard/settings").send().await.unwrap();
    assert_eq!(spa.status(), StatusCode::OK);
    assert!(spa.headers().get("content-type").unwrap().to_str().unwrap().contains("text/html"));
    assert_eq!(spa.text().await.unwrap(), "<html>spa-shell</html>");

    // Static asset with JS MIME type
    let js = proxied.get("http://static1.kiln.local/assets/app.js").send().await.unwrap();
    assert_eq!(js.status(), StatusCode::OK);
    let js_ct = js.headers().get("content-type").unwrap().to_str().unwrap();
    assert!(js_ct.contains("javascript"), "unexpected JS content-type: {js_ct}");
    assert_eq!(js.text().await.unwrap(), "console.log('ok');");

    // Missing asset with extension returns 404 (not index.html)
    let missing = proxied.get("http://static1.kiln.local/assets/missing.js").send().await.unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // Raw TCP path traversal attempts must never read secret.txt
    for raw_target in [
        "/../secret.txt",
        "/%2e%2e/secret.txt",
        "/..%5Csecret.txt",
        "/assets/../../secret.txt",
    ] {
        let mut tcp = TcpStream::connect(("127.0.0.1", gateway.port())).await.unwrap();
        let req = format!(
            "GET {raw_target} HTTP/1.1\r\nHost: static1.kiln.local\r\nConnection: close\r\n\r\n"
        );
        tcp.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        tcp.read_to_string(&mut out).await.unwrap();
        assert!(!out.contains("top-secret"), "traversal succeeded for {raw_target}: {out}");
        assert!(
            out.starts_with("HTTP/1.1 403") || out.starts_with("HTTP/1.1 400"),
            "expected 403/400 for {raw_target}, got: {out}"
        );
    }

    // Removing the route makes it 404
    gateway.remove_route("static1");
    let removed = proxied.get("http://static1.kiln.local/").send().await.unwrap();
    assert_eq!(removed.status(), StatusCode::NOT_FOUND);

    gateway.shutdown().await;
}

#[tokio::test]
async fn byok_placeholder_and_open_proxy_rejection() {
    let gateway = GatewayServer::start().await.unwrap();
    let client = reqwest::Client::new();

    // BYOK reserved endpoint returns 501 JSON
    let byok = client
        .post(format!("http://127.0.0.1:{}/v1/byok/a1b2c3d4/chat/completions", gateway.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(byok.status(), StatusCode::NOT_IMPLEMENTED);
    let json: serde_json::Value = byok.json().await.unwrap();
    assert_eq!(json["app_id"], "a1b2c3d4");

    // Non-.kiln.local HTTP proxy request is rejected
    let proxied = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(format!("http://127.0.0.1:{}", gateway.port())).unwrap())
        .build()
        .unwrap();
    let external = proxied.get("http://example.com/").send().await.unwrap();
    assert_eq!(external.status(), StatusCode::FORBIDDEN);

    // Non-.kiln.local CONNECT request is rejected
    let mut tcp = TcpStream::connect(("127.0.0.1", gateway.port())).await.unwrap();
    tcp.write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
        .await
        .unwrap();
    let mut buf = vec![0u8; 512];
    let n = tcp.read(&mut buf).await.unwrap();
    let resp = std::str::from_utf8(&buf[..n]).unwrap();
    assert!(resp.starts_with("HTTP/1.1 403"), "expected 403 for external CONNECT, got: {resp}");

    // Origin-form request with non-loopback Host header is rejected (DNS rebinding guard)
    let mut rebind_tcp = TcpStream::connect(("127.0.0.1", gateway.port())).await.unwrap();
    rebind_tcp
        .write_all(b"GET /pac.js HTTP/1.1\r\nHost: evil.com\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut rebind_resp = String::new();
    rebind_tcp.read_to_string(&mut rebind_resp).await.unwrap();
    assert!(
        rebind_resp.starts_with("HTTP/1.1 403"),
        "expected 403 for non-loopback Host, got: {rebind_resp}"
    );

    gateway.shutdown().await;
}
