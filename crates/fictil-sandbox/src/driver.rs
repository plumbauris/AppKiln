use async_trait::async_trait;
use fictil_core::{FictilManifest, FolderAccessMode, GrantedFolder, RuntimeSpec, Settings};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Win32 error: {0}")]
    Win32(String),

    #[error("process spawn failed: {0}")]
    ProcessSpawn(String),

    #[error("job object error: {0}")]
    JobObject(String),

    #[error("port broker error: {0}")]
    Port(String),

    #[error("timeout: {0}")]
    Timeout(String),

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("sandbox handle not found: {0}")]
    NotFound(String),

    #[error("runtime error: {0}")]
    Runtime(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxCapabilities {
    pub supports_hardlinks: bool,
    pub supports_job_objects: bool,
    pub supports_loopback_isolation: bool,
    pub supports_gui_windows: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SandboxHandleId(pub String);

impl fmt::Display for SandboxHandleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressEvent {
    pub runtime: String,
    pub stage: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

pub type ProgressSink = Arc<dyn Fn(ProgressEvent) + Send + Sync>;
pub type OutputLineSink = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone, Debug)]
pub struct SandboxContext {
    pub app_id: String,
    pub sandbox_dir: PathBuf,
    pub manifest: FictilManifest,
    pub settings: Settings,
    pub extra_env: HashMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub timeout: Duration,
    pub hide_window: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Clone, Debug)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub hide_window: bool,
    pub allocate_port: bool,
    pub log_file: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningSandboxHandle {
    pub id: SandboxHandleId,
    pub root_pid: u32,
    pub port: Option<u16>,
}

#[async_trait]
pub trait SandboxDriver: Send + Sync {
    fn id(&self) -> &'static str;

    fn capabilities(&self) -> SandboxCapabilities;

    async fn ensure_runtimes(
        &self,
        spec: &RuntimeSpec,
        progress: Option<ProgressSink>,
    ) -> Result<(), SandboxError>;

    async fn exec_command(
        &self,
        ctx: &SandboxContext,
        cmd: CommandSpec,
    ) -> Result<CommandOutput, SandboxError>;

    /// Executes a command like `exec_command` while optionally streaming cleaned
    /// stdout/stderr lines in real time to `on_line`. Default implementation
    /// delegates to `exec_command` so mock drivers remain backward-compatible.
    async fn exec_command_streaming(
        &self,
        ctx: &SandboxContext,
        cmd: CommandSpec,
        on_line: Option<OutputLineSink>,
    ) -> Result<CommandOutput, SandboxError> {
        let output = self.exec_command(ctx, cmd).await?;
        if let Some(sink) = on_line {
            for line in output.stdout.lines().chain(output.stderr.lines()) {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    sink(trimmed);
                }
            }
        }
        Ok(output)
    }

    async fn launch_app(
        &self,
        ctx: &SandboxContext,
        launch_spec: &LaunchSpec,
    ) -> Result<RunningSandboxHandle, SandboxError>;

    async fn list_pids(&self, handle_id: &SandboxHandleId) -> Result<Vec<u32>, SandboxError>;

    async fn terminate_tree(&self, handle_id: &SandboxHandleId) -> Result<(), SandboxError>;

    /// Propagates updated global `Settings` into stateful drivers.
    fn update_settings(&self, _next: Settings) {}

    /// Prepares driver-specific sandbox isolation state (e.g. AppContainer profile
    /// and base ACLs) prior to first execution.
    async fn prepare_sandbox(&self, _ctx: &SandboxContext) -> Result<(), SandboxError> {
        Ok(())
    }

    /// Destroys driver-specific persistent state (e.g. AppContainer profile) when
    /// an app is uninstalled.
    async fn destroy_sandbox(&self, _app_id: &str) -> Result<(), SandboxError> {
        Ok(())
    }

    /// Requests graceful shutdown (e.g. `WM_CLOSE` for native/system tools)
    /// before falling back to `terminate_tree` after `timeout`.
    async fn graceful_stop(
        &self,
        handle_id: &SandboxHandleId,
        _timeout: Duration,
    ) -> Result<(), SandboxError> {
        self.terminate_tree(handle_id).await
    }

    /// Applies user-approved host folder grants (read-only / read-write ACLs)
    /// for drivers that enforce kernel-level filesystem isolation.
    async fn apply_folder_grants(
        &self,
        _app_id: &str,
        _grants: &[GrantedFolder],
    ) -> Result<(), SandboxError> {
        Ok(())
    }

    /// Grants an ephemeral single-file ACL (e.g. for Pill context triggers) that is
    /// automatically revoked when the app stops or its sandbox is destroyed.
    async fn grant_ephemeral_file(
        &self,
        _app_id: &str,
        path: &Path,
        _mode: FolderAccessMode,
    ) -> Result<PathBuf, SandboxError> {
        Ok(path.to_path_buf())
    }

    /// Revokes all ephemeral single-file ACLs previously issued to `app_id`.
    async fn revoke_ephemeral_files(&self, _app_id: &str) -> Result<(), SandboxError> {
        Ok(())
    }
}
