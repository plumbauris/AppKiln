use kiln_ipc::{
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

    let pipe_name = format!(r"\\.\pipe\appkilnd-test-{}", uuid::Uuid::new_v4());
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
    assert_eq!(pipe, format!(r"\\.\pipe\appkilnd-{sid}"));
}

#[tokio::test]
async fn client_surfaces_rpc_error_and_times_out_when_no_server() {
    let pipe_name = format!(r"\\.\pipe\appkilnd-test-{}", uuid::Uuid::new_v4());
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

    let missing_pipe = format!(r"\\.\pipe\appkilnd-missing-{}", uuid::Uuid::new_v4());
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
        kiln_root: Some(r"D:\AppKiln".into()),
        active_clients: 2,
        running_apps: vec!["demo".into()],
    };
    let encoded = serde_json::to_string(&status).unwrap();
    let decoded: DaemonStatus = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, status);
}
