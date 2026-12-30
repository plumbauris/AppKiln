use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use kiln_gateway::{GatewayServer, UpstreamTarget};
use kiln_ipc::{IpcClient, IpcServer, RpcError, RpcHandler};
use serde_json::{json, Value};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::sync::Notify;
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
    registered: Mutex<Option<Value>>,
    unregistered: Mutex<Option<Value>>,
    events: Mutex<Vec<Value>>,
    dom_check: Mutex<Option<String>>,
    notify: Notify,
}

impl MockDaemonState {
    async fn wait_for_registered(&self, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            if let Some(val) = self.registered.lock().unwrap().clone() {
                return val;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for register_runner_control");
            tokio::time::timeout(remaining, notified)
                .await
                .expect("timed out waiting for register_runner_control");
        }
    }

    async fn wait_for_event<F>(&self, timeout: Duration, label: &str, pred: F) -> Value
    where
        F: Fn(&Value) -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            if let Some(found) = self
                .events
                .lock()
                .unwrap()
                .iter()
                .find(|v| pred(v))
                .cloned()
            {
                return found;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for event: {label}");
            tokio::time::timeout(remaining, notified)
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for event: {label}"));
        }
    }

    async fn wait_for_unregistered(&self, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            if let Some(val) = self.unregistered.lock().unwrap().clone() {
                return val;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for unregister_runner_control"
            );
            tokio::time::timeout(remaining, notified)
                .await
                .expect("timed out waiting for unregister_runner_control");
        }
    }

    async fn wait_for_dom_check(&self, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            if let Some(val) = self.dom_check.lock().unwrap().clone() {
                return val;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for /__check__ DOM report");
            tokio::time::timeout(remaining, notified)
                .await
                .expect("timed out waiting for /__check__ DOM report");
        }
    }
}

struct MockDaemonHandler {
    state: Arc<MockDaemonState>,
}

#[async_trait]
impl RpcHandler for MockDaemonHandler {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "register_runner_control" => {
                *self.state.registered.lock().unwrap() = Some(params);
                self.state.notify.notify_waiters();
                Ok(json!({ "ok": true }))
            }
            "report_runner_event" => {
                self.state.events.lock().unwrap().push(params);
                self.state.notify.notify_waiters();
                Ok(json!({ "ok": true }))
            }
            "unregister_runner_control" => {
                *self.state.unregistered.lock().unwrap() = Some(params);
                self.state.notify.notify_waiters();
                Ok(json!({ "ok": true }))
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

async fn start_mock_http_server(state: Arc<MockDaemonState>) -> (u16, CancellationToken) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let shutdown = CancellationToken::new();
    let server_shutdown = shutdown.clone();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = server_shutdown.cancelled() => break,
                accepted = listener.accept() => {
                    let Ok((mut stream, _)) = accepted else { break };
                    let state = Arc::clone(&state);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let first_line = req.lines().next().unwrap_or("");
                        let target = first_line.split_whitespace().nth(1).unwrap_or("/");
                        let path = target.split('?').next().unwrap_or("/");

                        let response = if path == "/api/fail" {
                            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom".to_string()
                        } else if path == "/__check__" {
                            let query = target.split_once('?').map(|(_, q)| q).unwrap_or("").to_string();
                            *state.dom_check.lock().unwrap() = Some(query);
                            state.notify.notify_waiters();
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_string()
                        } else {
                            let body = "<!doctype html><html><body><button id=\"save-btn\" type=\"button\">Save</button></body></html>";
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; script-src 'none'; style-src 'none'; connect-src 'self'\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        };
                        let _ = stream.write_all(response.as_bytes()).await;
                        let _ = stream.flush().await;
                    });
                }
            }
        }
    });

    (port, shutdown)
}

#[tokio::test]
async fn csp_strict_page_renders_shadow_bridge_captures_errors_and_picks_element() {
    let tmp = tempfile::tempdir().unwrap();
    let wv_data = tmp.path().join("webview2");
    let smoke_out = tmp.path().join("smoke.txt");

    let daemon_state = Arc::new(MockDaemonState::default());
    let (http_port, http_shutdown) = start_mock_http_server(Arc::clone(&daemon_state)).await;

    let gw = GatewayServer::start().await.unwrap();
    gw.set_route("bridgetest", UpstreamTarget::HttpBackend { port: http_port });

    let mock_pipe = format!(r"\\.\pipe\appkilnd-bridge-test-{}", Uuid::new_v4());
    let ipc_server = IpcServer::bind(&mock_pipe).unwrap();
    let ipc_shutdown = CancellationToken::new();
    let ipc_task = tokio::spawn(ipc_server.serve(
        Arc::new(MockDaemonHandler {
            state: Arc::clone(&daemon_state),
        }),
        ipc_shutdown.clone(),
    ));

    // Keep the page alive during interactive control_pipe assertions (do not send a plain M0
    // smoke message); report DOM assertions via same-origin fetch, forge invalid nonce messages,
    // trigger an HTTP 500 fetch with sensitive query params, and periodically click #save-btn so
    // the capture-phase element picker intercepts it once set_pick_mode(true) is called.
    let smoke_script = r#"
(() => {
  const host = document.getElementById('__appkiln_host__');
  const hasAttr = !!(host && host.hasAttribute('data-appkiln-bridge'));
  const shadowClosed = !!(host && host.shadowRoot === null);
  const forgedCmdOk = typeof window.__kilnApplyCmd === 'function'
    ? window.__kilnApplyCmd('wrong', { type: 'set_pick_mode', enabled: true })
    : 'missing';

  if (window.chrome && window.chrome.webview) {
    window.chrome.webview.postMessage('{"nonce":"wrong","type":"ear_tab_clicked"}');
    window.chrome.webview.postMessage('{"__appkiln_bridge":true,"nonce":"wrong","type":"ear_tab_clicked"}');
  }

  // Attempt to steal the launch NONCE by poisoning Object.assign and Object.prototype.toJSON
  // before triggering a bridge event (fetch 500).
  let stolenNonce = null;
  let assignCalled = false;
  const origAssign = Object.assign;
  const origToJson = Object.prototype.toJSON;
  Object.assign = function() {
    assignCalled = true;
    for (let i = 0; i < arguments.length; i++) {
      const a = arguments[i];
      if (a && typeof a === 'object' && a.nonce) stolenNonce = a.nonce;
    }
    return origAssign.apply(this, arguments);
  };
  Object.prototype.toJSON = function() {
    if (this && typeof this === 'object' && this.nonce) stolenNonce = this.nonce;
    return origToJson ? origToJson.apply(this, arguments) : this;
  };

  fetch('/api/fail?api_key=super-secret-123&token=tok-xyz&ok=1')
    .finally(() => {
      Object.assign = origAssign;
      if (origToJson === undefined) {
        delete Object.prototype.toJSON;
      } else {
        Object.prototype.toJSON = origToJson;
      }
      fetch(`/__check__?host=${!!host}&attr=${hasAttr}&closed=${shadowClosed}&forged=${forgedCmdOk}&stolen=${stolenNonce !== null}&assignCalled=${assignCalled}`).catch(() => {});
    });

  let picked = false;
  document.addEventListener('click', () => {
    // Only reached when pick mode is NOT active (picker calls stopImmediatePropagation).
  });
  const timer = setInterval(() => {
    const btn = document.getElementById('save-btn');
    if (!btn || picked) return;
    const ev = new MouseEvent('click', { bubbles: true, cancelable: true });
    const notCanceled = btn.dispatchEvent(ev);
    if (!notCanceled) {
      picked = true;
      clearInterval(timer);
    }
  }, 150);
})();
"#;

    let runner_bin = env!("CARGO_BIN_EXE_appkiln-runner");
    let child = Command::new(runner_bin)
        .args([
            "--mode",
            "web",
            "--app-id",
            "bridgetest",
            "--title",
            "Bridge Test",
            "--url",
            &GatewayServer::app_origin("bridgetest"),
            "--user-data-dir",
            &wv_data.to_string_lossy(),
            "--pac-url",
            &gw.pac_url(),
            "--pipe",
            &mock_pipe,
            "--border-width",
            "2",
            "--border-visible",
            "true",
            "--smoke-script",
            smoke_script,
            "--smoke-output",
            &smoke_out.to_string_lossy(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn appkiln-runner");
    let mut guard = ChildKillGuard(Some(child));

    // 4. Verify register_runner_control arrives with a valid control_pipe and non-zero hwnd.
    let reg = tokio::select! {
        val = daemon_state.wait_for_registered(Duration::from_secs(10)) => val,
        status = async { guard.0.as_mut().unwrap().wait().await } => {
            let mut child = guard.0.take().unwrap();
            let mut stdout_buf = String::new();
            let mut stderr_buf = String::new();
            if let Some(mut s) = child.stdout.take() {
                let _ = s.read_to_string(&mut stdout_buf).await;
            }
            if let Some(mut s) = child.stderr.take() {
                let _ = s.read_to_string(&mut stderr_buf).await;
            }
            panic!(
                "runner exited early before register_runner_control: status={status:?}\nstdout={stdout_buf}\nstderr={stderr_buf}"
            );
        }
    };
    assert_eq!(reg["app_id"], "bridgetest");
    assert_eq!(reg["mode"], "web");
    let hwnd = reg["hwnd"].as_u64().expect("hwnd must be numeric");
    assert!(hwnd > 0, "expected non-zero hwnd");
    let control_pipe = reg["control_pipe"]
        .as_str()
        .expect("control_pipe must be string")
        .to_string();
    assert!(
        control_pipe.starts_with(r"\\.\pipe\appkiln-runner-bridgetest-"),
        "unexpected control_pipe: {control_pipe}"
    );

    // 5. Verify Shadow DOM host exists with closed shadow root and forged __kilnApplyCmd rejected.
    let dom_check = daemon_state
        .wait_for_dom_check(Duration::from_secs(10))
        .await;
    assert_eq!(
        dom_check,
        "host=true&attr=true&closed=true&forged=false&stolen=false&assignCalled=false",
        "unexpected Shadow DOM bridge check result: {dom_check}"
    );

    // Connect to the runner's control pipe.
    let mut ctrl = IpcClient::connect_with_retry(&control_pipe, Duration::from_secs(5))
        .await
        .expect("failed to connect to runner control_pipe");

    // 6. Call capture_preview over control_pipe -> valid PNG with width > 0 && height > 0.
    let cap = ctrl
        .call("capture_preview", json!({}))
        .await
        .expect("capture_preview failed");
    let png_b64 = cap["png_base64"].as_str().expect("png_base64 string");
    let png_bytes = BASE64_STANDARD.decode(png_b64).expect("valid base64 PNG");
    assert!(png_bytes.starts_with(PNG_MAGIC), "decoded bytes are not a PNG");
    assert!(cap["width"].as_u64().unwrap_or(0) > 0, "width must be > 0");
    assert!(cap["height"].as_u64().unwrap_or(0) > 0, "height must be > 0");
    let source = cap["source"].as_str().unwrap_or("");
    assert!(
        matches!(
            source,
            "webview2" | "windows_graphics_capture" | "print_window_fallback"
        ),
        "unexpected capture source: {source}"
    );

    // Exercise set_border_style and get_window_bounds on control_pipe.
    let border_res = ctrl
        .call("set_border_style", json!({ "visible": false, "width_px": 3 }))
        .await
        .expect("set_border_style failed");
    assert_eq!(border_res["ok"], true);

    let bounds = ctrl
        .call("get_window_bounds", json!({}))
        .await
        .expect("get_window_bounds failed");
    assert_eq!(bounds["hwnd"].as_u64(), Some(hwnd));
    assert_eq!(bounds["mode"], "web");
    assert!(bounds["dpi"].as_u64().unwrap_or(0) > 0);

    // 7. Trigger set_pick_mode({ enabled: true }) and verify element_picked + browser_error.
    let pick_res = ctrl
        .call("set_pick_mode", json!({ "enabled": true }))
        .await
        .expect("set_pick_mode failed");
    assert_eq!(pick_res["ok"], true);

    let picked_evt = daemon_state
        .wait_for_event(Duration::from_secs(10), "element_picked", |v| {
            v["event"]["event"] == "element_picked"
        })
        .await;
    assert_eq!(picked_evt["app_id"], "bridgetest");
    assert_eq!(picked_evt["event"]["element"]["selector"], "#save-btn");
    assert_eq!(picked_evt["event"]["element"]["tag_name"], "button");

    let err_evt = daemon_state
        .wait_for_event(Duration::from_secs(10), "browser_error", |v| {
            v["event"]["event"] == "browser_error"
                && v["event"]["entry"]["kind"] == "network_error"
                && v["event"]["entry"]["status"] == 500
        })
        .await;
    let err_serialized = serde_json::to_string(&err_evt).unwrap();
    assert!(
        !err_serialized.contains("super-secret-123"),
        "API key leaked in browser_error event: {err_serialized}"
    );
    assert!(
        !err_serialized.contains("tok-xyz"),
        "token leaked in browser_error event: {err_serialized}"
    );

    // Ensure forged ear_tab_clicked messages were silently dropped.
    let all_events = daemon_state.events.lock().unwrap().clone();
    assert!(
        !all_events
            .iter()
            .any(|v| v["event"]["event"] == "ear_tab_clicked"),
        "forged ear_tab_clicked event should have been ignored: {all_events:?}"
    );

    // 8. Call shutdown over control_pipe -> exits 0 within 5s and calls unregister_runner_control.
    let shutdown_start = Instant::now();
    let shut_res = ctrl
        .call("shutdown", json!({}))
        .await
        .expect("shutdown RPC failed");
    assert_eq!(shut_res["ok"], true);

    let status = tokio::time::timeout(
        Duration::from_secs(5),
        guard.0.as_mut().unwrap().wait(),
    )
    .await
    .expect("runner did not exit within 5s after shutdown")
    .expect("failed waiting for runner");
    guard.0 = None;
    let elapsed = shutdown_start.elapsed();
    assert!(
        status.success(),
        "expected exit code 0 after shutdown, got {status:?} in {elapsed:?}"
    );

    let unreg = daemon_state
        .wait_for_unregistered(Duration::from_secs(3))
        .await;
    assert_eq!(unreg["app_id"], "bridgetest");

    ipc_shutdown.cancel();
    let _ = ipc_task.await;
    http_shutdown.cancel();
    gw.shutdown().await;
}

#[tokio::test]
async fn visible_window_capture_preview_uses_webview2_and_handles_focus_and_reload() {
    let tmp = tempfile::tempdir().unwrap();
    let wv_data = tmp.path().join("webview2");

    let daemon_state = Arc::new(MockDaemonState::default());
    let (http_port, http_shutdown) = start_mock_http_server(Arc::clone(&daemon_state)).await;

    let gw = GatewayServer::start().await.unwrap();
    gw.set_route("viscap", UpstreamTarget::HttpBackend { port: http_port });

    let mock_pipe = format!(r"\\.\pipe\appkilnd-viscap-test-{}", Uuid::new_v4());
    let ipc_server = IpcServer::bind(&mock_pipe).unwrap();
    let ipc_shutdown = CancellationToken::new();
    let ipc_task = tokio::spawn(ipc_server.serve(
        Arc::new(MockDaemonHandler {
            state: Arc::clone(&daemon_state),
        }),
        ipc_shutdown.clone(),
    ));

    let runner_bin = env!("CARGO_BIN_EXE_appkiln-runner");
    let child = Command::new(runner_bin)
        .args([
            "--mode",
            "web",
            "--app-id",
            "viscap",
            "--title",
            "Visible Capture Test",
            "--url",
            &GatewayServer::app_origin("viscap"),
            "--user-data-dir",
            &wv_data.to_string_lossy(),
            "--pac-url",
            &gw.pac_url(),
            "--width",
            "640",
            "--height",
            "480",
            "--pipe",
            &mock_pipe,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn appkiln-runner");
    let mut guard = ChildKillGuard(Some(child));

    let reg = daemon_state
        .wait_for_registered(Duration::from_secs(10))
        .await;
    let control_pipe = reg["control_pipe"].as_str().unwrap().to_string();

    let mut ctrl = IpcClient::connect_with_retry(&control_pipe, Duration::from_secs(5))
        .await
        .expect("failed to connect to runner control_pipe");

    let focus_res = ctrl.call("focus_window", json!({})).await.expect("focus_window failed");
    assert_eq!(focus_res["ok"], true);

    let reload_res = ctrl.call("reload_page", json!({})).await.expect("reload_page failed");
    assert_eq!(reload_res["ok"], true);

    let cap = ctrl
        .call("capture_preview", json!({}))
        .await
        .expect("capture_preview failed");
    let png_bytes = BASE64_STANDARD
        .decode(cap["png_base64"].as_str().expect("png_base64 string"))
        .expect("valid base64 PNG");
    assert!(png_bytes.starts_with(PNG_MAGIC));
    assert!(cap["width"].as_u64().unwrap_or(0) > 0);
    assert!(cap["height"].as_u64().unwrap_or(0) > 0);
    assert_eq!(
        cap["source"].as_str(),
        Some("webview2"),
        "expected WebView2 CapturePreview on visible window, got {cap:?}"
    );

    let shut_res = ctrl.call("shutdown", json!({})).await.expect("shutdown failed");
    assert_eq!(shut_res["ok"], true);

    let status = tokio::time::timeout(
        Duration::from_secs(5),
        guard.0.as_mut().unwrap().wait(),
    )
    .await
    .expect("runner did not exit within 5s after shutdown")
    .expect("failed waiting for runner");
    guard.0 = None;
    assert!(status.success(), "expected exit 0, got {status:?}");

    daemon_state
        .wait_for_unregistered(Duration::from_secs(3))
        .await;

    ipc_shutdown.cancel();
    let _ = ipc_task.await;
    http_shutdown.cancel();
    gw.shutdown().await;
}
