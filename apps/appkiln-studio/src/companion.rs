use crate::commands::{rpc_call, rpc_call_no_spawn, StudioState};
use kiln_ipc::IpcError;
use kiln_window::{compute_companion_dock_rect, DockPlacement, DockSide, RectPx, WindowBoundsSnapshot};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::{watch, Mutex, Notify};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    SetWindowPos, ShowWindow, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOWNOACTIVATE,
};

pub const COMPANION_WINDOW_LABEL: &str = "companion";

const DEFAULT_COMPANION_LOGICAL_WIDTH: f64 = 420.0;
const DEFAULT_COMPANION_LOGICAL_GAP: f64 = 8.0;
const MIN_COMPANION_LOGICAL_WIDTH: f64 = 340.0;
const MIN_COMPANION_LOGICAL_HEIGHT: f64 = 480.0;
const DOCK_JITTER_THRESHOLD_PX: i32 = 2;
const POLL_REQUESTS_INTERVAL: Duration = Duration::from_millis(250);
const DOCK_SYNC_INTERVAL: Duration = Duration::from_millis(160);
const DISCONNECTED_BACKOFF_INTERVAL: Duration = Duration::from_millis(1000);
const CLOSE_RPC_TIMEOUT: Duration = Duration::from_secs(15);
const EXIT_CLOSE_TIMEOUT: Duration = Duration::from_millis(1500);
const FALLBACK_WORK_AREA: RectPx = RectPx {
    left: 0,
    top: 0,
    right: 1920,
    bottom: 1040,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompanionWindowState {
    pub open: bool,
    pub app_id: Option<String>,
    pub pinned: bool,
    pub dock_side: Option<DockSide>,
}

#[derive(Debug, Clone, Deserialize)]
struct CompanionOpenRequest {
    app_id: String,
    #[allow(dead_code)]
    requested_at_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct PollCompanionRequestsReply {
    #[serde(default)]
    requests: Vec<CompanionOpenRequest>,
}

enum CloseAction {
    Close {
        app_id: String,
        generation: u64,
        done_tx: watch::Sender<bool>,
    },
    WaitInFlight(watch::Receiver<bool>),
    Nothing,
}

enum DockSyncOutcome {
    Skipped,
    Synced,
    Detached,
    Disconnected,
}

struct CompanionInner {
    open: bool,
    app_id: Option<String>,
    pinned: bool,
    dock_side: Option<DockSide>,
    last_applied_rect: Option<RectPx>,
    hidden_with_target: bool,
    closing_generation: Option<u64>,
    close_done_rx: Option<watch::Receiver<bool>>,
    generation: u64,
}

impl Default for CompanionInner {
    fn default() -> Self {
        Self {
            open: false,
            app_id: None,
            pinned: true,
            dock_side: None,
            last_applied_rect: None,
            hidden_with_target: false,
            closing_generation: None,
            close_done_rx: None,
            generation: 0,
        }
    }
}

struct CloseSessionGuard {
    controller: Arc<CompanionWindowController>,
    generation: u64,
    done_tx: Option<watch::Sender<bool>>,
}

impl Drop for CloseSessionGuard {
    fn drop(&mut self) {
        self.controller
            .finish_close_session(self.generation, self.done_tx.take());
    }
}

pub struct CompanionWindowController {
    inner: StdMutex<CompanionInner>,
    lifecycle_lock: Mutex<()>,
    shutdown: AtomicBool,
    shutdown_notify: Notify,
}

impl CompanionWindowController {
    pub fn new() -> Self {
        Self {
            inner: StdMutex::new(CompanionInner::default()),
            lifecycle_lock: Mutex::new(()),
            shutdown: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
        }
    }

    pub fn state_snapshot(&self) -> CompanionWindowState {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        CompanionWindowState {
            open: inner.open,
            app_id: inner.app_id.clone(),
            pinned: inner.pinned,
            dock_side: inner.dock_side,
        }
    }

    pub fn shutdown_coordinator(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.shutdown_notify.notify_waiters();
    }

    pub fn start_coordinator(self: Arc<Self>, app_handle: AppHandle) {
        tauri::async_runtime::spawn(async move {
            let mut next_poll_at = tokio::time::Instant::now();
            let mut next_dock_at = tokio::time::Instant::now();

            loop {
                if self.shutdown.load(Ordering::SeqCst) {
                    break;
                }

                let now = tokio::time::Instant::now();
                let should_dock = {
                    let inner = self
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    inner.open && inner.pinned && inner.app_id.is_some()
                };

                let mut disconnected = false;

                if now >= next_poll_at {
                    if let Some(studio_state) = app_handle.try_state::<StudioState>() {
                        match rpc_call_no_spawn(&studio_state, "poll_companion_requests", json!({}))
                            .await
                        {
                            Ok(val) => {
                                next_poll_at = tokio::time::Instant::now() + POLL_REQUESTS_INTERVAL;
                                if let Ok(reply) =
                                    serde_json::from_value::<PollCompanionRequestsReply>(val)
                                {
                                    // If several clicks queued within one tick, open the latest target
                                    // to avoid thrashing static->dev upgrades for superseded apps.
                                    if let Some(req) = reply.requests.into_iter().last() {
                                        if let Err(err) = self
                                            .open_for_app(&app_handle, &studio_state, &req.app_id)
                                            .await
                                        {
                                            eprintln!(
                                                "appkiln-studio warning: failed to auto-open Companion for '{}': {err}",
                                                req.app_id
                                            );
                                        }
                                    }
                                }
                            }
                            Err(err) if is_transient_pipe_error(&err) => {
                                disconnected = true;
                            }
                            Err(_) => {
                                next_poll_at = tokio::time::Instant::now() + POLL_REQUESTS_INTERVAL;
                            }
                        }
                    } else {
                        disconnected = true;
                    }
                }

                if !disconnected && should_dock && tokio::time::Instant::now() >= next_dock_at {
                    if let Some(studio_state) = app_handle.try_state::<StudioState>() {
                        match self.sync_dock_once(&app_handle, &studio_state).await {
                            DockSyncOutcome::Disconnected => disconnected = true,
                            DockSyncOutcome::Skipped
                            | DockSyncOutcome::Synced
                            | DockSyncOutcome::Detached => {
                                next_dock_at = tokio::time::Instant::now() + DOCK_SYNC_INTERVAL;
                            }
                        }
                    } else {
                        disconnected = true;
                    }
                }

                if disconnected {
                    let retry_at = tokio::time::Instant::now() + DISCONNECTED_BACKOFF_INTERVAL;
                    next_poll_at = retry_at;
                    next_dock_at = retry_at;
                } else if !should_dock {
                    next_dock_at = next_poll_at;
                }

                let wake_at = next_poll_at.min(next_dock_at);
                tokio::select! {
                    biased;
                    _ = self.shutdown_notify.notified() => break,
                    _ = tokio::time::sleep_until(wake_at) => {}
                }
            }
        });
    }

    pub async fn open_for_app(
        &self,
        app_handle: &AppHandle,
        studio_state: &StudioState,
        raw_app_id: &str,
    ) -> Result<CompanionWindowState, String> {
        let app_id = raw_app_id.trim();
        kiln_core::validate_app_id(app_id).map_err(|e| e.to_string())?;
        let rel_url = build_companion_url(app_id)?;

        let _guard = self.lifecycle_lock.lock().await;

        let (previous_app_id, pinned) = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (inner.app_id.clone(), inner.pinned)
        };

        // 1. Open/upgrade the backend session first so dev server is ready before UI mounts.
        rpc_call(
            studio_state,
            "open_companion_session",
            json!({ "app_id": app_id }),
        )
        .await?;

        // 2. Query live target bounds (best-effort; falls back to primary monitor right edge).
        let (placement, has_target_bounds) = match rpc_call_no_spawn(
            studio_state,
            "get_app_window_bounds",
            json!({ "app_id": app_id }),
        )
        .await
        .ok()
        .and_then(|val| serde_json::from_value::<WindowBoundsSnapshot>(val).ok())
        .filter(|b| b.rect.is_valid() && b.work_area.is_valid())
        {
            Some(bounds) => (
                compute_companion_dock_rect(
                    bounds.rect,
                    bounds.work_area,
                    scaled_companion_width(bounds.dpi),
                    scaled_companion_gap(bounds.dpi),
                ),
                true,
            ),
            None => (fallback_dock_placement(app_handle), false),
        };

        // 3. Reuse or build the borderless Companion webview window.
        let window = if let Some(existing) = app_handle.get_webview_window(COMPANION_WINDOW_LABEL) {
            if previous_app_id.as_deref() != Some(app_id) {
                let current_url = existing
                    .url()
                    .map_err(|e| format!("failed to read Companion window URL: {e}"))?;
                let target_url = build_companion_navigation_url(&current_url, &rel_url)?;
                existing
                    .navigate(target_url)
                    .map_err(|e| format!("failed to navigate Companion window: {e}"))?;
            }
            if pinned {
                apply_dock_rect_no_activate(&existing, placement.rect, false);
            }
            let _ = existing.show();
            let _ = existing.set_focus();
            existing
        } else {
            let built = WebviewWindowBuilder::new(
                app_handle,
                COMPANION_WINDOW_LABEL,
                WebviewUrl::App(PathBuf::from(&rel_url)),
            )
            .title("AppKiln Companion")
            .decorations(false)
            .resizable(true)
            .skip_taskbar(true)
            .min_inner_size(MIN_COMPANION_LOGICAL_WIDTH, MIN_COMPANION_LOGICAL_HEIGHT)
            .visible(false)
            .focused(true)
            .build()
            .map_err(|e| format!("failed to create Companion window: {e}"))?;
            apply_dock_rect_no_activate(&built, placement.rect, false);
            let _ = built.show();
            let _ = built.set_focus();
            built
        };

        let _ = window;

        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.open = true;
            inner.app_id = Some(app_id.to_string());
            inner.dock_side = if pinned && has_target_bounds {
                Some(placement.side)
            } else {
                None
            };
            inner.last_applied_rect = if pinned && has_target_bounds {
                Some(placement.rect)
            } else {
                None
            };
            inner.hidden_with_target = false;
            inner.generation = inner.generation.wrapping_add(1);
        }

        // If switching directly between two apps, close the superseded session in the background
        // so the previous app is not left stranded in dev mode.
        if let Some(old_app_id) = previous_app_id {
            if old_app_id != app_id {
                let pipe_name = studio_state.pipe_name.clone();
                let client_id = studio_state.client_id.clone();
                tauri::async_runtime::spawn(async move {
                    let temp_state = StudioState::new(pipe_name, client_id);
                    let _ = tokio::time::timeout(
                        CLOSE_RPC_TIMEOUT,
                        rpc_call_no_spawn(
                            &temp_state,
                            "close_companion_session",
                            json!({ "app_id": old_app_id }),
                        ),
                    )
                    .await;
                });
            }
        }

        Ok(self.state_snapshot())
    }

    pub async fn close_window(
        self: &Arc<Self>,
        app_handle: &AppHandle,
        studio_state: &StudioState,
    ) -> Result<Value, String> {
        let _guard = self.lifecycle_lock.lock().await;
        let action = self.begin_close_session(None);

        // Close window regardless of whether a session was still tracked.
        if let Some(window) = app_handle.get_webview_window(COMPANION_WINDOW_LABEL) {
            let _ = window.close();
        }

        match action {
            CloseAction::Close {
                app_id,
                generation,
                done_tx,
            } => {
                let _close_guard = CloseSessionGuard {
                    controller: Arc::clone(self),
                    generation,
                    done_tx: Some(done_tx),
                };
                match tokio::time::timeout(
                    CLOSE_RPC_TIMEOUT,
                    rpc_call_no_spawn(
                        studio_state,
                        "close_companion_session",
                        json!({ "app_id": app_id }),
                    ),
                )
                .await
                {
                    Ok(Ok(val)) => {
                        if let Some(rebuild) = val.get("rebuild").cloned() {
                            Ok(json!({ "ok": true, "rebuild": rebuild }))
                        } else {
                            Ok(json!({ "ok": true }))
                        }
                    }
                    Ok(Err(err)) if is_transient_pipe_error(&err) => Ok(json!({ "ok": true })),
                    Ok(Err(err)) => Err(format!("RPC 'close_companion_session' failed: {err}")),
                    Err(_) => Err("close_companion_session timed out".to_string()),
                }
            }
            CloseAction::WaitInFlight(mut rx) => {
                let _ = tokio::time::timeout(CLOSE_RPC_TIMEOUT, rx.wait_for(|&done| done)).await;
                Ok(json!({ "ok": true }))
            }
            CloseAction::Nothing => Ok(json!({ "ok": true })),
        }
    }

    pub async fn set_pinned(
        &self,
        app_handle: &AppHandle,
        studio_state: &StudioState,
        pinned: bool,
    ) -> Result<CompanionWindowState, String> {
        let should_unhide = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.pinned = pinned;
            inner.last_applied_rect = None;
            if !pinned {
                inner.dock_side = None;
                let was_hidden = inner.hidden_with_target;
                inner.hidden_with_target = false;
                was_hidden
            } else {
                false
            }
        };

        if should_unhide {
            if let Some(window) = app_handle.get_webview_window(COMPANION_WINDOW_LABEL) {
                show_no_activate(&window);
            }
        } else if pinned {
            let _ = self.sync_dock_once(app_handle, studio_state).await;
        }

        Ok(self.state_snapshot())
    }

    pub fn handle_window_destroyed(self: &Arc<Self>, app_handle: &AppHandle) {
        let CloseAction::Close {
            app_id,
            generation,
            done_tx,
        } = self.begin_close_session(None)
        else {
            return;
        };

        let Some(studio_state) = app_handle.try_state::<StudioState>() else {
            self.finish_close_session(generation, Some(done_tx));
            return;
        };
        let pipe_name = studio_state.pipe_name.clone();
        let client_id = studio_state.client_id.clone();
        let controller = Arc::clone(self);

        tauri::async_runtime::spawn(async move {
            let _close_guard = CloseSessionGuard {
                controller,
                generation,
                done_tx: Some(done_tx),
            };
            let temp_state = StudioState::new(pipe_name, client_id);
            let _ = tokio::time::timeout(
                CLOSE_RPC_TIMEOUT,
                rpc_call_no_spawn(
                    &temp_state,
                    "close_companion_session",
                    json!({ "app_id": app_id }),
                ),
            )
            .await;
        });
    }

    pub async fn close_on_exit(self: &Arc<Self>, studio_state: &StudioState) {
        self.shutdown_coordinator();
        match self.begin_close_session(None) {
            CloseAction::Close {
                app_id,
                generation,
                done_tx,
            } => {
                let _close_guard = CloseSessionGuard {
                    controller: Arc::clone(self),
                    generation,
                    done_tx: Some(done_tx),
                };
                let _ = tokio::time::timeout(
                    EXIT_CLOSE_TIMEOUT,
                    rpc_call_no_spawn(
                        studio_state,
                        "close_companion_session",
                        json!({ "app_id": app_id }),
                    ),
                )
                .await;
            }
            CloseAction::WaitInFlight(mut rx) => {
                let _ = tokio::time::timeout(EXIT_CLOSE_TIMEOUT, rx.wait_for(|&done| done)).await;
            }
            CloseAction::Nothing => {}
        }
    }

    async fn sync_dock_once(
        &self,
        app_handle: &AppHandle,
        studio_state: &StudioState,
    ) -> DockSyncOutcome {
        let (generation, app_id, hidden_with_target, last_applied_rect) = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !inner.open || !inner.pinned {
                return DockSyncOutcome::Skipped;
            }
            let Some(app_id) = inner.app_id.clone() else {
                return DockSyncOutcome::Skipped;
            };
            (
                inner.generation,
                app_id,
                inner.hidden_with_target,
                inner.last_applied_rect,
            )
        };

        let Some(window) = app_handle.get_webview_window(COMPANION_WINDOW_LABEL) else {
            return DockSyncOutcome::Skipped;
        };

        match rpc_call_no_spawn(
            studio_state,
            "get_app_window_bounds",
            json!({ "app_id": app_id }),
        )
        .await
        {
            Ok(val) => {
                let Ok(bounds) = serde_json::from_value::<WindowBoundsSnapshot>(val) else {
                    return DockSyncOutcome::Skipped;
                };
                if !bounds.visible || bounds.minimized {
                    let should_hide = {
                        let mut inner = self
                            .inner
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if inner.generation != generation || !inner.pinned {
                            false
                        } else if !inner.hidden_with_target {
                            inner.hidden_with_target = true;
                            true
                        } else {
                            false
                        }
                    };
                    if should_hide {
                        let _ = window.hide();
                    }
                    return DockSyncOutcome::Synced;
                }

                let compare_rect = if hidden_with_target {
                    None
                } else {
                    last_applied_rect
                };
                let placement_opt = compute_next_dock_placement(true, bounds, compare_rect);
                let mut rect_to_apply = None;
                let mut should_show = false;

                {
                    let mut inner = self
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if inner.generation == generation && inner.pinned {
                        if let Some(placement) = placement_opt {
                            inner.dock_side = Some(placement.side);
                            inner.last_applied_rect = Some(placement.rect);
                            rect_to_apply = Some(placement.rect);
                        }
                        if inner.hidden_with_target {
                            inner.hidden_with_target = false;
                            should_show = true;
                        }
                    }
                }

                if let Some(rect) = rect_to_apply {
                    apply_dock_rect_no_activate(&window, rect, true);
                }
                if should_show {
                    show_no_activate(&window);
                }
                DockSyncOutcome::Synced
            }
            Err(err) if is_transient_pipe_error(&err) => DockSyncOutcome::Disconnected,
            Err(_) => {
                // Target app closed or has no active window; detach cleanly and ensure
                // Companion is never left stuck hidden.
                let should_show = {
                    let mut inner = self
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if inner.generation != generation {
                        false
                    } else {
                        inner.dock_side = None;
                        inner.last_applied_rect = None;
                        let was_hidden = inner.hidden_with_target;
                        inner.hidden_with_target = false;
                        was_hidden
                    }
                };
                if should_show {
                    show_no_activate(&window);
                }
                DockSyncOutcome::Detached
            }
        }
    }

    fn begin_close_session(&self, expected_app_id: Option<&str>) -> CloseAction {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(app_id) = inner.app_id.clone() {
            if let Some(expected) = expected_app_id {
                if app_id != expected {
                    return CloseAction::Nothing;
                }
            }
            let (done_tx, done_rx) = watch::channel(false);
            let generation = inner.generation.wrapping_add(1);
            inner.open = false;
            inner.app_id = None;
            inner.dock_side = None;
            inner.last_applied_rect = None;
            inner.hidden_with_target = false;
            inner.closing_generation = Some(generation);
            inner.close_done_rx = Some(done_rx);
            inner.generation = generation;
            return CloseAction::Close {
                app_id,
                generation,
                done_tx,
            };
        }
        if let Some(rx) = inner.close_done_rx.clone() {
            return CloseAction::WaitInFlight(rx);
        }
        CloseAction::Nothing
    }

    fn finish_close_session(&self, generation: u64, done_tx: Option<watch::Sender<bool>>) {
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inner.closing_generation == Some(generation) {
                inner.closing_generation = None;
                inner.close_done_rx = None;
            }
        }
        if let Some(tx) = done_tx {
            let _ = tx.send(true);
        }
    }
}

pub fn build_companion_url(app_id: &str) -> Result<String, String> {
    let trimmed = app_id.trim();
    kiln_core::validate_app_id(trimmed).map_err(|e| e.to_string())?;
    Ok(format!(
        "companion?appId={}&standalone=1",
        encode_query_component(trimmed)
    ))
}

fn encode_query_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn build_companion_navigation_url(current: &Url, rel_url: &str) -> Result<Url, String> {
    let normalized = rel_url.trim_start_matches('/');
    let next = current
        .join(&format!("/{normalized}"))
        .map_err(|e| format!("failed to construct Companion navigation URL: {e}"))?;
    if next.scheme() != current.scheme() {
        return Err("Companion navigation URL scheme mismatch".to_string());
    }
    Ok(next)
}

pub fn scaled_companion_width(dpi: u32) -> i32 {
    let effective_dpi = if dpi == 0 { 96 } else { dpi };
    (DEFAULT_COMPANION_LOGICAL_WIDTH * effective_dpi as f64 / 96.0).round() as i32
}

pub fn scaled_companion_gap(dpi: u32) -> i32 {
    let effective_dpi = if dpi == 0 { 96 } else { dpi };
    (DEFAULT_COMPANION_LOGICAL_GAP * effective_dpi as f64 / 96.0).round() as i32
}

pub fn rect_diff_exceeds_threshold(current: RectPx, next: RectPx, threshold_px: i32) -> bool {
    let threshold = i64::from(threshold_px.max(0));
    (i64::from(current.left) - i64::from(next.left)).abs() >= threshold
        || (i64::from(current.top) - i64::from(next.top)).abs() >= threshold
        || (i64::from(current.right) - i64::from(next.right)).abs() >= threshold
        || (i64::from(current.bottom) - i64::from(next.bottom)).abs() >= threshold
}

pub fn compute_next_dock_placement(
    pinned: bool,
    bounds: WindowBoundsSnapshot,
    last_rect: Option<RectPx>,
) -> Option<DockPlacement> {
    if !pinned || !bounds.visible || bounds.minimized {
        return None;
    }
    if !bounds.rect.is_valid() || !bounds.work_area.is_valid() {
        return None;
    }
    let width = scaled_companion_width(bounds.dpi);
    let gap = scaled_companion_gap(bounds.dpi);
    let placement = compute_companion_dock_rect(bounds.rect, bounds.work_area, width, gap);
    if let Some(prev) = last_rect {
        if !rect_diff_exceeds_threshold(prev, placement.rect, DOCK_JITTER_THRESHOLD_PX) {
            return None;
        }
    }
    Some(placement)
}

fn is_transient_pipe_error(err: &IpcError) -> bool {
    !matches!(err, IpcError::Rpc(_))
}

fn fallback_dock_placement(app_handle: &AppHandle) -> DockPlacement {
    if let Ok(Some(monitor)) = app_handle.primary_monitor() {
        let area = monitor.work_area();
        let left = area.position.x;
        let top = area.position.y;
        let right = left.saturating_add(area.size.width.min(i32::MAX as u32) as i32);
        let bottom = top.saturating_add(area.size.height.min(i32::MAX as u32) as i32);
        let work_area = RectPx {
            left,
            top,
            right,
            bottom,
        };
        if work_area.is_valid() {
            let dpi = (monitor.scale_factor() * 96.0).round().max(96.0) as u32;
            return compute_companion_dock_rect(
                work_area,
                work_area,
                scaled_companion_width(dpi),
                scaled_companion_gap(dpi),
            );
        }
    }
    compute_companion_dock_rect(
        FALLBACK_WORK_AREA,
        FALLBACK_WORK_AREA,
        scaled_companion_width(96),
        scaled_companion_gap(96),
    )
}

fn apply_dock_rect_no_activate(window: &WebviewWindow, rect: RectPx, async_pos: bool) {
    if let Ok(raw_hwnd) = window.hwnd() {
        let hwnd = HWND(raw_hwnd.0 as *mut std::ffi::c_void);
        let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
        if async_pos {
            flags |= SWP_ASYNCWINDOWPOS;
        }
        // SAFETY: `hwnd` belongs to this process's live Companion window.
        // `SWP_NOZORDER | SWP_NOACTIVATE` updates position and size atomically
        // without altering z-order or stealing foreground focus.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                flags,
            );
        }
        return;
    }
    let _ = window.set_position(PhysicalPosition::new(rect.left, rect.top));
    let _ = window.set_size(PhysicalSize::new(
        rect.width().max(1) as u32,
        rect.height().max(1) as u32,
    ));
}

fn show_no_activate(window: &WebviewWindow) {
    if let Ok(raw_hwnd) = window.hwnd() {
        let hwnd = HWND(raw_hwnd.0 as *mut std::ffi::c_void);
        // SAFETY: `hwnd` belongs to this process's live Companion window; `SW_SHOWNOACTIVATE`
        // restores visibility without stealing foreground focus from the target app window.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        return;
    }
    let _ = window.show();
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_window::{DockSide, RectPx, WindowBoundsSnapshot, WindowMode};

    fn sample_bounds(left: i32, top: i32, right: i32, bottom: i32, dpi: u32) -> WindowBoundsSnapshot {
        WindowBoundsSnapshot {
            hwnd: 0x1234,
            rect: RectPx {
                left,
                top,
                right,
                bottom,
            },
            work_area: RectPx {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            dpi,
            visible: true,
            minimized: false,
            mode: WindowMode::Web,
        }
    }

    #[test]
    fn companion_url_encodes_app_id_and_standalone_flag() {
        assert_eq!(
            build_companion_url("my-app_01").unwrap(),
            "companion?appId=my-app_01&standalone=1"
        );
        assert_eq!(
            build_companion_url("  demo123  ").unwrap(),
            "companion?appId=demo123&standalone=1"
        );
        assert!(build_companion_url("").is_err());
        assert!(build_companion_url("   ").is_err());
        assert!(build_companion_url("../escape").is_err());
        assert!(build_companion_url("bad&id=1").is_err());
        assert!(build_companion_url("-leading-dash").is_err());
    }

    #[test]
    fn navigation_url_preserves_origin_and_replaces_query() {
        let current = Url::parse("http://localhost:1420/companion?appId=old&standalone=1").unwrap();
        let next =
            build_companion_navigation_url(&current, "companion?appId=new-app&standalone=1")
                .unwrap();
        assert_eq!(
            next.as_str(),
            "http://localhost:1420/companion?appId=new-app&standalone=1"
        );

        let custom = Url::parse("http://tauri.localhost/studio").unwrap();
        let next_custom =
            build_companion_navigation_url(&custom, "companion?appId=app2&standalone=1").unwrap();
        assert_eq!(
            next_custom.as_str(),
            "http://tauri.localhost/companion?appId=app2&standalone=1"
        );
    }

    #[test]
    fn dock_rect_diff_threshold_avoids_jitter_and_handles_dpi_physical_width() {
        assert_eq!(scaled_companion_width(96), 420);
        assert_eq!(scaled_companion_width(144), 630);
        assert_eq!(scaled_companion_width(192), 840);
        assert_eq!(scaled_companion_width(0), 420);

        let bounds = sample_bounds(100, 100, 900, 700, 144);
        let initial = compute_next_dock_placement(true, bounds, None).expect("initial placement");
        assert_eq!(initial.side, DockSide::Right);
        assert_eq!(initial.rect.width(), 630);

        // Sub-2px movement must be ignored to prevent jitter.
        let jitter = sample_bounds(101, 100, 901, 700, 144);
        assert_eq!(
            compute_next_dock_placement(true, jitter, Some(initial.rect)),
            None
        );

        // Movement >= 2px produces a fresh placement.
        let moved = sample_bounds(102, 100, 902, 700, 144);
        let next = compute_next_dock_placement(true, moved, Some(initial.rect))
            .expect("2px shift should update dock rect");
        assert_eq!(next.rect.left, initial.rect.left + 2);

        // When unpinned, free-drag position must never be overwritten.
        assert_eq!(compute_next_dock_placement(false, moved, None), None);
        assert_eq!(
            compute_next_dock_placement(false, moved, Some(initial.rect)),
            None
        );

        // Hidden or minimized targets produce no dock placement.
        let mut minimized = moved;
        minimized.minimized = true;
        assert_eq!(compute_next_dock_placement(true, minimized, None), None);

        let mut hidden = moved;
        hidden.visible = false;
        assert_eq!(compute_next_dock_placement(true, hidden, None), None);
    }

    #[test]
    fn begin_close_session_is_idempotent_and_tracks_in_flight_waiter() {
        let controller = Arc::new(CompanionWindowController::new());
        {
            let mut inner = controller.inner.lock().unwrap();
            inner.open = true;
            inner.app_id = Some("demo-app".into());
            inner.dock_side = Some(DockSide::Right);
        }

        let (app_id, generation, done_tx) = match controller.begin_close_session(None) {
            CloseAction::Close {
                app_id,
                generation,
                done_tx,
            } => (app_id, generation, done_tx),
            _ => panic!("expected first close to return CloseAction::Close"),
        };
        assert_eq!(app_id, "demo-app");
        assert!(!controller.state_snapshot().open);
        assert_eq!(controller.state_snapshot().app_id, None);
        assert_eq!(controller.state_snapshot().dock_side, None);

        // Second close (e.g. WindowEvent::Destroyed after close_companion_window) waits instead of double-closing.
        match controller.begin_close_session(None) {
            CloseAction::WaitInFlight(rx) => assert!(!*rx.borrow()),
            _ => panic!("expected second close to wait on in-flight close"),
        }

        controller.finish_close_session(generation, Some(done_tx));
        assert!(matches!(
            controller.begin_close_session(None),
            CloseAction::Nothing
        ));
    }
}
