use crate::daemon::{current_utc_rfc3339, DaemonHandler};
use crate::rpc::{
    optional_bool, optional_trimmed_str, read_manifest_if_present, require_context,
    validate_and_normalize_app_id,
};
use fictil_core::{AppState, FolderAccessMode, TriggerInputKind};
use fictil_ipc::RpcError;
use fictil_sandbox::grant_ephemeral_single_file_acl;
use regex::RegexBuilder;
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

const MAX_TRIGGER_TEXT_BYTES: usize = 16 * 1024;
const MAX_REGEX_COMPILED_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerMatch {
    pub app_id: String,
    pub app_name: String,
    pub trigger_id: String,
    pub trigger_label: String,
    pub match_kind: &'static str,
    pub matched_value: String,
    pub priority: u8,
}

impl DaemonHandler {
    pub(super) async fn handle_match_triggers(&self, params: Value) -> Result<Value, RpcError> {
        let text = params
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8_bytes(s, MAX_TRIGGER_TEXT_BYTES).to_string());
        let file_paths: Vec<String> = params
            .get("filePaths")
            .or_else(|| params.get("file_paths"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let has_image = params
            .get("hasImage")
            .or_else(|| params.get("has_image"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let (root, registry) = {
            let mut state = self.state.lock().await;
            state.touch_activity();
            let ctx = require_context(&state)?;
            (ctx.root.clone(), std::sync::Arc::clone(&ctx.registry))
        };

        let apps = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .list_apps()
                .map_err(|e| RpcError::internal(format!("failed to list apps: {e}")))?
        };

        let mut matches = Vec::<TriggerMatch>::new();
        for app in apps {
            if matches!(app.state, AppState::Importing | AppState::Uninstalling) {
                continue;
            }
            let Ok(sandbox_dir) = root.try_sandbox_dir(&app.id) else {
                continue;
            };
            let Some(manifest) = read_manifest_if_present(&sandbox_dir) else {
                continue;
            };
            for rule in &manifest.triggers {
                let label = rule
                    .label
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&rule.id)
                    .to_string();

                match &rule.input {
                    TriggerInputKind::FileExtensions { extensions } => {
                        for fp in &file_paths {
                            if let Some(ext) = Path::new(fp)
                                .extension()
                                .and_then(|e| e.to_str())
                                .map(|s| format!(".{}", s.to_ascii_lowercase()))
                            {
                                let matched = extensions.iter().any(|decl| {
                                    let norm = decl.trim().to_ascii_lowercase();
                                    let with_dot = if norm.starts_with('.') {
                                        norm
                                    } else {
                                        format!(".{norm}")
                                    };
                                    with_dot == ext
                                });
                                if matched {
                                    matches.push(TriggerMatch {
                                        app_id: app.id.clone(),
                                        app_name: app.name.clone(),
                                        trigger_id: rule.id.clone(),
                                        trigger_label: label.clone(),
                                        match_kind: "file_extension",
                                        matched_value: fp.clone(),
                                        priority: 0,
                                    });
                                    break;
                                }
                            }
                        }
                    }
                    TriggerInputKind::Regex { pattern } => {
                        if let Some(ref txt) = text {
                            if let Ok(re) = RegexBuilder::new(pattern)
                                .size_limit(MAX_REGEX_COMPILED_BYTES)
                                .dfa_size_limit(MAX_REGEX_COMPILED_BYTES)
                                .build()
                            {
                                if let Some(found) = re.find(txt) {
                                    matches.push(TriggerMatch {
                                        app_id: app.id.clone(),
                                        app_name: app.name.clone(),
                                        trigger_id: rule.id.clone(),
                                        trigger_label: label.clone(),
                                        match_kind: "regex",
                                        matched_value: found.as_str().chars().take(120).collect(),
                                        priority: 1,
                                    });
                                }
                            }
                        }
                    }
                    TriggerInputKind::ClipboardImage => {
                        if has_image {
                            matches.push(TriggerMatch {
                                app_id: app.id.clone(),
                                app_name: app.name.clone(),
                                trigger_id: rule.id.clone(),
                                trigger_label: label.clone(),
                                match_kind: "clipboard_image",
                                matched_value: "image".into(),
                                priority: 2,
                            });
                        }
                    }
                    TriggerInputKind::ClipboardText => {
                        if let Some(ref txt) = text {
                            matches.push(TriggerMatch {
                                app_id: app.id.clone(),
                                app_name: app.name.clone(),
                                trigger_id: rule.id.clone(),
                                trigger_label: label.clone(),
                                match_kind: "clipboard_text",
                                matched_value: txt.chars().take(120).collect(),
                                priority: 3,
                            });
                        }
                    }
                }
            }
        }

        matches.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| a.app_name.cmp(&b.app_name))
                .then_with(|| a.trigger_id.cmp(&b.trigger_id))
        });

        Ok(json!({ "matches": matches }))
    }

    pub(super) async fn handle_invoke_trigger(&self, params: Value) -> Result<Value, RpcError> {
        let app_id_raw = params
            .get("appId")
            .or_else(|| params.get("app_id"))
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("appId is required"))?;
        let app_id = validate_and_normalize_app_id(app_id_raw)?;
        let trigger_id = optional_trimmed_str(&params, "triggerId")?
            .or(optional_trimmed_str(&params, "trigger_id")?);
        let text = params
            .get("text")
            .and_then(Value::as_str)
            .map(|s| truncate_utf8_bytes(s, MAX_TRIGGER_TEXT_BYTES).to_string());
        let file_path_raw = optional_trimmed_str(&params, "filePath")?
            .or(optional_trimmed_str(&params, "file_path")?);
        let has_image = params
            .get("hasImage")
            .or_else(|| params.get("has_image"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let open_window = optional_bool(&params, "openWindow")?
            .or(optional_bool(&params, "open_window")?)
            .unwrap_or(true);
        let launch_app_flag = optional_bool(&params, "launch")?
            .unwrap_or(true);

        let (root, settings, _, registry, _host_guard) = self.begin_host_op().await?;

        let record = {
            let guard = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .get_app(&app_id)
                .map_err(|e| RpcError::internal(format!("failed to query app: {e}")))?
                .ok_or_else(|| RpcError::invalid_request(format!("app '{app_id}' not found")))?
        };
        let sandbox_dir = root
            .try_sandbox_dir(&app_id)
            .map_err(|e| RpcError::invalid_params(e.to_string()))?;

        // Grant ephemeral single-file read-only AppContainer ACL when a host file was dropped/passed.
        let granted_file: Option<PathBuf> = if let Some(ref raw_fp) = file_path_raw {
            let granted = if let Some(ac) = self.supervisor.appcontainer_driver() {
                ac.grant_ephemeral_file(&app_id, Path::new(raw_fp), FolderAccessMode::ReadOnly)
                    .await
            } else {
                grant_ephemeral_single_file_acl(&root, &app_id, raw_fp, FolderAccessMode::ReadOnly)
            }
            .map_err(|e| RpcError::invalid_params(format!("ephemeral file grant rejected: {e}")))?;
            Some(granted)
        } else {
            None
        };

        // Write structured trigger payload into `<sandbox>/userdata/app/.fictil-trigger.json`
        // so both Web and Native apps can consume the trigger cleanly inside their sandbox.
        let inbox_dir = sandbox_dir.join("userdata").join("app");
        fs::create_dir_all(&inbox_dir).map_err(|e| {
            RpcError::internal(format!("failed creating trigger inbox dir: {e}"))
        })?;
        let inbox_path = inbox_dir.join(".fictil-trigger.json");
        let payload = json!({
            "appId": app_id,
            "triggerId": trigger_id,
            "receivedAt": current_utc_rfc3339(),
            "text": text,
            "filePath": granted_file.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "hasImage": has_image,
        });
        let payload_bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|e| RpcError::internal(format!("failed serializing trigger payload: {e}")))?;
        fs::write(&inbox_path, payload_bytes)
            .map_err(|e| RpcError::internal(format!("failed writing trigger inbox: {e}")))?;

        let launch_result = if launch_app_flag {
            Some(
                self.supervisor
                    .launch_app(
                        &root,
                        &settings,
                        &app_id,
                        Some(record.state),
                        open_window,
                        false,
                        &self.window_hub,
                    )
                    .await
                    .map_err(RpcError::internal)?,
            )
        } else {
            None
        };

        self.touch_activity().await;
        Ok(json!({
            "ok": true,
            "appId": app_id,
            "grantedFile": granted_file.map(|p| p.to_string_lossy().into_owned()),
            "triggerInboxPath": inbox_path.to_string_lossy(),
            "launch": launch_result,
        }))
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
