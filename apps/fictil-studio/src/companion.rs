use crate::commands::{require_valid_app_id, rpc_call, rpc_call_no_spawn, StudioState};
use fictil_ipc::IpcError;
use fictil_window::{
    apply_tiled_target_rect, apply_window_backdrop, capture_window_placement,
    compute_auto_tile_pair, compute_companion_dock_rect, is_rect_within_tolerance,
    is_window_maximized, restore_window_placement_if_unmoved, BackdropKind, DockPlacement,
    DockSide, RectPx, SavedWindowPlacement, WindowBoundsSnapshot, WindowCornerStyle,
    AUTO_TILE_RESTORE_TOLERANCE_PX,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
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
const CLOSE_RPC_TIMEOUT: Duration = Duration::from_secs(310);
const REOPEN_WAIT_CLOSE_TIMEOUT: Duration = Duration::from_secs(15);
const CLEANUP_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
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
    pub auto_tiled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AutoTileSession {
    app_id: String,
    saved: SavedWindowPlacement,
    companion_width_px: i32,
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
        close_id: u64,
        done_tx: watch::Sender<bool>,
    },
    WaitInFlight(Vec<watch::Receiver<bool>>),
    Nothing,
}

enum DockSyncOutcome {
    Skipped,
    Synced,
    Detached,
    Disconnected,
}

struct InFlightClose {
    id: u64,
    rx: watch::Receiver<bool>,
}

struct InFlightOpen {
    id: u64,
    rx: watch::Receiver<bool>,
}

struct ExitClosePlan {
    active_close: Option<(String, u64, watch::Sender<bool>)>,
    waiters: Vec<watch::Receiver<bool>>,
    auto_tile_to_restore: Option<SavedWindowPlacement>,
}

struct CompanionInner {
    open: bool,
    app_id: Option<String>,
    pinned: bool,
    dock_side: Option<DockSide>,
    last_applied_rect: Option<RectPx>,
    auto_tile: Option<AutoTileSession>,
    hidden_with_target: bool,
    shutting_down: bool,
    inflight_closes: HashMap<String, InFlightClose>,
    next_close_id: u64,
    inflight_open: Option<InFlightOpen>,
    next_open_id: u64,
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
            auto_tile: None,
            hidden_with_target: false,
            shutting_down: false,
            inflight_closes: HashMap::new(),
            next_close_id: 0,
            inflight_open: None,
            next_open_id: 0,
            generation: 0,
        }
    }
}

struct InFlightCloseGuard {
    controller: Arc<CompanionWindowController>,
    app_id: String,
    close_id: u64,
    done_tx: Option<watch::Sender<bool>>,
}

impl Drop for InFlightCloseGuard {
    fn drop(&mut self) {
        self.controller
            .finish_inflight_close(&self.app_id, self.close_id, self.done_tx.take());
    }
}

struct InFlightOpenGuard {
    controller: Arc<CompanionWindowController>,
    open_id: u64,
    done_tx: Option<watch::Sender<bool>>,
}

impl Drop for InFlightOpenGuard {
    fn drop(&mut self) {
        self.controller
            .finish_inflight_open(self.open_id, self.done_tx.take());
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
            auto_tiled: inner.auto_tile.is_some(),
        }
    }

    pub fn shutdown_coordinator(&self) {
        self.mark_shutting_down();
    }

    fn mark_shutting_down(&self) {
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.shutting_down = true;
            self.shutdown.store(true, Ordering::SeqCst);
        }
        self.shutdown_notify.notify_waiters();
    }

    fn is_shutting_down(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    fn ensure_not_shutting_down(&self) -> Result<(), String> {
        if self.is_shutting_down() {
            return Err("Companion coordinator is shutting down".to_string());
        }
        Ok(())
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
                                                "fictil-studio warning: failed to auto-open Companion for '{}': {err}",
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
        self: &Arc<Self>,
        app_handle: &AppHandle,
        studio_state: &StudioState,
        raw_app_id: &str,
    ) -> Result<CompanionWindowState, String> {
        let app_id = require_valid_app_id(raw_app_id)?;
        let rel_url = build_companion_url(&app_id)?;
        self.ensure_not_shutting_down()?;

        let _guard = self.lifecycle_lock.lock().await;
        self.ensure_not_shutting_down()?;

        // Wait briefly for any stale in-flight close of this exact normalized app_id before
        // reopening so an older background close cannot tear down the newly reopened session,
        // without dropping the close task's InFlightCloseGuard if a long rebuild is still running.
        self.wait_for_inflight_close(&app_id, REOPEN_WAIT_CLOSE_TIMEOUT)
            .await?;
        self.ensure_not_shutting_down()?;

        let (previous_app_id, pinned, existing_tile_for_target) = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let same_app_tile = inner
                .auto_tile
                .as_ref()
                .filter(|tile| tile.app_id == app_id)
                .cloned();
            (inner.app_id.clone(), inner.pinned, same_app_tile)
        };

        let _open_guard = self.try_begin_inflight_open()?;

        // 1. Open/upgrade the backend session first so dev server is ready before UI mounts.
        rpc_call(
            studio_state,
            "open_companion_session",
            json!({ "app_id": app_id }),
        )
        .await?;

        // Abort immediately if Studio began exiting while open_companion_session was awaiting.
        // Close unconditionally even if previous_app_id matched, because close_on_exit may have
        // already cleared and closed the prior session before this RPC executed on fictild.
        if self.is_shutting_down() {
            best_effort_close_session(studio_state, &app_id, EXIT_CLOSE_TIMEOUT).await;
            return Err("Companion coordinator is shutting down".to_string());
        }

        // Before switching Companion to a different app, safely restore any previously auto-tiled
        // target window while the user's previous window is still intact.
        if previous_app_id.as_deref() != Some(app_id.as_str()) {
            let prev_saved = {
                let mut inner = self
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if inner
                    .auto_tile
                    .as_ref()
                    .is_some_and(|tile| tile.app_id != app_id)
                {
                    inner.auto_tile.take().map(|tile| tile.saved)
                } else {
                    None
                }
            };
            restore_saved_placement_best_effort(prev_saved).await;
        }

        // 2. Query live target bounds and apply temporary Auto-Tile Pair if enabled & space is tight.
        let auto_tile_enabled = studio_state.auto_tile_companion();
        let (placement, has_target_bounds, mut next_auto_tile, newly_tiled) = match rpc_call_no_spawn(
            studio_state,
            "get_app_window_bounds",
            json!({ "app_id": app_id }),
        )
        .await
        .ok()
        .and_then(|val| serde_json::from_value::<WindowBoundsSnapshot>(val).ok())
        .filter(|b| b.rect.is_valid() && b.work_area.is_valid())
        {
            Some(bounds) => {
                let desired_w = scaled_companion_width(bounds.dpi);
                let gap = scaled_companion_gap(bounds.dpi);
                if pinned
                    && auto_tile_enabled
                    && bounds.mode != fictil_window::WindowMode::Widget
                    && bounds.visible
                    && !bounds.minimized
                    && bounds.hwnd != 0
                {
                    if let Some(existing) = existing_tile_for_target
                        .filter(|tile| tile.saved.hwnd == bounds.hwnd)
                    {
                        let p = compute_companion_dock_rect(
                            bounds.rect,
                            bounds.work_area,
                            existing.companion_width_px,
                            gap,
                        );
                        (p, true, Some(existing), false)
                    } else {
                        let tiled = tokio::task::spawn_blocking(move || {
                            let is_max = is_window_maximized(bounds.hwnd);
                            let plan = compute_auto_tile_pair(
                                bounds.rect,
                                bounds.work_area,
                                is_max,
                                desired_w,
                                gap,
                                bounds.dpi,
                            )?;
                            let mut saved = capture_window_placement(bounds.hwnd)?;
                            let actual_target_rect = apply_tiled_target_rect(
                                saved.hwnd,
                                saved.pid,
                                plan.target_rect,
                            )?;
                            saved.tiled_target_rect = actual_target_rect;
                            Some((plan, saved))
                        })
                        .await
                        .ok()
                        .flatten();

                        if let Some((plan, saved)) = tiled {
                            let session = AutoTileSession {
                                app_id: app_id.clone(),
                                saved,
                                companion_width_px: plan.companion_rect.width(),
                            };
                            (
                                DockPlacement {
                                    rect: plan.companion_rect,
                                    side: DockSide::Right,
                                },
                                true,
                                Some(session),
                                true,
                            )
                        } else {
                            (
                                compute_companion_dock_rect(
                                    bounds.rect,
                                    bounds.work_area,
                                    desired_w,
                                    gap,
                                ),
                                true,
                                None,
                                false,
                            )
                        }
                    }
                } else {
                    (
                        compute_companion_dock_rect(
                            bounds.rect,
                            bounds.work_area,
                            desired_w,
                            gap,
                        ),
                        true,
                        existing_tile_for_target.filter(|tile| tile.saved.hwnd == bounds.hwnd),
                        false,
                    )
                }
            }
            None => (fallback_dock_placement(app_handle), false, None, false),
        };

        if self.is_shutting_down() {
            if newly_tiled {
                restore_saved_placement_best_effort(next_auto_tile.take().map(|t| t.saved)).await;
            }
            best_effort_close_session(studio_state, &app_id, EXIT_CLOSE_TIMEOUT).await;
            return Err("Companion coordinator is shutting down".to_string());
        }

        // 3. Reuse or build the borderless Companion webview window.
        let window_result: Result<WebviewWindow, String> = (|| {
            if let Some(existing) = app_handle.get_webview_window(COMPANION_WINDOW_LABEL) {
                if previous_app_id.as_deref() != Some(app_id.as_str()) {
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
                let _ = existing.unminimize();
                let _ = existing.show();
                let _ = existing.set_focus();
                Ok(existing)
            } else {
                let built = WebviewWindowBuilder::new(
                    app_handle,
                    COMPANION_WINDOW_LABEL,
                    WebviewUrl::App(PathBuf::from(&rel_url)),
                )
                .title("Fictil Companion")
                .decorations(false)
                .resizable(true)
                .skip_taskbar(true)
                .min_inner_size(MIN_COMPANION_LOGICAL_WIDTH, MIN_COMPANION_LOGICAL_HEIGHT)
                .visible(false)
                .focused(true)
                .build()
                .map_err(|e| format!("failed to create Companion window: {e}"))?;
                if let Ok(raw_hwnd) = built.hwnd() {
                    let _ = apply_window_backdrop(
                        raw_hwnd.0 as isize,
                        BackdropKind::Acrylic,
                        WindowCornerStyle::Round,
                        crate::pill::is_system_dark(),
                    );
                }
                apply_dock_rect_no_activate(&built, placement.rect, false);
                let _ = built.show();
                let _ = built.set_focus();
                Ok(built)
            }
        })();

        let window = match window_result {
            Ok(win) => win,
            Err(err) => {
                if newly_tiled {
                    restore_saved_placement_best_effort(next_auto_tile.take().map(|t| t.saved))
                        .await;
                }
                // Avoid leaving an orphaned backend session when window build/navigation fails.
                let shutting_down = self.is_shutting_down();
                let is_different_app = previous_app_id.as_deref() != Some(app_id.as_str());
                let no_window = app_handle
                    .get_webview_window(COMPANION_WINDOW_LABEL)
                    .is_none();
                if shutting_down || is_different_app || no_window {
                    if !is_different_app {
                        let mut inner = self
                            .inner
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if inner.app_id.as_deref() == Some(app_id.as_str()) {
                            inner.open = false;
                            inner.app_id = None;
                            inner.dock_side = None;
                            inner.last_applied_rect = None;
                            inner.auto_tile = None;
                            inner.hidden_with_target = false;
                            inner.generation = inner.generation.wrapping_add(1);
                        }
                    }
                    let timeout = if shutting_down {
                        EXIT_CLOSE_TIMEOUT
                    } else {
                        CLEANUP_CLOSE_TIMEOUT
                    };
                    best_effort_close_session(studio_state, &app_id, timeout).await;
                }
                return Err(err);
            }
        };

        // Atomically check `inner.shutting_down`, commit `inner.app_id`, and register any
        // app-switch background close under a single lock so neither close_on_exit nor a
        // subsequent open_for_app(old_app_id) can race across the commit boundary.
        let tile_rollback = if newly_tiled {
            next_auto_tile.as_ref().map(|t| t.saved.clone())
        } else {
            None
        };
        let old_close_to_spawn = match self.try_commit_opened_session(
            &app_id,
            previous_app_id,
            pinned,
            placement,
            has_target_bounds,
            next_auto_tile,
        ) {
            Ok(old_close) => old_close,
            Err(err) => {
                let _ = window.close();
                restore_saved_placement_best_effort(tile_rollback).await;
                best_effort_close_session(studio_state, &app_id, EXIT_CLOSE_TIMEOUT).await;
                return Err(err);
            }
        };

        // If switching directly between two apps, close the superseded session in the background
        // so the previous app is not left stranded in dev mode.
        if let Some((old_app_id, close_id, done_tx)) = old_close_to_spawn {
            let controller = Arc::clone(self);
            let pipe_name = studio_state.pipe_name.clone();
            let client_id = studio_state.client_id.clone();
            tauri::async_runtime::spawn(async move {
                let _close_guard = InFlightCloseGuard {
                    controller,
                    app_id: old_app_id.clone(),
                    close_id,
                    done_tx: Some(done_tx),
                };
                let temp_state = StudioState::new(pipe_name, client_id);
                best_effort_close_session(&temp_state, &old_app_id, CLOSE_RPC_TIMEOUT).await;
            });
        }

        Ok(self.state_snapshot())
    }

    pub async fn close_window(
        self: &Arc<Self>,
        app_handle: &AppHandle,
        studio_state: &StudioState,
    ) -> Result<Value, String> {
        let _guard = self.lifecycle_lock.lock().await;
        let (action, auto_tile_to_restore) = self.begin_close_session(None);

        // Close window regardless of whether a session was still tracked.
        if let Some(window) = app_handle.get_webview_window(COMPANION_WINDOW_LABEL) {
            let _ = window.close();
        }
        restore_saved_placement_best_effort(auto_tile_to_restore).await;

        match action {
            CloseAction::Close {
                app_id,
                close_id,
                done_tx,
            } => {
                let _close_guard = InFlightCloseGuard {
                    controller: Arc::clone(self),
                    app_id: app_id.clone(),
                    close_id,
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
            CloseAction::WaitInFlight(waiters) => {
                wait_for_all(waiters, CLOSE_RPC_TIMEOUT).await;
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
        let (action, auto_tile_to_restore) = self.begin_close_session(None);
        if let Some(saved) = auto_tile_to_restore {
            tauri::async_runtime::spawn(async move {
                restore_saved_placement_best_effort(Some(saved)).await;
            });
        }
        let CloseAction::Close {
            app_id,
            close_id,
            done_tx,
        } = action
        else {
            return;
        };

        let Some(studio_state) = app_handle.try_state::<StudioState>() else {
            self.finish_inflight_close(&app_id, close_id, Some(done_tx));
            return;
        };
        let pipe_name = studio_state.pipe_name.clone();
        let client_id = studio_state.client_id.clone();
        let controller = Arc::clone(self);

        tauri::async_runtime::spawn(async move {
            let _close_guard = InFlightCloseGuard {
                controller,
                app_id: app_id.clone(),
                close_id,
                done_tx: Some(done_tx),
            };
            let temp_state = StudioState::new(pipe_name, client_id);
            best_effort_close_session(&temp_state, &app_id, CLOSE_RPC_TIMEOUT).await;
        });
    }

    pub async fn close_on_exit(self: &Arc<Self>, studio_state: &StudioState) {
        let plan = self.begin_exit_close();
        let deadline = tokio::time::Instant::now() + EXIT_CLOSE_TIMEOUT;

        if let Some(saved) = plan.auto_tile_to_restore {
            let _ = tokio::time::timeout_at(
                deadline,
                restore_saved_placement_best_effort(Some(saved)),
            )
            .await;
        }

        let active_fut = async {
            if let Some((app_id, close_id, done_tx)) = plan.active_close {
                let _close_guard = InFlightCloseGuard {
                    controller: Arc::clone(self),
                    app_id: app_id.clone(),
                    close_id,
                    done_tx: Some(done_tx),
                };
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if !remaining.is_zero() {
                    best_effort_close_session(studio_state, &app_id, remaining).await;
                }
            }
        };

        let waiters_fut = async {
            let mut waiters = plan.waiters;
            for rx in &mut waiters {
                let _ = tokio::time::timeout_at(deadline, rx.wait_for(|&done| done)).await;
            }
        };

        let _ = tokio::time::timeout_at(deadline, async {
            tokio::join!(active_fut, waiters_fut);
        })
        .await;
    }

    async fn sync_dock_once(
        &self,
        app_handle: &AppHandle,
        studio_state: &StudioState,
    ) -> DockSyncOutcome {
        let (generation, app_id, hidden_with_target, last_applied_rect, active_tile) = {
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
                inner.auto_tile.clone(),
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

                let mut width_override = None;
                let mut clear_auto_tile = false;
                if let Some(tile) = active_tile.as_ref() {
                    if tile.saved.hwnd == bounds.hwnd
                        && is_rect_within_tolerance(
                            bounds.rect,
                            tile.saved.tiled_target_rect,
                            AUTO_TILE_RESTORE_TOLERANCE_PX,
                        )
                    {
                        width_override = Some(tile.companion_width_px);
                    } else {
                        // Target window was manually moved/resized or replaced; respect user layout.
                        clear_auto_tile = true;
                    }
                }

                let compare_rect = if hidden_with_target {
                    None
                } else {
                    last_applied_rect
                };
                let placement_opt = compute_next_dock_placement_with_width(
                    true,
                    bounds,
                    compare_rect,
                    width_override,
                );
                let mut rect_to_apply = None;
                let mut should_show = false;

                {
                    let mut inner = self
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if inner.generation == generation && inner.pinned {
                        if clear_auto_tile {
                            inner.auto_tile = None;
                        }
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
                // Target app closed or has no active window; detach cleanly, drop auto-tile
                // snapshot with no side effects, and ensure Companion is never left stuck hidden.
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
                        inner.auto_tile = None;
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

    fn register_inflight_close_locked(
        inner: &mut CompanionInner,
        app_id: &str,
    ) -> (u64, watch::Sender<bool>) {
        let key = app_id.to_ascii_lowercase();
        let (done_tx, done_rx) = watch::channel(false);
        inner.next_close_id = inner.next_close_id.wrapping_add(1);
        let close_id = inner.next_close_id;
        inner
            .inflight_closes
            .insert(key, InFlightClose { id: close_id, rx: done_rx });
        (close_id, done_tx)
    }

    #[cfg(test)]
    fn register_inflight_close(&self, app_id: &str) -> (String, u64, watch::Sender<bool>) {
        let normalized = app_id.trim().to_ascii_lowercase();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (close_id, done_tx) = Self::register_inflight_close_locked(&mut inner, &normalized);
        (normalized, close_id, done_tx)
    }

    fn get_inflight_close_waiter(&self, app_id: &str) -> Option<watch::Receiver<bool>> {
        let key = app_id.trim().to_ascii_lowercase();
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .inflight_closes
            .get(&key)
            .map(|entry| entry.rx.clone())
    }

    async fn wait_for_inflight_close(&self, app_id: &str, timeout: Duration) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + timeout;
        while let Some(mut rx) = self.get_inflight_close_waiter(app_id) {
            self.ensure_not_shutting_down()?;
            tokio::select! {
                biased;
                _ = self.shutdown_notify.notified() => {
                    return Err("Companion coordinator is shutting down".to_string());
                }
                res = tokio::time::timeout_at(deadline, rx.wait_for(|&done| done)) => {
                    if res.is_err() {
                        return Err(format!(
                            "previous Companion close/rebuild for '{app_id}' is still finishing; retry shortly"
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn try_begin_inflight_open(self: &Arc<Self>) -> Result<InFlightOpenGuard, String> {
        let (done_tx, done_rx) = watch::channel(false);
        let open_id = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inner.shutting_down {
                return Err("Companion coordinator is shutting down".to_string());
            }
            inner.next_open_id = inner.next_open_id.wrapping_add(1);
            let id = inner.next_open_id;
            inner.inflight_open = Some(InFlightOpen { id, rx: done_rx });
            id
        };
        Ok(InFlightOpenGuard {
            controller: Arc::clone(self),
            open_id,
            done_tx: Some(done_tx),
        })
    }

    fn try_commit_opened_session(
        &self,
        app_id: &str,
        previous_app_id: Option<String>,
        pinned: bool,
        placement: DockPlacement,
        has_target_bounds: bool,
        auto_tile: Option<AutoTileSession>,
    ) -> Result<Option<(String, u64, watch::Sender<bool>)>, String> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.shutting_down {
            return Err("Companion coordinator is shutting down".to_string());
        }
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
        inner.auto_tile = auto_tile;
        inner.hidden_with_target = false;
        inner.generation = inner.generation.wrapping_add(1);
        match previous_app_id {
            Some(old_app_id) if old_app_id != app_id => {
                let (close_id, done_tx) =
                    Self::register_inflight_close_locked(&mut inner, &old_app_id);
                Ok(Some((old_app_id, close_id, done_tx)))
            }
            _ => Ok(None),
        }
    }

    fn begin_exit_close(&self) -> ExitClosePlan {
        let plan = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.shutting_down = true;
            self.shutdown.store(true, Ordering::SeqCst);

            let mut waiters: Vec<watch::Receiver<bool>> = inner
                .inflight_closes
                .values()
                .map(|entry| entry.rx.clone())
                .collect();
            if let Some(open) = inner.inflight_open.as_ref() {
                waiters.push(open.rx.clone());
            }

            let auto_tile_to_restore = inner.auto_tile.take().map(|tile| tile.saved);

            let active_close = inner.app_id.take().map(|app_id| {
                inner.open = false;
                inner.dock_side = None;
                inner.last_applied_rect = None;
                inner.hidden_with_target = false;
                inner.generation = inner.generation.wrapping_add(1);
                let (close_id, done_tx) = Self::register_inflight_close_locked(&mut inner, &app_id);
                (app_id, close_id, done_tx)
            });

            ExitClosePlan {
                active_close,
                waiters,
                auto_tile_to_restore,
            }
        };
        self.shutdown_notify.notify_waiters();
        plan
    }

    fn finish_inflight_open(&self, open_id: u64, done_tx: Option<watch::Sender<bool>>) {
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if matches!(inner.inflight_open.as_ref(), Some(o) if o.id == open_id) {
                inner.inflight_open = None;
            }
        }
        if let Some(tx) = done_tx {
            let _ = tx.send(true);
        }
    }

    fn begin_close_session(
        &self,
        expected_app_id: Option<&str>,
    ) -> (CloseAction, Option<SavedWindowPlacement>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(app_id) = inner.app_id.clone() {
            if let Some(expected) = expected_app_id {
                if app_id != expected.trim().to_ascii_lowercase() {
                    return (CloseAction::Nothing, None);
                }
            }
            inner.open = false;
            inner.app_id = None;
            inner.dock_side = None;
            inner.last_applied_rect = None;
            let restore = inner.auto_tile.take().map(|tile| tile.saved);
            inner.hidden_with_target = false;
            inner.generation = inner.generation.wrapping_add(1);
            let (close_id, done_tx) = Self::register_inflight_close_locked(&mut inner, &app_id);
            return (
                CloseAction::Close {
                    app_id,
                    close_id,
                    done_tx,
                },
                restore,
            );
        }
        let restore = inner.auto_tile.take().map(|tile| tile.saved);
        if !inner.inflight_closes.is_empty() {
            let waiters = inner
                .inflight_closes
                .values()
                .map(|entry| entry.rx.clone())
                .collect();
            return (CloseAction::WaitInFlight(waiters), restore);
        }
        (CloseAction::Nothing, restore)
    }

    fn finish_inflight_close(
        &self,
        app_id: &str,
        close_id: u64,
        done_tx: Option<watch::Sender<bool>>,
    ) {
        let key = app_id.trim().to_ascii_lowercase();
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if matches!(inner.inflight_closes.get(&key), Some(entry) if entry.id == close_id) {
                inner.inflight_closes.remove(&key);
            }
        }
        if let Some(tx) = done_tx {
            let _ = tx.send(true);
        }
    }
}

async fn restore_saved_placement_best_effort(saved: Option<SavedWindowPlacement>) {
    let Some(saved) = saved else {
        return;
    };
    let _ = tokio::task::spawn_blocking(move || {
        let _ = restore_window_placement_if_unmoved(&saved, AUTO_TILE_RESTORE_TOLERANCE_PX);
    })
    .await;
}

async fn best_effort_close_session(
    studio_state: &StudioState,
    app_id: &str,
    timeout: Duration,
) {
    let _ = tokio::time::timeout(
        timeout,
        rpc_call_no_spawn(
            studio_state,
            "close_companion_session",
            json!({ "app_id": app_id }),
        ),
    )
    .await;
}

async fn wait_for_all(waiters: Vec<watch::Receiver<bool>>, timeout: Duration) {
    let _ = tokio::time::timeout(timeout, async {
        for mut rx in waiters {
            let _ = rx.wait_for(|&done| done).await;
        }
    })
    .await;
}

pub fn build_companion_url(app_id: &str) -> Result<String, String> {
    let normalized = require_valid_app_id(app_id)?;
    Ok(format!(
        "companion?appId={}&standalone=1",
        encode_query_component(&normalized)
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

#[cfg(test)]
pub fn compute_next_dock_placement(
    pinned: bool,
    bounds: WindowBoundsSnapshot,
    last_rect: Option<RectPx>,
) -> Option<DockPlacement> {
    compute_next_dock_placement_with_width(pinned, bounds, last_rect, None)
}

pub fn compute_next_dock_placement_with_width(
    pinned: bool,
    bounds: WindowBoundsSnapshot,
    last_rect: Option<RectPx>,
    width_override: Option<i32>,
) -> Option<DockPlacement> {
    if !pinned || !bounds.visible || bounds.minimized {
        return None;
    }
    if !bounds.rect.is_valid() || !bounds.work_area.is_valid() {
        return None;
    }
    let width = width_override.unwrap_or_else(|| scaled_companion_width(bounds.dpi));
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
    use fictil_window::{DockSide, RectPx, WindowBoundsSnapshot, WindowMode};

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

        let (app_id, close_id, done_tx) = match controller.begin_close_session(None).0 {
            CloseAction::Close {
                app_id,
                close_id,
                done_tx,
            } => (app_id, close_id, done_tx),
            _ => panic!("expected first close to return CloseAction::Close"),
        };
        assert_eq!(app_id, "demo-app");
        assert!(!controller.state_snapshot().open);
        assert_eq!(controller.state_snapshot().app_id, None);
        assert_eq!(controller.state_snapshot().dock_side, None);

        // Second close (e.g. WindowEvent::Destroyed after close_companion_window) waits instead of double-closing.
        match controller.begin_close_session(None).0 {
            CloseAction::WaitInFlight(waiters) => {
                assert_eq!(waiters.len(), 1);
                assert!(!*waiters[0].borrow());
            }
            _ => panic!("expected second close to wait on in-flight close"),
        }

        controller.finish_inflight_close(&app_id, close_id, Some(done_tx));
        assert!(matches!(
            controller.begin_close_session(None).0,
            CloseAction::Nothing
        ));
    }

    #[test]
    fn app_id_normalizes_to_lowercase_in_companion_url() {
        assert_eq!(
            build_companion_url("DemoApp").unwrap(),
            "companion?appId=demoapp&standalone=1"
        );
        assert_eq!(
            build_companion_url("  My-App_01  ").unwrap(),
            "companion?appId=my-app_01&standalone=1"
        );
    }

    #[test]
    fn per_app_inflight_close_tracks_waiter_and_cleans_up_on_drop() {
        let controller = Arc::new(CompanionWindowController::new());
        let (first_app, first_id, first_tx) = controller.register_inflight_close("DemoApp");
        assert_eq!(first_app, "demoapp");

        let rx = controller
            .get_inflight_close_waiter("DEMOAPP")
            .expect("waiter should match normalized lowercase app_id");
        assert!(!*rx.borrow());

        // A newer close registration for the same app must not be cleared by an older guard dropping.
        let (_second_app, second_id, second_tx) = controller.register_inflight_close("demoapp");
        let rx2 = controller
            .get_inflight_close_waiter("demoapp")
            .expect("newer waiter should remain registered");
        assert!(!*rx2.borrow());

        {
            let _stale_guard = InFlightCloseGuard {
                controller: Arc::clone(&controller),
                app_id: first_app.clone(),
                close_id: first_id,
                done_tx: Some(first_tx),
            };
        }
        assert!(*rx.borrow());
        assert!(controller.get_inflight_close_waiter("demoapp").is_some());
        assert!(!*rx2.borrow());

        {
            let _current_guard = InFlightCloseGuard {
                controller: Arc::clone(&controller),
                app_id: "demoapp".into(),
                close_id: second_id,
                done_tx: Some(second_tx),
            };
        }
        assert!(*rx2.borrow());
        assert!(controller.get_inflight_close_waiter("demoapp").is_none());
    }

    #[test]
    fn shutdown_flag_aborts_open_guard() {
        let controller = CompanionWindowController::new();
        assert!(controller.ensure_not_shutting_down().is_ok());
        controller.shutdown_coordinator();
        assert!(controller.ensure_not_shutting_down().is_err());
    }

    #[test]
    fn try_begin_inflight_open_rejects_atomically_when_shutting_down() {
        let controller = Arc::new(CompanionWindowController::new());
        {
            let guard = controller
                .try_begin_inflight_open()
                .expect("open before shutdown should succeed");
            assert!(controller.inner.lock().unwrap().inflight_open.is_some());
            drop(guard);
        }
        assert!(controller.inner.lock().unwrap().inflight_open.is_none());

        controller.mark_shutting_down();
        assert!(controller.inner.lock().unwrap().shutting_down);
        assert!(controller.try_begin_inflight_open().is_err());
        assert!(controller.inner.lock().unwrap().inflight_open.is_none());
    }

    #[test]
    fn try_commit_opened_session_rejects_when_shutting_down_flips_mid_open() {
        let controller = Arc::new(CompanionWindowController::new());
        let _open_guard = controller
            .try_begin_inflight_open()
            .expect("open should start before shutdown");

        controller.mark_shutting_down();

        let placement = DockPlacement {
            rect: RectPx {
                left: 908,
                top: 100,
                right: 1328,
                bottom: 700,
            },
            side: DockSide::Right,
        };
        let err = controller.try_commit_opened_session(
            "demoapp",
            Some("prevapp".into()),
            true,
            placement,
            true,
            None,
        );
        assert!(err.is_err());
        assert_eq!(controller.state_snapshot().app_id, None);
        assert!(!controller.state_snapshot().open);
        assert!(controller.get_inflight_close_waiter("prevapp").is_none());
    }

    #[test]
    fn auto_tile_session_tracks_snapshot_and_yields_saved_placement_on_close_and_exit() {
        let controller = Arc::new(CompanionWindowController::new());
        let saved = SavedWindowPlacement {
            hwnd: 0x4567,
            pid: 9999,
            flags: 0,
            show_cmd: 3,
            min_position: (-1, -1),
            max_position: (-1, -1),
            normal_rect: RectPx {
                left: 100,
                top: 100,
                right: 1100,
                bottom: 800,
            },
            tiled_target_rect: RectPx {
                left: 8,
                top: 8,
                right: 1444,
                bottom: 1032,
            },
        };
        let tile = AutoTileSession {
            app_id: "demoapp".into(),
            saved: saved.clone(),
            companion_width_px: 460,
        };
        let placement = DockPlacement {
            rect: RectPx {
                left: 1452,
                top: 8,
                right: 1912,
                bottom: 1032,
            },
            side: DockSide::Right,
        };

        controller
            .try_commit_opened_session("demoapp", None, true, placement, true, Some(tile.clone()))
            .expect("commit should succeed");
        let snap = controller.state_snapshot();
        assert!(snap.open);
        assert!(snap.auto_tiled);
        assert_eq!(snap.dock_side, Some(DockSide::Right));

        // Width override preserves exact tiled width during dock sync without drifting back to 420px.
        let tiled_bounds = sample_bounds(8, 8, 1444, 1032, 96);
        assert_eq!(
            compute_next_dock_placement_with_width(
                true,
                tiled_bounds,
                Some(placement.rect),
                Some(460),
            ),
            None
        );

        let (close_action, restored) = controller.begin_close_session(None);
        assert!(matches!(close_action, CloseAction::Close { .. }));
        assert_eq!(restored, Some(saved.clone()));
        assert!(!controller.state_snapshot().auto_tiled);

        // Exit close also returns any active auto-tile placement for restoration.
        {
            let mut inner = controller.inner.lock().unwrap();
            inner.open = true;
            inner.app_id = Some("demoapp".into());
            inner.auto_tile = Some(tile);
        }
        let exit_plan = controller.begin_exit_close();
        assert_eq!(exit_plan.auto_tile_to_restore, Some(saved));
        assert!(!controller.state_snapshot().auto_tiled);
    }

    #[test]
    fn begin_exit_close_collects_active_session_switch_close_and_inflight_open() {
        let controller = Arc::new(CompanionWindowController::new());
        let (_old_app, old_close_id, old_close_tx) = controller.register_inflight_close("app-a");
        let _open_guard = controller
            .try_begin_inflight_open()
            .expect("open should register before exit");
        {
            let mut inner = controller.inner.lock().unwrap();
            inner.open = true;
            inner.app_id = Some("app-b".into());
            inner.dock_side = Some(DockSide::Right);
        }

        let plan = controller.begin_exit_close();
        assert!(controller.inner.lock().unwrap().shutting_down);
        assert!(controller.is_shutting_down());

        // Active session close for app-b must be returned.
        let (active_app, active_close_id, active_done_tx) =
            plan.active_close.expect("active session close expected");
        assert_eq!(active_app, "app-b");
        assert_eq!(controller.state_snapshot().app_id, None);
        assert!(!controller.state_snapshot().open);

        // Both pre-existing app-switch close (app-a) and inflight_open waiters must be collected.
        assert_eq!(plan.waiters.len(), 2);
        assert!(plan.waiters.iter().all(|rx| !*rx.borrow()));

        controller.finish_inflight_close("app-a", old_close_id, Some(old_close_tx));
        controller.finish_inflight_close("app-b", active_close_id, Some(active_done_tx));
        drop(_open_guard);
        assert!(plan.waiters.iter().all(|rx| *rx.borrow()));
    }

    #[tokio::test]
    async fn wait_for_inflight_close_timeout_preserves_guard_and_matches_build_timeout_budget() {
        assert!(CLOSE_RPC_TIMEOUT >= Duration::from_secs(310));
        assert!(REOPEN_WAIT_CLOSE_TIMEOUT < CLOSE_RPC_TIMEOUT);
        assert!(EXIT_CLOSE_TIMEOUT <= Duration::from_secs(2));

        let controller = Arc::new(CompanionWindowController::new());
        let (app_id, close_id, done_tx) = controller.register_inflight_close("slow-rebuild");
        let _guard = InFlightCloseGuard {
            controller: Arc::clone(&controller),
            app_id: app_id.clone(),
            close_id,
            done_tx: Some(done_tx),
        };

        let err = controller
            .wait_for_inflight_close(&app_id, Duration::from_millis(20))
            .await
            .expect_err("timeout should return a retryable error");
        assert!(err.contains("retry"), "unexpected error: {err}");
        assert!(
            controller.get_inflight_close_waiter(&app_id).is_some(),
            "waiting timeout must not drop the close task's InFlightCloseGuard"
        );
    }
}
