use crate::companion::StartCompanionTurnParams;
use crate::daemon::DaemonHandler;
use crate::rpc::{
    build_optional_provider, optional_bool, optional_trimmed_str, optional_usize,
    read_manifest_if_present, required_non_empty_str, required_pid, validate_and_normalize_app_id,
};
use crate::supervisor::{
    load_and_normalize_manifest, redact_byok_token_patterns, RebuildOutcome, ServeMode,
};
use crate::window_hub::validate_local_pipe_name;
use fictil_agent::ApprovalDecision;
use fictil_core::{AppKind, UiLanguage, WidgetLayer, WidgetRecord};
use fictil_ipc::RpcError;
use fictil_sandbox::RuntimeKind;
use fictil_window::{BrowserErrorEntry, PickedElementInfo, RunnerEventPayload, WindowMode};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const CLOSE_COMPANION_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

impl DaemonHandler {
    pub(super) async fn handle_register_runner_control(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let pid = required_pid(&params, "pid")?;
        let hwnd = optional_usize(&params, "hwnd")?.unwrap_or(0);
        let control_pipe =
            validate_local_pipe_name(required_non_empty_str(&params, "control_pipe")?)
                .map_err(RpcError::invalid_params)?;
        let mode = parse_window_mode(required_non_empty_str(&params, "mode")?)?;
        self.window_hub
            .register_control(&app_id, pid, hwnd, control_pipe, mode);
        self.touch_activity().await;
        Ok(json!({ "ok": true }))
    }

    pub(super) async fn handle_unregister_runner_control(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let pid = required_pid(&params, "pid")?;
        self.window_hub.unregister_control(&app_id, pid);
        self.touch_activity().await;
        Ok(json!({ "ok": true }))
    }

    pub(super) async fn handle_report_runner_event(
        self: &Arc<Self>,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let pid = required_pid(&params, "pid")?;
        let event_val = params
            .get("event")
            .cloned()
            .ok_or_else(|| RpcError::invalid_params("missing required field 'event'"))?;
        let event: RunnerEventPayload = serde_json::from_value(event_val)
            .map_err(|e| RpcError::invalid_params(format!("invalid runner event payload: {e}")))?;

        let ctx_opt = {
            let mut state = self.state.lock().await;
            state.touch_activity();
            state
                .context
                .as_ref()
                .map(|c| (c.root.clone(), Arc::clone(&c.registry)))
        };
        let root_opt = ctx_opt.as_ref().map(|(r, _)| r);
        let redact = |text: &str| match root_opt {
            Some(root) => self.supervisor.redact_text(root, &app_id, text),
            None => redact_byok_token_patterns(text),
        };

        match event {
            RunnerEventPayload::EarTabClicked => {
                self.window_hub.queue_companion_request(&app_id);
            }
            RunnerEventPayload::BrowserError { mut entry } => {
                entry.message = redact(&entry.message);
                entry.source = entry.source.as_deref().map(redact);
                self.window_hub.record_browser_error(&app_id, entry);
            }
            RunnerEventPayload::ElementPicked { mut element } => {
                redact_picked_element(&mut element, &redact);
                self.window_hub.set_picked_element(&app_id, element.clone());
                self.companion.set_picked_element(&app_id, element);
            }
            RunnerEventPayload::BoundsChanged { bounds } => {
                self.window_hub.update_bounds(&app_id, pid, bounds);
            }
            RunnerEventPayload::WindowClosed => {
                self.window_hub.unregister_control(&app_id, pid);
                self.widget_host.mark_widget_closed(&app_id, pid).await;
            }
            RunnerEventPayload::WidgetLayoutChanged {
                x,
                y,
                width,
                height,
                monitor_id,
            } => {
                if let Some((root, registry)) = ctx_opt.as_ref() {
                    let sandbox_dir = root.try_sandbox_dir(&app_id).ok();
                    let spec = sandbox_dir
                        .as_deref()
                        .and_then(read_manifest_if_present)
                        .map(|m| m.effective_widget_spec())
                        .unwrap_or_default();
                    let guard = registry
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if guard.get_app(&app_id).ok().flatten().is_some() {
                        let mut rec = guard
                            .get_widget(&app_id)
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| WidgetRecord::from_spec(&app_id, &spec));
                        rec.x = Some(x);
                        rec.y = Some(y);
                        rec.width = width.max(spec.min_width);
                        rec.height = height.max(spec.min_height);
                        if monitor_id.is_some() {
                            rec.monitor_id = monitor_id;
                        }
                        let _ = guard.upsert_widget(&rec);
                    }
                }
            }
            RunnerEventPayload::WidgetLayerToggled => {
                if let Some((root, registry)) = ctx_opt.as_ref() {
                    let sandbox_dir = root.try_sandbox_dir(&app_id).ok();
                    let spec = sandbox_dir
                        .as_deref()
                        .and_then(read_manifest_if_present)
                        .map(|m| m.effective_widget_spec())
                        .unwrap_or_default();
                    let guard = registry
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if guard.get_app(&app_id).ok().flatten().is_some() {
                        let mut rec = guard
                            .get_widget(&app_id)
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| WidgetRecord::from_spec(&app_id, &spec));
                        rec.layer = match rec.layer {
                            WidgetLayer::Desktop => WidgetLayer::Top,
                            WidgetLayer::Top => WidgetLayer::Desktop,
                        };
                        let _ = guard.upsert_widget(&rec);
                    }
                }
            }
            RunnerEventPayload::WidgetLockToggled => {
                if let Some((root, registry)) = ctx_opt.as_ref() {
                    let sandbox_dir = root.try_sandbox_dir(&app_id).ok();
                    let spec = sandbox_dir
                        .as_deref()
                        .and_then(read_manifest_if_present)
                        .map(|m| m.effective_widget_spec())
                        .unwrap_or_default();
                    let guard = registry
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if guard.get_app(&app_id).ok().flatten().is_some() {
                        let mut rec = guard
                            .get_widget(&app_id)
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| WidgetRecord::from_spec(&app_id, &spec));
                        rec.locked = !rec.locked;
                        let _ = guard.upsert_widget(&rec);
                    }
                }
            }
            RunnerEventPayload::WidgetHideRequested => {
                if let Some((root, registry)) = ctx_opt {
                    let handler = Arc::clone(self);
                    let target_id = app_id.clone();
                    tokio::spawn(async move {
                        let _ = handler
                            .disable_widget_internal(&root, &registry, &target_id)
                            .await;
                    });
                }
            }
            RunnerEventPayload::NetworkBlocked { host, port, reason } => {
                if let Some((_, registry)) = ctx_opt {
                    let event = fictil_core::NetworkAuditEvent {
                        id: 0,
                        app_id: app_id.clone(),
                        timestamp: current_utc_rfc3339(),
                        host,
                        port,
                        decision: fictil_core::NetworkAuditDecision::Blocked,
                        reason: Some(reason),
                    };
                    let guard = registry
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let _ = guard.record_network_audit_event(&event);
                }
            }
        }
        Ok(json!({ "ok": true }))
    }

    pub(super) async fn handle_poll_companion_requests(&self) -> Result<Value, RpcError> {
        self.touch_activity().await;
        let requests = self.window_hub.poll_companion_requests();
        Ok(json!({ "requests": requests }))
    }

    pub(super) async fn handle_get_app_window_bounds(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        self.touch_activity().await;
        let fallback_pids = self.supervisor.running_app_pids(&app_id).await;
        let bounds = self
            .window_hub
            .get_window_bounds(&app_id, fallback_pids)
            .await
            .map_err(RpcError::invalid_request)?;
        serde_json::to_value(bounds)
            .map_err(|e| RpcError::internal(format!("failed to serialize window bounds: {e}")))
    }

    pub(super) async fn handle_capture_app_screenshot(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        self.touch_activity().await;
        let fallback_pids = self.supervisor.running_app_pids(&app_id).await;
        let capture = self
            .window_hub
            .capture_screenshot(&app_id, fallback_pids)
            .await
            .map_err(RpcError::internal)?;
        serde_json::to_value(capture)
            .map_err(|e| RpcError::internal(format!("failed to serialize screenshot: {e}")))
    }

    pub(super) async fn handle_set_element_pick_mode(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let enabled = optional_bool(&params, "enabled")?
            .ok_or_else(|| RpcError::invalid_params("missing boolean field 'enabled'"))?;
        self.touch_activity().await;
        let supported = self
            .window_hub
            .set_element_pick_mode(&app_id, enabled)
            .await
            .map_err(RpcError::internal)?;
        Ok(json!({
            "ok": true,
            "supported": supported,
        }))
    }

    pub(super) async fn handle_get_app_browser_errors(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let clear = optional_bool(&params, "clear")?.unwrap_or(false);
        self.touch_activity().await;
        let errors = self.window_hub.get_browser_errors(&app_id, clear);
        Ok(json!({ "errors": errors }))
    }

    pub(super) async fn handle_open_companion_session(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let (root, settings, _, registry, _host_guard) = self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let maint_guard = self
            .companion
            .begin_maintenance(&app_id)
            .map_err(RpcError::invalid_request)?;
        if self.supervisor.is_deleting(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being deleted"
            )));
        }
        if self.companion.is_rebuilding(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is currently closing or rebuilding"
            )));
        }
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let manifest =
            load_and_normalize_manifest(&sandbox_dir, &app_id).map_err(RpcError::invalid_request)?;
        let app_name = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .ok()
                .flatten()
                .map(|r| r.name)
                .unwrap_or_else(|| manifest.name.clone())
        };

        let (serve_mode, upgraded) = self
            .supervisor
            .ensure_dev_mode(&root, &settings, &app_id)
            .await
            .map_err(|err| {
                if err == "manifest start command requires re-approval" {
                    RpcError::invalid_request(err)
                } else {
                    RpcError::internal(self.supervisor.redact_text(&root, &app_id, &err))
                }
            })?;
        if upgraded {
            self.window_hub.reload_page(&app_id).await;
        }
        let browser_errors = self.window_hub.get_browser_errors(&app_id, false);
        let latest_picked = self.window_hub.get_picked_element(&app_id);
        let snapshot = self
            .companion
            .open_session_under_guard(
                &maint_guard,
                &self.supervisor,
                &app_id,
                &app_name,
                manifest.kind,
                serve_mode,
                upgraded,
                browser_errors,
                latest_picked,
            )
            .map_err(RpcError::invalid_request)?;
        self.touch_activity().await;
        serde_json::to_value(snapshot)
            .map_err(|e| RpcError::internal(format!("failed to serialize session: {e}")))
    }

    pub(super) async fn handle_close_companion_session(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let (root, settings, _, _, _host_guard) = self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let Some((plan, _maint_guard)) = self
            .companion
            .begin_close(&app_id)
            .map_err(RpcError::invalid_request)?
        else {
            return Ok(json!({
                "ok": true,
                "rebuild": RebuildOutcome::NotApplicable,
            }));
        };

        if let Some(mut rx) = plan.active_done_rx {
            if tokio::time::timeout(CLOSE_COMPANION_WAIT_TIMEOUT, rx.wait_for(|&d| d))
                .await
                .is_err()
            {
                self.companion.abort_close_rebuilding(&app_id);
                return Err(RpcError::internal(
                    "Companion turn is still cancelling; retry close_companion_session shortly",
                ));
            }
        }

        let rebuild = if plan.should_rebuild {
            match self
                .supervisor
                .rebuild_and_switch_to_static(&root, &settings, &app_id)
                .await
            {
                Ok(outcome) => {
                    if matches!(outcome, RebuildOutcome::SwitchedToStatic { .. }) {
                        self.window_hub.reload_page(&app_id).await;
                    }
                    outcome
                }
                Err(err) => {
                    let scrubbed = self.supervisor.redact_text(&root, &app_id, &err);
                    self.companion.finish_close(&app_id);
                    return Err(RpcError::internal(scrubbed));
                }
            }
        } else {
            RebuildOutcome::NotApplicable
        };

        self.companion.finish_close(&app_id);
        self.touch_activity().await;
        Ok(json!({
            "ok": true,
            "rebuild": rebuild,
        }))
    }

    pub(super) async fn handle_get_companion_session(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let (root, _, _, registry) = self.snapshot_context().await?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let manifest =
            load_and_normalize_manifest(&sandbox_dir, &app_id).map_err(RpcError::invalid_request)?;
        let app_name = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .ok()
                .flatten()
                .map(|r| r.name)
                .unwrap_or_else(|| manifest.name.clone())
        };
        let serve_mode = self
            .supervisor
            .current_serve_mode(&app_id)
            .unwrap_or(match manifest.kind {
                AppKind::NativeGui | AppKind::Cli => ServeMode::NativeGui,
                AppKind::Web | AppKind::Service => ServeMode::DevServer,
            });
        let browser_errors = self.window_hub.get_browser_errors(&app_id, false);
        let latest_picked = self.window_hub.get_picked_element(&app_id);
        let snapshot = self.companion.get_session(
            &app_id,
            &app_name,
            manifest.kind,
            serve_mode,
            browser_errors,
            latest_picked,
        );
        serde_json::to_value(snapshot)
            .map_err(|e| RpcError::internal(format!("failed to serialize session: {e}")))
    }

    pub(super) async fn handle_send_companion_message(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let (root, settings, runtime_manager, registry, _host_guard) =
            self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        if self.supervisor.is_deleting(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is being deleted"
            )));
        }
        if self.companion.is_in_maintenance(&app_id) || self.companion.is_rebuilding(&app_id) {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is currently rebuilding or rolling back"
            )));
        }
        let prompt = required_non_empty_str(&params, "prompt")?.to_string();
        let screenshot_png_base64 = optional_trimmed_str(&params, "screenshot_png_base64")?;
        let include_logs = optional_bool(&params, "include_logs")?.unwrap_or(true);
        let mut picked_element: Option<PickedElementInfo> = match params.get("picked_element") {
            None | Some(Value::Null) => None,
            Some(val) => Some(serde_json::from_value(val.clone()).map_err(|e| {
                RpcError::invalid_params(format!("invalid picked_element: {e}"))
            })?),
        };

        if screenshot_png_base64
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && !settings.ai.resolve_active().inputs.image
        {
            return Err(RpcError::invalid_request(
                "Active AI model does not accept image inputs; remove the screenshot or enable image input for this model in Settings.",
            ));
        }
        let driver = self
            .supervisor
            .driver()
            .ok_or_else(|| RpcError::invalid_request("fictil_root is not configured"))?;
        let provider = build_optional_provider(&root, &settings).ok_or_else(|| {
            RpcError::invalid_request(
                "AI provider is not configured; set an AI provider and API key in Settings first",
            )
        })?;
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        let manifest =
            load_and_normalize_manifest(&sandbox_dir, &app_id).map_err(RpcError::invalid_request)?;
        let app_name = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .ok()
                .flatten()
                .map(|r| r.name)
                .unwrap_or_else(|| manifest.name.clone())
        };
        let serve_mode = self
            .supervisor
            .current_serve_mode(&app_id)
            .unwrap_or(match manifest.kind {
                AppKind::NativeGui | AppKind::Cli => ServeMode::NativeGui,
                AppKind::Web | AppKind::Service => ServeMode::DevServer,
            });
        let redact = |text: &str| self.supervisor.redact_text(&root, &app_id, text);
        if let Some(ref mut elem) = picked_element {
            redact_picked_element(elem, &redact);
        }
        let recent_backend_logs = if include_logs {
            self.supervisor
                .get_app_logs(&root, &app_id, Some(80))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let recent_browser_errors: Vec<BrowserErrorEntry> = if include_logs {
            self.window_hub.get_browser_errors(&app_id, false)
        } else {
            Vec::new()
        };
        let git_exe = runtime_manager
            .resolve_installed(RuntimeKind::MinGit)
            .unwrap_or_else(|| PathBuf::from("git"));
        let extra_env = self
            .supervisor
            .load_app_extra_env(&root, &settings, &app_id)
            .map_err(|e| RpcError::internal(self.supervisor.redact_text(&root, &app_id, &e)))?;
        let ui_language = match settings.language {
            UiLanguage::ZhCn => "zh-CN".to_string(),
            UiLanguage::En => "en".to_string(),
            UiLanguage::Auto => String::new(),
        };

        let turn_id = self
            .companion
            .start_turn(StartCompanionTurnParams {
                root,
                settings,
                manifest,
                extra_env,
                driver,
                git_exe,
                provider,
                supervisor: Arc::clone(&self.supervisor),
                app_id,
                app_name,
                serve_mode,
                prompt,
                screenshot_png_base64,
                picked_element,
                recent_backend_logs,
                recent_browser_errors,
                ui_language,
            })
            .map_err(RpcError::invalid_request)?;
        drop(_host_guard);

        self.touch_activity().await;
        Ok(json!({ "turn_id": turn_id }))
    }

    pub(super) async fn handle_respond_companion_approval(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let approval_id = required_non_empty_str(&params, "approval_id")?;
        let decision_val = params
            .get("decision")
            .cloned()
            .ok_or_else(|| RpcError::invalid_params("missing required field 'decision'"))?;
        let decision: ApprovalDecision = serde_json::from_value(decision_val)
            .map_err(|e| RpcError::invalid_params(format!("invalid approval decision: {e}")))?;
        self.companion
            .respond_approval(&app_id, approval_id, decision)
            .map_err(RpcError::invalid_request)?;
        self.touch_activity().await;
        Ok(json!({ "ok": true }))
    }

    pub(super) async fn handle_cancel_companion_turn(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        self.companion
            .cancel_turn(&app_id)
            .map_err(RpcError::invalid_request)?;
        self.touch_activity().await;
        Ok(json!({ "ok": true }))
    }
}

fn parse_window_mode(raw: &str) -> Result<WindowMode, RpcError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "web" => Ok(WindowMode::Web),
        "overlay" => Ok(WindowMode::Overlay),
        "widget" => Ok(WindowMode::Widget),
        other => Err(RpcError::invalid_params(format!(
            "unsupported window mode '{other}'; expected 'web', 'overlay', or 'widget'"
        ))),
    }
}

fn redact_picked_element(element: &mut PickedElementInfo, redact: &dyn Fn(&str) -> String) {
    element.selector = redact(&element.selector);
    element.text = redact(&element.text);
    element.page_url = element.page_url.as_deref().map(redact);
    for val in element.computed_style.values_mut() {
        *val = redact(val);
    }
}
