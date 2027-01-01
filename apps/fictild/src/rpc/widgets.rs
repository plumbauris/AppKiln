use crate::daemon::DaemonHandler;
use crate::rpc::{
    optional_bool, optional_f64, optional_i32, optional_trimmed_str, optional_u32,
    read_manifest_if_present, required_non_empty_str, validate_and_normalize_app_id,
};
use crate::supervisor::{app_requires_backend, load_and_normalize_manifest};
use crate::widget_host::AddWidgetRequest;
use fictil_core::{
    AppKind, AppRecord, AppState, FictilManifest, FictilRoot, RegistryDb, Settings, WidgetLayer,
    WidgetRecord,
};
use fictil_gateway::GatewayServer;
use fictil_ipc::RpcError;
use fictil_window::WindowMode;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

#[derive(Clone, Debug, Serialize)]
pub(super) struct WidgetSummary {
    pub(super) app_id: String,
    pub(super) app_name: String,
    pub(super) app_state: AppState,
    pub(super) enabled: bool,
    pub(super) active: bool,
    pub(super) x: Option<i32>,
    pub(super) y: Option<i32>,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) min_width: u32,
    pub(super) min_height: u32,
    pub(super) monitor_id: Option<String>,
    pub(super) layer: WidgetLayer,
    pub(super) locked: bool,
    pub(super) opacity: f64,
    pub(super) transparent: bool,
    pub(super) requires_backend: bool,
    pub(super) has_static_build: bool,
    pub(super) declared_widget: bool,
}

impl DaemonHandler {
    fn build_widget_summary(
        &self,
        root: &FictilRoot,
        app: &AppRecord,
        record: Option<&WidgetRecord>,
    ) -> WidgetSummary {
        let sandbox_dir = root
            .try_sandbox_dir(&app.id)
            .unwrap_or_else(|_| app.sandbox_path.clone());
        let manifest_opt = read_manifest_if_present(&sandbox_dir);
        let declared_widget = manifest_opt.as_ref().is_some_and(|m| m.widget.is_some());
        let has_static_build = manifest_opt.as_ref().is_some_and(|m| m.build.is_some());
        let requires_backend = manifest_opt
            .as_ref()
            .map(|m| app_requires_backend(&sandbox_dir, m, Some(app.state)))
            .unwrap_or(true);
        let spec = manifest_opt
            .as_ref()
            .map(FictilManifest::effective_widget_spec)
            .unwrap_or_default();
        let active = self.widget_host.is_widget_active(&app.id);
        let (enabled, x, y, width, height, monitor_id, layer, locked, opacity) = match record {
            Some(rec) => (
                rec.enabled,
                rec.x,
                rec.y,
                rec.width.max(spec.min_width),
                rec.height.max(spec.min_height),
                rec.monitor_id.clone(),
                rec.layer,
                rec.locked,
                rec.opacity.clamp(0.25, 1.0),
            ),
            None => (
                false,
                None,
                None,
                spec.default_width.max(spec.min_width),
                spec.default_height.max(spec.min_height),
                None,
                spec.default_layer,
                false,
                0.92,
            ),
        };
        WidgetSummary {
            app_id: app.id.clone(),
            app_name: app.name.clone(),
            app_state: app.state,
            enabled,
            active,
            x,
            y,
            width,
            height,
            min_width: spec.min_width,
            min_height: spec.min_height,
            monitor_id,
            layer,
            locked,
            opacity,
            transparent: spec.transparent,
            requires_backend,
            has_static_build,
            declared_widget,
        }
    }

    pub(super) async fn handle_list_widgets(&self) -> Result<Value, RpcError> {
        let (root, _, _, registry) = self.snapshot_context().await?;
        let (apps, widget_map) = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let apps = guard
                .list_apps()
                .map_err(|e| RpcError::internal(format!("failed to list apps: {e}")))?;
            let rows = guard
                .list_widgets()
                .map_err(|e| RpcError::internal(format!("failed to list widgets: {e}")))?;
            let map: HashMap<String, WidgetRecord> =
                rows.into_iter().map(|r| (r.app_id.clone(), r)).collect();
            (apps, map)
        };
        let widgets: Vec<WidgetSummary> = apps
            .iter()
            .filter(|a| a.kind == AppKind::Web && a.state != AppState::Uninstalling)
            .map(|app| self.build_widget_summary(&root, app, widget_map.get(&app.id)))
            .collect();
        Ok(json!({ "widgets": widgets }))
    }

    pub(super) async fn enable_widget_internal(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        registry: &Arc<StdMutex<RegistryDb>>,
        app_id: &str,
    ) -> Result<WidgetSummary, RpcError> {
        let (app, existing_widget) = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let app = guard
                .get_app(app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?;
            let widget = guard
                .get_widget(app_id)
                .map_err(|e| RpcError::internal(format!("failed to read widget record: {e}")))?;
            (app, widget)
        };

        if app.kind != AppKind::Web {
            return Err(RpcError::invalid_request(format!(
                "app '{app_id}' is a native GUI app; only Web apps can be pinned as desktop widgets"
            )));
        }
        match app.state {
            AppState::Importing => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is still importing"
                )));
            }
            AppState::Uninstalling => {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is being uninstalled"
                )));
            }
            AppState::Draft | AppState::Installed => {}
        }

        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;
        if !sandbox_dir.is_dir() {
            return Err(RpcError::invalid_request(format!(
                "sandbox not found for app '{app_id}'"
            )));
        }
        let manifest =
            load_and_normalize_manifest(&sandbox_dir, app_id).map_err(RpcError::invalid_request)?;
        let spec = manifest.effective_widget_spec();

        let was_running_before = self.supervisor.app_state_snapshot(app_id).is_some();

        // Single-surface mutual exclusion: detach any open standalone window while keeping
        // the backend process & gateway route warm.
        self.supervisor
            .detach_standalone_window(app_id, &self.window_hub)
            .await;

        let launch_outcome = self
            .supervisor
            .launch_app(
                root,
                settings,
                app_id,
                Some(app.state),
                false,
                false,
                &self.window_hub,
            )
            .await
            .map_err(|err| {
                if err == "manifest start command requires re-approval" {
                    RpcError::invalid_request(err)
                } else {
                    RpcError::internal(self.supervisor.redact_text(root, app_id, &err))
                }
            })?;

        let origin = launch_outcome
            .origin
            .unwrap_or_else(|| GatewayServer::app_origin(app_id));

        let mut record = existing_widget.unwrap_or_else(|| WidgetRecord::from_spec(app_id, &spec));
        record.enabled = true;
        record.width = record.width.max(spec.min_width);
        record.height = record.height.max(spec.min_height);
        record.opacity = record.opacity.clamp(0.25, 1.0);

        let tokens = self.resolve_current_theme_tokens(settings.theme_mode).await;
        let theme_tokens_json = serde_json::to_value(&tokens).ok();
        let title = if app.name.trim().is_empty() {
            manifest.name.clone()
        } else {
            app.name.clone()
        };

        let network_policy = Some(self.build_runner_network_policy_for_app(root, registry, app_id));

        let added = match self
            .widget_host
            .add_widget(
                root,
                AddWidgetRequest {
                    app_id: app_id.to_string(),
                    title,
                    url: origin,
                    x: record.x,
                    y: record.y,
                    width: record.width,
                    height: record.height,
                    min_width: spec.min_width,
                    min_height: spec.min_height,
                    transparent: spec.transparent,
                    layer: record.layer,
                    locked: record.locked,
                    opacity: record.opacity,
                    theme_tokens: theme_tokens_json,
                    network_policy,
                },
            )
            .await
        {
            Ok(info) => info,
            Err(err) => {
                if !was_running_before {
                    let _ = self.supervisor.stop_app(app_id).await;
                }
                return Err(RpcError::internal(err));
            }
        };

        if let Some(bounds) = added.bounds {
            if record.x.is_none() || record.y.is_none() {
                record.x = Some(bounds.rect.left);
                record.y = Some(bounds.rect.top);
            }
        }

        self.window_hub.register_control(
            app_id,
            added.pid,
            added.hwnd,
            added.control_pipe,
            WindowMode::Widget,
        );
        if let Some(bounds) = added.bounds {
            self.window_hub.update_bounds(app_id, added.pid, bounds);
        }

        {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .upsert_widget(&record)
                .map_err(|e| RpcError::internal(format!("failed to persist widget state: {e}")))?;
        }

        Ok(self.build_widget_summary(root, &app, Some(&record)))
    }

    pub(super) async fn disable_widget_internal(
        &self,
        root: &FictilRoot,
        registry: &Arc<StdMutex<RegistryDb>>,
        app_id: &str,
    ) -> Result<WidgetSummary, RpcError> {
        let (app, mut record) = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let app = guard
                .get_app(app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?;
            let existing = guard
                .get_widget(app_id)
                .map_err(|e| RpcError::internal(format!("failed to read widget record: {e}")))?;
            (app, existing)
        };

        if let Some(ref mut rec) = record {
            rec.enabled = false;
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .upsert_widget(rec)
                .map_err(|e| RpcError::internal(format!("failed to persist widget state: {e}")))?;
        }

        let _ = self.widget_host.remove_widget(app_id).await;
        self.window_hub.remove_control(app_id);
        let _ = self.supervisor.stop_app(app_id).await;

        Ok(self.build_widget_summary(root, &app, record.as_ref()))
    }

    pub(super) async fn handle_enable_widget(&self, params: Value) -> Result<Value, RpcError> {
        let (root, settings, _, registry, _host_guard) = self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let summary = self
            .enable_widget_internal(&root, &settings, &registry, &app_id)
            .await?;
        self.touch_activity().await;
        serde_json::to_value(summary)
            .map_err(|e| RpcError::internal(format!("failed to serialize widget summary: {e}")))
    }

    pub(super) async fn handle_disable_widget(&self, params: Value) -> Result<Value, RpcError> {
        let (root, _, _, registry, _host_guard) = self.begin_host_op().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let summary = self
            .disable_widget_internal(&root, &registry, &app_id)
            .await?;
        self.touch_activity().await;
        serde_json::to_value(summary)
            .map_err(|e| RpcError::internal(format!("failed to serialize widget summary: {e}")))
    }

    pub(super) async fn handle_update_widget_layout(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let (root, _, _, registry) = self.snapshot_context().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let x = optional_i32(&params, "x")?;
        let y = optional_i32(&params, "y")?;
        let width = optional_u32(&params, "width")?;
        let height = optional_u32(&params, "height")?;
        let monitor_id = optional_trimmed_str(&params, "monitor_id")?;
        let opacity = optional_f64(&params, "opacity")?;

        let (app, mut record) = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let app = guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?;
            if app.kind != AppKind::Web {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is not a Web app"
                )));
            }
            let sandbox_dir = root
                .try_sandbox_dir(&app_id)
                .unwrap_or_else(|_| app.sandbox_path.clone());
            let spec = read_manifest_if_present(&sandbox_dir)
                .map(|m| m.effective_widget_spec())
                .unwrap_or_default();
            let mut rec = guard
                .get_widget(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read widget record: {e}")))?
                .unwrap_or_else(|| WidgetRecord::from_spec(&app_id, &spec));
            if let Some(nx) = x {
                rec.x = Some(nx);
            }
            if let Some(ny) = y {
                rec.y = Some(ny);
            }
            if let Some(nw) = width {
                rec.width = nw.max(spec.min_width);
            }
            if let Some(nh) = height {
                rec.height = nh.max(spec.min_height);
            }
            if let Some(mid) = monitor_id {
                rec.monitor_id = Some(mid);
            }
            if let Some(op) = opacity {
                rec.opacity = op.clamp(0.25, 1.0);
            }
            guard
                .upsert_widget(&rec)
                .map_err(|e| RpcError::internal(format!("failed to save widget layout: {e}")))?;
            (app, rec)
        };

        if self.widget_host.is_widget_active(&app_id) {
            let _ = self
                .widget_host
                .update_layout(
                    &app_id,
                    x,
                    y,
                    width.map(|_| record.width),
                    height.map(|_| record.height),
                    opacity.map(|_| record.opacity),
                )
                .await;
        }
        record.opacity = record.opacity.clamp(0.25, 1.0);
        let summary = self.build_widget_summary(&root, &app, Some(&record));
        serde_json::to_value(summary)
            .map_err(|e| RpcError::internal(format!("failed to serialize widget summary: {e}")))
    }

    pub(super) async fn handle_set_widget_layer(&self, params: Value) -> Result<Value, RpcError> {
        let (root, _, _, registry) = self.snapshot_context().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let layer = parse_widget_layer(required_non_empty_str(&params, "layer")?)?;

        let (app, record) = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let app = guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?;
            if app.kind != AppKind::Web {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is not a Web app"
                )));
            }
            let sandbox_dir = root
                .try_sandbox_dir(&app_id)
                .unwrap_or_else(|_| app.sandbox_path.clone());
            let spec = read_manifest_if_present(&sandbox_dir)
                .map(|m| m.effective_widget_spec())
                .unwrap_or_default();
            let mut rec = guard
                .get_widget(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read widget record: {e}")))?
                .unwrap_or_else(|| WidgetRecord::from_spec(&app_id, &spec));
            rec.layer = layer;
            guard
                .upsert_widget(&rec)
                .map_err(|e| RpcError::internal(format!("failed to save widget layer: {e}")))?;
            (app, rec)
        };

        if self.widget_host.is_widget_active(&app_id) {
            self.widget_host
                .set_layer(&app_id, layer)
                .await
                .map_err(RpcError::internal)?;
        }
        let summary = self.build_widget_summary(&root, &app, Some(&record));
        serde_json::to_value(summary)
            .map_err(|e| RpcError::internal(format!("failed to serialize widget summary: {e}")))
    }

    pub(super) async fn handle_set_widget_locked(&self, params: Value) -> Result<Value, RpcError> {
        let (root, _, _, registry) = self.snapshot_context().await?;
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        let locked = optional_bool(&params, "locked")?
            .ok_or_else(|| RpcError::invalid_params("missing boolean field 'locked'"))?;

        let (app, record) = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let app = guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read app record: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?;
            if app.kind != AppKind::Web {
                return Err(RpcError::invalid_request(format!(
                    "app '{app_id}' is not a Web app"
                )));
            }
            let sandbox_dir = root
                .try_sandbox_dir(&app_id)
                .unwrap_or_else(|_| app.sandbox_path.clone());
            let spec = read_manifest_if_present(&sandbox_dir)
                .map(|m| m.effective_widget_spec())
                .unwrap_or_default();
            let mut rec = guard
                .get_widget(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to read widget record: {e}")))?
                .unwrap_or_else(|| WidgetRecord::from_spec(&app_id, &spec));
            rec.locked = locked;
            guard.upsert_widget(&rec).map_err(|e| {
                RpcError::internal(format!("failed to save widget lock state: {e}"))
            })?;
            (app, rec)
        };

        if self.widget_host.is_widget_active(&app_id) {
            self.widget_host
                .set_locked(&app_id, locked)
                .await
                .map_err(RpcError::internal)?;
        }
        let summary = self.build_widget_summary(&root, &app, Some(&record));
        serde_json::to_value(summary)
            .map_err(|e| RpcError::internal(format!("failed to serialize widget summary: {e}")))
    }

    pub(super) async fn handle_open_widget_companion(
        &self,
        params: Value,
    ) -> Result<Value, RpcError> {
        let app_id = validate_and_normalize_app_id(required_non_empty_str(&params, "app_id")?)?;
        self.window_hub.queue_companion_request(&app_id);
        self.touch_activity().await;
        Ok(json!({ "ok": true, "app_id": app_id }))
    }

    pub(crate) fn spawn_widget_auto_restore(self: &Arc<Self>) {
        let handler = Arc::clone(self);
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            let ctx_opt = {
                let state = handler.state.lock().await;
                state.context.as_ref().map(|ctx| {
                    (
                        ctx.root.clone(),
                        ctx.settings.clone(),
                        Arc::clone(&ctx.registry),
                    )
                })
            };
            let Some((root, settings, registry)) = ctx_opt else {
                return;
            };
            let enabled_ids: Vec<String> = {
                let guard = registry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard
                    .list_enabled_widgets()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|w| w.app_id)
                    .collect()
            };
            if enabled_ids.is_empty() {
                return;
            }
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_millis(350)) => {}
            }
            for app_id in enabled_ids {
                if shutdown.is_cancelled() || handler.supervisor.is_shutting_down() {
                    break;
                }
                if let Err(err) = handler
                    .enable_widget_internal(&root, &settings, &registry, &app_id)
                    .await
                {
                    eprintln!(
                        "fictild: failed to auto-restore widget '{app_id}': {}",
                        err.message
                    );
                }
            }
        });
    }
}

fn parse_widget_layer(raw: &str) -> Result<WidgetLayer, RpcError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "desktop" => Ok(WidgetLayer::Desktop),
        "top" => Ok(WidgetLayer::Top),
        other => Err(RpcError::invalid_params(format!(
            "unsupported widget layer '{other}'; expected 'desktop' or 'top'"
        ))),
    }
}
