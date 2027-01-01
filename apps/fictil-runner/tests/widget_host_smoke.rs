use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use fictil_gateway::{GatewayServer, UpstreamTarget};
use fictil_ipc::{IpcClient, IpcServer, RpcError, RpcHandler};
use serde_json::{json, Value};
use std::fs;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

struct ChildKillGuard(Option<Child>);

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.start_kill();
        }
    }
}

#[derive(Default)]
struct MockDaemonState {
    events: Mutex<Vec<Value>>,
}

struct MockDaemonHandler {
    state: Arc<MockDaemonState>,
}

#[async_trait]
impl RpcHandler for MockDaemonHandler {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "report_runner_event" => {
                self.state.events.lock().unwrap().push(params);
                Ok(json!({ "ok": true }))
            }
            "register_runner_control" | "unregister_runner_control" => Ok(json!({ "ok": true })),
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

async fn call_pipe(pipe: &str, method: &str, params: Value) -> Value {
    let mut client = IpcClient::connect_with_retry(pipe, Duration::from_secs(10))
        .await
        .unwrap_or_else(|e| panic!("failed to connect to {pipe} for {method}: {e}"));
    client
        .call(method, params)
        .await
        .unwrap_or_else(|e| panic!("RPC '{method}' failed: {e}"))
}

#[cfg(windows)]
fn measure_widget_tree_private_working_set_mb(host_pid: u32) -> Option<(usize, f64)> {
    // Collect host_pid + all descendant processes (including WebView2 msedgewebview2.exe children)
    // and sum their Private Working Set via Win32_PerfFormattedData_PerfProc_Process.
    let ps_script = format!(
        r#"
$root = {host_pid};
$all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId;
$pids = New-Object 'System.Collections.Generic.HashSet[int]';
[void]$pids.Add($root);
$changed = $true;
while ($changed) {{
  $changed = $false;
  foreach ($p in $all) {{
    if ($pids.Contains([int]$p.ParentProcessId) -and -not $pids.Contains([int]$p.ProcessId)) {{
      [void]$pids.Add([int]$p.ProcessId);
      $changed = $true;
    }}
  }}
}}
$perf = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process | Where-Object {{ $pids.Contains([int]$_.IDProcess) }};
$bytes = ($perf | Measure-Object -Property WorkingSetPrivate -Sum).Sum;
if (-not $bytes) {{ $bytes = 0 }};
Write-Output ("$($pids.Count),$([math]::Round($bytes / 1MB, 2))");
"#
    );
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &ps_script])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().rev().find(|l| l.contains(','))?.trim();
    let (cnt_str, mb_str) = line.split_once(',')?;
    let count = cnt_str.trim().parse::<usize>().ok()?;
    let mb = mb_str.trim().parse::<f64>().ok()?;
    Some((count, mb))
}

#[tokio::test]
async fn shared_widget_host_hosts_multiple_static_widgets_captures_png_purges_origin_and_exits_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let w1_dir = tmp.path().join("w1");
    let w2_dir = tmp.path().join("w2");
    let wv_data = tmp.path().join("widget-host-wv2");
    fs::create_dir_all(&w1_dir).unwrap();
    fs::create_dir_all(&w2_dir).unwrap();

    fs::write(
        w1_dir.join("index.html"),
        r#"<!doctype html><html><body style="margin:0;background:rgba(255,250,245,0.85);color:#241c17;font-family:sans-serif;padding:16px"><h3>Widget 1</h3><script>localStorage.setItem('w1_key','hello');</script></body></html>"#,
    )
    .unwrap();
    fs::write(
        w2_dir.join("index.html"),
        r#"<!doctype html><html><body style="margin:0;background:rgba(245,250,255,0.85);color:#17242c;font-family:sans-serif;padding:16px"><h3>Widget 2</h3><script>localStorage.setItem('w2_key','world');</script></body></html>"#,
    )
    .unwrap();

    let gw = GatewayServer::start().await.unwrap();
    gw.set_route("w1", UpstreamTarget::StaticDir { path: w1_dir });
    gw.set_route("w2", UpstreamTarget::StaticDir { path: w2_dir });

    let daemon_state = Arc::new(MockDaemonState::default());
    let mock_daemon_pipe = format!(r"\\.\pipe\fictild-wh-smoke-{}", Uuid::new_v4());
    let control_pipe = format!(r"\\.\pipe\fictil-widget-host-smoke-{}", Uuid::new_v4());

    let ipc_server = IpcServer::bind(&mock_daemon_pipe).unwrap();
    let ipc_shutdown = CancellationToken::new();
    let ipc_task = tokio::spawn(ipc_server.serve(
        Arc::new(MockDaemonHandler {
            state: Arc::clone(&daemon_state),
        }),
        ipc_shutdown.clone(),
    ));

    let runner_bin = env!("CARGO_BIN_EXE_fictil-runner");
    let child = Command::new(runner_bin)
        .args([
            "--mode",
            "widget-host",
            "--pipe",
            &mock_daemon_pipe,
            "--control-pipe",
            &control_pipe,
            "--pac-url",
            &gw.pac_url(),
            "--user-data-dir",
            &wv_data.to_string_lossy(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fictil-runner --mode widget-host");
    let host_pid = child.id().expect("widget-host pid");
    let mut guard = ChildKillGuard(Some(child));

    // 1. Wait for widget-host IPC pipe readiness.
    let ping = call_pipe(&control_pipe, "ping", json!({})).await;
    assert_eq!(ping["ok"], true);
    assert_eq!(ping["mode"], "widget-host");
    assert_eq!(ping["pid"].as_u64(), Some(u64::from(host_pid)));

    // 2. Add two static widgets into the single shared WebContext host.
    let added1 = call_pipe(
        &control_pipe,
        "add_widget",
        json!({
            "app_id": "w1",
            "title": "Widget One",
            "url": GatewayServer::app_origin("w1"),
            "x": 80,
            "y": 80,
            "width": 300,
            "height": 200,
            "min_width": 220,
            "min_height": 140,
            "transparent": true,
            "layer": "desktop",
            "locked": false,
            "opacity": 0.92
        }),
    )
    .await;
    let hwnd1 = added1["hwnd"].as_u64().unwrap_or(0);
    assert!(hwnd1 > 0, "expected non-zero hwnd for w1: {added1}");

    let added2 = call_pipe(
        &control_pipe,
        "add_widget",
        json!({
            "app_id": "w2",
            "title": "Widget Two",
            "url": GatewayServer::app_origin("w2"),
            "x": 420,
            "y": 80,
            "width": 280,
            "height": 190,
            "min_width": 220,
            "min_height": 140,
            "transparent": true,
            "layer": "top",
            "locked": false,
            "opacity": 0.92
        }),
    )
    .await;
    let hwnd2 = added2["hwnd"].as_u64().unwrap_or(0);
    assert!(hwnd2 > 0 && hwnd2 != hwnd1, "expected distinct non-zero hwnd for w2: {added2}");

    // 3. Verify list_active_widgets and get_widget_bounds.
    let listed = call_pipe(&control_pipe, "list_active_widgets", json!({})).await;
    let widgets = listed["widgets"].as_array().unwrap();
    assert_eq!(widgets.len(), 2, "expected 2 active widgets in shared host");

    let bounds = call_pipe(&control_pipe, "get_widget_bounds", json!({ "app_id": "w1" })).await;
    assert_eq!(bounds["mode"], "widget");
    assert!(bounds["rect"]["right"].as_i64().unwrap() > bounds["rect"]["left"].as_i64().unwrap());

    // 4. Verify live layer, lock, theme tokens, and focus_widget(flash=true).
    call_pipe(
        &control_pipe,
        "set_widget_layer",
        json!({ "app_id": "w1", "layer": "top" }),
    )
    .await;
    call_pipe(
        &control_pipe,
        "set_widget_layer",
        json!({ "app_id": "w1", "layer": "desktop" }),
    )
    .await;
    call_pipe(
        &control_pipe,
        "set_widget_locked",
        json!({ "app_id": "w1", "locked": true }),
    )
    .await;
    call_pipe(
        &control_pipe,
        "set_widget_locked",
        json!({ "app_id": "w1", "locked": false }),
    )
    .await;
    call_pipe(
        &control_pipe,
        "set_theme_tokens",
        json!({
            "tokens": {
                "accentLight": "#B84A27",
                "accentDark": "#E07A56"
            }
        }),
    )
    .await;
    call_pipe(
        &control_pipe,
        "focus_widget",
        json!({ "app_id": "w1", "flash": true }),
    )
    .await;

    // Allow WebView2 pages to finish painting & settle before capture + memory reading.
    tokio::time::sleep(Duration::from_millis(900)).await;

    // 5. Verify WebView2 screenshot capture on widget.
    let capture = call_pipe(&control_pipe, "capture_widget", json!({ "app_id": "w1" })).await;
    let png_b64 = capture["png_base64"].as_str().expect("png_base64 string");
    let png_bytes = BASE64_STANDARD.decode(png_b64).expect("valid base64 png");
    assert!(
        png_bytes.len() > 64 && png_bytes.starts_with(PNG_MAGIC),
        "expected valid PNG screenshot from widget-host, got {} bytes",
        png_bytes.len()
    );

    // 6. Measure real Windows Private Working Set across widget-host + WebView2 process tree.
    #[cfg(windows)]
    if let Some((proc_count, private_ws_mb)) = measure_widget_tree_private_working_set_mb(host_pid) {
        eprintln!(
            "[M6 Memory Benchmark] 2 active static widgets in shared widget-host: {proc_count} process(es), total Private Working Set = {private_ws_mb:.2} MB"
        );
    }

    // 7. Verify per-origin CDP Storage.clearDataForOrigin purge + remove_widget.
    let purged = call_pipe(
        &control_pipe,
        "purge_widget_origin",
        json!({ "origin": GatewayServer::app_origin("w1") }),
    )
    .await;
    assert_eq!(purged["ok"], true);
    assert_eq!(purged["purged"], true);

    call_pipe(&control_pipe, "remove_widget", json!({ "app_id": "w1" })).await;
    call_pipe(&control_pipe, "remove_widget", json!({ "app_id": "w2" })).await;
    let after_remove = call_pipe(&control_pipe, "list_active_widgets", json!({})).await;
    assert_eq!(after_remove["widgets"].as_array().unwrap().len(), 0);

    // 8. Clean shutdown.
    let shut = call_pipe(&control_pipe, "shutdown", json!({})).await;
    assert_eq!(shut["ok"], true);

    let mut child = guard.0.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = tokio::time::timeout(
        deadline.saturating_duration_since(Instant::now()),
        child.wait(),
    )
    .await
    .expect("widget-host did not exit after shutdown")
    .expect("wait on widget-host");
    assert!(status.success(), "widget-host exited with {status}");

    ipc_shutdown.cancel();
    let _ = ipc_task.await;
    gw.shutdown().await;
}
