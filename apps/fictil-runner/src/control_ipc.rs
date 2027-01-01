use async_trait::async_trait;
use fictil_ipc::{IpcClient, IpcServer, RpcError, RpcHandler};
use fictil_window::{
    BorderStyle, BrowserErrorEntry, CaptureSource, PickedElementInfo, RunnerEventPayload,
    RunnerNetworkPolicy, WindowBoundsSnapshot, WindowMode,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Maximum raw WebView2 IPC message size accepted from renderer scripts (64 KiB).
pub const MAX_BRIDGE_MESSAGE_BYTES: usize = 64 * 1024;
const EVENT_QUEUE_CAPACITY: usize = 128;
const MAX_ERROR_MESSAGE_CHARS: usize = 1024;
const MAX_ELEMENT_TEXT_CHARS: usize = 200;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_RPC_TIMEOUT: Duration = Duration::from_secs(2);
const DAEMON_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const DAEMON_RPC_TIMEOUT: Duration = Duration::from_secs(2);
const UNREGISTER_TIMEOUT: Duration = Duration::from_millis(1500);
const INFLIGHT_EVENT_FLUSH_GRACE: Duration = Duration::from_millis(250);
const SHUTDOWN_RPC_FLUSH_GRACE: Duration = Duration::from_millis(80);

/// Mode-agnostic control command delivered to either web mode or overlay mode.
#[derive(Debug)]
pub enum RunnerCommand {
    CapturePreview {
        reply: oneshot::Sender<Result<CapturePreviewReply, String>>,
    },
    SetPickMode {
        enabled: bool,
        reply: oneshot::Sender<Result<(), String>>,
    },
    SetBorderStyle {
        style: BorderStyle,
        reply: oneshot::Sender<Result<(), String>>,
    },
    SetDownloadDir {
        download_dir: Option<PathBuf>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    UpdateNetworkPolicy {
        policy: RunnerNetworkPolicy,
        reply: oneshot::Sender<Result<(), String>>,
    },
    GetWindowBounds {
        reply: oneshot::Sender<Result<WindowBoundsSnapshot, String>>,
    },
    FocusWindow {
        reply: oneshot::Sender<Result<(), String>>,
    },
    ReloadPage {
        reply: oneshot::Sender<Result<(), String>>,
    },
    Shutdown {
        reply: oneshot::Sender<Result<(), String>>,
    },
}

/// Callback plugged in by each runner mode (`EventLoopProxy` for web, `PostMessageW` for overlay).
pub type CommandDispatcher = Arc<dyn Fn(RunnerCommand) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturePreviewReply {
    pub png_base64: String,
    pub width: u32,
    pub height: u32,
    pub source: CaptureSource,
}

#[derive(Debug, PartialEq)]
pub enum BridgeMessageDecision {
    Event(RunnerEventPayload),
    RevealDownload(String),
    Ignore,
    PassThroughSmoke,
}

#[derive(Debug, Deserialize)]
struct SetPickModeParams {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct SetBorderStyleParams {
    visible: bool,
    width_px: u32,
}

#[derive(Debug, Deserialize)]
struct SetDownloadDirParams {
    download_dir: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UpdateNetworkPolicyParams {
    policy: RunnerNetworkPolicy,
}

pub fn control_pipe_name(app_id: &str, pid: u32) -> String {
    format!(r"\\.\pipe\fictil-runner-{app_id}-{pid}")
}

/// Creates the bounded non-blocking event channel passed into `ControlHandle::start`.
pub fn event_channel() -> (
    mpsc::Sender<RunnerEventPayload>,
    mpsc::Receiver<RunnerEventPayload>,
) {
    mpsc::channel(EVENT_QUEUE_CAPACITY)
}

/// Handle managing the runner's control Named Pipe and outbound event reporting to `fictild`.
pub struct ControlHandle {
    event_tx: mpsc::Sender<RunnerEventPayload>,
    shutdown: CancellationToken,
    shutdown_from_rpc: Arc<AtomicBool>,
    unregister_tx: Option<oneshot::Sender<()>>,
    worker_thread: Option<JoinHandle<()>>,
}

impl ControlHandle {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        app_id: String,
        pid: u32,
        hwnd: usize,
        mode: WindowMode,
        daemon_pipe: Option<String>,
        dispatcher: CommandDispatcher,
        event_tx: mpsc::Sender<RunnerEventPayload>,
        event_rx: mpsc::Receiver<RunnerEventPayload>,
    ) -> Result<Self, String> {
        let control_pipe = control_pipe_name(&app_id, pid);
        let shutdown = CancellationToken::new();
        let shutdown_from_rpc = Arc::new(AtomicBool::new(false));
        let (unregister_tx, unregister_rx) = oneshot::channel::<()>();
        let (ready_tx, ready_rx) = oneshot::channel::<Result<(), String>>();

        let handler = Arc::new(RunnerControlHandler {
            dispatcher,
            shutdown_from_rpc: Arc::clone(&shutdown_from_rpc),
        });

        let server_shutdown = shutdown.clone();
        let worker_control_pipe = control_pipe;
        let worker_thread = thread::Builder::new()
            .name("fictil-control-ipc".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!(
                            "fictil-runner control runtime init failed: {err}"
                        )));
                        return;
                    }
                };

                rt.block_on(async move {
                    let server = match IpcServer::bind(&worker_control_pipe) {
                        Ok(srv) => srv,
                        Err(err) => {
                            let _ = ready_tx.send(Err(format!(
                                "failed to bind control pipe '{worker_control_pipe}': {err}"
                            )));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));

                    let serve_fut = server.serve(handler, server_shutdown);
                    let reporter_fut = run_daemon_reporter(
                        app_id,
                        pid,
                        hwnd,
                        worker_control_pipe,
                        mode,
                        daemon_pipe,
                        event_rx,
                        unregister_rx,
                    );
                    let (serve_res, ()) = tokio::join!(serve_fut, reporter_fut);
                    if let Err(err) = serve_res {
                        eprintln!("fictil-runner control pipe server error: {err}");
                    }
                });
            })
            .map_err(|e| format!("failed to spawn control IPC thread: {e}"))?;

        match ready_rx.blocking_recv() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let _ = worker_thread.join();
                return Err(err);
            }
            Err(_) => {
                let _ = worker_thread.join();
                return Err("control IPC thread exited before binding pipe".into());
            }
        }

        Ok(Self {
            event_tx,
            shutdown,
            shutdown_from_rpc,
            unregister_tx: Some(unregister_tx),
            worker_thread: Some(worker_thread),
        })
    }

    /// Enqueues an event without blocking the UI thread.
    pub fn emit_event(&self, event: RunnerEventPayload) {
        let _ = self.event_tx.try_send(event);
    }

    /// Flushes queued events, calls `unregister_runner_control`, stops the IPC server, and joins.
    pub fn finish(&mut self) {
        if let Some(tx) = self.unregister_tx.take() {
            let _ = tx.send(());
        }
        if self.shutdown_from_rpc.load(Ordering::SeqCst) {
            thread::sleep(SHUTDOWN_RPC_FLUSH_GRACE);
        }
        self.shutdown.cancel();
        if let Some(handle) = self.worker_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ControlHandle {
    fn drop(&mut self) {
        if self.worker_thread.is_some() {
            self.finish();
        }
    }
}

enum CallOutcome {
    Ok,
    Shutdown,
    Failed,
}

async fn call_daemon_bounded(
    client: &mut IpcClient,
    method: &str,
    params: Value,
    unregister_rx: &mut oneshot::Receiver<()>,
) -> CallOutcome {
    tokio::select! {
        biased;
        _ = &mut *unregister_rx => CallOutcome::Shutdown,
        res = tokio::time::timeout(DAEMON_RPC_TIMEOUT, client.call(method, params)) => match res {
            Ok(Ok(_)) => CallOutcome::Ok,
            Ok(Err(err)) => {
                eprintln!("fictil-runner {method} failed: {err}");
                CallOutcome::Failed
            }
            Err(_) => {
                eprintln!("fictil-runner {method} timed out after {DAEMON_RPC_TIMEOUT:?}");
                CallOutcome::Failed
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_daemon_reporter(
    app_id: String,
    pid: u32,
    hwnd: usize,
    control_pipe: String,
    mode: WindowMode,
    daemon_pipe: Option<String>,
    mut event_rx: mpsc::Receiver<RunnerEventPayload>,
    mut unregister_rx: oneshot::Receiver<()>,
) {
    let Some(pipe) = daemon_pipe else {
        // No daemon pipe configured; drain until shutdown so emitters stay quiet.
        loop {
            tokio::select! {
                _ = &mut unregister_rx => break,
                item = event_rx.recv() => {
                    if item.is_none() {
                        break;
                    }
                }
            }
        }
        return;
    };

    let mut client = tokio::select! {
        _ = &mut unregister_rx => return,
        res = IpcClient::connect_with_retry(&pipe, DAEMON_CONNECT_TIMEOUT) => match res {
            Ok(c) => Some(c),
            Err(err) => {
                eprintln!("fictil-runner failed to connect to daemon pipe '{pipe}': {err}");
                None
            }
        }
    };

    if let Some(c) = client.as_mut() {
        let reg_params = json!({
            "app_id": app_id,
            "pid": pid,
            "hwnd": hwnd,
            "control_pipe": control_pipe,
            "mode": mode.as_cli_value(),
        });
        match call_daemon_bounded(c, "register_runner_control", reg_params, &mut unregister_rx)
            .await
        {
            CallOutcome::Ok => {}
            CallOutcome::Shutdown => return,
            CallOutcome::Failed => {
                client = None;
            }
        }
    }

    let mut shutdown_requested = false;
    loop {
        tokio::select! {
            biased;
            _ = &mut unregister_rx => {
                shutdown_requested = true;
                break;
            }
            maybe_event = event_rx.recv() => match maybe_event {
                Some(event) => {
                    if let Some(c) = client.as_mut() {
                        let params = json!({
                            "app_id": app_id,
                            "pid": pid,
                            "event": event,
                        });
                        let outcome = {
                            let call_fut = tokio::time::timeout(
                                DAEMON_RPC_TIMEOUT,
                                c.call("report_runner_event", params),
                            );
                            tokio::pin!(call_fut);
                            tokio::select! {
                                biased;
                                _ = &mut unregister_rx => {
                                    shutdown_requested = true;
                                    match tokio::time::timeout(INFLIGHT_EVENT_FLUSH_GRACE, &mut call_fut).await {
                                        Ok(Ok(Ok(_))) => CallOutcome::Ok,
                                        Ok(Ok(Err(err))) => {
                                            eprintln!("fictil-runner report_runner_event failed during shutdown: {err}");
                                            CallOutcome::Failed
                                        }
                                        Ok(Err(_)) | Err(_) => CallOutcome::Shutdown,
                                    }
                                }
                                res = &mut call_fut => match res {
                                    Ok(Ok(_)) => CallOutcome::Ok,
                                    Ok(Err(err)) => {
                                        eprintln!("fictil-runner report_runner_event failed: {err}");
                                        CallOutcome::Failed
                                    }
                                    Err(_) => {
                                        eprintln!("fictil-runner report_runner_event timed out after {DAEMON_RPC_TIMEOUT:?}");
                                        CallOutcome::Failed
                                    }
                                }
                            }
                        };
                        match outcome {
                            CallOutcome::Ok => {}
                            CallOutcome::Shutdown => return,
                            CallOutcome::Failed => {
                                client = None;
                            }
                        }
                        if shutdown_requested {
                            break;
                        }
                    }
                }
                None => break,
            }
        }
    }

    if shutdown_requested {
        let _ = tokio::time::timeout(UNREGISTER_TIMEOUT, async {
            if let Some(c) = client.as_mut() {
                while let Ok(event) = event_rx.try_recv() {
                    let params = json!({
                        "app_id": app_id,
                        "pid": pid,
                        "event": event,
                    });
                    if c.call("report_runner_event", params).await.is_err() {
                        client = None;
                        break;
                    }
                }
            }
            if let Some(c) = client.as_mut() {
                let _ = c
                    .call(
                        "unregister_runner_control",
                        json!({
                            "app_id": app_id,
                            "pid": pid,
                        }),
                    )
                    .await;
            }
        })
        .await;
    }
}

struct RunnerControlHandler {
    dispatcher: CommandDispatcher,
    shutdown_from_rpc: Arc<AtomicBool>,
}

impl RunnerControlHandler {
    async fn dispatch<T>(
        &self,
        timeout: Duration,
        make_cmd: impl FnOnce(oneshot::Sender<Result<T, String>>) -> RunnerCommand,
    ) -> Result<T, RpcError> {
        let (tx, rx) = oneshot::channel();
        (self.dispatcher)(make_cmd(tx));
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(msg))) => Err(RpcError::internal(msg)),
            Ok(Err(_)) => Err(RpcError::internal("runner UI thread closed reply channel")),
            Err(_) => Err(RpcError::internal("runner command timed out")),
        }
    }
}

#[async_trait]
impl RpcHandler for RunnerControlHandler {
    async fn handle(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        match method {
            "capture_preview" => {
                let reply = self
                    .dispatch(COMMAND_TIMEOUT, |reply| RunnerCommand::CapturePreview {
                        reply,
                    })
                    .await?;
                serde_json::to_value(reply).map_err(|e| RpcError::internal(e.to_string()))
            }
            "set_pick_mode" => {
                let parsed: SetPickModeParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.dispatch(COMMAND_TIMEOUT, |reply| RunnerCommand::SetPickMode {
                    enabled: parsed.enabled,
                    reply,
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "set_border_style" => {
                let parsed: SetBorderStyleParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                let style = BorderStyle::new(parsed.visible, parsed.width_px);
                self.dispatch(COMMAND_TIMEOUT, |reply| RunnerCommand::SetBorderStyle {
                    style,
                    reply,
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "set_download_dir" => {
                let parsed: SetDownloadDirParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                let download_dir = parsed
                    .download_dir
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                self.dispatch(COMMAND_TIMEOUT, |reply| RunnerCommand::SetDownloadDir {
                    download_dir,
                    reply,
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "update_network_policy" => {
                let parsed: UpdateNetworkPolicyParams = serde_json::from_value(params)
                    .map_err(|e| RpcError::invalid_params(e.to_string()))?;
                self.dispatch(COMMAND_TIMEOUT, |reply| {
                    RunnerCommand::UpdateNetworkPolicy {
                        policy: parsed.policy,
                        reply,
                    }
                })
                .await?;
                Ok(json!({ "ok": true }))
            }
            "get_window_bounds" => {
                let snapshot = self
                    .dispatch(COMMAND_TIMEOUT, |reply| RunnerCommand::GetWindowBounds {
                        reply,
                    })
                    .await?;
                serde_json::to_value(snapshot).map_err(|e| RpcError::internal(e.to_string()))
            }
            "focus_window" => {
                self.dispatch(COMMAND_TIMEOUT, |reply| RunnerCommand::FocusWindow { reply })
                    .await?;
                Ok(json!({ "ok": true }))
            }
            "reload_page" => {
                self.dispatch(COMMAND_TIMEOUT, |reply| RunnerCommand::ReloadPage { reply })
                    .await?;
                Ok(json!({ "ok": true }))
            }
            "shutdown" => {
                self.shutdown_from_rpc.store(true, Ordering::SeqCst);
                match self
                    .dispatch(SHUTDOWN_RPC_TIMEOUT, |reply| RunnerCommand::Shutdown { reply })
                    .await
                {
                    Ok(_) => Ok(json!({ "ok": true })),
                    Err(err) => {
                        self.shutdown_from_rpc.store(false, Ordering::SeqCst);
                        Err(err)
                    }
                }
            }
            other => Err(RpcError::method_not_found(other)),
        }
    }
}

/// Validates and routes an incoming WebView2 `postMessage` string.
pub fn classify_bridge_message(
    raw: &str,
    expected_nonce: &str,
    allow_smoke_passthrough: bool,
) -> BridgeMessageDecision {
    if raw.len() > MAX_BRIDGE_MESSAGE_BYTES {
        return BridgeMessageDecision::Ignore;
    }

    let parsed = serde_json::from_str::<Value>(raw);
    let obj = match parsed {
        Ok(Value::Object(map)) => map,
        _ => {
            return if allow_smoke_passthrough {
                BridgeMessageDecision::PassThroughSmoke
            } else {
                BridgeMessageDecision::Ignore
            };
        }
    };

    let looks_like_bridge = obj.contains_key("__fictil_bridge") || obj.contains_key("nonce");
    if !looks_like_bridge {
        return if allow_smoke_passthrough {
            BridgeMessageDecision::PassThroughSmoke
        } else {
            BridgeMessageDecision::Ignore
        };
    }

    if obj.get("__fictil_bridge").and_then(Value::as_bool) != Some(true) {
        return BridgeMessageDecision::Ignore;
    }
    let Some(msg_nonce) = obj.get("nonce").and_then(Value::as_str) else {
        return BridgeMessageDecision::Ignore;
    };
    if !constant_time_eq(msg_nonce.as_bytes(), expected_nonce.as_bytes()) {
        return BridgeMessageDecision::Ignore;
    }

    let Some(msg_type) = obj.get("type").and_then(Value::as_str) else {
        return BridgeMessageDecision::Ignore;
    };
    match msg_type {
        "ear_tab_clicked" => BridgeMessageDecision::Event(RunnerEventPayload::EarTabClicked),
        "browser_error" => {
            let Some(entry_val) = obj.get("entry").cloned() else {
                return BridgeMessageDecision::Ignore;
            };
            let Ok(mut entry) = serde_json::from_value::<BrowserErrorEntry>(entry_val) else {
                return BridgeMessageDecision::Ignore;
            };
            entry.message = sanitize_message_text(&entry.message, MAX_ERROR_MESSAGE_CHARS);
            entry.source = entry
                .source
                .as_deref()
                .map(|s| sanitize_url_for_report(s));
            if entry.timestamp_ms == 0 {
                entry.timestamp_ms = current_unix_ms();
            }
            BridgeMessageDecision::Event(RunnerEventPayload::BrowserError { entry })
        }
        "element_picked" => {
            let Some(elem_val) = obj.get("element").cloned() else {
                return BridgeMessageDecision::Ignore;
            };
            let Ok(mut element) = serde_json::from_value::<PickedElementInfo>(elem_val) else {
                return BridgeMessageDecision::Ignore;
            };
            element.text = truncate_chars(&element.text, MAX_ELEMENT_TEXT_CHARS);
            element.selector = truncate_chars(&element.selector, MAX_ERROR_MESSAGE_CHARS);
            element.page_url = element
                .page_url
                .as_deref()
                .map(sanitize_url_for_report);
            BridgeMessageDecision::Event(RunnerEventPayload::ElementPicked { element })
        }
        "reveal_download" => {
            let Some(id) = obj.get("download_id").and_then(Value::as_str) else {
                return BridgeMessageDecision::Ignore;
            };
            if id.is_empty()
                || id.len() > 64
                || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return BridgeMessageDecision::Ignore;
            }
            BridgeMessageDecision::RevealDownload(id.to_string())
        }
        _ => BridgeMessageDecision::Ignore,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => s[..idx].to_string(),
        None => s.to_string(),
    }
}

fn sanitize_message_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars));
    for token in raw.split_inclusive(char::is_whitespace) {
        let trimmed_end = token.trim_end_matches(char::is_whitespace);
        let ws = &token[trimmed_end.len()..];
        if trimmed_end.contains("://") || trimmed_end.contains('?') {
            out.push_str(&sanitize_url_for_report(trimmed_end));
        } else {
            out.push_str(trimmed_end);
        }
        out.push_str(ws);
        if out.chars().count() >= max_chars {
            break;
        }
    }
    truncate_chars(&out, max_chars)
}

/// Strips URL userinfo (`user:pass@`) and redacts sensitive query/fragment parameters.
pub fn sanitize_url_for_report(raw: &str) -> String {
    let without_userinfo = if let Some(scheme_pos) = raw.find("://") {
        let rest_start = scheme_pos + 3;
        let rest = &raw[rest_start..];
        let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..auth_end];
        if let Some(at_pos) = authority.rfind('@') {
            format!(
                "{}{}",
                &raw[..rest_start],
                &raw[rest_start + at_pos + 1..]
            )
        } else {
            raw.to_string()
        }
    } else {
        raw.to_string()
    };

    let (before_hash, hash_part) = match without_userinfo.split_once('#') {
        Some((b, h)) => (b, Some(h)),
        None => (without_userinfo.as_str(), None),
    };
    let (base, query_part) = match before_hash.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (before_hash, None),
    };

    let mut out = String::from(base);
    if let Some(q) = query_part {
        out.push('?');
        out.push_str(&sanitize_kv_segment(q));
    }
    if let Some(h) = hash_part {
        out.push('#');
        if h.contains('=') {
            out.push_str(&sanitize_kv_segment(h));
        } else {
            out.push_str(h);
        }
    }
    truncate_chars(&out, MAX_ERROR_MESSAGE_CHARS)
}

fn sanitize_kv_segment(segment: &str) -> String {
    segment
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((k, _)) if is_sensitive_param_key(k) => format!("{k}=[REDACTED]"),
            _ => pair.to_string(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn is_sensitive_param_key(raw_key: &str) -> bool {
    let lower = raw_key.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "key",
        "token",
        "secret",
        "auth",
        "passw",
        "sig",
        "credential",
        "session",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fictil_window::BrowserErrorKind;
    use std::time::Instant;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::ServerOptions;
    use uuid::Uuid;

    async fn spawn_stalled_daemon(
        stall_on_method: &'static str,
    ) -> (String, oneshot::Receiver<()>, CancellationToken) {
        let pipe = format!(r"\\.\pipe\fictild-stall-test-{}", Uuid::new_v4());
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&pipe)
            .unwrap();
        let (reached_tx, reached_rx) = oneshot::channel::<()>();
        let mut reached_tx = Some(reached_tx);
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();

        tokio::spawn(async move {
            tokio::select! {
                _ = cancel_clone.cancelled() => return,
                res = server.connect() => {
                    if res.is_err() {
                        return;
                    }
                }
            }
            let (read_half, mut write_half) = tokio::io::split(server);
            let mut reader = BufReader::new(read_half);
            let mut line = String::new();
            loop {
                line.clear();
                let n = tokio::select! {
                    _ = cancel_clone.cancelled() => break,
                    res = reader.read_line(&mut line) => match res {
                        Ok(n) => n,
                        Err(_) => break,
                    },
                };
                if n == 0 {
                    break;
                }
                let req: Value = serde_json::from_str(&line).unwrap();
                let method = req["method"].as_str().unwrap_or("");
                if method == stall_on_method {
                    if let Some(tx) = reached_tx.take() {
                        let _ = tx.send(());
                    }
                    cancel_clone.cancelled().await;
                    break;
                }
                let id = req["id"].as_u64().unwrap_or(0);
                let resp = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"ok":true}}}}"#);
                let _ = write_half.write_all(resp.as_bytes()).await;
                let _ = write_half.write_all(b"\n").await;
                let _ = write_half.flush().await;
            }
        });

        (pipe, reached_rx, cancel)
    }

    #[tokio::test]
    async fn finish_does_not_hang_when_register_runner_control_stalls() {
        let (pipe, stalled, cancel) = spawn_stalled_daemon("register_runner_control").await;
        let (tx, rx) = event_channel();
        let app_id = format!("stallreg-{}", &Uuid::new_v4().simple().to_string()[..6]);
        let mut handle = tokio::task::spawn_blocking(move || {
            ControlHandle::start(
                app_id,
                std::process::id(),
                1,
                WindowMode::Web,
                Some(pipe),
                Arc::new(|_| {}),
                tx,
                rx,
            )
            .unwrap()
        })
        .await
        .unwrap();

        tokio::time::timeout(Duration::from_secs(2), stalled)
            .await
            .expect("daemon never received register_runner_control")
            .expect("stalled daemon task exited unexpectedly");

        let start = Instant::now();
        tokio::task::spawn_blocking(move || handle.finish())
            .await
            .unwrap();
        let elapsed = start.elapsed();
        cancel.cancel();

        assert!(
            elapsed < Duration::from_secs(1),
            "ControlHandle::finish stalled on register_runner_control: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn finish_does_not_hang_when_report_runner_event_stalls() {
        let (pipe, stalled, cancel) = spawn_stalled_daemon("report_runner_event").await;
        let (tx, rx) = event_channel();
        let app_id = format!("stallevt-{}", &Uuid::new_v4().simple().to_string()[..6]);
        let mut handle = tokio::task::spawn_blocking(move || {
            ControlHandle::start(
                app_id,
                std::process::id(),
                1,
                WindowMode::Web,
                Some(pipe),
                Arc::new(|_| {}),
                tx,
                rx,
            )
            .unwrap()
        })
        .await
        .unwrap();

        handle.emit_event(RunnerEventPayload::EarTabClicked);
        tokio::time::timeout(Duration::from_secs(2), stalled)
            .await
            .expect("daemon never received report_runner_event")
            .expect("stalled daemon task exited unexpectedly");

        let start = Instant::now();
        tokio::task::spawn_blocking(move || handle.finish())
            .await
            .unwrap();
        let elapsed = start.elapsed();
        cancel.cancel();

        assert!(
            elapsed < Duration::from_secs(1),
            "ControlHandle::finish stalled on report_runner_event: {elapsed:?}"
        );
    }

    #[test]
    fn sanitize_url_strips_userinfo_and_sensitive_params() {
        let cleaned = sanitize_url_for_report(
            "https://alice:pw@example.com/api/fail?api_key=s3cr3t&ok=1&access_token=abc#id_token=xyz",
        );
        assert_eq!(
            cleaned,
            "https://example.com/api/fail?api_key=[REDACTED]&ok=1&access_token=[REDACTED]#id_token=[REDACTED]"
        );
    }

    #[test]
    fn classify_bridge_message_enforces_nonce_and_size_limits() {
        let nonce = "a1b2c3d4";

        // Forged envelopes rejected even when smoke passthrough is enabled.
        assert_eq!(
            classify_bridge_message(r#"{"nonce":"wrong","type":"ear_tab_clicked"}"#, nonce, true),
            BridgeMessageDecision::Ignore
        );
        assert_eq!(
            classify_bridge_message(
                r#"{"__fictil_bridge":true,"nonce":"wrong","type":"ear_tab_clicked"}"#,
                nonce,
                true
            ),
            BridgeMessageDecision::Ignore
        );
        assert_eq!(
            classify_bridge_message(
                r#"{"__fictil_bridge":false,"nonce":"a1b2c3d4","type":"ear_tab_clicked"}"#,
                nonce,
                true
            ),
            BridgeMessageDecision::Ignore
        );

        // Valid bridge envelope accepted.
        assert_eq!(
            classify_bridge_message(
                r#"{"__fictil_bridge":true,"nonce":"a1b2c3d4","type":"ear_tab_clicked"}"#,
                nonce,
                false
            ),
            BridgeMessageDecision::Event(RunnerEventPayload::EarTabClicked)
        );

        // Plain M0 smoke payload passes through only in smoke mode.
        assert_eq!(
            classify_bridge_message("http://persist1.fictil.local|clay-42", nonce, true),
            BridgeMessageDecision::PassThroughSmoke
        );
        assert_eq!(
            classify_bridge_message("http://persist1.fictil.local|clay-42", nonce, false),
            BridgeMessageDecision::Ignore
        );

        // Oversized payloads always rejected.
        let huge = "x".repeat(MAX_BRIDGE_MESSAGE_BYTES + 1);
        assert_eq!(
            classify_bridge_message(&huge, nonce, true),
            BridgeMessageDecision::Ignore
        );
    }

    #[test]
    fn classify_bridge_message_sanitizes_browser_error_and_truncates_element_text() {
        let nonce = "nonce-ok";
        let err_msg = json!({
            "__fictil_bridge": true,
            "nonce": nonce,
            "type": "browser_error",
            "entry": {
                "kind": "network_error",
                "message": "HTTP 500 https://user:pw@app.fictil.local/api/fail?api_key=leak&ok=1",
                "source": "https://user:pw@app.fictil.local/api/fail?token=leak2",
                "status": 500,
                "timestamp_ms": 42
            }
        })
        .to_string();
        match classify_bridge_message(&err_msg, nonce, false) {
            BridgeMessageDecision::Event(RunnerEventPayload::BrowserError { entry }) => {
                assert_eq!(entry.kind, BrowserErrorKind::NetworkError);
                assert!(!entry.message.contains("leak"));
                assert!(!entry.message.contains("user:pw"));
                assert_eq!(
                    entry.source.as_deref(),
                    Some("https://app.fictil.local/api/fail?token=[REDACTED]")
                );
            }
            other => panic!("expected BrowserError event, got {other:?}"),
        }

        let long_text = "陶".repeat(260);
        let pick_msg = json!({
            "__fictil_bridge": true,
            "nonce": nonce,
            "type": "element_picked",
            "element": {
                "selector": "#save-btn",
                "tag_name": "button",
                "text": long_text,
                "rect": { "x": 1.0, "y": 2.0, "width": 30.0, "height": 20.0 },
                "computed_style": { "color": "rgb(0, 0, 0)" },
                "framework_hint": "react:SaveButton",
                "page_url": "http://app.fictil.local/?secret=hide-me"
            }
        })
        .to_string();
        match classify_bridge_message(&pick_msg, nonce, false) {
            BridgeMessageDecision::Event(RunnerEventPayload::ElementPicked { element }) => {
                assert_eq!(element.text.chars().count(), MAX_ELEMENT_TEXT_CHARS);
                assert_eq!(
                    element.page_url.as_deref(),
                    Some("http://app.fictil.local/?secret=[REDACTED]")
                );
            }
            other => panic!("expected ElementPicked event, got {other:?}"),
        }
    }
}
