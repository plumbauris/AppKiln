use fictil_ipc::{
    build_user_only_sddl, current_user_sid_string, default_pipe_name, DaemonStatus, IpcClient,
    IpcError, IpcServer, RpcError, RpcHandler,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct EchoHandler;

#[async_trait::async_trait]
impl RpcHandler for EchoHandler {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "ping" => Ok(json!({ "pong": true, "echo": params })),
            "noop" => Ok(Value::Null),
            _ => Err(RpcError::method_not_found(method)),
        }
    }
}

#[tokio::test]
async fn pipe_enforces_user_only_dacl_and_handles_concurrent_clients() {
    let sid = current_user_sid_string().unwrap();
    assert!(sid.starts_with("S-1-5-"));
    let sddl = build_user_only_sddl(&sid);
    assert_eq!(sddl, format!("D:(A;;GA;;;{sid})"));

    let pipe_name = format!(r"\\.\pipe\fictild-test-{}", uuid::Uuid::new_v4());
    let server = IpcServer::bind(&pipe_name).unwrap();
    let inspected_sddl = server.query_dacl_sddl().unwrap();
    assert!(inspected_sddl.contains(&sid));
    assert!(!inspected_sddl.contains("WD")); // No Everyone ACE
    assert!(!inspected_sddl.contains("AU")); // No Authenticated Users ACE

    let shutdown = CancellationToken::new();
    let srv_handle = tokio::spawn(server.serve(Arc::new(EchoHandler), shutdown.clone()));

    let mut tasks = Vec::new();
    for i in 0..6 {
        let p = pipe_name.clone();
        tasks.push(tokio::spawn(async move {
            let mut client = IpcClient::connect_with_retry(&p, Duration::from_secs(3))
                .await
                .unwrap();
            let resp = client.call("ping", json!({ "n": i })).await.unwrap();
            assert_eq!(resp["pong"], json!(true));
            assert_eq!(resp["echo"]["n"], json!(i));
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }

    shutdown.cancel();
    srv_handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn default_pipe_name_uses_current_user_sid() {
    let sid = current_user_sid_string().unwrap();
    let pipe = default_pipe_name().unwrap();
    assert_eq!(pipe, format!(r"\\.\pipe\fictild-{sid}"));
}

#[tokio::test]
async fn client_surfaces_rpc_error_and_times_out_when_no_server() {
    let pipe_name = format!(r"\\.\pipe\fictild-test-{}", uuid::Uuid::new_v4());
    let server = IpcServer::bind(&pipe_name).unwrap();
    let shutdown = CancellationToken::new();
    let srv_handle = tokio::spawn(server.serve(Arc::new(EchoHandler), shutdown.clone()));

    let mut client = IpcClient::connect_with_retry(&pipe_name, Duration::from_secs(2))
        .await
        .unwrap();
    // Multiple sequential calls on the same connection reuse incrementing request IDs
    let first = client.call("ping", json!({ "seq": 1 })).await.unwrap();
    let second = client.call("ping", json!({ "seq": 2 })).await.unwrap();
    let null_resp = client.call("noop", json!({})).await.unwrap();
    assert_eq!(first["echo"]["seq"], json!(1));
    assert_eq!(second["echo"]["seq"], json!(2));
    assert_eq!(null_resp, Value::Null);

    let err = client
        .call("does_not_exist", json!({}))
        .await
        .unwrap_err();
    match err {
        IpcError::Rpc(rpc_err) => {
            assert_eq!(rpc_err.code, -32601);
            assert!(rpc_err.message.contains("does_not_exist"));
        }
        other => panic!("expected IpcError::Rpc, got {other:?}"),
    }

    drop(client);
    shutdown.cancel();
    srv_handle.await.unwrap().unwrap();

    let missing_pipe = format!(r"\\.\pipe\fictild-missing-{}", uuid::Uuid::new_v4());
    let err = IpcClient::connect_with_retry(&missing_pipe, Duration::from_millis(120))
        .await
        .unwrap_err();
    assert!(matches!(err, IpcError::ConnectTimeout { .. }));
}

#[tokio::test]
async fn daemon_status_round_trips_json() {
    let status = DaemonStatus {
        pid: 1234,
        gateway_port: 44123,
        pac_url: "http://127.0.0.1:44123/proxy.pac".into(),
        fictil_root: Some(r"D:\Fictil".into()),
        active_clients: 2,
        running_apps: vec!["demo".into()],
    };
    let encoded = serde_json::to_string(&status).unwrap();
    let decoded: DaemonStatus = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, status);
}

#[tokio::test]
async fn shutdown_exits_cleanly_with_idle_client_connected() {
    let pipe_name = format!(r"\\.\pipe\fictild-idle-{}", uuid::Uuid::new_v4());
    let server = IpcServer::bind(&pipe_name).unwrap();
    let shutdown = CancellationToken::new();
    let srv_handle = tokio::spawn(server.serve(Arc::new(EchoHandler), shutdown.clone()));

    let mut client = IpcClient::connect_with_retry(&pipe_name, Duration::from_secs(2))
        .await
        .unwrap();
    let resp = client.call("ping", json!({ "alive": true })).await.unwrap();
    assert_eq!(resp["pong"], json!(true));

    // Keep `client` connected and idle while cancelling the server.
    shutdown.cancel();
    let srv_result = tokio::time::timeout(Duration::from_secs(2), srv_handle)
        .await
        .expect("server must exit promptly even with an idle client connected");
    srv_result.unwrap().unwrap();
    drop(client);
}

#[tokio::test]
async fn shutdown_cancels_stalled_response_write() {
    use tokio::io::AsyncWriteExt;
    use tokio::net::windows::named_pipe::ClientOptions;
    use tokio::sync::Notify;

    struct LargeResponseHandler {
        sending: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl RpcHandler for LargeResponseHandler {
        async fn handle(&self, _method: &str, _params: Value) -> Result<Value, RpcError> {
            self.sending.notify_one();
            Ok(json!({ "blob": "x".repeat(2 * 1024 * 1024) }))
        }
    }

    let pipe_name = format!(r"\\.\pipe\fictild-stalled-{}", uuid::Uuid::new_v4());
    let server = IpcServer::bind(&pipe_name).unwrap();
    let shutdown = CancellationToken::new();
    let sending = Arc::new(Notify::new());
    let srv_handle = tokio::spawn(server.serve(
        Arc::new(LargeResponseHandler {
            sending: Arc::clone(&sending),
        }),
        shutdown.clone(),
    ));

    let mut raw_client = ClientOptions::new().open(&pipe_name).unwrap();
    raw_client
        .write_all(br#"{"jsonrpc":"2.0","id":1,"method":"big","params":{}}"#)
        .await
        .unwrap();
    raw_client.write_all(b"\n").await.unwrap();
    raw_client.flush().await.unwrap();

    // Wait until the handler is returning a payload larger than the pipe buffer,
    // without ever reading from `raw_client`.
    sending.notified().await;
    tokio::time::sleep(Duration::from_millis(25)).await;

    shutdown.cancel();
    let srv_result = tokio::time::timeout(Duration::from_secs(2), srv_handle)
        .await
        .expect("server must cancel stalled response write on shutdown");
    srv_result.unwrap().unwrap();
    drop(raw_client);
}

#[tokio::test]
async fn named_pipe_transport_abstraction_binds_connects_and_validates_endpoints() {
    use fictil_ipc::{IpcEndpoint, IpcTransport, NamedPipeTransport};

    let default_ep = NamedPipeTransport::default_endpoint().unwrap();
    assert_eq!(default_ep.as_display_str(), default_pipe_name().unwrap());

    let bad_transport = NamedPipeTransport::new(IpcEndpoint::WindowsNamedPipe("   ".into()));
    assert!(bad_transport.bind_server().is_err());

    let pipe_name = format!(r"\\.\pipe\fictild-transport-{}", uuid::Uuid::new_v4());
    let transport = NamedPipeTransport::new(IpcEndpoint::WindowsNamedPipe(pipe_name.clone()));
    assert_eq!(transport.endpoint().as_display_str(), pipe_name);

    let server = transport.bind_server().unwrap();
    let shutdown = CancellationToken::new();
    let srv_handle = tokio::spawn(server.serve(Arc::new(EchoHandler), shutdown.clone()));

    let mut client = transport
        .connect_with_retry(Duration::from_secs(2))
        .await
        .unwrap();
    let resp = client.call("ping", json!({ "via": "transport" })).await.unwrap();
    assert_eq!(resp["pong"], json!(true));
    assert_eq!(resp["echo"]["via"], json!("transport"));

    drop(client);
    shutdown.cancel();
    srv_handle.await.unwrap().unwrap();
}
