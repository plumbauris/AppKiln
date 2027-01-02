use crate::driver::{
    CommandOutput, CommandSpec, LaunchSpec, ProgressSink, RunningSandboxHandle,
    SandboxCapabilities, SandboxContext, SandboxDriver, SandboxError, SandboxHandleId,
};
use crate::job::{is_pid_alive, post_wm_close_to_pids, to_wide_null, JobObjectGuard, OwnedHandle};
use crate::port::PortBroker;
use crate::registry::DRIVER_ID_HOST_TOOL;
use async_trait::async_trait;
use fictil_core::{AppLocalState, FictilRoot, IsolationLevel, RuntimeSpec, Settings};
use std::collections::HashMap;
use std::mem::size_of;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use windows::core::{w, PCWSTR};
use windows::Win32::System::Threading::{GetProcessId, CREATE_NO_WINDOW};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

enum HostToolHandle {
    UserJob(JobObjectGuard),
    ElevatedProcess { pid: u32 },
}

/// Controlled host-tool driver (`id = "host-tool"`) gated behind Advanced Developer Mode.
///
/// - `IsolationLevel::HostUser`: preserves real host `USERPROFILE` / `APPDATA` / `LOCALAPPDATA`
///   / `TEMP` (for disk cleaners or system utilities that must see real user paths) while still
///   managing process tree lifecycle via `JobObjectGuard` and `WM_CLOSE` `graceful_stop`.
/// - `IsolationLevel::HostAdmin`: explicitly prompts Windows UAC via `ShellExecuteExW("runas")`,
///   tracks the elevated PID, and sends `WM_CLOSE` on `graceful_stop`. Never runs automated
///   background `exec_command` as administrator.
pub struct HostToolSandbox {
    root: FictilRoot,
    settings: Arc<RwLock<Settings>>,
    active: Arc<Mutex<HashMap<SandboxHandleId, HostToolHandle>>>,
}

impl HostToolSandbox {
    pub fn new(root: FictilRoot, settings: Settings) -> Self {
        Self {
            root,
            settings: Arc::new(RwLock::new(settings)),
            active: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn effective_isolation(&self, ctx: &SandboxContext) -> IsolationLevel {
        let local_level = self
            .root
            .try_app_local_state_path(&ctx.app_id)
            .ok()
            .and_then(|p| AppLocalState::load_or_default(&p).ok())
            .and_then(|s| s.permissions_override)
            .map(|p| p.isolation_level);
        local_level
            .or_else(|| {
                ctx.manifest
                    .declared_permissions
                    .as_ref()
                    .map(|p| p.isolation_level)
            })
            .unwrap_or(IsolationLevel::HostUser)
    }

    fn build_host_user_env(extra: &HashMap<String, String>) -> HashMap<String, String> {
        let mut env: HashMap<String, String> = std::env::vars().collect();
        for (k, v) in extra {
            env.insert(k.clone(), v.clone());
        }
        env
    }
}

#[async_trait]
impl SandboxDriver for HostToolSandbox {
    fn id(&self) -> &'static str {
        DRIVER_ID_HOST_TOOL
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
        _spec: &RuntimeSpec,
        _progress: Option<ProgressSink>,
    ) -> Result<(), SandboxError> {
        Ok(())
    }

    async fn exec_command(
        &self,
        ctx: &SandboxContext,
        cmd: CommandSpec,
    ) -> Result<CommandOutput, SandboxError> {
        if self.effective_isolation(ctx) == IsolationLevel::HostAdmin {
            return Err(SandboxError::InvalidConfig(
                "host_admin mode never executes automated background commands as administrator"
                    .into(),
            ));
        }

        let mut merged_extra = ctx.extra_env.clone();
        merged_extra.extend(cmd.env);
        let env = Self::build_host_user_env(&merged_extra);

        let job = JobObjectGuard::create()?;
        let mut proc_cmd = Command::new(&cmd.program);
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

        let child = proc_cmd.spawn().map_err(|e| {
            SandboxError::ProcessSpawn(format!("failed to spawn host tool {}: {e}", cmd.program.display()))
        })?;
        if let Some(pid) = child.id() {
            let _ = job.assign_pid(pid);
        }

        match timeout(cmd.timeout, child.wait_with_output()).await {
            Ok(Ok(out)) => {
                let _ = job.terminate_tree();
                Ok(CommandOutput {
                    exit_code: out.status.code().unwrap_or(-1),
                    stdout: crate::win_userland::decode_console_bytes(&out.stdout),
                    stderr: crate::win_userland::decode_console_bytes(&out.stderr),
                })
            }
            Ok(Err(err)) => {
                let _ = job.terminate_tree();
                Err(SandboxError::Io(err))
            }
            Err(_) => {
                let _ = job.terminate_tree();
                Err(SandboxError::Timeout(format!(
                    "host tool {} timed out after {:?}",
                    cmd.program.display(),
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
        let level = self.effective_isolation(ctx);
        if level == IsolationLevel::HostAdmin {
            let pid = launch_elevated_via_runas(
                &launch_spec.program,
                &launch_spec.args,
                &launch_spec.cwd,
            )?;
            let handle_id = SandboxHandleId(format!("host-admin-{}-{}", ctx.app_id, Uuid::new_v4()));
            self.active
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(handle_id.clone(), HostToolHandle::ElevatedProcess { pid });
            return Ok(RunningSandboxHandle {
                id: handle_id,
                root_pid: pid,
                port: None,
            });
        }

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
            merged_extra.entry("PORT".into()).or_insert(port_str);
        }
        let env = Self::build_host_user_env(&merged_extra);
        let job = JobObjectGuard::create()?;
        let child = job.spawn_child_with_log(
            &launch_spec.program,
            &resolved_args,
            &launch_spec.cwd,
            &env,
            launch_spec.hide_window,
            launch_spec.log_file.as_deref(),
        )?;
        let handle_id = SandboxHandleId(format!("host-user-{}-{}", ctx.app_id, Uuid::new_v4()));
        self.active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(handle_id.clone(), HostToolHandle::UserJob(job));

        Ok(RunningSandboxHandle {
            id: handle_id,
            root_pid: child.pid,
            port,
        })
    }

    async fn list_pids(&self, handle_id: &SandboxHandleId) -> Result<Vec<u32>, SandboxError> {
        let active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        let entry = active
            .get(handle_id)
            .ok_or_else(|| SandboxError::NotFound(handle_id.to_string()))?;
        match entry {
            HostToolHandle::UserJob(job) => job.list_pids(),
            HostToolHandle::ElevatedProcess { pid } => {
                if is_pid_alive(*pid) {
                    Ok(vec![*pid])
                } else {
                    Ok(Vec::new())
                }
            }
        }
    }

    async fn terminate_tree(&self, handle_id: &SandboxHandleId) -> Result<(), SandboxError> {
        let entry = self
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(handle_id)
            .ok_or_else(|| SandboxError::NotFound(handle_id.to_string()))?;
        match entry {
            HostToolHandle::UserJob(job) => job.terminate_tree(),
            HostToolHandle::ElevatedProcess { pid } => {
                // Non-admin daemon cannot force-kill an elevated process; best-effort WM_CLOSE.
                let _ = post_wm_close_to_pids(&[pid]);
                Ok(())
            }
        }
    }

    async fn graceful_stop(
        &self,
        handle_id: &SandboxHandleId,
        timeout_budget: Duration,
    ) -> Result<(), SandboxError> {
        if !timeout_budget.is_zero() {
            let pids = self.list_pids(handle_id).await?;
            if pids.is_empty() {
                self.active
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(handle_id);
                return Ok(());
            }
            let posted = post_wm_close_to_pids(&pids);
            if posted > 0 {
                let deadline = tokio::time::Instant::now() + timeout_budget;
                loop {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    match self.list_pids(handle_id).await {
                        Ok(remaining) if remaining.is_empty() => {
                            self.active
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .remove(handle_id);
                            return Ok(());
                        }
                        Err(SandboxError::NotFound(_)) => return Ok(()),
                        _ => {}
                    }
                    if tokio::time::Instant::now() >= deadline {
                        break;
                    }
                }
            }
        }
        self.terminate_tree(handle_id).await
    }

    fn update_settings(&self, next: Settings) {
        *self.settings.write().unwrap_or_else(|p| p.into_inner()) = next;
    }
}

fn launch_elevated_via_runas(
    program: &Path,
    args: &[String],
    cwd: &Path,
) -> Result<u32, SandboxError> {
    let prog_wide = to_wide_null(&program.to_string_lossy(), "host_admin program")?;
    let joined_args = args
        .iter()
        .map(|a| {
            if a.contains([' ', '\t', '"']) || a.is_empty() {
                format!("\"{}\"", a.replace('"', "\\\""))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let args_wide = to_wide_null(&joined_args, "host_admin args")?;
    let cwd_wide = to_wide_null(&cwd.to_string_lossy(), "host_admin cwd")?;

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(prog_wide.as_ptr()),
        lpParameters: if joined_args.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(args_wide.as_ptr())
        },
        lpDirectory: if cwd.as_os_str().is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(cwd_wide.as_ptr())
        },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    // SAFETY: All wide string buffers remain alive across `ShellExecuteExW`.
    unsafe { ShellExecuteExW(&mut sei) }.map_err(|e| {
        SandboxError::ProcessSpawn(format!(
            "UAC elevation (ShellExecuteExW runas) failed or was cancelled for {}: {e}",
            program.display()
        ))
    })?;

    if sei.hProcess.is_invalid() {
        return Ok(0);
    }
    let owned = OwnedHandle(sei.hProcess);
    // SAFETY: `owned.0` is a valid process handle returned by `ShellExecuteExW`.
    let pid = unsafe { GetProcessId(owned.0) };
    Ok(pid)
}
