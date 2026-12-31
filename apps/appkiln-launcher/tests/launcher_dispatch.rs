use async_trait::async_trait;
use kiln_ipc::{IpcServer, RpcError, RpcHandler};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn launcher_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_appkiln-launcher"))
}

struct RecordingHandler {
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    error_reply: Option<RpcError>,
    ping_only_reply: Value,
    shutdown: CancellationToken,
}

#[async_trait]
impl RpcHandler for RecordingHandler {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_string(), params));
        if let Some(err) = &self.error_reply {
            return Err(err.clone());
        }
        match method {
            "ping" => Ok(self.ping_only_reply.clone()),
            "launch_app" => Ok(json!({
                "app_id": "demo01",
                "kind": "web",
                "origin": "http://demo01.kiln.local",
                "runner_pid": 4242,
                "root_pid": 0,
                "serve_mode": "static_dist"
            })),
            "shutdown" => {
                let token = self.shutdown.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    token.cancel();
                });
                Ok(json!({
                    "shutting_down": true,
                    "pid": std::process::id()
                }))
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

async fn start_mock_server(
    pipe: &str,
    error_reply: Option<RpcError>,
) -> (
    Arc<Mutex<Vec<(String, Value)>>>,
    CancellationToken,
    tokio::task::JoinHandle<()>,
) {
    let server = IpcServer::bind(pipe).expect("bind mock IPC server");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let shutdown = CancellationToken::new();
    let handler = Arc::new(RecordingHandler {
        calls: Arc::clone(&calls),
        error_reply,
        ping_only_reply: json!({ "pong": true }),
        shutdown: shutdown.clone(),
    });
    let srv_shutdown = shutdown.clone();
    let handle = tokio::spawn(async move {
        let _ = server.serve(handler, srv_shutdown).await;
    });
    (calls, shutdown, handle)
}

async fn run_launcher(args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(launcher_bin());
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .expect("appkiln-launcher timed out (possible modal dialog hang)")
        .expect("failed to execute appkiln-launcher")
}

#[tokio::test]
async fn launcher_app_mode_spawns_daemon_silently_dispatches_launch_app_and_never_spawns_studio() {
    let pipe = format!(r"\\.\pipe\appkilnd-launcher-test-{}", Uuid::new_v4());
    let (calls, shutdown, server_task) = start_mock_server(&pipe, None).await;
    let missing_daemon = std::env::temp_dir().join(format!("nonexistent-appkilnd-{}.exe", Uuid::new_v4()));
    let missing_daemon_str = missing_daemon.to_string_lossy().into_owned();

    let output = run_launcher(&[
        "--app",
        "Demo01",
        "--pipe",
        &pipe,
        "--daemon-bin",
        &missing_daemon_str,
        "--no-ui",
    ])
    .await;

    shutdown.cancel();
    let _ = server_task.await;

    assert!(
        output.status.success(),
        "expected exit 0, got {:?}, stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let recorded = calls.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1, "expected exactly 1 RPC, got {recorded:?}");
    assert_eq!(recorded[0].0, "launch_app");
    assert_eq!(
        recorded[0].1,
        json!({
            "app_id": "demo01",
            "open_window": true
        })
    );
}

#[tokio::test]
async fn launcher_app_mode_rejects_invalid_app_id_and_propagates_rpc_error_without_hanging() {
    let invalid_out = run_launcher(&["--app", "../bad", "--no-ui"]).await;
    assert!(
        !invalid_out.status.success(),
        "expected invalid --app to fail immediately, got {:?}",
        invalid_out.status
    );

    let pipe = format!(r"\\.\pipe\appkilnd-launcher-err-{}", Uuid::new_v4());
    let (calls, shutdown, server_task) =
        start_mock_server(&pipe, Some(RpcError::invalid_request("app not found"))).await;
    let missing_daemon = std::env::temp_dir().join(format!("nonexistent-appkilnd-{}.exe", Uuid::new_v4()));
    let missing_daemon_str = missing_daemon.to_string_lossy().into_owned();

    let rpc_err_out = run_launcher(&[
        "--app",
        "demo01",
        "--pipe",
        &pipe,
        "--daemon-bin",
        &missing_daemon_str,
        "--no-ui",
    ])
    .await;

    shutdown.cancel();
    let _ = server_task.await;

    assert!(
        !rpc_err_out.status.success(),
        "expected RPC error to exit non-zero, got {:?}",
        rpc_err_out.status
    );
    let stderr = String::from_utf8_lossy(&rpc_err_out.stderr);
    assert!(
        stderr.contains("app not found"),
        "expected stderr to propagate RPC error without respawning daemon, got: {stderr}"
    );
    let recorded = calls.lock().unwrap().clone();
    assert_eq!(
        recorded.len(),
        1,
        "launcher must not respawn daemon or retry on RpcError, got {recorded:?}"
    );
}

#[tokio::test]
async fn launcher_ping_only_stays_backwards_compatible() {
    let pipe = format!(r"\\.\pipe\appkilnd-launcher-ping-{}", Uuid::new_v4());
    let (calls, shutdown, server_task) = start_mock_server(&pipe, None).await;

    let ping_out = run_launcher(&["--pipe", &pipe, "--ping-only", "--no-ui"]).await;
    assert!(
        ping_out.status.success(),
        "expected --ping-only exit 0, stderr: {}",
        String::from_utf8_lossy(&ping_out.stderr)
    );

    let default_out = run_launcher(&["--pipe", &pipe, "--no-ui"]).await;
    assert!(
        default_out.status.success(),
        "expected default mode exit 0, stderr: {}",
        String::from_utf8_lossy(&default_out.stderr)
    );

    shutdown.cancel();
    let _ = server_task.await;

    let recorded = calls.lock().unwrap().clone();
    assert_eq!(recorded.len(), 2, "expected 2 ping RPCs, got {recorded:?}");
    assert_eq!(recorded[0], ("ping".to_string(), json!({})));
    assert_eq!(recorded[1], ("ping".to_string(), json!({})));
}

#[tokio::test]
async fn launcher_shutdown_daemon_exits_zero_when_absent_without_spawning() {
    let pipe = format!(r"\\.\pipe\appkilnd-launcher-shutdown-absent-{}", Uuid::new_v4());
    let missing_daemon =
        std::env::temp_dir().join(format!("nonexistent-appkilnd-{}.exe", Uuid::new_v4()));
    let missing_daemon_str = missing_daemon.to_string_lossy().into_owned();

    let output = run_launcher(&[
        "--shutdown-daemon",
        "--pipe",
        &pipe,
        "--daemon-bin",
        &missing_daemon_str,
        "--no-ui",
    ])
    .await;

    assert!(
        output.status.success(),
        "expected exit 0 when no daemon is listening, got {:?}, stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn launcher_shutdown_daemon_sends_shutdown_rpc_to_running_daemon() {
    let pipe = format!(r"\\.\pipe\appkilnd-launcher-shutdown-live-{}", Uuid::new_v4());
    let (calls, shutdown, server_task) = start_mock_server(&pipe, None).await;

    let output = run_launcher(&["--shutdown-daemon", "--pipe", &pipe, "--no-ui"]).await;

    assert!(
        output.status.success(),
        "expected exit 0 after shutting down mock daemon, got {:?}, stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let recorded = calls.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1, "expected exactly 1 RPC, got {recorded:?}");
    assert_eq!(recorded[0].0, "shutdown");

    shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), server_task)
        .await
        .expect("mock IPC server did not shut down cleanly");
}

#[tokio::test]
async fn launcher_shutdown_daemon_waits_for_real_appkilnd_exit() {
    let appkilnd_bin = launcher_bin().with_file_name("appkilnd.exe");
    assert!(
        appkilnd_bin.is_file(),
        "expected {} to exist (run `cargo build --bins` first)",
        appkilnd_bin.display()
    );

    let pipe = format!(r"\\.\pipe\appkilnd-launcher-real-exit-{}", Uuid::new_v4());
    let kiln_root = std::env::temp_dir().join(format!("appkiln-shutdown-test-{}", Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&kiln_root);

    let mut daemon = Command::new(&appkilnd_bin)
        .args([
            "--pipe",
            &pipe,
            "--kiln-root",
            &kiln_root.to_string_lossy(),
            "--idle-secs",
            "300",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn appkilnd.exe");

    let connect_result = kiln_ipc::IpcClient::connect_with_retry(&pipe, Duration::from_secs(5)).await;
    if let Err(err) = connect_result {
        let _ = daemon.kill().await;
        let _ = daemon.wait().await;
        let _ = std::fs::remove_dir_all(&kiln_root);
        panic!("appkilnd.exe did not bind {pipe}: {err}");
    }
    drop(connect_result);

    let output = run_launcher(&["--shutdown-daemon", "--pipe", &pipe, "--no-ui"]).await;
    let exited = daemon.try_wait().expect("try_wait appkilnd.exe");

    if exited.is_none() {
        let _ = daemon.kill().await;
        let _ = daemon.wait().await;
    }
    let _ = std::fs::remove_dir_all(&kiln_root);

    assert!(
        output.status.success(),
        "expected exit 0 after real appkilnd shutdown, got {:?}, stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let status = exited.expect("expected appkilnd.exe to have already exited before launcher returned");
    assert!(
        status.success(),
        "expected appkilnd.exe to exit cleanly, got {status:?}"
    );
}
