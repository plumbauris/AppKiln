use crate::driver::{
    CommandOutput, CommandSpec, LaunchSpec, ProgressSink, RunningSandboxHandle,
    SandboxCapabilities, SandboxContext, SandboxDriver, SandboxError, SandboxHandleId,
};
use crate::env::EnvBuilder;
use crate::job::JobObjectGuard;
use crate::port::PortBroker;
use crate::runtime::{RuntimeCatalog, RuntimeKind, RuntimeManager};
use async_trait::async_trait;
use kiln_core::{KilnRoot, RuntimeSpec, Settings};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

const READER_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

pub struct WinUserlandSandbox {
    root: KilnRoot,
    settings: Settings,
    runtime_manager: RuntimeManager,
    active_jobs: Arc<Mutex<HashMap<SandboxHandleId, JobObjectGuard>>>,
}

impl WinUserlandSandbox {
    pub fn new(root: KilnRoot, settings: Settings) -> Self {
        Self::with_catalog(root, settings, RuntimeCatalog::default_windows_x64())
    }

    pub fn with_catalog(root: KilnRoot, settings: Settings, catalog: RuntimeCatalog) -> Self {
        let runtime_manager = RuntimeManager::new(root.clone(), catalog);
        Self {
            root,
            settings,
            runtime_manager,
            active_jobs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn runtime_manager(&self) -> &RuntimeManager {
        &self.runtime_manager
    }

    /// Resolves bare managed runtime command names (`uv`, `node`, `pnpm`, `git`)
    /// to their full path under `<KilnRoot>/runtimes/` because `CreateProcessW`
    /// with `lpApplicationName = NULL` searches the parent `PATH`, not child `lpEnvironment`.
    fn resolve_program(&self, program: &Path) -> PathBuf {
        if program.components().count() == 1 {
            let raw = program.to_string_lossy();
            let stem = strip_exe_suffix(&raw);
            let kind = match stem.to_ascii_lowercase().as_str() {
                "uv" => Some(RuntimeKind::Uv),
                "node" => Some(RuntimeKind::Node),
                "pnpm" => Some(RuntimeKind::Pnpm),
                "git" => Some(RuntimeKind::MinGit),
                _ => None,
            };
            if let Some(kind) = kind {
                if let Some(resolved) = self.runtime_manager.resolve_installed(kind) {
                    return resolved;
                }
            }
        }
        program.to_path_buf()
    }
}

#[async_trait]
impl SandboxDriver for WinUserlandSandbox {
    fn id(&self) -> &'static str {
        "win-userland"
    }

    fn capabilities(&self) -> SandboxCapabilities {
        SandboxCapabilities {
            supports_hardlinks: true,
            supports_job_objects: true,
            supports_loopback_isolation: false,
            supports_gui_windows: true,
        }
    }

    async fn ensure_runtimes(
        &self,
        spec: &RuntimeSpec,
        progress: Option<ProgressSink>,
    ) -> Result<(), SandboxError> {
        let mirror = self.settings.mirror_preset;
        let mirror_config = &self.settings.mirror_config;
        if spec.python.is_some() {
            self.runtime_manager
                .ensure_runtime_with_config(
                    RuntimeKind::Uv,
                    mirror,
                    mirror_config,
                    progress.clone(),
                )
                .await?;
        }
        if spec.node.is_some() {
            self.runtime_manager
                .ensure_runtime_with_config(
                    RuntimeKind::Node,
                    mirror,
                    mirror_config,
                    progress.clone(),
                )
                .await?;
            self.runtime_manager
                .ensure_runtime_with_config(RuntimeKind::Pnpm, mirror, mirror_config, progress)
                .await?;
        }
        Ok(())
    }

    async fn exec_command(
        &self,
        ctx: &SandboxContext,
        cmd: CommandSpec,
    ) -> Result<CommandOutput, SandboxError> {
        ensure_sandbox_dirs(&ctx.sandbox_dir)?;

        let mut merged_extra = ctx.extra_env.clone();
        merged_extra.extend(cmd.env);
        let env = EnvBuilder::build(&self.root, &ctx.sandbox_dir, &ctx.settings, &merged_extra);
        let program = self.resolve_program(&cmd.program);

        let job = JobObjectGuard::create()?;
        let mut proc_cmd = Command::new(&program);
        proc_cmd
            .args(&cmd.args)
            .current_dir(&cmd.cwd)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if cmd.hide_window {
            proc_cmd.creation_flags(CREATE_NO_WINDOW.0);
        }

        let mut child = proc_cmd.spawn().map_err(|e| {
            SandboxError::ProcessSpawn(format!("failed to spawn {}: {e}", program.display()))
        })?;

        if let Some(pid) = child.id() {
            if let Err(err) = job.assign_process_id(pid) {
                let already_exited = matches!(child.try_wait(), Ok(Some(_)));
                if !already_exited {
                    let _ = child.kill().await;
                    return Err(err);
                }
            }
        }

        let stdout_task = child.stdout.take().map(spawn_pipe_reader);
        let stderr_task = child.stderr.take().map(spawn_pipe_reader);

        match timeout(cmd.timeout, child.wait()).await {
            Ok(Ok(status)) => {
                let _ = job.terminate_tree();
                let stdout = finish_pipe_reader(stdout_task).await;
                let stderr = finish_pipe_reader(stderr_task).await;
                Ok(CommandOutput {
                    exit_code: status.code().unwrap_or(-1),
                    stdout,
                    stderr,
                })
            }
            Ok(Err(err)) => {
                let _ = job.terminate_tree();
                abort_pipe_reader(stdout_task);
                abort_pipe_reader(stderr_task);
                Err(SandboxError::Io(err))
            }
            Err(_) => {
                let _ = job.terminate_tree();
                let _ = child.kill().await;
                abort_pipe_reader(stdout_task);
                abort_pipe_reader(stderr_task);
                Err(SandboxError::Timeout(format!(
                    "command {} timed out after {:?}",
                    program.display(),
                    cmd.timeout
                )))
            }
        }
    }

    async fn launch_app(
        &self,
        ctx: &SandboxContext,
        launch_spec: &LaunchSpec,
    ) -> Result<RunningSandboxHandle, SandboxError> {
        ensure_sandbox_dirs(&ctx.sandbox_dir)?;

        let port = if launch_spec.allocate_port {
            Some(PortBroker::allocate_loopback_port()?)
        } else {
            None
        };

        let mut merged_extra = ctx.extra_env.clone();
        merged_extra.extend(launch_spec.env.clone());
        let mut resolved_args = launch_spec.args.clone();

        if let Some(p) = port {
            let port_str = p.to_string();
            for arg in &mut resolved_args {
                if arg.contains("{{PORT}}") {
                    *arg = arg.replace("{{PORT}}", &port_str);
                }
            }
            for val in merged_extra.values_mut() {
                if val.contains("{{PORT}}") {
                    *val = val.replace("{{PORT}}", &port_str);
                }
            }
            if !merged_extra.keys().any(|k| k.eq_ignore_ascii_case("PORT")) {
                merged_extra.insert("PORT".into(), port_str);
            }
        }

        let env = EnvBuilder::build(&self.root, &ctx.sandbox_dir, &ctx.settings, &merged_extra);
        let program = self.resolve_program(&launch_spec.program);

        let job = JobObjectGuard::create()?;
        let child = job.spawn_child_with_log(
            &program,
            &resolved_args,
            &launch_spec.cwd,
            &env,
            launch_spec.hide_window,
            launch_spec.log_file.as_deref(),
        )?;
        let handle_id = SandboxHandleId(format!("{}-{}", ctx.app_id, Uuid::new_v4()));

        let mut jobs = self
            .active_jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        jobs.insert(handle_id.clone(), job);

        Ok(RunningSandboxHandle {
            id: handle_id,
            root_pid: child.pid,
            port,
        })
    }

    async fn list_pids(&self, handle_id: &SandboxHandleId) -> Result<Vec<u32>, SandboxError> {
        let jobs = self
            .active_jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let job = jobs
            .get(handle_id)
            .ok_or_else(|| SandboxError::NotFound(handle_id.to_string()))?;
        job.list_pids()
    }

    async fn terminate_tree(&self, handle_id: &SandboxHandleId) -> Result<(), SandboxError> {
        let job = {
            let mut jobs = self
                .active_jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            jobs.remove(handle_id)
                .ok_or_else(|| SandboxError::NotFound(handle_id.to_string()))?
        };
        job.terminate_tree()
    }
}

fn ensure_sandbox_dirs(sandbox_dir: &Path) -> Result<(), SandboxError> {
    let userdata = sandbox_dir.join("userdata");
    for dir in [
        sandbox_dir.to_path_buf(),
        sandbox_dir.join("temp"),
        userdata.join("home"),
        userdata.join("appdata").join("roaming"),
        userdata.join("appdata").join("local"),
        userdata.join("xdg").join("config"),
        userdata.join("xdg").join("data"),
        userdata.join("xdg").join("cache"),
        userdata.join("app"),
    ] {
        fs::create_dir_all(dir)?;
    }
    Ok(())
}

fn strip_exe_suffix(name: &str) -> &str {
    let bytes = name.as_bytes();
    if bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe") {
        // Safe: matching ASCII `b".exe"` guarantees `bytes.len() - 4` is a UTF-8 char boundary.
        &name[..name.len() - 4]
    } else {
        name
    }
}

fn spawn_pipe_reader<R: AsyncRead + Unpin + Send + 'static>(
    mut reader: R,
) -> tokio::task::JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf).await;
        buf
    })
}

async fn finish_pipe_reader(task: Option<tokio::task::JoinHandle<Vec<u8>>>) -> String {
    let Some(handle) = task else {
        return String::new();
    };
    match timeout(READER_DRAIN_TIMEOUT, handle).await {
        Ok(Ok(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        _ => String::new(),
    }
}

fn abort_pipe_reader(task: Option<tokio::task::JoinHandle<Vec<u8>>>) {
    if let Some(handle) = task {
        handle.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_exe_suffix_handles_non_ascii_without_panicking() {
        assert_eq!(strip_exe_suffix("工具"), "工具");
        assert_eq!(strip_exe_suffix("脚本.EXE"), "脚本");
        assert_eq!(strip_exe_suffix("node.exe"), "node");
        assert_eq!(strip_exe_suffix(".exe"), "");
        assert_eq!(strip_exe_suffix("uv"), "uv");
    }
}
