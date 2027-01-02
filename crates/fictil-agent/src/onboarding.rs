use crate::dep_progress::{DepProgressSnapshot, DepProgressTracker};
use crate::error::{redact_error_message, AgentError};
use crate::importer::{import_source_with_options, ImportResult, ImportSource};
use crate::policy::{
    is_reparse_or_symlink, ApprovalDecision, ApprovalPrompter, ApprovalRequest,
    OnboardingTrustMode, PolicyDecision, ToolPolicyGate,
};
use crate::provider::{
    ChatMessage, ContentPart, LlmProvider, LlmRequest, LlmStreamEvent, Role, StreamSink,
    ToolResult,
};
use crate::scanner::{scan_workspace, CompatibilityVerdict, ScanReport};
use crate::security_audit::{audit_workspace, AuditRiskLevel, SecurityAuditReport};
use crate::tools::WorkspaceToolbox;
use async_trait::async_trait;
use fictil_core::{
    is_protected_manifest_env_key, AppKind, CapabilitySet, DeclaredPermissions, FictilManifest,
    FictilRoot, IsolationLevel, ManifestCommand, NetworkPolicy, ReadinessSpec, RuntimeSpec,
    SecretRequirement, SecretRedactor, SecretStore, Settings, WindowSpec,
};
use fictil_sandbox::{
    strip_ansi_escapes, CommandSpec, LaunchSpec, OutputLineSink, PortBroker, ProgressEvent,
    ProgressSink, RunningSandboxHandle, SandboxContext, SandboxDriver, SandboxError,
    SandboxHandleId,
};
use fictil_snapshot::SnapshotEngine;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const DEFAULT_MAX_REPAIR_ROUNDS: u32 = 5;
const DEFAULT_MAX_AGENT_TURNS: u32 = 20;
const MAX_LLM_LOG_LINES: usize = 120;
const MAX_LOG_READ_BYTES: u64 = 256 * 1024;
const MAX_LOG_TAIL_BYTES: usize = 32 * 1024;
const READINESS_POLL_INTERVAL: Duration = Duration::from_millis(100);
const DEFAULT_SETUP_TIMEOUT: Duration = Duration::from_secs(300);
const COMPILED_SETUP_TIMEOUT: Duration = Duration::from_secs(1800);
const MAX_TOOL_SUMMARY_CHARS: usize = 240;
const OVERSIZED_LOG_LINE_PLACEHOLDER: &str =
    "...[single log line exceeded tail buffer; omitted for secret safety]...";
pub const APPROVED_START_FILENAME: &str = "approved_start.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedStartRecord {
    pub cmd: String,
    pub args: Vec<String>,
    pub cwd: String,
}

impl ApprovedStartRecord {
    pub fn from_manifest(manifest: &FictilManifest) -> Self {
        let cwd = normalize_approved_cwd(manifest.start.cwd.as_deref());
        Self {
            cmd: manifest.start.cmd.trim().to_string(),
            args: manifest.start.args.clone(),
            cwd,
        }
    }
}

fn normalize_approved_cwd(raw: Option<&str>) -> String {
    let normalized = raw.unwrap_or(".").trim().replace('\\', "/");
    if normalized.is_empty() {
        ".".into()
    } else {
        normalized
    }
}

pub fn approved_start_path(sandbox_dir: &Path) -> PathBuf {
    sandbox_dir.join(".fictil").join(APPROVED_START_FILENAME)
}

pub fn save_approved_start(
    sandbox_dir: &Path,
    manifest: &FictilManifest,
) -> Result<(), AgentError> {
    let sb_meta = fs::symlink_metadata(sandbox_dir)
        .map_err(|e| AgentError::ToolExecution(format!("cannot inspect sandbox dir: {e}")))?;
    if is_reparse_or_symlink(&sb_meta) {
        return Err(AgentError::PolicyDenied(
            "sandbox directory must not be a symlink or reparse point".into(),
        ));
    }
    let fictil_dir = sandbox_dir.join(".fictil");
    if let Ok(meta) = fs::symlink_metadata(&fictil_dir) {
        if is_reparse_or_symlink(&meta) {
            return Err(AgentError::PolicyDenied(
                ".fictil directory must not be a symlink or reparse point".into(),
            ));
        }
    } else {
        fs::create_dir_all(&fictil_dir)
            .map_err(|e| AgentError::ToolExecution(format!("failed creating .fictil dir: {e}")))?;
    }
    let path = approved_start_path(sandbox_dir);
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if is_reparse_or_symlink(&meta) {
            return Err(AgentError::PolicyDenied(
                "approved_start.json must not be a symlink or reparse point".into(),
            ));
        }
    }
    let record = ApprovedStartRecord::from_manifest(manifest);
    let bytes = serde_json::to_vec_pretty(&record)
        .map_err(|e| AgentError::ToolExecution(format!("failed encoding approved start: {e}")))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)
        .map_err(|e| AgentError::ToolExecution(format!("failed writing approved start: {e}")))?;
    if let Err(err) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(AgentError::ToolExecution(format!(
            "failed committing approved start: {err}"
        )));
    }
    Ok(())
}

pub fn load_approved_start(sandbox_dir: &Path) -> Option<ApprovedStartRecord> {
    let sb_meta = fs::symlink_metadata(sandbox_dir).ok()?;
    if is_reparse_or_symlink(&sb_meta) || !sb_meta.is_dir() {
        return None;
    }
    let fictil_dir = sandbox_dir.join(".fictil");
    let fictil_meta = fs::symlink_metadata(&fictil_dir).ok()?;
    if is_reparse_or_symlink(&fictil_meta) || !fictil_meta.is_dir() {
        return None;
    }
    let path = approved_start_path(sandbox_dir);
    let meta = fs::symlink_metadata(&path).ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return None;
    }
    let raw = fs::read_to_string(&path).ok()?;
    serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()
}

pub fn matches_approved_start(sandbox_dir: &Path, manifest: &FictilManifest) -> bool {
    let Some(saved) = load_approved_start(sandbox_dir) else {
        return false;
    };
    saved == ApprovedStartRecord::from_manifest(manifest)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum OnboardingPhase {
    Importing,
    Scanning,
    AwaitingInstallPlan,
    Unsupported,
    AwaitingSecrets,
    ProvisioningRuntimes,
    ConfiguringWithAi,
    InstallingDeps,
    Launching,
    SelfHealing { round: u32, max_rounds: u32 },
    Ready,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreInstallPlan {
    pub app_id: String,
    pub app_name: String,
    pub source_type: String,
    pub workspace_bytes: u64,
    pub has_existing_manifest: bool,
    pub required_toolchains: Vec<String>,
    pub recommended_mode: OnboardingTrustMode,
    pub reason_zh: String,
    pub reason_en: String,
    pub scan_report: ScanReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_audit: Option<SecurityAuditReport>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallPlanDecision {
    pub mode: OnboardingTrustMode,
}

#[async_trait]
pub trait InstallPlanPrompter: Send + Sync {
    async fn request_install_plan(
        &self,
        plan: PreInstallPlan,
    ) -> Result<InstallPlanDecision, AgentError>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OnboardingEvent {
    Imported {
        app_id: String,
        name: String,
        sandbox_dir: PathBuf,
    },
    PhaseChanged {
        phase: OnboardingPhase,
    },
    CompatibilityVerdict {
        report: ScanReport,
    },
    SecurityAuditCompleted {
        report: SecurityAuditReport,
    },
    InstallPlanRequested {
        plan: PreInstallPlan,
    },
    TrustModeSelected {
        mode: OnboardingTrustMode,
    },
    LogLine {
        source: String,
        line: String,
    },
    AiTextDelta {
        delta: String,
    },
    ToolActivity {
        tool_name: String,
        summary: String,
        is_error: bool,
    },
    ApprovalRequested {
        request: ApprovalRequest,
    },
    SecretsRequested {
        app_id: String,
        requirements: Vec<SecretRequirement>,
    },
    RuntimeProgress {
        progress: ProgressEvent,
    },
    DepProgress {
        progress: DepProgressSnapshot,
    },
    Completed {
        app_id: String,
        name: String,
        origin: Option<String>,
        repair_rounds_used: u32,
    },
    Failed {
        message: String,
    },
    Cancelled,
}

pub type OnboardingEventSink = Arc<dyn Fn(OnboardingEvent) + Send + Sync>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretSubmission {
    pub env_values: HashMap<String, String>,
    pub enable_byok_proxy: bool,
}

#[async_trait]
pub trait SecretPrompter: Send + Sync {
    async fn request_secrets(
        &self,
        app_id: &str,
        reqs: Vec<SecretRequirement>,
    ) -> Result<SecretSubmission, AgentError>;
}

#[async_trait]
pub trait ByokProxyProvisioner: Send + Sync {
    async fn provision_byok(&self, app_id: &str) -> Result<HashMap<String, String>, AgentError>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardingConfig {
    pub max_repair_rounds: u32,
    pub max_agent_turns: u32,
    pub auto_install_runtimes: bool,
}

impl Default for OnboardingConfig {
    fn default() -> Self {
        Self {
            max_repair_rounds: DEFAULT_MAX_REPAIR_ROUNDS,
            max_agent_turns: DEFAULT_MAX_AGENT_TURNS,
            auto_install_runtimes: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OnboardingOutcome {
    pub app_id: String,
    pub manifest: FictilManifest,
    pub running_handle: RunningSandboxHandle,
    pub origin: Option<String>,
    pub repair_rounds_used: u32,
}

pub struct OnboardingDeps {
    pub root: FictilRoot,
    pub settings: Settings,
    pub driver: Arc<dyn SandboxDriver>,
    pub git_exe: PathBuf,
    pub provider: Option<Arc<dyn LlmProvider>>,
    pub approval_prompter: Arc<dyn ApprovalPrompter>,
    pub secret_prompter: Option<Arc<dyn SecretPrompter>>,
    pub byok_provisioner: Option<Arc<dyn ByokProxyProvisioner>>,
    pub config: OnboardingConfig,
    pub event_sink: Option<OnboardingEventSink>,
}

pub struct OnboardingOrchestrator {
    deps: OnboardingDeps,
    install_plan_prompter: Option<Arc<dyn InstallPlanPrompter>>,
    initial_trust_mode: OnboardingTrustMode,
}

impl OnboardingOrchestrator {
    pub fn new(deps: OnboardingDeps) -> Self {
        Self {
            deps,
            install_plan_prompter: None,
            initial_trust_mode: OnboardingTrustMode::Strict,
        }
    }

    pub fn with_install_plan_prompter(
        mut self,
        prompter: Arc<dyn InstallPlanPrompter>,
    ) -> Self {
        self.install_plan_prompter = Some(prompter);
        self
    }

    pub fn with_trust_mode(mut self, mode: OnboardingTrustMode) -> Self {
        self.initial_trust_mode = mode;
        self
    }

    pub async fn run(
        &self,
        source: &ImportSource,
        preferred_name: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<OnboardingOutcome, AgentError> {
        if cancel.is_cancelled() {
            self.emit_cancelled();
            return Err(AgentError::Cancelled);
        }

        self.emit_phase(OnboardingPhase::Importing);
        let imported = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                self.emit_cancelled();
                return Err(AgentError::Cancelled);
            }
            res = import_source_with_options(
                &self.deps.root,
                source,
                preferred_name,
                &self.deps.git_exe,
                &self.deps.settings.mirror_config,
                self.deps.settings.inherit_system_proxy,
            ) => match res {
                Ok(imported) => imported,
                Err(err) => {
                    self.emit_terminal_error(&SecretRedactor::default(), &err);
                    return Err(err);
                }
            },
        };

        self.emit(OnboardingEvent::Imported {
            app_id: imported.app_id.clone(),
            name: imported.name.clone(),
            sandbox_dir: imported.sandbox_dir.clone(),
        });

        self.run_imported(imported, cancel).await
    }

    pub async fn run_imported(
        &self,
        imported: ImportResult,
        cancel: CancellationToken,
    ) -> Result<OnboardingOutcome, AgentError> {
        let mut redactor = SecretRedactor::default();
        let res = self.run_imported_inner(imported, &mut redactor, cancel).await;
        if let Err(ref err) = res {
            self.emit_terminal_error(&redactor, err);
        }
        res
    }

    async fn run_imported_inner(
        &self,
        imported: ImportResult,
        redactor: &mut SecretRedactor,
        cancel: CancellationToken,
    ) -> Result<OnboardingOutcome, AgentError> {
        ensure_not_cancelled(&cancel)?;

        // 1. Pre-flight compatibility scan runs BEFORE any LLM call.
        self.emit_phase(OnboardingPhase::Scanning);
        let ws_for_scan = imported.workspace_dir.clone();
        let report = tokio::task::spawn_blocking(move || scan_workspace(&ws_for_scan))
            .await
            .map_err(|e| AgentError::ToolExecution(format!("scan task failed: {e}")))??;

        self.emit(OnboardingEvent::CompatibilityVerdict {
            report: report.clone(),
        });

        let ws_for_audit = imported.workspace_dir.clone();
        let audit_report = tokio::task::spawn_blocking(move || audit_workspace(&ws_for_audit))
            .await
            .ok()
            .and_then(Result::ok);
        if let Some(ref sec_report) = audit_report {
            self.emit(OnboardingEvent::SecurityAuditCompleted {
                report: sec_report.clone(),
            });
        }

        let suggested_kind = match &report.verdict {
            CompatibilityVerdict::Unsupported {
                reason_zh,
                reason_en,
                detected_blockers,
            } => {
                if let Some(manifest) = resolve_pre_scan_manifest_override(
                    &imported.sandbox_dir,
                    &imported.workspace_dir,
                    &imported.app_id,
                ) {
                    self.emit_log(
                        "manifest",
                        redactor,
                        "Proceeding with user-approved sandbox fictil.manifest.json override despite unsupported workspace scan blockers.",
                    );
                    manifest.kind
                } else {
                    self.emit_phase(OnboardingPhase::Unsupported);
                    return Err(AgentError::Unsupported {
                        reason_zh: reason_zh.clone(),
                        reason_en: reason_en.clone(),
                        blockers: detected_blockers.clone(),
                    });
                }
            }
            CompatibilityVerdict::Supported { suggested_kind, .. } => *suggested_kind,
        };

        ensure_not_cancelled(&cancel)?;

        // 2. Load existing manifest (if valid) and commit baseline Shadow Git snapshot
        //    before any AI modification or setup/launch step.
        let mut manifest_opt = load_and_normalize_manifest(
            &imported.sandbox_dir,
            &imported.workspace_dir,
            &imported.app_id,
        );
        if let Some(ref err_msg) = manifest_opt.1 {
            self.emit_log("manifest", redactor, err_msg);
        }
        let mut current_manifest = manifest_opt.0.take();

        // 2a. Pre-install review & trust-mode selection (zero code has executed yet).
        let ws_for_size = imported.workspace_dir.clone();
        let workspace_bytes = tokio::task::spawn_blocking(move || compute_bounded_dir_bytes(&ws_for_size))
            .await
            .unwrap_or(0);
        let pre_install_plan = recommend_install_plan(
            &imported,
            &report,
            audit_report.as_ref(),
            current_manifest.is_some(),
            workspace_bytes,
        );
        let selected_trust_mode = if let Some(ref prompter) = self.install_plan_prompter {
            ensure_not_cancelled(&cancel)?;
            self.emit_phase(OnboardingPhase::AwaitingInstallPlan);
            self.emit(OnboardingEvent::InstallPlanRequested {
                plan: pre_install_plan.clone(),
            });
            let decision = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AgentError::Cancelled),
                res = prompter.request_install_plan(pre_install_plan) => res?,
            };
            decision.mode
        } else {
            self.initial_trust_mode
        };
        self.emit(OnboardingEvent::TrustModeSelected {
            mode: selected_trust_mode,
        });

        let interactive_plan_selected = self.install_plan_prompter.is_some()
            || selected_trust_mode != OnboardingTrustMode::Strict;
        let chosen_permissions =
            permissions_for_trust_mode(selected_trust_mode, audit_report.as_ref());

        let mut bootstrap = bootstrap_manifest(&imported, suggested_kind);
        if interactive_plan_selected {
            bootstrap.declared_permissions = Some(chosen_permissions.clone());
        } else if let Some(ref sec_report) = audit_report {
            bootstrap.declared_permissions = Some(sec_report.recommended_permissions.clone());
        }
        if interactive_plan_selected {
            if let Some(ref mut existing) = current_manifest {
                existing.declared_permissions = Some(chosen_permissions.clone());
                let _ = existing.save(&imported.sandbox_dir.join("fictil.manifest.json"));
            }
        }
        let snapshot_manifest = current_manifest.clone().unwrap_or_else(|| bootstrap.clone());
        let snapshot = SnapshotEngine::new(imported.sandbox_dir.clone(), self.deps.git_exe.clone());
        commit_snapshot_blocking(snapshot.clone(), snapshot_manifest, "Imported source").await?;
        {
            let snap_pin = snapshot.clone();
            let _ = tokio::task::spawn_blocking(move || snap_pin.pin_upstream_ref(None)).await;
        }

        ensure_not_cancelled(&cancel)?;

        // 3. Load existing DPAPI secrets and prompt for any missing detected secrets.
        let secrets_path = self
            .deps
            .root
            .try_app_secrets_path(&imported.app_id)
            .map_err(|e| AgentError::ToolExecution(format!("invalid sandbox secrets path: {e}")))?;
        let mut secret_env: HashMap<String, String> = SecretStore::load_all(&secrets_path)
            .map_err(|e| AgentError::ToolExecution(format!("failed to load app secrets: {e}")))?
            .into_iter()
            .collect();
        let mut byok_env: HashMap<String, String> = HashMap::new();
        let mut byok_enabled = false;
        let mut dismissed_optional_secrets: HashSet<String> = HashSet::new();
        *redactor = build_secret_redactor(&secret_env, &byok_env);

        let initial_reqs =
            select_initial_secret_requirements(current_manifest.as_ref(), &report.detected_secrets);
        self.ensure_secrets(
            &imported.app_id,
            &secrets_path,
            &initial_reqs,
            &mut secret_env,
            &mut byok_env,
            &mut byok_enabled,
            &mut dismissed_optional_secrets,
            redactor,
            &cancel,
        )
        .await?;

        let redactor_cell = Arc::new(RwLock::new(redactor.clone()));
        let forwarding_prompter = Arc::new(EventApprovalPrompter {
            inner: self.deps.approval_prompter.clone(),
            redactor: Arc::clone(&redactor_cell),
            event_sink: self.deps.event_sink.clone(),
        });
        let policy = Arc::new(
            ToolPolicyGate::new(
                imported.sandbox_dir.clone(),
                imported.app_id.clone(),
                forwarding_prompter,
            )
            .with_fictil_root(self.deps.root.root().to_path_buf())
            .with_trust_mode(selected_trust_mode),
        );

        let logs_dir = self
            .deps
            .root
            .try_app_logs_dir(&imported.app_id)
            .map_err(|e| AgentError::ToolExecution(format!("invalid app logs dir: {e}")))?;
        fs::create_dir_all(&logs_dir).map_err(|e| {
            AgentError::ToolExecution(format!("failed to create app logs dir: {e}"))
        })?;
        let app_log_path = logs_dir.join("app.log");

        // 4. If no valid manifest exists yet, pre-provision detected runtimes/toolchains
        //    (Step 3: ProvisioningRuntimes) BEFORE invoking the AI configuration agent (Step 4)
        //    so `node`, `pnpm`, `uv`, `cargo`, `go`, etc. are already installed on PATH.
        if current_manifest.is_none() {
            let Some(provider) = self.deps.provider.clone() else {
                return Err(AgentError::InvalidConfig(
                    "no fictil.manifest.json found and no AI provider is configured".into(),
                ));
            };

            let mut pre_provisioned_toolchains: Vec<String> = Vec::new();
            if self.deps.config.auto_install_runtimes && !report.required_toolchains.is_empty() {
                let pre_spec = build_runtime_spec_from_scan(&report.required_toolchains);
                let effective_tc = pre_spec.effective_toolchains();
                if !effective_tc.is_empty() {
                    ensure_not_cancelled(&cancel)?;
                    self.emit_phase(OnboardingPhase::ProvisioningRuntimes);
                    let progress_sink = self.deps.event_sink.clone().map(|sink| -> ProgressSink {
                        Arc::new(move |progress: ProgressEvent| {
                            sink(OnboardingEvent::RuntimeProgress { progress });
                        })
                    });
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(AgentError::Cancelled),
                        res = self.deps.driver.ensure_runtimes(&pre_spec, progress_sink) => {
                            match res {
                                Ok(()) => {
                                    pre_provisioned_toolchains =
                                        effective_tc.keys().cloned().collect();
                                }
                                Err(err) => {
                                    self.emit_log(
                                        "runtimes",
                                        redactor,
                                        &format!("Pre-provisioning detected toolchains warning: {err}"),
                                    );
                                }
                            }
                        }
                    }
                }
            }

            ensure_not_cancelled(&cancel)?;
            self.emit_phase(OnboardingPhase::ConfiguringWithAi);
            let combined = combine_secret_env(&secret_env, &byok_env);
            // Do not lock synthetic bootstrap userdata_paths in WorkspaceToolbox::write_manifest;
            // only entries from an imported user manifest are immutable.
            let mut ai_ctx_manifest = bootstrap.clone();
            ai_ctx_manifest.userdata_paths.clear();
            let sandbox_ctx = SandboxContext {
                app_id: imported.app_id.clone(),
                sandbox_dir: imported.sandbox_dir.clone(),
                manifest: ai_ctx_manifest,
                settings: self.deps.settings.clone(),
                extra_env: combined,
            };
            sync_redactor_cell(&redactor_cell, redactor);
            let user_prompt = build_initial_ai_prompt(
                &imported,
                &report,
                &initial_reqs,
                &pre_provisioned_toolchains,
            );
            self.run_agent_loop(
                provider,
                Arc::clone(&policy),
                sandbox_ctx,
                redactor,
                build_system_prompt(&imported.app_id),
                user_prompt,
                true,
                &cancel,
            )
            .await?;

            let (reloaded, err_msg) = load_and_normalize_manifest(
                &imported.sandbox_dir,
                &imported.workspace_dir,
                &imported.app_id,
            );
            if let Some(msg) = err_msg {
                self.emit_log("manifest", redactor, &msg);
            }
            current_manifest = reloaded.map(|mut m| {
                let mut needs_save = false;
                if preserve_imported_source_meta(&mut m, &imported.source_meta) {
                    needs_save = true;
                }
                let effective_mode = policy.trust_mode();
                if interactive_plan_selected || effective_mode != OnboardingTrustMode::Strict {
                    m.declared_permissions = Some(permissions_for_trust_mode(
                        effective_mode,
                        audit_report.as_ref(),
                    ));
                    needs_save = true;
                } else if m.declared_permissions.is_none() {
                    if let Some(ref sec_report) = audit_report {
                        m.declared_permissions = Some(sec_report.recommended_permissions.clone());
                        needs_save = true;
                    }
                }
                if needs_save {
                    let _ = m.save(&imported.sandbox_dir.join("fictil.manifest.json"));
                }
                m
            });
        }

        // 5. Provision -> Setup -> Launch -> Readiness -> Self-Healing loop.
        let mut repair_rounds_used = 0u32;
        loop {
            ensure_not_cancelled(&cancel)?;

            let attempt_result = match current_manifest.clone() {
                None => Err(AttemptFailure::Repairable(RepairFailure {
                    error_summary: "No valid fictil.manifest.json exists yet. Use write_manifest to create a valid manifest whose id matches the sandbox app_id.".into(),
                    log_tail: String::new(),
                })),
                Some(manifest) => {
                    self.try_prepare_and_launch(
                        &imported,
                        &manifest,
                        &snapshot,
                        &secrets_path,
                        &app_log_path,
                        &policy,
                        &redactor_cell,
                        &mut secret_env,
                        &mut byok_env,
                        &mut byok_enabled,
                        &mut dismissed_optional_secrets,
                        redactor,
                        &cancel,
                    )
                    .await
                }
            };

            match attempt_result {
                Ok((manifest, running_handle, origin)) => {
                    // Persist approved start record and commit final snapshot before declaring Ready;
                    // clean up process if either step or cancellation fails.
                    if cancel.is_cancelled() {
                        terminate_tree_quiet(self.deps.driver.as_ref(), &running_handle.id).await;
                        return Err(AgentError::Cancelled);
                    }
                    if let Err(err) = save_approved_start(&imported.sandbox_dir, &manifest) {
                        terminate_tree_quiet(self.deps.driver.as_ref(), &running_handle.id).await;
                        return Err(err);
                    }
                    if let Err(err) = commit_snapshot_blocking(
                        snapshot.clone(),
                        manifest.clone(),
                        "Initial working setup",
                    )
                    .await
                    {
                        terminate_tree_quiet(self.deps.driver.as_ref(), &running_handle.id).await;
                        return Err(err);
                    }
                    if cancel.is_cancelled() {
                        terminate_tree_quiet(self.deps.driver.as_ref(), &running_handle.id).await;
                        return Err(AgentError::Cancelled);
                    }

                    self.emit_phase(OnboardingPhase::Ready);
                    self.emit(OnboardingEvent::Completed {
                        app_id: imported.app_id.clone(),
                        name: manifest.name.clone(),
                        origin: origin.clone(),
                        repair_rounds_used,
                    });
                    return Ok(OnboardingOutcome {
                        app_id: imported.app_id,
                        manifest,
                        running_handle,
                        origin,
                        repair_rounds_used,
                    });
                }
                Err(AttemptFailure::Fatal(err)) => return Err(err),
                Err(AttemptFailure::Repairable(failure)) => {
                    let scrubbed_err = redact_error_message(redactor, &failure.error_summary);
                    let scrubbed_log =
                        cap_tail_lines(&redactor.redact(&failure.log_tail), MAX_LLM_LOG_LINES);
                    let Some(provider) = self.deps.provider.clone() else {
                        let msg = if scrubbed_log.trim().is_empty() {
                            scrubbed_err
                        } else {
                            format!("{scrubbed_err}\n{scrubbed_log}")
                        };
                        return Err(AgentError::ToolExecution(msg));
                    };
                    if repair_rounds_used >= self.deps.config.max_repair_rounds {
                        let msg = if scrubbed_log.trim().is_empty() {
                            scrubbed_err
                        } else {
                            format!("{scrubbed_err}\n{scrubbed_log}")
                        };
                        return Err(AgentError::ToolExecution(format!(
                            "onboarding failed after {repair_rounds_used} repair round(s): {msg}"
                        )));
                    }

                    repair_rounds_used += 1;
                    self.emit_phase(OnboardingPhase::SelfHealing {
                        round: repair_rounds_used,
                        max_rounds: self.deps.config.max_repair_rounds,
                    });

                    let combined = combine_secret_env(&secret_env, &byok_env);
                    let ctx_manifest = current_manifest.clone().unwrap_or_else(|| {
                        let mut m = bootstrap.clone();
                        m.userdata_paths.clear();
                        m
                    });
                    let sandbox_ctx = SandboxContext {
                        app_id: imported.app_id.clone(),
                        sandbox_dir: imported.sandbox_dir.clone(),
                        manifest: ctx_manifest,
                        settings: self.deps.settings.clone(),
                        extra_env: combined,
                    };
                    let repair_prompt = build_repair_prompt(
                        repair_rounds_used,
                        self.deps.config.max_repair_rounds,
                        current_manifest.as_ref(),
                        &scrubbed_err,
                        &scrubbed_log,
                    );
                    sync_redactor_cell(&redactor_cell, redactor);
                    self.run_agent_loop(
                        provider,
                        Arc::clone(&policy),
                        sandbox_ctx,
                        redactor,
                        build_system_prompt(&imported.app_id),
                        repair_prompt,
                        current_manifest.is_none(),
                        &cancel,
                    )
                    .await?;

                    let (reloaded, err_msg) = load_and_normalize_manifest(
                        &imported.sandbox_dir,
                        &imported.workspace_dir,
                        &imported.app_id,
                    );
                    if let Some(msg) = err_msg {
                        self.emit_log("manifest", redactor, &msg);
                    }
                    if let Some(mut next_manifest) = reloaded {
                        let mut needs_save =
                            preserve_imported_source_meta(&mut next_manifest, &imported.source_meta);
                        let effective_mode = policy.trust_mode();
                        if interactive_plan_selected || effective_mode != OnboardingTrustMode::Strict
                        {
                            next_manifest.declared_permissions = Some(permissions_for_trust_mode(
                                effective_mode,
                                audit_report.as_ref(),
                            ));
                            needs_save = true;
                        }
                        if needs_save {
                            let _ = next_manifest
                                .save(&imported.sandbox_dir.join("fictil.manifest.json"));
                        }
                        current_manifest = Some(next_manifest);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn try_prepare_and_launch(
        &self,
        imported: &ImportResult,
        manifest: &FictilManifest,
        snapshot: &SnapshotEngine,
        secrets_path: &Path,
        app_log_path: &Path,
        policy: &Arc<ToolPolicyGate>,
        redactor_cell: &Arc<RwLock<SecretRedactor>>,
        secret_env: &mut HashMap<String, String>,
        byok_env: &mut HashMap<String, String>,
        byok_enabled: &mut bool,
        dismissed_optional_secrets: &mut HashSet<String>,
        redactor: &mut SecretRedactor,
        cancel: &CancellationToken,
    ) -> Result<(FictilManifest, RunningSandboxHandle, Option<String>), AttemptFailure> {
        // Ensure any secrets newly declared in fictil.manifest.json are collected first.
        self.ensure_secrets(
            &imported.app_id,
            secrets_path,
            &manifest.required_secrets,
            secret_env,
            byok_env,
            byok_enabled,
            dismissed_optional_secrets,
            redactor,
            cancel,
        )
        .await
        .map_err(AttemptFailure::Fatal)?;
        sync_redactor_cell(redactor_cell, redactor);

        // Security gate (static): validate manifest paths, protected env keys, and hard-deny Red
        // commands upfront before touching disk or downloading runtimes. Yellow command approvals
        // are prompted just-in-time in their actual execution phase (InstallingDeps / Launching)
        // so the progress stepper advances monotonically without false checkmarks or backwards jumps.
        validate_manifest_static_safety(
            &self.deps.root,
            &imported.sandbox_dir,
            policy.as_ref(),
            manifest,
            cancel,
        )
        .map_err(AttemptFailure::Fatal)?;

        // Keep Shadow Git excludes synced with manifest userdata_paths.
        let snap_clone = snapshot.clone();
        let manifest_clone = manifest.clone();
        tokio::task::spawn_blocking(move || snap_clone.init_or_sync(&manifest_clone))
            .await
            .map_err(|e| AttemptFailure::Fatal(AgentError::ToolExecution(format!("snapshot sync task failed: {e}"))))?
            .map_err(|e| AttemptFailure::Fatal(AgentError::ToolExecution(format!("snapshot sync failed: {e}"))))?;

        // Provision runtimes and internal compiler toolchains if enabled and requested.
        if self.deps.config.auto_install_runtimes
            && !manifest.runtimes.effective_toolchains().is_empty()
        {
            ensure_not_cancelled(cancel).map_err(AttemptFailure::Fatal)?;
            self.emit_phase(OnboardingPhase::ProvisioningRuntimes);
            let progress_sink = self.deps.event_sink.clone().map(|sink| -> ProgressSink {
                Arc::new(move |progress: ProgressEvent| {
                    sink(OnboardingEvent::RuntimeProgress { progress });
                })
            });
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AttemptFailure::Fatal(AgentError::Cancelled)),
                res = self.deps.driver.ensure_runtimes(&manifest.runtimes, progress_sink) => {
                    res.map_err(|e| AttemptFailure::Fatal(AgentError::ToolExecution(
                        redact_error_message(redactor, &format!("runtime provisioning failed: {e}"))
                    )))?;
                }
            }
        }

        let combined_secrets = combine_secret_env(secret_env, byok_env);
        let sandbox_ctx = SandboxContext {
            app_id: imported.app_id.clone(),
            sandbox_dir: imported.sandbox_dir.clone(),
            manifest: manifest.clone(),
            settings: self.deps.settings.clone(),
            extra_env: combined_secrets.clone(),
        };

        // Run setup commands (`manifest.setup`).
        if !manifest.setup.is_empty() {
            ensure_not_cancelled(cancel).map_err(AttemptFailure::Fatal)?;
            self.emit_phase(OnboardingPhase::InstallingDeps);
            let total_setup_steps = manifest.setup.len();
            for (idx, step) in manifest.setup.iter().enumerate() {
                ensure_not_cancelled(cancel).map_err(AttemptFailure::Fatal)?;
                authorize_setup_step(
                    &self.deps.root,
                    &imported.sandbox_dir,
                    policy.as_ref(),
                    step,
                    cancel,
                )
                .await
                .map_err(AttemptFailure::Fatal)?;
                let cwd = policy
                    .check_read_path(step.cwd.as_deref().unwrap_or("."))
                    .map_err(AttemptFailure::Fatal)?;
                let mut step_env = merge_command_env(&step.env, &combined_secrets);
                inject_streaming_progress_env(&step.cmd, &mut step_env);
                inject_pnpm_compat_env(&cwd, &imported.workspace_dir, &step.cmd, &mut step_env);

                let tracker = Arc::new(std::sync::Mutex::new(DepProgressTracker::for_step(
                    &cwd,
                    idx,
                    total_setup_steps,
                    &step.cmd,
                    &step.args,
                )));
                let initial_progress = tracker
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .snapshot();
                self.emit(OnboardingEvent::LogLine {
                    source: format!("setup[{idx}]"),
                    line: format!("Running: {}", initial_progress.active_command),
                });
                self.emit(OnboardingEvent::DepProgress {
                    progress: initial_progress,
                });

                let streamed_lines = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let sink_opt = self.deps.event_sink.clone();
                let line_sink: OutputLineSink = {
                    let redactor_clone = redactor.clone();
                    let tracker_clone = Arc::clone(&tracker);
                    let counter_clone = Arc::clone(&streamed_lines);
                    let last_progress_emit = Arc::new(std::sync::Mutex::new(
                        Instant::now()
                            .checked_sub(Duration::from_secs(1))
                            .unwrap_or_else(Instant::now),
                    ));
                    Arc::new(move |raw_line: &str| {
                        let safe = redactor_clone.redact(raw_line);
                        let trimmed = safe.trim();
                        if trimmed.is_empty() {
                            return;
                        }
                        counter_clone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if let Some(sink) = &sink_opt {
                            sink(OnboardingEvent::LogLine {
                                source: format!("setup[{idx}]"),
                                line: trimmed.to_string(),
                            });
                            let maybe_snap = {
                                let mut guard =
                                    tracker_clone.lock().unwrap_or_else(|p| p.into_inner());
                                if guard.ingest_line(trimmed) {
                                    let mut last = last_progress_emit
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner());
                                    if last.elapsed() >= Duration::from_millis(120)
                                        || guard.snapshot().done
                                    {
                                        *last = Instant::now();
                                        Some(guard.snapshot())
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                }
                            };
                            if let Some(progress) = maybe_snap {
                                sink(OnboardingEvent::DepProgress { progress });
                            }
                        }
                    })
                };

                let setup_timeout = if is_compiled_build_step(&step.cmd, &step.args) {
                    COMPILED_SETUP_TIMEOUT
                } else {
                    DEFAULT_SETUP_TIMEOUT
                };
                let mut step_args = step.args.clone();
                if ensure_tauri_custom_protocol_feature(
                    &cwd,
                    &imported.workspace_dir,
                    &step.cmd,
                    &mut step_args,
                ) {
                    self.emit(OnboardingEvent::LogLine {
                        source: format!("setup[{idx}]"),
                        line: "Detected Tauri release build without custom-protocol; adding --features tauri/custom-protocol so frontendDist is embedded.".into(),
                    });
                }
                let cmd_spec = CommandSpec {
                    program: PathBuf::from(&step.cmd),
                    args: step_args,
                    cwd: cwd.clone(),
                    env: step_env.clone(),
                    timeout: setup_timeout,
                    hide_window: true,
                };
                let exec_res = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(AttemptFailure::Fatal(AgentError::Cancelled)),
                    res = self.deps.driver.exec_command_streaming(&sandbox_ctx, cmd_spec, Some(line_sink.clone())) => res,
                };
                let exec_res = match exec_res {
                    Ok(output)
                        if output.exit_code != 0
                            && should_fallback_npm_registry(
                                &step.cmd,
                                &self.deps.settings,
                                &output.stdout,
                                &output.stderr,
                            ) =>
                    {
                        self.emit(OnboardingEvent::LogLine {
                            source: format!("setup[{idx}]"),
                            line: "Mirror returned HTTP 404 for package tarball/metadata; retrying with official registry https://registry.npmjs.org ...".into(),
                        });
                        let mut fallback_env = step_env.clone();
                        fallback_env.insert(
                            "NPM_CONFIG_REGISTRY".into(),
                            "https://registry.npmjs.org".into(),
                        );
                        fallback_env.insert(
                            "pnpm_config_registry".into(),
                            "https://registry.npmjs.org".into(),
                        );
                        let fallback_spec = CommandSpec {
                            program: PathBuf::from(&step.cmd),
                            args: step.args.clone(),
                            cwd: cwd.clone(),
                            env: fallback_env,
                            timeout: DEFAULT_SETUP_TIMEOUT,
                            hide_window: true,
                        };
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return Err(AttemptFailure::Fatal(AgentError::Cancelled)),
                            res = self.deps.driver.exec_command_streaming(&sandbox_ctx, fallback_spec, Some(line_sink)) => res,
                        }
                    }
                    other => other,
                };
                match exec_res {
                    Ok(output) => {
                        let combined_out = format_command_output(&output.stdout, &output.stderr);
                        let scrubbed_tail = cap_tail_lines(&redactor.redact(&combined_out), MAX_LLM_LOG_LINES);
                        if streamed_lines.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                            for line in scrubbed_tail.lines().filter(|l| !l.trim().is_empty()) {
                                self.emit(OnboardingEvent::LogLine {
                                    source: format!("setup[{idx}]"),
                                    line: line.to_string(),
                                });
                            }
                        }
                        if output.exit_code != 0 {
                            return Err(AttemptFailure::Repairable(RepairFailure {
                                error_summary: format!(
                                    "Setup step {idx} (`{}`) failed with exit code {}.",
                                    step.cmd, output.exit_code
                                ),
                                log_tail: scrubbed_tail,
                            }));
                        }
                        let final_progress = {
                            let mut guard = tracker.lock().unwrap_or_else(|p| p.into_inner());
                            guard.mark_done();
                            guard.snapshot()
                        };
                        self.emit(OnboardingEvent::DepProgress {
                            progress: final_progress,
                        });
                    }
                    Err(err) => {
                        let msg = redact_error_message(redactor, &err.to_string());
                        return Err(AttemptFailure::Repairable(RepairFailure {
                            error_summary: format!(
                                "Setup step {idx} (`{}`) failed to execute: {msg}",
                                step.cmd
                            ),
                            log_tail: String::new(),
                        }));
                    }
                }
            }
        }

        // Launch the app inside the sandbox Job Object with stdout/stderr redirected to app.log.
        ensure_not_cancelled(cancel).map_err(AttemptFailure::Fatal)?;
        self.emit_phase(OnboardingPhase::Launching);
        authorize_start_command(
            &self.deps.root,
            &imported.sandbox_dir,
            policy.as_ref(),
            manifest,
            cancel,
        )
        .await
        .map_err(AttemptFailure::Fatal)?;
        let start_cwd = policy
            .check_read_path(manifest.start.cwd.as_deref().unwrap_or("."))
            .map_err(AttemptFailure::Fatal)?;
        ensure_plain_userdata_dirs(policy.as_ref(), &manifest.userdata_paths)
            .map_err(AttemptFailure::Fatal)?;
        let launch_env = merge_command_env(&manifest.start.env, &combined_secrets);
        let allocate_port =
            manifest.kind == AppKind::Web || manifest_uses_port_placeholder(manifest);
        let launch_spec = LaunchSpec {
            program: PathBuf::from(&manifest.start.cmd),
            args: manifest.start.args.clone(),
            cwd: start_cwd,
            env: launch_env,
            hide_window: matches!(manifest.kind, AppKind::Web),
            allocate_port,
            log_file: Some(app_log_path.to_path_buf()),
        };

        // Call launch_app directly (after cancel check) so a synchronous spawn can never be dropped
        // with an orphaned Job Object handle on a tokio::select! tie.
        let handle = match self.deps.driver.launch_app(&sandbox_ctx, &launch_spec).await {
            Ok(h) => h,
            Err(err) => {
                let msg = redact_error_message(redactor, &err.to_string());
                return Err(AttemptFailure::Repairable(RepairFailure {
                    error_summary: format!("Failed to launch `{}`: {msg}", manifest.start.cmd),
                    log_tail: String::new(),
                }));
            }
        };

        if cancel.is_cancelled() {
            terminate_tree_quiet(self.deps.driver.as_ref(), &handle.id).await;
            return Err(AttemptFailure::Fatal(AgentError::Cancelled));
        }

        // Readiness probe (HTTP or visible native GUI window) raced with exit watcher & cancellation.
        let readiness_res = match &manifest.readiness {
            ReadinessSpec::Http { url, timeout_sec } => {
                let resolved_url = match resolve_readiness_url(url, handle.port) {
                    Ok(u) => u,
                    Err(err) => {
                        terminate_tree_quiet(self.deps.driver.as_ref(), &handle.id).await;
                        return Err(AttemptFailure::Repairable(RepairFailure {
                            error_summary: err,
                            log_tail: String::new(),
                        }));
                    }
                };
                let origin = derive_origin(&resolved_url);
                let dur = Duration::from_secs((*timeout_sec).max(1) as u64);
                wait_for_http_ready_with_exit_check(
                    self.deps.driver.as_ref(),
                    &handle.id,
                    &resolved_url,
                    dur,
                    cancel,
                )
                .await
                .map(|()| origin)
            }
            ReadinessSpec::Window { timeout_sec } => {
                let dur = Duration::from_secs((*timeout_sec).max(1) as u64);
                wait_for_visible_window(self.deps.driver.as_ref(), &handle.id, dur, cancel)
                    .await
                    .map(|()| None)
            }
        };

        match readiness_res {
            Ok(origin) => Ok((manifest.clone(), handle, origin)),
            Err(AgentError::Cancelled) => {
                terminate_tree_quiet(self.deps.driver.as_ref(), &handle.id).await;
                Err(AttemptFailure::Fatal(AgentError::Cancelled))
            }
            Err(err) => {
                terminate_tree_quiet(self.deps.driver.as_ref(), &handle.id).await;
                let scrubbed_err = redact_error_message(redactor, &err.to_string());
                let log_tail = read_log_tail_redacted(app_log_path, redactor, MAX_LLM_LOG_LINES);
                for line in log_tail.lines().filter(|l| !l.trim().is_empty()) {
                    self.emit(OnboardingEvent::LogLine {
                        source: "app".into(),
                        line: line.to_string(),
                    });
                }
                Err(AttemptFailure::Repairable(RepairFailure {
                    error_summary: format!("App launch readiness failed: {scrubbed_err}"),
                    log_tail,
                }))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn ensure_secrets(
        &self,
        app_id: &str,
        secrets_path: &Path,
        reqs: &[SecretRequirement],
        secret_env: &mut HashMap<String, String>,
        byok_env: &mut HashMap<String, String>,
        byok_enabled: &mut bool,
        dismissed_optional_secrets: &mut HashSet<String>,
        redactor: &mut SecretRedactor,
        cancel: &CancellationToken,
    ) -> Result<(), AgentError> {
        let mut seen = HashSet::new();
        let mut missing = Vec::new();
        for req in reqs {
            if !seen.insert(req.env.clone()) {
                continue;
            }
            if req.optional && dismissed_optional_secrets.contains(&req.env) {
                continue;
            }
            let already_set = secret_env
                .get(&req.env)
                .is_some_and(|v| !v.is_empty());
            let covered_by_byok = *byok_enabled && req.supports_byok_proxy;
            if !already_set && !covered_by_byok {
                missing.push(req.clone());
            }
        }

        if missing.is_empty() {
            return Ok(());
        }

        let Some(prompter) = self.deps.secret_prompter.clone() else {
            let required_missing: Vec<&str> = missing
                .iter()
                .filter(|r| !r.optional)
                .map(|r| r.env.as_str())
                .collect();
            if required_missing.is_empty() {
                return Ok(());
            }
            return Err(AgentError::InvalidConfig(format!(
                "missing required secret(s): {}",
                required_missing.join(", ")
            )));
        };

        self.emit_phase(OnboardingPhase::AwaitingSecrets);
        self.emit(OnboardingEvent::SecretsRequested {
            app_id: app_id.to_string(),
            requirements: missing.clone(),
        });

        let submission = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AgentError::Cancelled),
            res = prompter.request_secrets(app_id, missing.clone()) => res?,
        };

        let mut provided_keys = HashSet::new();
        for (key, value) in submission.env_values {
            let trimmed_key = key.trim();
            if trimmed_key.is_empty() || trimmed_key.contains('\0') || trimmed_key.contains('=') {
                return Err(AgentError::InvalidConfig(format!(
                    "invalid secret key name: {trimmed_key:?}"
                )));
            }
            if value.is_empty() {
                continue;
            }
            SecretStore::set_secret(secrets_path, trimmed_key, &value).map_err(|e| {
                AgentError::ToolExecution(format!("failed to persist secret {trimmed_key}: {e}"))
            })?;
            provided_keys.insert(trimmed_key.to_string());
            secret_env.insert(trimmed_key.to_string(), value);
        }

        for req in &missing {
            if req.optional
                && !provided_keys.contains(&req.env)
                && !(submission.enable_byok_proxy && req.supports_byok_proxy)
            {
                dismissed_optional_secrets.insert(req.env.clone());
            }
        }

        if submission.enable_byok_proxy {
            let Some(provisioner) = self.deps.byok_provisioner.clone() else {
                return Err(AgentError::InvalidConfig(
                    "BYOK proxy was requested but no provisioner is configured".into(),
                ));
            };
            let provisioned = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AgentError::Cancelled),
                res = provisioner.provision_byok(app_id) => res?,
            };
            for (k, v) in provisioned {
                let trimmed_key = k.trim();
                if trimmed_key.is_empty() || trimmed_key.contains('\0') || trimmed_key.contains('=') {
                    continue;
                }
                byok_env.insert(trimmed_key.to_string(), v);
            }
            *byok_enabled = true;
        }

        *redactor = build_secret_redactor(secret_env, byok_env);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_agent_loop(
        &self,
        provider: Arc<dyn LlmProvider>,
        policy: Arc<ToolPolicyGate>,
        sandbox_ctx: SandboxContext,
        redactor: &SecretRedactor,
        system_prompt: String,
        initial_user_prompt: String,
        require_manifest: bool,
        cancel: &CancellationToken,
    ) -> Result<(), AgentError> {
        let toolbox = WorkspaceToolbox::new(
            policy,
            self.deps.driver.clone(),
            sandbox_ctx,
            redactor.clone(),
        );
        let tools = toolbox.tool_definitions();
        let mut messages = vec![ChatMessage {
            role: Role::User,
            parts: vec![ContentPart::Text(initial_user_prompt)],
        }];

        let max_turns = self.deps.config.max_agent_turns.max(1);
        let nudge_turn = if max_turns >= 6 {
            Some(max_turns - 4)
        } else {
            None
        };
        let mut nudged_for_manifest = false;
        let mut hit_turn_limit = true;

        for turn in 0..max_turns {
            ensure_not_cancelled(cancel)?;

            if require_manifest
                && !toolbox.manifest_changed()
                && !nudged_for_manifest
                && nudge_turn.is_some_and(|t| turn >= t)
            {
                nudged_for_manifest = true;
                messages.push(ChatMessage {
                    role: Role::User,
                    parts: vec![ContentPart::Text(format!(
                        "[Fictil] Only {} turns remain and fictil.manifest.json has not been saved yet. Stop exploring source files or running test builds, and call write_manifest NOW (put install/build steps in manifest.setup; Fictil will run them and verify launch).",
                        max_turns.saturating_sub(turn)
                    ))],
                });
            }

            let sink_opt = self.deps.event_sink.clone();
            let sink_redactor = redactor.clone();
            let sink: StreamSink = Arc::new(move |ev| {
                if let (Some(ref out), LlmStreamEvent::TextDelta(delta)) = (&sink_opt, ev) {
                    out(OnboardingEvent::AiTextDelta {
                        delta: sink_redactor.redact(&delta),
                    });
                }
            });

            let req = LlmRequest {
                system_prompt: Some(system_prompt.clone()),
                messages: messages.clone(),
                tools: tools.clone(),
                max_tokens: None,
                temperature: Some(0.0),
            };

            let resp = provider.stream_chat(req, sink, cancel.clone()).await?;
            ensure_not_cancelled(cancel)?;

            let assistant_parts = resp.to_assistant_parts(redactor);
            if !assistant_parts.is_empty() {
                messages.push(ChatMessage {
                    role: Role::Assistant,
                    parts: assistant_parts,
                });
            }

            if resp.tool_calls.is_empty() {
                hit_turn_limit = false;
                break;
            }

            let mut result_parts = Vec::with_capacity(resp.tool_calls.len());
            for call in resp.tool_calls {
                ensure_not_cancelled(cancel)?;
                let exec_res = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(AgentError::Cancelled),
                    res = toolbox.execute(&call.name, call.arguments) => res,
                };
                let (content, is_error) = match exec_res {
                    Ok(out) => (redactor.redact(&out), false),
                    Err(AgentError::Cancelled) => return Err(AgentError::Cancelled),
                    Err(err) => (redact_error_message(redactor, &err.to_string()), true),
                };
                self.emit(OnboardingEvent::ToolActivity {
                    tool_name: call.name.clone(),
                    summary: truncate_chars(&content, MAX_TOOL_SUMMARY_CHARS),
                    is_error,
                });
                result_parts.push(ContentPart::ToolResult(ToolResult {
                    call_id: call.id,
                    name: call.name,
                    content,
                    is_error,
                }));
            }
            messages.push(ChatMessage {
                role: Role::Tool,
                parts: result_parts,
            });
        }

        // If exploration hit the turn limit (or stopped) without saving a required manifest,
        // execute one focused finalization turn exposing ONLY `write_manifest` so the model
        // cannot spend another turn searching files or probing commands.
        if require_manifest && !toolbox.manifest_changed() {
            ensure_not_cancelled(cancel)?;
            let manifest_only_tools: Vec<_> = tools
                .into_iter()
                .filter(|t| t.name == "write_manifest")
                .collect();
            if !manifest_only_tools.is_empty() {
                self.emit_log(
                    "agent",
                    redactor,
                    "Manifest not saved yet; requesting final write_manifest call before verification.",
                );
                messages.push(ChatMessage {
                    role: Role::User,
                    parts: vec![ContentPart::Text(
                        "[Fictil] FINAL TURN: fictil.manifest.json is still missing. Call `write_manifest` immediately with your complete manifest JSON (put install and build steps inside `setup`, and set `start` to the built executable or server command)."
                            .into(),
                    )],
                });
                let sink_opt = self.deps.event_sink.clone();
                let sink_redactor = redactor.clone();
                let sink: StreamSink = Arc::new(move |ev| {
                    if let (Some(ref out), LlmStreamEvent::TextDelta(delta)) = (&sink_opt, ev) {
                        out(OnboardingEvent::AiTextDelta {
                            delta: sink_redactor.redact(&delta),
                        });
                    }
                });
                let req = LlmRequest {
                    system_prompt: Some(system_prompt),
                    messages,
                    tools: manifest_only_tools,
                    max_tokens: None,
                    temperature: Some(0.0),
                };
                if let Ok(resp) = provider.stream_chat(req, sink, cancel.clone()).await {
                    ensure_not_cancelled(cancel)?;
                    for call in resp.tool_calls {
                        if call.name != "write_manifest" {
                            continue;
                        }
                        ensure_not_cancelled(cancel)?;
                        let exec_res = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return Err(AgentError::Cancelled),
                            res = toolbox.execute(&call.name, call.arguments) => res,
                        };
                        let (content, is_error) = match exec_res {
                            Ok(out) => (redactor.redact(&out), false),
                            Err(AgentError::Cancelled) => return Err(AgentError::Cancelled),
                            Err(err) => (redact_error_message(redactor, &err.to_string()), true),
                        };
                        self.emit(OnboardingEvent::ToolActivity {
                            tool_name: call.name,
                            summary: truncate_chars(&content, MAX_TOOL_SUMMARY_CHARS),
                            is_error,
                        });
                    }
                }
            }
        }

        if hit_turn_limit {
            self.emit_log(
                "agent",
                redactor,
                &format!("Reached max_agent_turns ({max_turns}); proceeding to launch verification"),
            );
        }
        Ok(())
    }

    fn emit(&self, event: OnboardingEvent) {
        if let Some(ref sink) = self.deps.event_sink {
            sink(event);
        }
    }

    fn emit_phase(&self, phase: OnboardingPhase) {
        self.emit(OnboardingEvent::PhaseChanged { phase });
    }

    fn emit_log(&self, source: &str, redactor: &SecretRedactor, raw: &str) {
        self.emit(OnboardingEvent::LogLine {
            source: source.to_string(),
            line: redactor.redact(raw),
        });
    }

    fn emit_cancelled(&self) {
        self.emit_phase(OnboardingPhase::Cancelled);
        self.emit(OnboardingEvent::Cancelled);
    }

    fn emit_terminal_error(&self, redactor: &SecretRedactor, err: &AgentError) {
        match err {
            AgentError::Cancelled => self.emit_cancelled(),
            AgentError::Unsupported { .. } => {
                // PhaseChanged(Unsupported) and CompatibilityVerdict were already emitted.
            }
            other => {
                let message = redact_error_message(redactor, &other.to_string());
                self.emit_phase(OnboardingPhase::Failed);
                self.emit(OnboardingEvent::Failed { message });
            }
        }
    }
}

struct RepairFailure {
    error_summary: String,
    log_tail: String,
}

enum AttemptFailure {
    Fatal(AgentError),
    Repairable(RepairFailure),
}

struct EventApprovalPrompter {
    inner: Arc<dyn ApprovalPrompter>,
    redactor: Arc<RwLock<SecretRedactor>>,
    event_sink: Option<OnboardingEventSink>,
}

#[async_trait]
impl ApprovalPrompter for EventApprovalPrompter {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        let redactor = self
            .redactor
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let redacted = ApprovalRequest {
            id: req.id,
            app_id: req.app_id,
            action_kind: req.action_kind,
            title_zh: redactor.redact(&req.title_zh),
            title_en: redactor.redact(&req.title_en),
            summary_zh: redactor.redact(&req.summary_zh),
            summary_en: redactor.redact(&req.summary_en),
            impact_zh: redactor.redact(&req.impact_zh),
            impact_en: redactor.redact(&req.impact_en),
            raw_command: redactor.redact(&req.raw_command),
            allow_trust_session: req.allow_trust_session,
        };
        if let Some(ref sink) = self.event_sink {
            sink(OnboardingEvent::ApprovalRequested {
                request: redacted.clone(),
            });
        }
        let decision = self.inner.request_approval(redacted).await?;
        if decision == ApprovalDecision::UpgradeToTrusted {
            if let Some(sink) = &self.event_sink {
                sink(OnboardingEvent::TrustModeSelected {
                    mode: OnboardingTrustMode::Trusted,
                });
            }
        }
        Ok(decision)
    }
}

fn sync_redactor_cell(cell: &Arc<RwLock<SecretRedactor>>, redactor: &SecretRedactor) {
    *cell.write().unwrap_or_else(|p| p.into_inner()) = redactor.clone();
}

/// Polls until a visible top-level window belonging to any PID in the sandbox job
/// appears, the sandbox process tree exits, `cancel` fires, or `timeout` expires.
pub async fn wait_for_visible_window(
    driver: &dyn SandboxDriver,
    handle_id: &SandboxHandleId,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<(), AgentError> {
    let deadline = Instant::now() + timeout;
    loop {
        ensure_not_cancelled(cancel)?;
        let pids = match driver.list_pids(handle_id).await {
            Ok(p) => p,
            Err(SandboxError::NotFound(_)) => {
                return Err(AgentError::ToolExecution(
                    "sandbox process exited before showing a visible window".into(),
                ));
            }
            Err(e) => {
                return Err(AgentError::ToolExecution(format!(
                    "failed to query sandbox PIDs: {e}"
                )));
            }
        };
        if pids.is_empty() {
            return Err(AgentError::ToolExecution(
                "sandbox process exited before showing a visible window".into(),
            ));
        }

        if has_visible_window_for_pids(&pids)? {
            return Ok(());
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(AgentError::ToolExecution(format!(
                "no visible window appeared within {timeout:?}"
            )));
        }
        let wait = READINESS_POLL_INTERVAL.min(remaining);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AgentError::Cancelled),
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

#[cfg(windows)]
fn has_visible_window_for_pids(pids: &[u32]) -> Result<bool, AgentError> {
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    };

    struct EnumCtx<'a> {
        pids: &'a HashSet<u32>,
        found: bool,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EnumCtx<'_>);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || !ctx.pids.contains(&pid) {
            return BOOL(1);
        }
        let mut class_buf = [0u16; 64];
        let class_len = GetClassNameW(hwnd, &mut class_buf);
        if class_len > 0 {
            let class_name = String::from_utf16_lossy(&class_buf[..class_len as usize]);
            if class_name.eq_ignore_ascii_case("ConsoleWindowClass") {
                return BOOL(1);
            }
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok()
            && (rect.right <= rect.left || rect.bottom <= rect.top)
        {
            return BOOL(1);
        }
        ctx.found = true;
        BOOL(0)
    }

    let pid_set: HashSet<u32> = pids.iter().copied().collect();
    let mut ctx = EnumCtx {
        pids: &pid_set,
        found: false,
    };
    // SAFETY: `ctx` outlives the synchronous `EnumWindows` call. Returning FALSE to stop
    // enumeration causes `EnumWindows` to return Err, so `ctx.found` is the source of truth.
    let _ = unsafe { EnumWindows(Some(enum_proc), LPARAM((&mut ctx as *mut EnumCtx<'_>) as isize)) };
    Ok(ctx.found)
}

#[cfg(not(windows))]
fn has_visible_window_for_pids(_pids: &[u32]) -> Result<bool, AgentError> {
    Err(AgentError::ToolExecution(
        "native window readiness probing is only supported on Windows".into(),
    ))
}

async fn wait_for_http_ready_with_exit_check(
    driver: &dyn SandboxDriver,
    handle_id: &SandboxHandleId,
    url: &str,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<(), AgentError> {
    let probe = PortBroker::wait_http_ready(url, timeout);
    let exit_watcher = async {
        loop {
            match driver.list_pids(handle_id).await {
                Ok(pids) if pids.is_empty() => return,
                Err(SandboxError::NotFound(_)) => return,
                _ => {}
            }
            tokio::time::sleep(READINESS_POLL_INTERVAL).await;
        }
    };

    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AgentError::Cancelled),
        _ = exit_watcher => Err(AgentError::ToolExecution(format!(
            "sandbox process exited before HTTP endpoint became ready at {url}"
        ))),
        res = probe => res.map_err(|e| AgentError::ToolExecution(format!("HTTP readiness failed: {e}"))),
    }
}

async fn terminate_tree_quiet(driver: &dyn SandboxDriver, handle_id: &SandboxHandleId) {
    let _ = driver.terminate_tree(handle_id).await;
}

fn ensure_not_cancelled(cancel: &CancellationToken) -> Result<(), AgentError> {
    if cancel.is_cancelled() {
        Err(AgentError::Cancelled)
    } else {
        Ok(())
    }
}

async fn commit_snapshot_blocking(
    snapshot: SnapshotEngine,
    manifest: FictilManifest,
    summary: &str,
) -> Result<(), AgentError> {
    let summary = summary.to_string();
    tokio::task::spawn_blocking(move || {
        snapshot.init_or_sync(&manifest)?;
        snapshot.commit_snapshot(&summary)?;
        Ok::<(), fictil_snapshot::SnapshotError>(())
    })
    .await
    .map_err(|e| AgentError::ToolExecution(format!("snapshot task failed: {e}")))?
    .map_err(|e| AgentError::ToolExecution(format!("snapshot commit failed: {e}")))
}

fn load_and_normalize_manifest(
    sandbox_dir: &Path,
    workspace_dir: &Path,
    app_id: &str,
) -> (Option<FictilManifest>, Option<String>) {
    let sandbox_manifest = sandbox_dir.join("fictil.manifest.json");
    let workspace_manifest = workspace_dir.join("fictil.manifest.json");

    let (path, from_workspace) = if is_safe_regular_file(&sandbox_manifest) {
        (sandbox_manifest.clone(), false)
    } else if is_safe_regular_file(&workspace_manifest) {
        (workspace_manifest, true)
    } else {
        return (None, None);
    };

    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(err) => {
            return (
                None,
                Some(format!(
                    "Ignoring unreadable fictil.manifest.json at {}: {err}",
                    path.display()
                )),
            );
        }
    };
    let mut manifest: FictilManifest = match serde_json::from_str(raw.trim_start_matches('\u{feff}')) {
        Ok(m) => m,
        Err(err) => {
            return (
                None,
                Some(format!(
                    "Ignoring invalid fictil.manifest.json at {}: {err}",
                    path.display()
                )),
            );
        }
    };

    let id_changed = manifest.id != app_id;
    if id_changed {
        manifest.id = app_id.to_string();
    }
    if let Err(err) = manifest.validate() {
        return (
            None,
            Some(format!(
                "Ignoring invalid fictil.manifest.json at {}: {err}",
                path.display()
            )),
        );
    }
    if from_workspace || id_changed {
        if let Err(err) = manifest.save(&sandbox_manifest) {
            return (
                None,
                Some(format!("Failed to persist normalized manifest: {err}")),
            );
        }
    }
    (Some(manifest), None)
}

fn resolve_pre_scan_manifest_override(
    sandbox_dir: &Path,
    workspace_dir: &Path,
    app_id: &str,
) -> Option<FictilManifest> {
    if !is_safe_regular_file(&sandbox_dir.join("fictil.manifest.json")) {
        return None;
    }
    load_and_normalize_manifest(sandbox_dir, workspace_dir, app_id).0
}

fn is_safe_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !is_reparse_or_symlink(&m) && m.is_file())
        .unwrap_or(false)
}

const DEFAULT_USERDATA_PATHS: &[&str] = &["data", "*.sqlite", "*.db"];

fn bootstrap_manifest(imported: &ImportResult, kind: AppKind) -> FictilManifest {
    let readiness = match kind {
        AppKind::Web | AppKind::Service => ReadinessSpec::Http {
            url: "http://127.0.0.1:{{PORT}}/".into(),
            timeout_sec: 45,
        },
        AppKind::NativeGui | AppKind::Cli => ReadinessSpec::Window { timeout_sec: 30 },
    };
    FictilManifest {
        schema: "https://fictil.dev/schemas/manifest-v1.json".into(),
        schema_version: 1,
        id: imported.app_id.clone(),
        name: imported.name.clone(),
        kind,
        app_mode: Default::default(),
        runtimes: RuntimeSpec::default(),
        required_secrets: vec![],
        setup: vec![],
        start: ManifestCommand {
            cmd: "placeholder".into(),
            args: vec![],
            cwd: Some(".".into()),
            env: BTreeMap::new(),
        },
        build: None,
        services: vec![],
        routes: vec![],
        readiness,
        window: WindowSpec {
            width: 1180,
            height: 780,
            title: imported.name.clone(),
        },
        widget: None,
        declared_permissions: None,
        triggers: vec![],
        shutdown: None,
        userdata_paths: DEFAULT_USERDATA_PATHS.iter().map(|s| (*s).into()).collect(),
        source: imported.source_meta.clone(),
    }
}

fn validate_manifest_static_safety(
    root: &FictilRoot,
    sandbox_dir: &Path,
    policy: &ToolPolicyGate,
    manifest: &FictilManifest,
    cancel: &CancellationToken,
) -> Result<(), AgentError> {
    // Reject manifests attempting to override sandbox-protected environment variables.
    for (idx, step) in manifest.setup.iter().enumerate() {
        for key in step.env.keys() {
            if is_protected_manifest_env_key(key) {
                return Err(AgentError::PolicyDenied(format!(
                    "manifest setup[{idx}].env must not set protected environment variable {key:?}"
                )));
            }
        }
    }
    for key in manifest.start.env.keys() {
        if is_protected_manifest_env_key(key) {
            return Err(AgentError::PolicyDenied(format!(
                "manifest start.env must not set protected environment variable {key:?}"
            )));
        }
    }

    if let Some(cwd) = &manifest.start.cwd {
        policy.check_read_path(cwd)?;
    }
    for step in &manifest.setup {
        ensure_not_cancelled(cancel)?;
        if let Some(cwd) = &step.cwd {
            policy.check_read_path(cwd)?;
        }
        let trusted_stem = resolve_trusted_runtime_stem(root, sandbox_dir, &step.cmd);
        let classify_cmd = trusted_stem.as_deref().unwrap_or(step.cmd.as_str());
        if let PolicyDecision::Deny { reason } = policy.classify_command(classify_cmd, &step.args) {
            return Err(AgentError::PolicyDenied(format!(
                "manifest setup command denied by policy: {reason}"
            )));
        }
    }

    ensure_not_cancelled(cancel)?;
    let start_trusted_stem = resolve_trusted_runtime_stem(root, sandbox_dir, &manifest.start.cmd);
    let start_classify_cmd = start_trusted_stem
        .as_deref()
        .unwrap_or(manifest.start.cmd.as_str());
    if let PolicyDecision::Deny { reason } =
        policy.classify_command(start_classify_cmd, &manifest.start.args)
    {
        return Err(AgentError::PolicyDenied(format!(
            "manifest start command denied by policy: {reason}"
        )));
    }
    Ok(())
}

async fn authorize_setup_step(
    root: &FictilRoot,
    sandbox_dir: &Path,
    policy: &ToolPolicyGate,
    step: &fictil_core::ManifestCommand,
    cancel: &CancellationToken,
) -> Result<(), AgentError> {
    let trusted_stem = resolve_trusted_runtime_stem(root, sandbox_dir, &step.cmd);
    let classify_cmd = trusted_stem.as_deref().unwrap_or(step.cmd.as_str());
    match policy.classify_command(classify_cmd, &step.args) {
        PolicyDecision::Allow => Ok(()),
        PolicyDecision::Deny { reason } => Err(AgentError::PolicyDenied(format!(
            "manifest setup command denied by policy: {reason}"
        ))),
        PolicyDecision::RequireApproval(mut req) => {
            if classify_cmd != step.cmd {
                req.raw_command = format_display_command(&step.cmd, &step.args);
            }
            request_approval_cancellable(policy, req, cancel).await
        }
    }
}

async fn authorize_start_command(
    root: &FictilRoot,
    sandbox_dir: &Path,
    policy: &ToolPolicyGate,
    manifest: &FictilManifest,
    cancel: &CancellationToken,
) -> Result<(), AgentError> {
    let start_trusted_stem = resolve_trusted_runtime_stem(root, sandbox_dir, &manifest.start.cmd);
    let start_classify_cmd = start_trusted_stem
        .as_deref()
        .unwrap_or(manifest.start.cmd.as_str());
    match policy.classify_command(start_classify_cmd, &manifest.start.args) {
        PolicyDecision::Allow => Ok(()),
        PolicyDecision::Deny { reason } => Err(AgentError::PolicyDenied(format!(
            "manifest start command denied by policy: {reason}"
        ))),
        PolicyDecision::RequireApproval(mut req) => {
            let start_cwd_rel = manifest.start.cwd.as_deref().unwrap_or(".");
            let exempt_safe_start = req.action_kind == "command_exec"
                && start_trusted_stem.as_deref().is_some_and(|stem| {
                    is_safe_manifest_start_command(
                        policy,
                        stem,
                        start_cwd_rel,
                        &manifest.start.args,
                    )
                });
            if !exempt_safe_start {
                if start_classify_cmd != manifest.start.cmd {
                    req.raw_command =
                        format_display_command(&manifest.start.cmd, &manifest.start.args);
                }
                request_approval_cancellable(policy, req, cancel).await?;
            }
            Ok(())
        }
    }
}

fn format_display_command(cmd: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    for token in std::iter::once(cmd).chain(args.iter().map(String::as_str)) {
        if token.is_empty() || token.chars().any(char::is_whitespace) {
            parts.push(format!("\"{}\"", token.replace('"', "\\\"")));
        } else {
            parts.push(token.to_string());
        }
    }
    parts.join(" ")
}

async fn request_approval_cancellable(
    policy: &ToolPolicyGate,
    req: ApprovalRequest,
    cancel: &CancellationToken,
) -> Result<(), AgentError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AgentError::Cancelled),
        res = policy.request_approval(req) => res,
    }
}

/// Returns the normalized lowercase runtime stem (`python`, `python3`, `pythonw`,
/// `node`, `pnpm`, `npm`, `npx`, `uv`, `git`) when `cmd` is either a bare command
/// name or a canonical non-reparse executable residing in Fictil's managed
/// `runtimes/`, `store/uv-python/`, or on the host `PATH` (never inside `sandbox_dir`).
pub fn resolve_trusted_runtime_stem(
    root: &FictilRoot,
    sandbox_dir: &Path,
    cmd: &str,
) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let has_path_sep = trimmed.contains('/') || trimmed.contains('\\');
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let base_lower = base.trim_end_matches(|c: char| c == ' ' || c == '.').to_ascii_lowercase();
    let stem = base_lower
        .strip_suffix(".exe")
        .or_else(|| base_lower.strip_suffix(".com"))
        .unwrap_or(&base_lower)
        .to_string();

    if !has_path_sep {
        return Some(stem);
    }

    if !matches!(
        stem.as_str(),
        "python"
            | "python3"
            | "pythonw"
            | "node"
            | "pnpm"
            | "npm"
            | "npx"
            | "uv"
            | "git"
            | "go"
            | "cargo"
            | "rustc"
            | "rustup"
            | "cmake"
            | "ninja"
            | "dotnet"
            | "clang"
            | "clang++"
            | "gcc"
            | "g++"
            | "sccache"
    ) {
        return None;
    }

    let cmd_path = Path::new(trimmed);
    if !cmd_path.is_file() {
        return None;
    }
    let meta = fs::symlink_metadata(cmd_path).ok()?;
    if is_reparse_or_symlink(&meta) {
        return None;
    }
    let canon_cmd = fs::canonicalize(cmd_path).ok()?;
    let canon_sandbox = fs::canonicalize(sandbox_dir).ok()?;
    if canon_cmd.starts_with(&canon_sandbox) {
        return None;
    }
    if let Ok(canon_runtimes) = fs::canonicalize(root.runtimes_dir()) {
        if canon_cmd.starts_with(&canon_runtimes) {
            return Some(stem);
        }
    }
    if let Ok(canon_uv_python) = fs::canonicalize(root.store_dir().join("uv-python")) {
        if canon_cmd.starts_with(&canon_uv_python) {
            return Some(stem);
        }
    }
    if let Ok(canon_cargo) = fs::canonicalize(root.store_dir().join("cargo")) {
        if canon_cmd.starts_with(&canon_cargo) {
            return Some(stem);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join(base);
            if candidate.is_file() {
                if let Ok(canon_candidate) = fs::canonicalize(&candidate) {
                    if canon_candidate == canon_cmd {
                        return Some(stem);
                    }
                }
            }
        }
    }
    None
}

pub fn is_safe_manifest_start_command(
    policy: &ToolPolicyGate,
    stem: &str,
    start_cwd_rel: &str,
    args: &[String],
) -> bool {
    matches!(stem, "python" | "python3")
        && is_safe_static_http_server(policy, start_cwd_rel, args)
}

/// Ensures plain, non-glob, directory-like relative entries in `manifest.userdata_paths`
/// exist inside `workspace_dir` before launching the app (for example `"data"` when a
/// backend checks `os.path.exists(FLATNOTES_PATH)` at startup).
///
/// Glob patterns (`*.sqlite`), file-like entries whose final segment contains `.`
/// (`notes.db`, `.env`), invalid/escaping paths, and pre-existing files/symlinks are
/// safely skipped.
pub fn ensure_plain_userdata_dirs(
    policy: &ToolPolicyGate,
    userdata_paths: &[String],
) -> Result<(), AgentError> {
    for raw in userdata_paths {
        let trimmed = raw.trim().trim_end_matches(['/', '\\']);
        if trimmed.is_empty()
            || trimmed == "."
            || trimmed.contains(['*', '?', '[', ']'])
        {
            continue;
        }
        let segments: Vec<&str> = trimmed
            .split(['/', '\\'])
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        let Some(last) = segments.last() else {
            continue;
        };
        if last.contains('.') {
            continue;
        }
        let clean_rel = segments.join("/");
        let Ok(resolved) = policy.check_write_path(&clean_rel) else {
            continue;
        };
        match fs::symlink_metadata(&resolved) {
            Ok(_) => continue,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(&resolved).map_err(|e| {
                    AgentError::ToolExecution(format!(
                        "failed to create userdata directory '{clean_rel}': {e}"
                    ))
                })?;
            }
            Err(err) => {
                return Err(AgentError::ToolExecution(format!(
                    "failed to inspect userdata directory '{clean_rel}': {err}"
                )));
            }
        }
    }
    Ok(())
}

/// Only permits Python's static-only `-m http.server` with optional port/`{{PORT}}`,
/// optional `--bind`/`-b` restricted to `127.0.0.1` or `localhost`, and optional
/// `--directory`/`-d` verified inside `workspace_dir` via `ToolPolicyGate::check_read_path`.
fn is_safe_static_http_server(
    policy: &ToolPolicyGate,
    start_cwd_rel: &str,
    args: &[String],
) -> bool {
    if args.len() < 2 || args[0] != "-m" || !args[1].eq_ignore_ascii_case("http.server") {
        return false;
    }

    let mut seen_port = false;
    let mut idx = 2usize;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if matches!(arg, "--bind" | "-b") {
            let Some(host) = args.get(idx + 1).map(String::as_str) else {
                return false;
            };
            if !is_loopback_bind_host(host) {
                return false;
            }
            idx += 2;
        } else if let Some(host) = arg.strip_prefix("--bind=") {
            if !is_loopback_bind_host(host) {
                return false;
            }
            idx += 1;
        } else if matches!(arg, "--directory" | "-d") {
            let Some(dir) = args.get(idx + 1).map(String::as_str) else {
                return false;
            };
            if !is_safe_workspace_dir(policy, start_cwd_rel, dir) {
                return false;
            }
            idx += 2;
        } else if let Some(dir) = arg.strip_prefix("--directory=") {
            if !is_safe_workspace_dir(policy, start_cwd_rel, dir) {
                return false;
            }
            idx += 1;
        } else if !seen_port && is_valid_http_server_port_arg(arg) {
            seen_port = true;
            idx += 1;
        } else {
            return false;
        }
    }
    true
}

fn is_loopback_bind_host(host: &str) -> bool {
    host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost")
}

fn is_valid_http_server_port_arg(arg: &str) -> bool {
    if arg == "{{PORT}}" {
        return true;
    }
    !arg.is_empty()
        && arg.bytes().all(|b| b.is_ascii_digit())
        && arg.parse::<u16>().is_ok_and(|p| p >= 1)
}

fn is_safe_workspace_dir(policy: &ToolPolicyGate, start_cwd_rel: &str, dir: &str) -> bool {
    let rel = join_workspace_rel(start_cwd_rel, dir);
    policy
        .check_read_path(&rel)
        .is_ok_and(|abs| abs.is_dir())
}

fn join_workspace_rel(cwd_rel: &str, entry: &str) -> String {
    let cwd = cwd_rel.trim().replace('\\', "/");
    let cwd = cwd.trim_start_matches("./").trim_end_matches('/');
    let entry = entry.replace('\\', "/");
    if cwd.is_empty() || cwd == "." {
        entry
    } else {
        format!("{cwd}/{entry}")
    }
}

fn manifest_uses_port_placeholder(manifest: &FictilManifest) -> bool {
    if manifest.start.args.iter().any(|a| a.contains("{{PORT}}")) {
        return true;
    }
    if manifest.start.env.values().any(|v| v.contains("{{PORT}}")) {
        return true;
    }
    matches!(&manifest.readiness, ReadinessSpec::Http { url, .. } if url.contains("{{PORT}}"))
}

fn resolve_readiness_url(template: &str, allocated_port: Option<u16>) -> Result<String, String> {
    if template.contains("{{PORT}}") {
        let Some(port) = allocated_port else {
            return Err(format!(
                "readiness URL {template:?} references {{{{PORT}}}} but no loopback port was allocated"
            ));
        };
        Ok(template.replace("{{PORT}}", &port.to_string()))
    } else {
        Ok(template.to_string())
    }
}

fn derive_origin(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let origin = match parsed.port() {
        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
        None => format!("{}://{host}", parsed.scheme()),
    };
    Some(origin)
}

fn build_secret_redactor(
    secret_env: &HashMap<String, String>,
    byok_env: &HashMap<String, String>,
) -> SecretRedactor {
    let mut values: Vec<String> = secret_env.values().cloned().collect();
    for (k, v) in byok_env {
        let upper = k.to_ascii_uppercase();
        if upper.ends_with("_URL") || upper.ends_with("_HOST") || upper.ends_with("_PORT") {
            continue;
        }
        values.push(v.clone());
    }
    SecretRedactor::new(values)
}

fn combine_secret_env(
    secret_env: &HashMap<String, String>,
    byok_env: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut combined = secret_env.clone();
    for (k, v) in byok_env {
        let existing_ci = combined
            .keys()
            .find(|ek| ek.eq_ignore_ascii_case(k))
            .cloned();
        if let Some(old_k) = existing_ci {
            combined.remove(&old_k);
        }
        combined.insert(k.clone(), v.clone());
    }
    combined
}

fn merge_command_env(
    cmd_env: &BTreeMap<String, String>,
    secret_overrides: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut env = HashMap::new();
    for (k, v) in cmd_env {
        if is_protected_manifest_env_key(k) {
            continue;
        }
        if secret_overrides.keys().any(|sk| sk.eq_ignore_ascii_case(k)) {
            continue;
        }
        env.insert(k.clone(), v.clone());
    }
    env
}

/// Curated recipes and built-in templates ship author-verified `requiredSecrets`
/// lists; do not block onboarding on maintainer-only `.env.example` keys such as
/// `LOCIZE_API_KEY` (Omni-Tools) or optional secondary providers (NextChat).
fn select_initial_secret_requirements(
    manifest: Option<&FictilManifest>,
    detected_secrets: &[SecretRequirement],
) -> Vec<SecretRequirement> {
    match manifest {
        Some(m) if matches!(m.source.source_type.as_str(), "recipe" | "template") => {
            m.required_secrets.clone()
        }
        Some(m) => {
            let mut reqs = detected_secrets.to_vec();
            merge_secret_requirements(&mut reqs, &m.required_secrets);
            reqs
        }
        None => detected_secrets.to_vec(),
    }
}

fn should_fallback_npm_registry(
    cmd: &str,
    settings: &Settings,
    stdout: &str,
    stderr: &str,
) -> bool {
    let stem = cmd
        .trim()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = stem
        .strip_suffix(".exe")
        .or_else(|| stem.strip_suffix(".cmd"))
        .unwrap_or(&stem);
    if !matches!(stem, "pnpm" | "npm") {
        return false;
    }
    let using_mirror = match settings.mirror_preset {
        fictil_core::MirrorPreset::China => true,
        fictil_core::MirrorPreset::Custom => settings
            .mirror_config
            .npm_registry
            .as_deref()
            .map(str::trim)
            .is_some_and(|r| !r.is_empty() && !r.contains("registry.npmjs.org")),
        fictil_core::MirrorPreset::Global => false,
    };
    if !using_mirror {
        return false;
    }
    let combined = format!("{stdout}\n{stderr}");
    combined.contains("ERR_PNPM_TARBALL_HTTP_STATUS")
        || combined.contains("ERR_PNPM_FETCH_404")
        || combined.contains("returned HTTP 404")
        || combined.contains("E404")
}

fn inject_streaming_progress_env(cmd: &str, env: &mut HashMap<String, String>) {
    let stem = Path::new(cmd.trim())
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(cmd)
        .to_ascii_lowercase();
    let has_ci = |map: &HashMap<String, String>, key: &str| {
        map.keys().any(|k| k.eq_ignore_ascii_case(key))
    };
    if !has_ci(env, "NO_COLOR") {
        env.insert("NO_COLOR".into(), "1".into());
    }
    match stem.as_str() {
        "pnpm" => {
            if !has_ci(env, "npm_config_reporter") {
                env.insert("npm_config_reporter".into(), "append-only".into());
            }
            if !has_ci(env, "pnpm_config_reporter") {
                env.insert("pnpm_config_reporter".into(), "append-only".into());
            }
            if !has_ci(env, "CI") {
                env.insert("CI".into(), "true".into());
            }
        }
        "uv" | "pip" | "pip3" | "python" | "python3" => {
            if !has_ci(env, "PYTHONUNBUFFERED") {
                env.insert("PYTHONUNBUFFERED".into(), "1".into());
            }
        }
        _ => {}
    }
}

/// Injects `shamefully-hoist=true` for `pnpm` commands running inside npm/yarn repositories
/// (even if a stale `pnpm-lock.yaml` exists from an earlier failed attempt), unless `.npmrc`
/// or `env` explicitly configures `shamefully-hoist` or `node-linker`.
pub(crate) fn inject_pnpm_compat_env(
    cwd: &Path,
    workspace_dir: &Path,
    cmd: &str,
    env: &mut HashMap<String, String>,
) {
    let stem = Path::new(cmd.trim())
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(cmd)
        .to_ascii_lowercase();
    if stem != "pnpm" {
        return;
    }
    let has_ci = |key: &str| env.keys().any(|k| k.eq_ignore_ascii_case(key));
    if has_ci("pnpm_config_shamefully_hoist")
        || has_ci("npm_config_shamefully_hoist")
        || has_ci("pnpm_config_node_linker")
        || has_ci("npm_config_node_linker")
    {
        return;
    }

    let canon_ws = fs::canonicalize(workspace_dir).unwrap_or_else(|_| workspace_dir.to_path_buf());
    let canon_cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    if !canon_cwd.starts_with(&canon_ws) {
        return;
    }

    let mut cur: &Path = &canon_cwd;
    let mut found_npm_or_yarn_lock = false;
    loop {
        if npmrc_configures_hoisting_or_linker(&cur.join(".npmrc")) {
            return;
        }
        if cur.join("package-lock.json").is_file() || cur.join("yarn.lock").is_file() {
            found_npm_or_yarn_lock = true;
        }
        if cur == canon_ws {
            break;
        }
        match cur.parent() {
            Some(parent) if parent.starts_with(&canon_ws) => cur = parent,
            _ => break,
        }
    }

    if found_npm_or_yarn_lock {
        env.insert("pnpm_config_shamefully_hoist".into(), "true".into());
        env.insert("npm_config_shamefully_hoist".into(), "true".into());
    }
}

fn npmrc_configures_hoisting_or_linker(path: &Path) -> bool {
    if !is_safe_regular_file(path) {
        return false;
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    for line in raw.trim_start_matches('\u{feff}').lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let key = trimmed
            .split_once('=')
            .map(|(k, _)| k)
            .unwrap_or(trimmed)
            .trim()
            .to_ascii_lowercase();
        if key == "shamefully-hoist" || key == "node-linker" {
            return true;
        }
    }
    false
}

fn merge_secret_requirements(target: &mut Vec<SecretRequirement>, extras: &[SecretRequirement]) {
    let mut seen: HashSet<String> = target.iter().map(|s| s.env.clone()).collect();
    for req in extras {
        if seen.insert(req.env.clone()) {
            target.push(req.clone());
        }
    }
}

fn format_command_output(stdout: &str, stderr: &str) -> String {
    match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout.to_string(),
        (true, false) => stderr.to_string(),
        (false, false) => format!("{stdout}\n{stderr}"),
    }
}

fn read_log_tail_redacted(path: &Path, redactor: &SecretRedactor, max_lines: usize) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let Ok(meta) = file.metadata() else {
        return String::new();
    };
    let file_len = meta.len();
    let skip_partial_first_line = file_len > MAX_LOG_READ_BYTES;
    if skip_partial_first_line {
        let offset = file_len - MAX_LOG_READ_BYTES;
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return String::new();
        }
    }
    let mut buf = Vec::new();
    if file.take(MAX_LOG_READ_BYTES).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let slice = if skip_partial_first_line {
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            &buf[pos + 1..]
        } else {
            return OVERSIZED_LOG_LINE_PLACEHOLDER.to_string();
        }
    } else {
        &buf[..]
    };
    let raw = fictil_sandbox::decode_console_bytes(slice);
    // Always redact BEFORE stripping ANSI or capping lines/bytes so secrets crossing truncation bounds never leak.
    let redacted = redactor.redact(&raw);
    let cleaned = strip_ansi_escapes(&redacted);
    cap_tail_lines(&cleaned, max_lines)
}

fn cap_tail_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    let mut tail = lines[start..].join("\n");
    if tail.len() > MAX_LOG_TAIL_BYTES {
        let mut cut = tail.len() - MAX_LOG_TAIL_BYTES;
        while cut < tail.len() && !tail.is_char_boundary(cut) {
            cut += 1;
        }
        tail = tail[cut..].to_string();
    }
    tail
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let prefix: String = s.chars().take(max_chars).collect();
    format!("{prefix}...")
}

fn build_runtime_spec_from_scan(required_toolchains: &[String]) -> RuntimeSpec {
    let mut spec = RuntimeSpec::default();
    for raw in required_toolchains {
        let id = raw.trim().to_ascii_lowercase();
        match id.as_str() {
            "node" | "pnpm" => {
                if spec.node.is_none() {
                    spec.node = Some("22".into());
                }
            }
            "uv" | "python" => {
                if spec.python.is_none() {
                    spec.python = Some("3.12".into());
                }
            }
            // Skip proprietary license-gated `msvc` during unattended pre-scan provisioning;
            // if already installed by the user it is automatically picked up via EnvBuilder.
            "msvc" | "" => {}
            other => {
                spec.toolchains.insert(other.to_string(), "latest".into());
            }
        }
    }
    spec
}

pub fn is_compiled_build_step(cmd: &str, args: &[String]) -> bool {
    let stem = Path::new(cmd.trim())
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(cmd)
        .to_ascii_lowercase();
    if matches!(
        stem.as_str(),
        "cargo" | "rustc" | "go" | "cmake" | "ninja" | "dotnet" | "clang" | "clang++" | "gcc" | "g++"
    ) {
        return true;
    }
    args.iter()
        .any(|a| a.to_ascii_lowercase().contains("tauri") || a.to_ascii_lowercase().contains("wails"))
}

/// Ensures an AI-authored `fictil.manifest.json` never erases the authoritative
/// `source.type` / `source.url` captured when the user imported the project.
fn preserve_imported_source_meta(
    manifest: &mut FictilManifest,
    imported_source: &fictil_core::SourceMeta,
) -> bool {
    let imported_has_url = imported_source
        .url
        .as_deref()
        .map(str::trim)
        .is_some_and(|u| !u.is_empty());
    let manifest_has_url = manifest
        .source
        .url
        .as_deref()
        .map(str::trim)
        .is_some_and(|u| !u.is_empty());
    if imported_has_url && manifest.source.url != imported_source.url {
        manifest.source = imported_source.clone();
        return true;
    }
    if !manifest_has_url
        && !imported_source.source_type.trim().is_empty()
        && manifest.source.source_type != imported_source.source_type
    {
        manifest.source = imported_source.clone();
        return true;
    }
    false
}

/// For direct `cargo build --release` commands inside a Tauri repository, ensures
/// `--features tauri/custom-protocol` is passed when `custom-protocol` is not already
/// specified so Tauri embeds `frontendDist` instead of trying to connect to `devUrl`.
pub fn ensure_tauri_custom_protocol_feature(
    cwd: &Path,
    workspace_dir: &Path,
    cmd: &str,
    args: &mut Vec<String>,
) -> bool {
    let stem = Path::new(cmd.trim())
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(cmd)
        .to_ascii_lowercase();
    if stem != "cargo" {
        return false;
    }
    if args.first().map(String::as_str) != Some("build") {
        return false;
    }
    if !args.iter().any(|a| a == "--release" || a == "-r") {
        return false;
    }
    if args.iter().any(|a| a.contains("custom-protocol")) {
        return false;
    }
    let has_tauri_conf = is_safe_regular_file(&cwd.join("tauri.conf.json"))
        || is_safe_regular_file(&cwd.join("src-tauri").join("tauri.conf.json"))
        || is_safe_regular_file(&workspace_dir.join("src-tauri").join("tauri.conf.json"));
    if !has_tauri_conf {
        return false;
    }
    let insert_pos = args
        .iter()
        .position(|a| a == "--")
        .unwrap_or(args.len());
    args.insert(insert_pos, "tauri/custom-protocol".into());
    args.insert(insert_pos, "--features".into());
    true
}

pub fn permissions_for_trust_mode(
    mode: OnboardingTrustMode,
    audit: Option<&SecurityAuditReport>,
) -> DeclaredPermissions {
    match mode {
        OnboardingTrustMode::Trusted => DeclaredPermissions {
            isolation_level: IsolationLevel::UserlandCompat,
            network_policy: NetworkPolicy::Full,
            allowed_domains: Vec::new(),
            capabilities: CapabilitySet::default(),
            file_associations: Vec::new(),
            oauth_schemes: Vec::new(),
        },
        OnboardingTrustMode::Standard | OnboardingTrustMode::Strict => audit
            .map(|r| r.recommended_permissions.clone())
            .unwrap_or(DeclaredPermissions {
                isolation_level: IsolationLevel::AppContainer,
                network_policy: NetworkPolicy::Offline,
                allowed_domains: Vec::new(),
                capabilities: CapabilitySet::default(),
                file_associations: Vec::new(),
                oauth_schemes: Vec::new(),
            }),
    }
}

pub fn recommend_install_plan(
    imported: &ImportResult,
    report: &ScanReport,
    audit: Option<&SecurityAuditReport>,
    has_existing_manifest: bool,
    workspace_bytes: u64,
) -> PreInstallPlan {
    let source_type = imported.source_meta.source_type.trim().to_ascii_lowercase();
    let is_local = matches!(source_type.as_str(), "local" | "local_dir");
    let risk_level = audit
        .map(|a| a.risk_level)
        .unwrap_or(AuditRiskLevel::Green);
    let requires_admin = audit.is_some_and(|a| a.requires_admin_manifest);

    let (recommended_mode, reason_zh, reason_en) = if risk_level == AuditRiskLevel::Red || requires_admin {
        (
            OnboardingTrustMode::Strict,
            "检测到高风险特征或管理员提权声明，推荐「严格模式」逐项确认并强隔离运行；如确认为可信项目可手动切换。".to_string(),
            "High-risk indicators or administrator elevation markers were detected. Strict mode is recommended; switch manually only if you trust this source.".to_string(),
        )
    } else if risk_level == AuditRiskLevel::Yellow {
        if is_local {
            (
                OnboardingTrustMode::Standard,
                "检测到本地项目的构建脚本或常规注意项，推荐「标准模式」托管装配；如果是你自己开发的项目，可直接切换为「信任模式」免打扰极速装配。".to_string(),
                "Detected build scripts or advisory items in this local folder. Standard mode is recommended; switch to Trusted mode for unattended setup if this is your own project.".to_string(),
            )
        } else {
            (
                OnboardingTrustMode::Strict,
                "外部项目包含自动安装脚本或统计遥测特征，推荐「严格模式」审慎装配与隔离；确认安全后可切换为「标准模式」或「信任模式」。".to_string(),
                "This external project contains lifecycle scripts or telemetry signals. Strict mode is recommended unless you trust the author.".to_string(),
            )
        }
    } else if is_local {
        (
            OnboardingTrustMode::Standard,
            "静态安全体检通过，推荐「标准模式」（自动放行常规构建命令 + 强隔离运行）；若是你自己的本地项目，可直接选择「信任模式」全自动装配。".to_string(),
            "Static security audit passed. Standard mode is recommended; choose Trusted mode for unattended setup if this is your own local project.".to_string(),
        )
    } else {
        (
            OnboardingTrustMode::Standard,
            "静态安全体检通过，未发现高风险脚本或遥测，推荐「标准模式」托管装配并按推荐白名单隔离运行。".to_string(),
            "Static security audit passed with no high-risk scripts or telemetry. Standard mode is recommended for managed setup and isolated runtime.".to_string(),
        )
    };

    PreInstallPlan {
        app_id: imported.app_id.clone(),
        app_name: imported.name.clone(),
        source_type: imported.source_meta.source_type.clone(),
        workspace_bytes,
        has_existing_manifest,
        required_toolchains: report.required_toolchains.clone(),
        recommended_mode,
        reason_zh,
        reason_en,
        scan_report: report.clone(),
        security_audit: audit.cloned(),
    }
}

fn compute_bounded_dir_bytes(root: &Path) -> u64 {
    const MAX_ENTRIES: usize = 8000;
    let mut stack = vec![root.to_path_buf()];
    let mut total = 0u64;
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES {
                return total;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn build_system_prompt(app_id: &str) -> String {
    format!(
        "You are Fictil's zero-config onboarding engineer. Configure, build, and repair the imported app inside the isolated Windows x64 sandbox so it launches cleanly.\n\
         Rules:\n\
         - Be fast and decisive: read ONLY key config/build files (`package.json`, `Cargo.toml`, `src-tauri/tauri.conf.json`, `pyproject.toml`, `go.mod`, `CMakeLists.txt`, etc.), then call `write_manifest` promptly (aim for <= 5 turns) with id \"{app_id}\".\n\
         - Do NOT exhaust turns auditing unrelated app source files or running long installs/compiles inside `run_command` — put install & build steps inside `manifest.setup` and let Fictil execute them with live progress and a 30-minute build timeout. If setup or launch fails, Fictil automatically provides the exact error logs in self-healing.\n\
         - Preserve every existing entry in userdataPaths when updating a manifest; for a new manifest, include workspace-relative persistent data patterns such as {DEFAULT_USERDATA_PATHS:?}. Fictil automatically redirects `APPDATA`, `LOCALAPPDATA`, `USERPROFILE`, `HOME`, and `XDG_*` into `<sandbox>/userdata/` — NEVER run commands probing `$env:APPDATA`, `%APPDATA%`, or `$env:USERPROFILE` (blocked by policy).\n\
         - Declare all needed managed runtimes/compilers in manifest.runtimes (use runtimes.node / runtimes.python and/or runtimes.toolchains with IDs from: \"node\", \"uv\", \"go\", \"rust\", \"cmake\", \"ninja\", \"llvm-mingw\", \"msvc\", \"dotnet\").\n\
         - Detected managed runtimes/toolchains (and host/portable MSVC + Windows SDK when available) are already wired onto PATH/INCLUDE/LIB inside the sandbox. Use `list_files` and `read_file` to inspect files, and call `node`, `pnpm`, `uv`, `cargo`, `rustc`, `rustup`, `go`, `cmake`, `dotnet` directly as single commands instead of probing the filesystem with `powershell -Command \"a; b; c\"`.\n\
         - For web apps, bind strictly to 127.0.0.1 and use {{{{PORT}}}} in start.args and readiness.url.\n\
         - For compiled projects (Go, Rust, Tauri, Wails, C/C++ CMake, .NET): put build steps in manifest.setup and output the final Windows .exe INSIDE the workspace directory (note: CARGO_TARGET_DIR defaults to a temp dir outside workspace, so for Rust/Tauri pass `--target-dir ./target` or `--target-dir ./src-tauri/target`, and for Go pass `-o ./bin/app.exe`), then set start.cmd to that workspace-relative .exe path with kind \"native_gui\" and readiness `{{\"type\":\"window\",\"timeoutSec\":45}}` (or kind \"web\" with 127.0.0.1:{{{{PORT}}}} for HTTP servers).\n\
         - For Tauri v2 projects on Windows: in `manifest.setup`, run frontend install (`pnpm install`), frontend build (`pnpm build`), and release Rust build (`cargo build --release --features tauri/custom-protocol --manifest-path src-tauri/Cargo.toml --target-dir ./src-tauri/target` — `--features tauri/custom-protocol` is REQUIRED so Tauri embeds `frontendDist` instead of opening `devUrl` localhost:1420). Determine the exact `.exe` filename from `mainBinaryName` in `src-tauri/tauri.conf.json` (or `[package].name` in `src-tauri/Cargo.toml`), e.g. `./src-tauri/target/release/<binary>.exe`, and set `start.cmd` to that path with `kind: \"native_gui\"`.\n\
         - Never read, write, or ask for secret/.env values; reference only environment variable names in requiredSecrets.\n\
         - Make minimal, surgical edits via patch_file/write_file and do not leave background server processes running."
    )
}

fn build_initial_ai_prompt(
    imported: &ImportResult,
    report: &ScanReport,
    reqs: &[SecretRequirement],
    pre_provisioned_toolchains: &[String],
) -> String {
    let secret_names: Vec<&str> = reqs.iter().map(|r| r.env.as_str()).collect();
    let report_json = serde_json::to_string_pretty(report).unwrap_or_default();
    let provisioned_note = if pre_provisioned_toolchains.is_empty() {
        String::new()
    } else {
        format!(
            "\nPre-provisioned managed runtimes/toolchains already available on PATH: {:?} (no need to probe `.cargo`/`.rustup`/toolchain folders via PowerShell).",
            pre_provisioned_toolchains
        )
    };
    format!(
        "App name: {}\nApp ID: {}\nScan report:\n{}{}\nConfigured secret env var names (values are hidden and injected at runtime): {:?}\n\
         Recommended userdataPaths for persistent data: {:?}\n\
         Inspect the workspace, install/configure minimal files if needed, and save a valid fictil.manifest.json via write_manifest.",
        imported.name,
        imported.app_id,
        report_json,
        provisioned_note,
        secret_names,
        DEFAULT_USERDATA_PATHS
    )
}

fn build_repair_prompt(
    round: u32,
    max_rounds: u32,
    manifest: Option<&FictilManifest>,
    scrubbed_error: &str,
    scrubbed_log_tail: &str,
) -> String {
    let manifest_block = manifest
        .and_then(|m| serde_json::to_string_pretty(m).ok())
        .unwrap_or_else(|| "<missing>".into());
    let log_section = if scrubbed_log_tail.trim().is_empty() {
        String::new()
    } else {
        format!(
            "\n\nLog tail (redacted, <= {MAX_LLM_LOG_LINES} lines):\n{scrubbed_log_tail}"
        )
    };
    format!(
        "Self-healing repair round {round}/{max_rounds}.\n\
         Current fictil.manifest.json:\n{manifest_block}\n\n\
         Error summary (redacted):\n{scrubbed_error}{log_section}\n\n\
         Diagnose and fix the root cause with minimal changes using the workspace tools. Do not start long-running servers directly; Fictil will relaunch and verify readiness after you finish."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_log_tail_redacted_omits_oversized_single_line_secret() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("app.log");
        let secret = "sk-oversized-single-line-secret-999999";
        let mut content = vec![b'A'; (MAX_LOG_READ_BYTES as usize) + 64];
        content.extend_from_slice(secret.as_bytes());
        fs::write(&log_path, content).unwrap();

        let redactor = SecretRedactor::new([secret.to_string()]);
        let tail = read_log_tail_redacted(&log_path, &redactor, 50);
        assert_eq!(tail, OVERSIZED_LOG_LINE_PLACEHOLDER);
        assert!(!tail.contains(secret));
        assert!(!tail.contains("999999"));
    }

    #[test]
    fn inject_pnpm_compat_env_hoists_npm_and_yarn_repos_even_with_stale_pnpm_lock() {
        // (a) package-lock.json + stale pnpm-lock.yaml -> injects both hoist flags.
        {
            let tmp = tempfile::tempdir().unwrap();
            let ws = tmp.path().join("workspace");
            fs::create_dir_all(&ws).unwrap();
            fs::write(ws.join("package-lock.json"), "{}").unwrap();
            fs::write(ws.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();

            let mut env = HashMap::new();
            inject_pnpm_compat_env(&ws, &ws, "pnpm", &mut env);
            assert_eq!(
                env.get("pnpm_config_shamefully_hoist").map(String::as_str),
                Some("true")
            );
            assert_eq!(
                env.get("npm_config_shamefully_hoist").map(String::as_str),
                Some("true")
            );

            // Non-pnpm command stays untouched.
            let mut npm_env = HashMap::new();
            inject_pnpm_compat_env(&ws, &ws, "npm", &mut npm_env);
            assert!(npm_env.is_empty());
        }

        // (b) yarn.lock in workspace root when cwd is a subdir -> injects both.
        {
            let tmp = tempfile::tempdir().unwrap();
            let ws = tmp.path().join("workspace");
            let sub = ws.join("client");
            fs::create_dir_all(&sub).unwrap();
            fs::write(ws.join("yarn.lock"), "").unwrap();

            let mut env = HashMap::new();
            inject_pnpm_compat_env(&sub, &ws, "pnpm.cmd", &mut env);
            assert_eq!(
                env.get("pnpm_config_shamefully_hoist").map(String::as_str),
                Some("true")
            );
            assert_eq!(
                env.get("npm_config_shamefully_hoist").map(String::as_str),
                Some("true")
            );
        }

        // (c) pure pnpm-lock.yaml only -> leaves unset.
        {
            let tmp = tempfile::tempdir().unwrap();
            let ws = tmp.path().join("workspace");
            fs::create_dir_all(&ws).unwrap();
            fs::write(ws.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();

            let mut env = HashMap::new();
            inject_pnpm_compat_env(&ws, &ws, "pnpm", &mut env);
            assert!(env.is_empty());
        }

        // (d) explicit .npmrc configuration (case-insensitive, non-comment) or env override -> leaves unset.
        {
            let tmp = tempfile::tempdir().unwrap();
            let ws = tmp.path().join("workspace");
            fs::create_dir_all(&ws).unwrap();
            fs::write(ws.join("package-lock.json"), "{}").unwrap();

            // Comments only must NOT suppress injection.
            fs::write(
                ws.join(".npmrc"),
                "\u{feff}# shamefully-hoist=false\n; node-linker=isolated\n",
            )
            .unwrap();
            let mut env_comments = HashMap::new();
            inject_pnpm_compat_env(&ws, &ws, "pnpm", &mut env_comments);
            assert_eq!(
                env_comments
                    .get("pnpm_config_shamefully_hoist")
                    .map(String::as_str),
                Some("true")
            );

            // Active shamefully-hoist=false suppresses injection.
            fs::write(ws.join(".npmrc"), "SHAMEFULLY-HOIST=false\n").unwrap();
            let mut env_sh = HashMap::new();
            inject_pnpm_compat_env(&ws, &ws, "pnpm", &mut env_sh);
            assert!(env_sh.is_empty());

            // Active node-linker=isolated suppresses injection.
            fs::write(ws.join(".npmrc"), "Node-Linker = isolated\n").unwrap();
            let mut env_nl = HashMap::new();
            inject_pnpm_compat_env(&ws, &ws, "pnpm", &mut env_nl);
            assert!(env_nl.is_empty());

            // Explicit env override suppresses injection even without .npmrc.
            fs::remove_file(ws.join(".npmrc")).unwrap();
            let mut env_override = HashMap::new();
            env_override.insert("PNPM_CONFIG_NODE_LINKER".into(), "isolated".into());
            inject_pnpm_compat_env(&ws, &ws, "pnpm", &mut env_override);
            assert!(!env_override.contains_key("pnpm_config_shamefully_hoist"));
            assert!(!env_override.contains_key("npm_config_shamefully_hoist"));
        }
    }

    #[test]
    fn valid_sandbox_manifest_overrides_unsupported_workspace_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let sandbox_dir = tmp.path().join("sandbox");
        let workspace_dir = sandbox_dir.join("workspace");
        fs::create_dir_all(&workspace_dir).unwrap();
        fs::write(
            workspace_dir.join("pom.xml"),
            "<project><modelVersion>4.0.0</modelVersion></project>\n",
        )
        .unwrap();

        let report = scan_workspace(&workspace_dir).unwrap();
        assert!(
            matches!(report.verdict, CompatibilityVerdict::Unsupported { .. }),
            "expected pom.xml workspace to scan as Unsupported, got {:?}",
            report.verdict
        );

        // Absent sandbox manifest returns None even if workspace/fictil.manifest.json exists.
        let valid_manifest = FictilManifest::sample_web("override-app", "Override App");
        let manifest_json = serde_json::to_string_pretty(&valid_manifest).unwrap();
        fs::write(workspace_dir.join("fictil.manifest.json"), &manifest_json).unwrap();
        assert!(resolve_pre_scan_manifest_override(&sandbox_dir, &workspace_dir, "override-app").is_none());

        // Invalid sandbox manifest returns None.
        fs::write(sandbox_dir.join("fictil.manifest.json"), "{not-valid-json").unwrap();
        assert!(resolve_pre_scan_manifest_override(&sandbox_dir, &workspace_dir, "override-app").is_none());

        // Valid (BOM-prefixed) sandbox manifest returns Some(manifest).
        fs::write(
            sandbox_dir.join("fictil.manifest.json"),
            format!("\u{feff}{manifest_json}"),
        )
        .unwrap();
        let resolved =
            resolve_pre_scan_manifest_override(&sandbox_dir, &workspace_dir, "override-app")
                .expect("valid sandbox manifest should override unsupported scan");
        assert_eq!(resolved.id, "override-app");
        assert_eq!(resolved.kind, AppKind::Web);
    }

    #[test]
    fn ensure_plain_userdata_dirs_creates_safe_dirs_and_skips_globs_files_and_escapes() {
        struct NoopPrompter;
        #[async_trait::async_trait]
        impl crate::policy::ApprovalPrompter for NoopPrompter {
            async fn request_approval(
                &self,
                req: crate::policy::ApprovalRequest,
            ) -> Result<crate::policy::ApprovalDecision, AgentError> {
                Err(AgentError::ApprovalDenied(req.raw_command))
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let sandbox_dir = tmp.path().join("sandbox");
        let workspace_dir = sandbox_dir.join("workspace");
        fs::create_dir_all(&workspace_dir).unwrap();
        fs::write(workspace_dir.join("existing_file"), "keep").unwrap();

        let policy = ToolPolicyGate::new(
            sandbox_dir.clone(),
            "test-app".into(),
            Arc::new(NoopPrompter),
        );
        let paths: Vec<String> = [
            "data",
            "storage/notes/",
            "./uploads",
            "*.sqlite",
            "data/*.db",
            "notes.db",
            "nested/config.json",
            ".hidden",
            "existing_file",
            "../outside",
            ".fictil/secret",
            "",
            ".",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        ensure_plain_userdata_dirs(&policy, &paths).expect("should succeed cleanly");
        // Calling a second time must remain idempotent.
        ensure_plain_userdata_dirs(&policy, &paths).expect("idempotent second call");

        assert!(workspace_dir.join("data").is_dir());
        assert!(workspace_dir.join("storage").join("notes").is_dir());
        assert!(workspace_dir.join("uploads").is_dir());
        assert!(!workspace_dir.join("notes.db").exists());
        assert!(!workspace_dir.join("nested").exists());
        assert!(!workspace_dir.join(".hidden").exists());
        assert!(workspace_dir.join("existing_file").is_file());
        assert!(!sandbox_dir.join("outside").exists());
        assert!(!workspace_dir.join(".fictil").exists());
    }

    #[test]
    fn should_fallback_npm_registry_only_for_mirror_404_on_npm_or_pnpm() {
        let china = Settings {
            mirror_preset: fictil_core::MirrorPreset::China,
            ..Settings::default()
        };
        let global = Settings {
            mirror_preset: fictil_core::MirrorPreset::Global,
            ..Settings::default()
        };
        let custom_mirror = Settings {
            mirror_preset: fictil_core::MirrorPreset::Custom,
            mirror_config: fictil_core::MirrorConfig {
                npm_registry: Some("https://registry.npmmirror.com".into()),
                ..fictil_core::MirrorConfig::default()
            },
            ..Settings::default()
        };
        let custom_official = Settings {
            mirror_preset: fictil_core::MirrorPreset::Custom,
            mirror_config: fictil_core::MirrorConfig {
                npm_registry: Some("https://registry.npmjs.org".into()),
                ..fictil_core::MirrorConfig::default()
            },
            ..Settings::default()
        };

        let err_404 = "ERR_PNPM_TARBALL_HTTP_STATUS  GET https://registry.npmmirror.com/@mermaid-js/mermaid-max/-/mermaid-max-13.0.0.tgz: returned HTTP 404";
        assert!(should_fallback_npm_registry("pnpm", &china, "", err_404));
        assert!(should_fallback_npm_registry("pnpm.exe", &china, err_404, ""));
        assert!(should_fallback_npm_registry("npm.cmd", &custom_mirror, "", "npm error code E404"));
        assert!(!should_fallback_npm_registry("pnpm", &global, "", err_404));
        assert!(!should_fallback_npm_registry("pnpm", &custom_official, "", err_404));
        assert!(!should_fallback_npm_registry("uv", &china, "", err_404));
        assert!(!should_fallback_npm_registry("pnpm", &china, "", "ERR_PNPM_OTHER_PM_EXPECTED"));
    }

    #[test]
    fn select_initial_secret_requirements_trusts_recipe_and_template_manifests() {
        let detected = vec![SecretRequirement {
            env: "LOCIZE_API_KEY".into(),
            label: "LOCIZE_API_KEY".into(),
            optional: false,
            supports_byok_proxy: false,
            byok_base_url_env: None,
        }];

        let mut recipe_manifest = FictilManifest::sample_web("omni", "Omni-Tools");
        recipe_manifest.source.source_type = "recipe".into();
        recipe_manifest.required_secrets.clear();
        assert!(
            select_initial_secret_requirements(Some(&recipe_manifest), &detected).is_empty(),
            "curated recipe should not inherit maintainer-only .env.example secrets"
        );

        let mut git_manifest = FictilManifest::sample_web("custom-git", "Custom Git");
        git_manifest.source.source_type = "git".into();
        git_manifest.required_secrets.clear();
        let merged = select_initial_secret_requirements(Some(&git_manifest), &detected);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].env, "LOCIZE_API_KEY");
    }

    #[test]
    fn recommend_install_plan_and_permissions_follow_risk_and_source() {
        let make_imported = |source_type: &str| ImportResult {
            app_id: "demo-app".into(),
            name: "Demo".into(),
            sandbox_dir: PathBuf::from("D:/tmp/demo"),
            workspace_dir: PathBuf::from("D:/tmp/demo/workspace"),
            source_meta: fictil_core::SourceMeta {
                source_type: source_type.into(),
                url: None,
                imported_at: "2027-01-02T00:00:00Z".into(),
            },
        };
        let scan = ScanReport {
            verdict: CompatibilityVerdict::Supported {
                tier: crate::scanner::SupportTier::Tier2Compiled,
                detected_stack: vec!["Tauri".into(), "Rust".into()],
                suggested_kind: AppKind::NativeGui,
                has_existing_manifest: false,
            },
            detected_secrets: vec![],
            key_files: vec!["src-tauri/Cargo.toml".into()],
            required_toolchains: vec!["node".into(), "rust".into()],
        };
        let make_audit = |risk: AuditRiskLevel, admin: bool| SecurityAuditReport {
            risk_level: risk,
            summary_zh: "ok".into(),
            summary_en: "ok".into(),
            findings: vec![],
            detected_domains: vec![],
            recommended_permissions: DeclaredPermissions {
                isolation_level: IsolationLevel::AppContainer,
                network_policy: NetworkPolicy::Allowlist,
                allowed_domains: vec!["api.example.com".into()],
                capabilities: CapabilitySet::default(),
                file_associations: vec![],
                oauth_schemes: vec![],
            },
            requires_admin_manifest: admin,
            scanned_files: 3,
        };

        // Green local -> Standard recommended.
        let green_local = recommend_install_plan(
            &make_imported("local"),
            &scan,
            Some(&make_audit(AuditRiskLevel::Green, false)),
            false,
            1024,
        );
        assert_eq!(green_local.recommended_mode, OnboardingTrustMode::Standard);

        // Yellow local -> Standard (user can 1-click Trusted).
        let yellow_local = recommend_install_plan(
            &make_imported("local_dir"),
            &scan,
            Some(&make_audit(AuditRiskLevel::Yellow, false)),
            false,
            1024,
        );
        assert_eq!(yellow_local.recommended_mode, OnboardingTrustMode::Standard);

        // Yellow external git -> Strict recommended.
        let yellow_git = recommend_install_plan(
            &make_imported("git"),
            &scan,
            Some(&make_audit(AuditRiskLevel::Yellow, false)),
            false,
            1024,
        );
        assert_eq!(yellow_git.recommended_mode, OnboardingTrustMode::Strict);

        // Red or admin manifest -> Strict recommended even for local.
        let red_local = recommend_install_plan(
            &make_imported("local"),
            &scan,
            Some(&make_audit(AuditRiskLevel::Red, false)),
            false,
            1024,
        );
        assert_eq!(red_local.recommended_mode, OnboardingTrustMode::Strict);

        // Trusted mode yields L1 UserlandCompat + Full networking; Standard/Strict keep AppContainer + audit policy.
        let audit_sample = make_audit(AuditRiskLevel::Green, false);
        let trusted_perms =
            permissions_for_trust_mode(OnboardingTrustMode::Trusted, Some(&audit_sample));
        assert_eq!(trusted_perms.isolation_level, IsolationLevel::UserlandCompat);
        assert_eq!(trusted_perms.network_policy, NetworkPolicy::Full);

        let standard_perms =
            permissions_for_trust_mode(OnboardingTrustMode::Standard, Some(&audit_sample));
        assert_eq!(standard_perms.isolation_level, IsolationLevel::AppContainer);
        assert_eq!(standard_perms.network_policy, NetworkPolicy::Allowlist);
        assert_eq!(standard_perms.allowed_domains, vec!["api.example.com"]);
    }

    #[test]
    fn ensure_tauri_custom_protocol_feature_appends_only_when_missing_in_tauri_release() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        let tauri_dir = ws.join("src-tauri");
        fs::create_dir_all(&tauri_dir).unwrap();
        fs::write(tauri_dir.join("tauri.conf.json"), "{}").unwrap();

        let mut args = vec![
            "build".into(),
            "--release".into(),
            "--manifest-path".into(),
            "src-tauri/Cargo.toml".into(),
        ];
        assert!(ensure_tauri_custom_protocol_feature(&ws, &ws, "cargo", &mut args));
        assert!(args.windows(2).any(|w| w == ["--features", "tauri/custom-protocol"]));

        // Idempotent when already present.
        assert!(!ensure_tauri_custom_protocol_feature(&ws, &ws, "cargo", &mut args));

        // Debug builds stay untouched.
        let mut debug_args = vec!["build".into()];
        assert!(!ensure_tauri_custom_protocol_feature(&ws, &ws, "cargo", &mut debug_args));
    }

    #[test]
    fn preserve_imported_source_meta_restores_local_path_when_ai_overwrites_it() {
        let mut manifest = FictilManifest::sample_web("local-app", "Local App");
        manifest.source = fictil_core::SourceMeta {
            source_type: "workspace".into(),
            url: None,
            imported_at: "2026-02-01T00:00:00Z".into(),
        };
        let imported = fictil_core::SourceMeta {
            source_type: "local".into(),
            url: Some("D:\\projects\\Littora".into()),
            imported_at: "2027-01-02T10:00:00Z".into(),
        };

        assert!(preserve_imported_source_meta(&mut manifest, &imported));
        assert_eq!(manifest.source.source_type, "local");
        assert_eq!(manifest.source.url.as_deref(), Some("D:\\projects\\Littora"));

        // Second call is idempotent when already matching.
        assert!(!preserve_imported_source_meta(&mut manifest, &imported));
    }
}
