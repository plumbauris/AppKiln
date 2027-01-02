use crate::supervisor::ManagedAppSupervisor;
use async_trait::async_trait;
use fictil_agent::{
    AgentError, ApprovalDecision, ApprovalPrompter, ApprovalRequest, ByokProxyProvisioner,
    DepProgressSnapshot, InstallPlanDecision, InstallPlanPrompter, OnboardingConfig,
    OnboardingDeps, OnboardingEvent, OnboardingEventSink, OnboardingOrchestrator, OnboardingPhase,
    OnboardingTrustMode, PreInstallPlan, ScanReport, SecretPrompter, SecretSubmission,
    SecurityAuditReport,
};
use fictil_core::{FictilManifest, FictilRoot, SecretRequirement, Settings};
use fictil_sandbox::WinUserlandSandbox;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_JOB_LOGS: usize = 500;

#[derive(Clone, Debug, Serialize)]
pub struct OnboardingJobSnapshot {
    pub job_id: String,
    pub app_id: String,
    pub phase: OnboardingPhase,
    pub logs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<ScanReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security_audit: Option<SecurityAuditReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_install_plan: Option<PreInstallPlan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trust_mode: Option<OnboardingTrustMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_approval: Option<ApprovalRequest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_secrets: Option<Vec<SecretRequirement>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dep_progress: Option<DepProgressSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

struct JobEntry {
    job_id: String,
    app_id: String,
    phase: OnboardingPhase,
    logs: VecDeque<String>,
    compatibility: Option<ScanReport>,
    security_audit: Option<SecurityAuditReport>,
    pending_install_plan: Option<PreInstallPlan>,
    install_plan_tx: Option<oneshot::Sender<InstallPlanDecision>>,
    trust_mode: Option<OnboardingTrustMode>,
    pending_approval: Option<ApprovalRequest>,
    approval_tx: Option<oneshot::Sender<ApprovalDecision>>,
    pending_secrets: Option<Vec<SecretRequirement>>,
    secrets_tx: Option<oneshot::Sender<SecretSubmission>>,
    dep_progress: Option<DepProgressSnapshot>,
    last_runtime_dl_mb: HashMap<String, u64>,
    error: Option<String>,
    origin: Option<String>,
    cancel: CancellationToken,
    finished: bool,
    created_seq: u64,
    done_tx: watch::Sender<bool>,
    done_rx: watch::Receiver<bool>,
}

impl JobEntry {
    fn snapshot(&self) -> OnboardingJobSnapshot {
        OnboardingJobSnapshot {
            job_id: self.job_id.clone(),
            app_id: self.app_id.clone(),
            phase: self.phase.clone(),
            logs: self.logs.iter().cloned().collect(),
            compatibility: self.compatibility.clone(),
            security_audit: self.security_audit.clone(),
            pending_install_plan: self.pending_install_plan.clone(),
            trust_mode: self.trust_mode,
            pending_approval: self.pending_approval.clone(),
            pending_secrets: self.pending_secrets.clone(),
            dep_progress: self.dep_progress.clone(),
            error: self.error.clone(),
            origin: self.origin.clone(),
        }
    }

    fn push_log(&mut self, line: String) {
        if self.logs.len() >= MAX_JOB_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(line);
    }
}

pub type SettingsProvider = Arc<dyn Fn() -> Settings + Send + Sync>;
pub type OnReadyCallback =
    Arc<dyn Fn(&FictilRoot, &FictilManifest, Option<&SecurityAuditReport>) + Send + Sync>;

pub struct StartJobParams {
    pub root: FictilRoot,
    pub settings: Settings,
    pub settings_provider: SettingsProvider,
    pub driver: Arc<WinUserlandSandbox>,
    pub git_exe: PathBuf,
    pub provider: Option<Arc<dyn fictil_agent::LlmProvider>>,
    pub imported: fictil_agent::ImportResult,
    pub supervisor: Arc<ManagedAppSupervisor>,
    pub on_ready: OnReadyCallback,
    pub await_install_plan: bool,
    pub initial_trust_mode: Option<OnboardingTrustMode>,
}

#[derive(Clone, Default)]
pub struct OnboardingJobManager {
    jobs: Arc<StdMutex<HashMap<String, JobEntry>>>,
    next_seq: Arc<AtomicU64>,
}

impl OnboardingJobManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_active_jobs(&self) -> bool {
        self.jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .any(|entry| !entry.finished)
    }

    pub fn has_active_job_for_app(&self, app_id: &str) -> bool {
        self.jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .any(|entry| !entry.finished && entry.app_id == app_id)
    }

    pub fn latest_job_for_app(&self, app_id: &str) -> Option<OnboardingJobSnapshot> {
        self.jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .filter(|entry| entry.app_id == app_id)
            .max_by_key(|entry| entry.created_seq)
            .map(JobEntry::snapshot)
    }

    pub fn list_active_jobs(&self) -> Vec<OnboardingJobSnapshot> {
        let mut out: Vec<OnboardingJobSnapshot> = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .filter(|entry| !entry.finished)
            .map(JobEntry::snapshot)
            .collect();
        out.sort_by(|a, b| a.job_id.cmp(&b.job_id));
        out
    }

    #[cfg(test)]
    pub(crate) fn insert_active_job_for_test(&self, job_id: &str, app_id: &str) {
        let (done_tx, done_rx) = watch::channel(false);
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        jobs.insert(
            job_id.to_string(),
            JobEntry {
                job_id: job_id.to_string(),
                app_id: app_id.to_string(),
                phase: OnboardingPhase::Scanning,
                logs: VecDeque::new(),
                compatibility: None,
                security_audit: None,
                pending_install_plan: None,
                install_plan_tx: None,
                trust_mode: None,
                pending_approval: None,
                approval_tx: None,
                pending_secrets: None,
                secrets_tx: None,
                dep_progress: None,
                last_runtime_dl_mb: HashMap::new(),
                error: None,
                origin: None,
                cancel: CancellationToken::new(),
                finished: false,
                created_seq: self.next_seq.fetch_add(1, Ordering::Relaxed) + 1,
                done_tx,
                done_rx,
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn insert_failed_job_for_test(&self, job_id: &str, app_id: &str, error: &str) {
        let (done_tx, done_rx) = watch::channel(true);
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        jobs.insert(
            job_id.to_string(),
            JobEntry {
                job_id: job_id.to_string(),
                app_id: app_id.to_string(),
                phase: OnboardingPhase::Failed,
                logs: VecDeque::new(),
                compatibility: None,
                security_audit: None,
                pending_install_plan: None,
                install_plan_tx: None,
                trust_mode: None,
                pending_approval: None,
                approval_tx: None,
                pending_secrets: None,
                secrets_tx: None,
                dep_progress: None,
                last_runtime_dl_mb: HashMap::new(),
                error: Some(error.to_string()),
                origin: None,
                cancel: CancellationToken::new(),
                finished: true,
                created_seq: self.next_seq.fetch_add(1, Ordering::Relaxed) + 1,
                done_tx,
                done_rx,
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn remove_job_for_test(&self, job_id: &str) {
        self.jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(job_id);
    }

    pub fn get_job(&self, job_id: &str) -> Option<OnboardingJobSnapshot> {
        self.jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(job_id)
            .map(JobEntry::snapshot)
    }

    pub fn start_job(&self, params: StartJobParams) -> String {
        self.start_job_inner(params, false)
            .expect("unconditional start_job never fails")
    }

    pub fn start_job_if_no_active_for_app(
        &self,
        params: StartJobParams,
    ) -> Result<String, String> {
        self.start_job_inner(params, true)
    }

    fn start_job_inner(
        &self,
        params: StartJobParams,
        reject_if_active_for_app: bool,
    ) -> Result<String, String> {
        let job_id = Uuid::new_v4().to_string();
        let app_id = params.imported.app_id.clone();
        let cancel = CancellationToken::new();
        let (done_tx, done_rx) = watch::channel(false);

        {
            let mut jobs = self
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if reject_if_active_for_app
                && jobs
                    .values()
                    .any(|entry| !entry.finished && entry.app_id == app_id)
            {
                return Err(format!(
                    "an onboarding job is already running for app '{app_id}'"
                ));
            }
            jobs.insert(
                job_id.clone(),
                JobEntry {
                    job_id: job_id.clone(),
                    app_id: app_id.clone(),
                    phase: OnboardingPhase::Scanning,
                    logs: VecDeque::new(),
                    compatibility: None,
                    security_audit: None,
                    pending_install_plan: None,
                    install_plan_tx: None,
                    trust_mode: params.initial_trust_mode,
                    pending_approval: None,
                    approval_tx: None,
                    pending_secrets: None,
                    secrets_tx: None,
                    dep_progress: None,
                    last_runtime_dl_mb: HashMap::new(),
                    error: None,
                    origin: None,
                    cancel: cancel.clone(),
                    finished: false,
                    created_seq: self.next_seq.fetch_add(1, Ordering::Relaxed) + 1,
                    done_tx,
                    done_rx,
                },
            );
        }

        let manager = self.clone();
        let task_job_id = job_id.clone();
        let task_app_id = app_id.clone();
        let task_cancel = cancel.clone();

        tokio::spawn(async move {
            let approval_prompter = Arc::new(JobApprovalPrompter {
                manager: manager.clone(),
                job_id: task_job_id.clone(),
                cancel: task_cancel.clone(),
            });
            let secret_prompter = Arc::new(JobSecretPrompter {
                manager: manager.clone(),
                job_id: task_job_id.clone(),
                cancel: task_cancel.clone(),
            });
            let byok_provisioner = Arc::new(JobByokProvisioner {
                root: params.root.clone(),
                settings_provider: Arc::clone(&params.settings_provider),
                supervisor: Arc::clone(&params.supervisor),
            });

            let sink_manager = manager.clone();
            let sink_job_id = task_job_id.clone();
            let sink_app_id = task_app_id.clone();
            let sink_supervisor = Arc::clone(&params.supervisor);
            let sink_root = params.root.clone();
            let event_sink: OnboardingEventSink = Arc::new(move |event| {
                handle_onboarding_event(
                    &sink_manager,
                    &sink_job_id,
                    &sink_app_id,
                    &sink_supervisor,
                    &sink_root,
                    event,
                );
            });

            let mut orchestrator = OnboardingOrchestrator::new(OnboardingDeps {
                root: params.root.clone(),
                settings: params.settings,
                driver: params.driver.clone(),
                git_exe: params.git_exe,
                provider: params.provider,
                approval_prompter,
                secret_prompter: Some(secret_prompter),
                byok_provisioner: Some(byok_provisioner),
                config: OnboardingConfig::default(),
                event_sink: Some(event_sink),
            });
            if let Some(mode) = params.initial_trust_mode {
                orchestrator = orchestrator.with_trust_mode(mode);
            }
            if params.await_install_plan {
                let install_plan_prompter = Arc::new(JobInstallPlanPrompter {
                    manager: manager.clone(),
                    job_id: task_job_id.clone(),
                    cancel: task_cancel.clone(),
                });
                orchestrator = orchestrator.with_install_plan_prompter(install_plan_prompter);
            }

            let result = orchestrator.run_imported(params.imported, task_cancel.clone()).await;

            match result {
                Ok(outcome) => {
                    if task_cancel.is_cancelled() || params.supervisor.is_shutting_down() {
                        let _ = fictil_sandbox::SandboxDriver::terminate_tree(
                            params.driver.as_ref(),
                            &outcome.running_handle.id,
                        )
                        .await;
                        manager.finish_cancelled(&task_job_id);
                        return;
                    }

                    match params
                        .supervisor
                        .adopt_running(
                            outcome.app_id.clone(),
                            outcome.manifest.kind,
                            Arc::clone(&params.driver) as Arc<dyn fictil_sandbox::SandboxDriver>,
                            outcome.running_handle,
                        )
                        .await
                    {
                        Ok(origin) => {
                            if task_cancel.is_cancelled() || params.supervisor.is_shutting_down() {
                                let _ = params.supervisor.stop_app(&outcome.app_id).await;
                                manager.finish_cancelled(&task_job_id);
                                return;
                            }
                            let audit_snapshot = manager
                                .get_job(&task_job_id)
                                .and_then(|snap| snap.security_audit);
                            (params.on_ready)(
                                &params.root,
                                &outcome.manifest,
                                audit_snapshot.as_ref(),
                            );
                            if !manager.finish_ready_if_active(&task_job_id, origin) {
                                let _ = params.supervisor.stop_app(&outcome.app_id).await;
                                manager.finish_cancelled(&task_job_id);
                            }
                        }
                        Err(err) => {
                            if task_cancel.is_cancelled() || params.supervisor.is_shutting_down() {
                                manager.finish_cancelled(&task_job_id);
                            } else {
                                let scrubbed =
                                    params.supervisor.redact_text(&params.root, &task_app_id, &err);
                                manager.finish_failed(&task_job_id, scrubbed);
                            }
                        }
                    }
                }
                Err(AgentError::Cancelled) => {
                    manager.finish_cancelled(&task_job_id);
                }
                Err(AgentError::Unsupported {
                    reason_en,
                    reason_zh,
                    ..
                }) => {
                    let msg = format!("{reason_zh} / {reason_en}");
                    manager.finish_unsupported(&task_job_id, msg);
                }
                Err(err) => {
                    let scrubbed =
                        params
                            .supervisor
                            .redact_text(&params.root, &task_app_id, &err.to_string());
                    manager.finish_failed(&task_job_id, scrubbed);
                }
            }
        });

        Ok(job_id)
    }

    pub fn respond_approval(
        &self,
        job_id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), String> {
        let tx = {
            let mut jobs = self
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let entry = jobs
                .get_mut(job_id)
                .ok_or_else(|| format!("onboarding job not found: {job_id}"))?;
            let Some(pending) = entry.pending_approval.as_ref() else {
                return Err(format!("onboarding job '{job_id}' has no pending approval"));
            };
            if pending.id != approval_id {
                return Err(format!(
                    "approval_id mismatch: expected '{}', got '{approval_id}'",
                    pending.id
                ));
            }
            entry.pending_approval = None;
            entry
                .approval_tx
                .take()
                .ok_or_else(|| format!("approval channel already consumed for job '{job_id}'"))?
        };
        tx.send(decision)
            .map_err(|_| format!("onboarding job '{job_id}' is no longer waiting for approval"))
    }

    pub fn submit_install_plan(
        &self,
        job_id: &str,
        decision: InstallPlanDecision,
    ) -> Result<(), String> {
        let tx = {
            let mut jobs = self
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let entry = jobs
                .get_mut(job_id)
                .ok_or_else(|| format!("onboarding job not found: {job_id}"))?;
            if entry.pending_install_plan.is_none() || entry.install_plan_tx.is_none() {
                return Err(format!(
                    "onboarding job '{job_id}' is not currently awaiting pre-install confirmation"
                ));
            }
            entry.pending_install_plan = None;
            entry.trust_mode = Some(decision.mode);
            entry
                .install_plan_tx
                .take()
                .ok_or_else(|| format!("install plan channel already consumed for job '{job_id}'"))?
        };
        tx.send(decision)
            .map_err(|_| format!("onboarding job '{job_id}' is no longer waiting for install plan"))
    }

    pub fn can_submit_secrets(&self, app_id: &str, job_id: Option<&str>) -> Result<bool, String> {
        let jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(target_job_id) = job_id {
            let entry = jobs
                .get(target_job_id)
                .ok_or_else(|| format!("onboarding job not found: {target_job_id}"))?;
            if entry.app_id != app_id {
                return Err(format!(
                    "onboarding job '{target_job_id}' belongs to app '{}', not '{app_id}'",
                    entry.app_id
                ));
            }
            if entry.secrets_tx.is_none() {
                return Err(format!(
                    "onboarding job '{target_job_id}' is not currently awaiting secrets"
                ));
            }
            Ok(true)
        } else {
            Ok(jobs
                .values()
                .any(|e| !e.finished && e.app_id == app_id && e.secrets_tx.is_some()))
        }
    }

    /// Sends secrets to a waiting onboarding job.
    /// - When `job_id` is `Some`, strictly validates that job exists, matches `app_id`, and is awaiting secrets.
    /// - When `job_id` is `None`, delivers to an active awaiting job for `app_id` if present; returns `Ok(false)` otherwise.
    pub fn try_submit_secrets(
        &self,
        app_id: &str,
        job_id: Option<&str>,
        submission: SecretSubmission,
    ) -> Result<bool, String> {
        let tx = {
            let mut jobs = self
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(target_job_id) = job_id {
                let entry = jobs
                    .get_mut(target_job_id)
                    .ok_or_else(|| format!("onboarding job not found: {target_job_id}"))?;
                if entry.app_id != app_id {
                    return Err(format!(
                        "onboarding job '{target_job_id}' belongs to app '{}', not '{app_id}'",
                        entry.app_id
                    ));
                }
                if entry.secrets_tx.is_none() {
                    return Err(format!(
                        "onboarding job '{target_job_id}' is not currently awaiting secrets"
                    ));
                }
                entry.pending_secrets = None;
                entry.secrets_tx.take()
            } else {
                let found_key = jobs
                    .iter()
                    .find(|(_, e)| !e.finished && e.app_id == app_id && e.secrets_tx.is_some())
                    .map(|(k, _)| k.clone());
                match found_key {
                    Some(key) => {
                        let entry = jobs.get_mut(&key).expect("key found above");
                        entry.pending_secrets = None;
                        entry.secrets_tx.take()
                    }
                    None => None,
                }
            }
        };

        let Some(tx) = tx else {
            return Ok(false);
        };
        tx.send(submission)
            .map_err(|_| "onboarding job is no longer waiting for secrets".to_string())?;
        Ok(true)
    }

    pub fn cancel_job(&self, job_id: &str) -> Result<(), String> {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = jobs
            .get_mut(job_id)
            .ok_or_else(|| format!("onboarding job not found: {job_id}"))?;
        entry.cancel.cancel();
        entry.pending_install_plan = None;
        entry.install_plan_tx.take();
        entry.pending_approval = None;
        entry.approval_tx.take();
        entry.pending_secrets = None;
        entry.secrets_tx.take();
        Ok(())
    }

    pub async fn cancel_for_app_and_wait(&self, app_id: &str, timeout: Duration) -> bool {
        let waiters: Vec<watch::Receiver<bool>> = {
            let mut jobs = self
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut out = Vec::new();
            for entry in jobs.values_mut() {
                if entry.app_id == app_id && !entry.finished {
                    entry.cancel.cancel();
                    entry.pending_approval = None;
                    entry.approval_tx.take();
                    entry.pending_secrets = None;
                    entry.secrets_tx.take();
                    out.push(entry.done_rx.clone());
                }
            }
            out
        };
        wait_all_done(waiters, timeout).await
    }

    pub async fn cancel_all_and_wait(&self, timeout: Duration) {
        let waiters: Vec<watch::Receiver<bool>> = {
            let mut jobs = self
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut out = Vec::new();
            for entry in jobs.values_mut() {
                if !entry.finished {
                    entry.cancel.cancel();
                    entry.pending_approval = None;
                    entry.approval_tx.take();
                    entry.pending_secrets = None;
                    entry.secrets_tx.take();
                    out.push(entry.done_rx.clone());
                }
            }
            out
        };
        let _ = wait_all_done(waiters, timeout).await;
    }

    fn finish_ready_if_active(&self, job_id: &str, origin: Option<String>) -> bool {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(entry) = jobs.get_mut(job_id) else {
            return false;
        };
        if entry.cancel.is_cancelled() {
            return false;
        }
        entry.phase = OnboardingPhase::Ready;
        entry.origin = origin;
        entry.pending_install_plan = None;
        entry.install_plan_tx.take();
        entry.pending_approval = None;
        entry.approval_tx.take();
        entry.pending_secrets = None;
        entry.secrets_tx.take();
        entry.error = None;
        entry.finished = true;
        let _ = entry.done_tx.send(true);
        true
    }

    fn finish_failed(&self, job_id: &str, error: String) {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = jobs.get_mut(job_id) {
            entry.phase = OnboardingPhase::Failed;
            entry.error = Some(error.clone());
            entry.push_log(format!("[error] {error}"));
            entry.pending_approval = None;
            entry.approval_tx.take();
            entry.pending_secrets = None;
            entry.secrets_tx.take();
            entry.finished = true;
            let _ = entry.done_tx.send(true);
        }
    }

    fn finish_unsupported(&self, job_id: &str, error: String) {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = jobs.get_mut(job_id) {
            entry.phase = OnboardingPhase::Unsupported;
            entry.error = Some(error);
            entry.pending_approval = None;
            entry.approval_tx.take();
            entry.pending_secrets = None;
            entry.secrets_tx.take();
            entry.finished = true;
            let _ = entry.done_tx.send(true);
        }
    }

    fn finish_cancelled(&self, job_id: &str) {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = jobs.get_mut(job_id) {
            entry.phase = OnboardingPhase::Cancelled;
            entry.pending_approval = None;
            entry.approval_tx.take();
            entry.pending_secrets = None;
            entry.secrets_tx.take();
            entry.finished = true;
            let _ = entry.done_tx.send(true);
        }
    }
}

async fn wait_all_done(waiters: Vec<watch::Receiver<bool>>, timeout: Duration) -> bool {
    if waiters.is_empty() {
        return true;
    }
    tokio::time::timeout(timeout, async {
        for mut rx in waiters {
            let _ = rx.wait_for(|&done| done).await;
        }
    })
    .await
    .is_ok()
}

fn handle_onboarding_event(
    manager: &OnboardingJobManager,
    job_id: &str,
    app_id: &str,
    supervisor: &ManagedAppSupervisor,
    root: &FictilRoot,
    event: OnboardingEvent,
) {
    let mut jobs = manager
        .jobs
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(entry) = jobs.get_mut(job_id) else {
        return;
    };
    if entry.finished {
        return;
    }
    match event {
        OnboardingEvent::PhaseChanged { phase } => {
            // Delay terminal Ready/Failed/Cancelled until the outer task finishes adoption/cleanup.
            if !matches!(
                phase,
                OnboardingPhase::Ready | OnboardingPhase::Failed | OnboardingPhase::Cancelled
            ) {
                entry.phase = phase;
            }
        }
        OnboardingEvent::CompatibilityVerdict { report } => {
            entry.compatibility = Some(report);
        }
        OnboardingEvent::SecurityAuditCompleted { report } => {
            entry.security_audit = Some(report);
        }
        OnboardingEvent::InstallPlanRequested { plan } => {
            if entry.pending_install_plan.is_none() {
                entry.pending_install_plan = Some(plan);
            }
        }
        OnboardingEvent::TrustModeSelected { mode } => {
            entry.trust_mode = Some(mode);
        }
        OnboardingEvent::LogLine { source, line } => {
            let safe = supervisor.redact_text(root, app_id, &line);
            let formatted = format!("[{source}] {safe}");
            entry.push_log(formatted.clone());
            supervisor.record_log_line(app_id, formatted);
        }
        OnboardingEvent::ToolActivity {
            tool_name,
            summary,
            is_error,
        } => {
            let tag = if is_error { "tool-error" } else { "tool" };
            let safe = supervisor.redact_text(root, app_id, &summary);
            entry.push_log(format!("[{tag}:{tool_name}] {safe}"));
        }
        OnboardingEvent::RuntimeProgress { progress } => {
            if progress.stage == "downloading" {
                let mb = progress.downloaded_bytes / (1024 * 1024);
                let prev = entry
                    .last_runtime_dl_mb
                    .get(&progress.runtime)
                    .copied()
                    .unwrap_or(0);
                if mb >= prev + 2 || (prev == 0 && progress.downloaded_bytes > 0) {
                    entry.last_runtime_dl_mb.insert(progress.runtime.clone(), mb);
                    let line = match progress.total_bytes {
                        Some(total) if total > 0 => {
                            let pct = ((progress.downloaded_bytes as f64 / total as f64) * 100.0)
                                .min(100.0) as u32;
                            format!(
                                "[runtime:{}] downloading {}% ({:.1} / {:.1} MB)",
                                progress.runtime,
                                pct,
                                progress.downloaded_bytes as f64 / (1024.0 * 1024.0),
                                total as f64 / (1024.0 * 1024.0),
                            )
                        }
                        _ => format!(
                            "[runtime:{}] downloading {:.1} MB",
                            progress.runtime,
                            progress.downloaded_bytes as f64 / (1024.0 * 1024.0),
                        ),
                    };
                    entry.push_log(line);
                }
            } else {
                entry.last_runtime_dl_mb.remove(&progress.runtime);
                entry.push_log(format!("[runtime:{}] {}", progress.runtime, progress.stage));
            }
        }
        OnboardingEvent::DepProgress { progress } => {
            entry.dep_progress = Some(progress);
        }
        OnboardingEvent::ApprovalRequested { request } => {
            if entry.pending_approval.is_none() {
                entry.pending_approval = Some(request);
            }
        }
        OnboardingEvent::SecretsRequested { requirements, .. } => {
            if entry.pending_secrets.is_none() {
                entry.pending_secrets = Some(requirements);
            }
        }
        OnboardingEvent::Imported { .. }
        | OnboardingEvent::AiTextDelta { .. }
        | OnboardingEvent::Completed { .. }
        | OnboardingEvent::Failed { .. }
        | OnboardingEvent::Cancelled => {}
    }
}

struct JobApprovalPrompter {
    manager: OnboardingJobManager,
    job_id: String,
    cancel: CancellationToken,
}

#[async_trait]
impl ApprovalPrompter for JobApprovalPrompter {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError> {
        if self.cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut jobs = self
                .manager
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(entry) = jobs.get_mut(&self.job_id) else {
                return Err(AgentError::Cancelled);
            };
            if entry.cancel.is_cancelled() {
                return Err(AgentError::Cancelled);
            }
            entry.pending_approval = Some(req);
            entry.approval_tx = Some(tx);
        }

        let res = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(AgentError::Cancelled),
            recv = rx => recv.map_err(|_| AgentError::Cancelled),
        };

        let mut jobs = self
            .manager
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = jobs.get_mut(&self.job_id) {
            entry.pending_approval = None;
            entry.approval_tx.take();
        }
        res
    }
}

struct JobInstallPlanPrompter {
    manager: OnboardingJobManager,
    job_id: String,
    cancel: CancellationToken,
}

#[async_trait]
impl InstallPlanPrompter for JobInstallPlanPrompter {
    async fn request_install_plan(
        &self,
        plan: PreInstallPlan,
    ) -> Result<InstallPlanDecision, AgentError> {
        if self.cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut jobs = self
                .manager
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(entry) = jobs.get_mut(&self.job_id) else {
                return Err(AgentError::Cancelled);
            };
            if entry.cancel.is_cancelled() {
                return Err(AgentError::Cancelled);
            }
            entry.phase = OnboardingPhase::AwaitingInstallPlan;
            entry.pending_install_plan = Some(plan);
            entry.install_plan_tx = Some(tx);
        }

        let res = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(AgentError::Cancelled),
            recv = rx => recv.map_err(|_| AgentError::Cancelled),
        };

        let mut jobs = self
            .manager
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = jobs.get_mut(&self.job_id) {
            entry.pending_install_plan = None;
            entry.install_plan_tx.take();
        }
        res
    }
}

struct JobSecretPrompter {
    manager: OnboardingJobManager,
    job_id: String,
    cancel: CancellationToken,
}

#[async_trait]
impl SecretPrompter for JobSecretPrompter {
    async fn request_secrets(
        &self,
        _app_id: &str,
        reqs: Vec<SecretRequirement>,
    ) -> Result<SecretSubmission, AgentError> {
        if self.cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        let (tx, rx) = oneshot::channel();
        {
            let mut jobs = self
                .manager
                .jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(entry) = jobs.get_mut(&self.job_id) else {
                return Err(AgentError::Cancelled);
            };
            if entry.cancel.is_cancelled() {
                return Err(AgentError::Cancelled);
            }
            entry.phase = OnboardingPhase::AwaitingSecrets;
            entry.pending_secrets = Some(reqs);
            entry.secrets_tx = Some(tx);
        }

        let res = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(AgentError::Cancelled),
            recv = rx => recv.map_err(|_| AgentError::Cancelled),
        };

        let mut jobs = self
            .manager
            .jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = jobs.get_mut(&self.job_id) {
            entry.pending_secrets = None;
            entry.secrets_tx.take();
        }
        res
    }
}

struct JobByokProvisioner {
    root: FictilRoot,
    settings_provider: SettingsProvider,
    supervisor: Arc<ManagedAppSupervisor>,
}

#[async_trait]
impl ByokProxyProvisioner for JobByokProvisioner {
    async fn provision_byok(&self, app_id: &str) -> Result<HashMap<String, String>, AgentError> {
        let settings = (self.settings_provider)();
        let lease = self
            .supervisor
            .get_or_enable_byok_proxy(&self.root, &settings, app_id)
            .map_err(AgentError::ToolExecution)?;
        let mut env = HashMap::new();
        let base_url = lease.base_url.clone();
        env.insert("OPENAI_BASE_URL".into(), lease.base_url);
        env.insert("OPENAI_API_KEY".into(), lease.token);
        if let Ok(sandbox_dir) = self.root.try_sandbox_dir(app_id) {
            crate::supervisor::inject_manifest_byok_base_url_aliases(
                &mut env,
                &sandbox_dir,
                &base_url,
            );
        }
        Ok(env)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancel_for_app_and_wait_returns_false_on_timeout_and_true_when_done() {
        let manager = OnboardingJobManager::new();
        let cancel = CancellationToken::new();
        let (done_tx, done_rx) = watch::channel(false);
        {
            let mut jobs = manager.jobs.lock().unwrap();
            jobs.insert(
                "job-1".into(),
                JobEntry {
                    job_id: "job-1".into(),
                    app_id: "app-1".into(),
                    phase: OnboardingPhase::Scanning,
                    logs: VecDeque::new(),
                    compatibility: None,
                    security_audit: None,
                    pending_install_plan: None,
                    install_plan_tx: None,
                    trust_mode: None,
                    pending_approval: None,
                    approval_tx: None,
                    pending_secrets: None,
                    secrets_tx: None,
                    dep_progress: None,
                    last_runtime_dl_mb: HashMap::new(),
                    error: None,
                    origin: None,
                    cancel: cancel.clone(),
                    finished: false,
                    created_seq: 1,
                    done_tx: done_tx.clone(),
                    done_rx,
                },
            );
        }

        assert!(
            !manager
                .cancel_for_app_and_wait("app-1", Duration::from_millis(50))
                .await
        );
        assert!(cancel.is_cancelled());

        let _ = done_tx.send(true);
        assert!(
            manager
                .cancel_for_app_and_wait("app-1", Duration::from_millis(200))
                .await
        );
    }
}
