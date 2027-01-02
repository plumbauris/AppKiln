use crate::driver::{
    CommandOutput, CommandSpec, LaunchSpec, OutputLineSink, ProgressEvent, ProgressSink,
    RunningSandboxHandle, SandboxCapabilities, SandboxContext, SandboxDriver, SandboxError,
    SandboxHandleId,
};
use crate::env::EnvBuilder;
use crate::job::{post_wm_close_to_pids, JobObjectGuard};
use crate::port::PortBroker;
use crate::runtime::{RuntimeCatalog, RuntimeKind, RuntimeManager};
use crate::toolchain_manager::{
    resolve_internal_toolchain_program, MsvcEnvManifest, ToolchainManager,
};
use async_trait::async_trait;
use fictil_core::{FictilRoot, RuntimeSpec, Settings};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

const READER_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const UV_PYTHON_FIND_TIMEOUT: Duration = Duration::from_secs(15);
const UV_PYTHON_INSTALL_TIMEOUT: Duration = Duration::from_secs(300);

pub struct WinUserlandSandbox {
    root: FictilRoot,
    settings: Arc<RwLock<Settings>>,
    runtime_manager: RuntimeManager,
    active_jobs: Arc<Mutex<HashMap<SandboxHandleId, JobObjectGuard>>>,
}

impl WinUserlandSandbox {
    pub fn new(root: FictilRoot, settings: Settings) -> Self {
        Self::with_catalog(root, settings, RuntimeCatalog::default_windows_x64())
    }

    pub fn with_catalog(root: FictilRoot, settings: Settings, catalog: RuntimeCatalog) -> Self {
        let runtime_manager = RuntimeManager::new(root.clone(), catalog);
        Self {
            root,
            settings: Arc::new(RwLock::new(settings)),
            runtime_manager,
            active_jobs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn update_settings(&self, next: Settings) {
        let mut guard = self
            .settings
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = next;
    }

    pub fn root(&self) -> &FictilRoot {
        &self.root
    }

    pub fn current_settings(&self) -> Settings {
        self.settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn runtime_manager(&self) -> &RuntimeManager {
        &self.runtime_manager
    }

    /// Resolves bare managed runtime command names (`uv`, `node`, `pnpm`, `git`,
    /// `python`, `python3`, `pythonw`) to their full path under `<FictilRoot>/runtimes/`
    /// or `<FictilRoot>/store/uv-python/` because `CreateProcessW` with
    /// `lpApplicationName = NULL` searches the parent `PATH`, not child `lpEnvironment`.
    fn resolve_program(&self, program: &Path, cwd: &Path) -> PathBuf {
        if !program.is_absolute() && program.components().count() > 1 {
            let candidate = cwd.join(program);
            if candidate.is_file() {
                return candidate;
            }
        }
        if program.components().count() == 1 {
            let raw = program.to_string_lossy();
            let stem = strip_exe_suffix(&raw).to_ascii_lowercase();
            let kind = match stem.as_str() {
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
            if matches!(stem.as_str(), "python" | "python3" | "pythonw") {
                let exe_name = if stem == "pythonw" {
                    "pythonw.exe"
                } else {
                    "python.exe"
                };
                if let Some(managed) = find_managed_python_in_store(&self.root, None, exe_name) {
                    return managed;
                }
            }
            if let Some(resolved) = resolve_internal_toolchain_program(&self.root, &stem) {
                return resolved;
            }
            let local_in_cwd = cwd.join(program);
            if local_in_cwd.is_file() {
                return local_in_cwd;
            }
        }
        program.to_path_buf()
    }

    async fn ensure_managed_python(
        &self,
        uv_bin: &Path,
        raw_version: &str,
        settings: &Settings,
        progress: Option<ProgressSink>,
    ) -> Result<PathBuf, SandboxError> {
        let version = raw_version.trim();
        validate_python_version_spec(version)?;

        if let Some(existing) = find_managed_python_in_store(&self.root, Some(version), "python.exe")
        {
            emit_python_progress(&progress, "cached");
            return Ok(existing);
        }

        let temp_dir = self.root.temp_dir();
        let _ = fs::create_dir_all(&temp_dir);
        let uv_python_dir = self.root.store_dir().join("uv-python");
        let _ = fs::create_dir_all(&uv_python_dir);
        let mut env = EnvBuilder::build(&self.root, &temp_dir, settings, &HashMap::new());
        env.insert("UV_PYTHON_PREFERENCE".into(), "only-managed".into());

        // Check via `uv python find <ver>` with UV_PYTHON_PREFERENCE=only-managed first.
        if let Ok(found) = run_uv_python_cmd(
            uv_bin,
            &["python", "find", version],
            &env,
            UV_PYTHON_FIND_TIMEOUT,
        )
        .await
        {
            if found.exit_code == 0 {
                let candidate = PathBuf::from(found.stdout.trim());
                if candidate.is_file() {
                    emit_python_progress(&progress, "cached");
                    return Ok(candidate);
                }
            }
        }

        emit_python_progress(&progress, "downloading");
        let primary_mirror = env.get("UV_PYTHON_INSTALL_MIRROR").cloned();
        let candidates =
            python_install_mirror_candidates(primary_mirror.as_deref(), settings.mirror_preset);
        let mut last_err_msg: Option<String> = None;
        let mut installed_ok = false;

        for (idx, candidate_mirror) in candidates.iter().enumerate() {
            let mut attempt_env = env.clone();
            match candidate_mirror {
                Some(url) => {
                    attempt_env.insert("UV_PYTHON_INSTALL_MIRROR".into(), url.clone());
                }
                None => {
                    attempt_env.remove("UV_PYTHON_INSTALL_MIRROR");
                }
            }
            if idx > 0 {
                emit_python_progress(&progress, "downloading (mirror fallback)");
            }
            let install_out = run_uv_python_cmd(
                uv_bin,
                &["python", "install", version],
                &attempt_env,
                UV_PYTHON_INSTALL_TIMEOUT,
            )
            .await?;
            if install_out.exit_code == 0 {
                installed_ok = true;
                break;
            }
            let detail = if install_out.stderr.trim().is_empty() {
                install_out.stdout.trim()
            } else {
                install_out.stderr.trim()
            };
            last_err_msg = Some(format!(
                "uv python install {version} failed (exit {}): {detail}",
                install_out.exit_code
            ));
        }

        if !installed_ok {
            return Err(SandboxError::Runtime(last_err_msg.unwrap_or_else(|| {
                format!("uv python install {version} failed")
            })));
        }

        if let Some(installed) =
            find_managed_python_in_store(&self.root, Some(version), "python.exe")
        {
            emit_python_progress(&progress, "ready");
            return Ok(installed);
        }

        let after_find = run_uv_python_cmd(
            uv_bin,
            &["python", "find", version],
            &env,
            UV_PYTHON_FIND_TIMEOUT,
        )
        .await?;
        if after_find.exit_code == 0 {
            let candidate = PathBuf::from(after_find.stdout.trim());
            if candidate.is_file() {
                emit_python_progress(&progress, "ready");
                return Ok(candidate);
            }
        }

        Err(SandboxError::Runtime(format!(
            "uv python install {version} completed but managed python executable was not found in {}",
            uv_python_dir.display()
        )))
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
        let settings = self.current_settings();
        let mirror = settings.mirror_preset;
        let mirror_config = &settings.mirror_config;
        let inherit_proxy = settings.inherit_system_proxy;
        let extra_toolchains = spec.effective_toolchains();
        let py_ver_opt = spec
            .python
            .as_deref()
            .or_else(|| extra_toolchains.get("python").map(String::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(py_ver) = py_ver_opt {
            let uv_bin = self
                .runtime_manager
                .ensure_runtime_with_options(
                    RuntimeKind::Uv,
                    mirror,
                    mirror_config,
                    inherit_proxy,
                    progress.clone(),
                )
                .await?;
            self.ensure_managed_python(&uv_bin, py_ver, &settings, progress.clone())
                .await?;
        } else if extra_toolchains.contains_key("uv") {
            self.runtime_manager
                .ensure_runtime_with_options(
                    RuntimeKind::Uv,
                    mirror,
                    mirror_config,
                    inherit_proxy,
                    progress.clone(),
                )
                .await?;
        }
        if spec.node.is_some()
            || extra_toolchains.contains_key("node")
            || extra_toolchains.contains_key("pnpm")
        {
            self.runtime_manager
                .ensure_runtime_with_options(
                    RuntimeKind::Node,
                    mirror,
                    mirror_config,
                    inherit_proxy,
                    progress.clone(),
                )
                .await?;
            self.runtime_manager
                .ensure_runtime_with_options(
                    RuntimeKind::Pnpm,
                    mirror,
                    mirror_config,
                    inherit_proxy,
                    progress.clone(),
                )
                .await?;
            // Many Node/Vite build configs (e.g. Omni-Tools `vite.config.ts`) invoke
            // `git rev-parse --short HEAD` inside the isolated sandbox PATH; ensure
            // portable MinGit is available whenever the runtime catalog provides it.
            if self.runtime_manager.has_asset(RuntimeKind::MinGit) {
                self.runtime_manager
                    .ensure_runtime_with_options(
                        RuntimeKind::MinGit,
                        mirror,
                        mirror_config,
                        inherit_proxy,
                        progress.clone(),
                    )
                    .await?;
            }
        }
        // Provision any additional data-driven toolchains declared under `spec.toolchains`
        // (e.g. `go`, `rust`, `cmake`, `ninja`, `llvm-mingw`, `sccache`, `dotnet`).
        if extra_toolchains
            .keys()
            .any(|k| !matches!(k.as_str(), "node" | "python" | "uv" | "pnpm" | "git"))
        {
            let tc_mgr = ToolchainManager::default_windows_x64(self.root.clone());
            for id in extra_toolchains.keys() {
                if matches!(id.as_str(), "node" | "python" | "uv" | "pnpm" | "git") {
                    continue;
                }
                if id.eq_ignore_ascii_case("msvc")
                    && tc_mgr.resolve_installed("msvc").is_none()
                    && MsvcEnvManifest::detect_host_readonly().is_some()
                {
                    if let Some(ref sink) = progress {
                        sink(ProgressEvent {
                            runtime: "msvc".into(),
                            stage: "host_detected".into(),
                            downloaded_bytes: 0,
                            total_bytes: None,
                        });
                    }
                    continue;
                }
                tc_mgr
                    .ensure_toolchain(
                        id,
                        mirror,
                        mirror_config,
                        inherit_proxy,
                        false,
                        progress.clone(),
                    )
                    .await?;
            }
        }
        Ok(())
    }

    async fn exec_command(
        &self,
        ctx: &SandboxContext,
        cmd: CommandSpec,
    ) -> Result<CommandOutput, SandboxError> {
        self.exec_command_streaming(ctx, cmd, None).await
    }

    async fn exec_command_streaming(
        &self,
        ctx: &SandboxContext,
        cmd: CommandSpec,
        on_line: Option<OutputLineSink>,
    ) -> Result<CommandOutput, SandboxError> {
        ensure_sandbox_dirs(&ctx.sandbox_dir)?;

        let mut merged_extra = ctx.extra_env.clone();
        merged_extra.extend(cmd.env);
        let env = EnvBuilder::build(&self.root, &ctx.sandbox_dir, &ctx.settings, &merged_extra);
        let program = self.resolve_program(&cmd.program, &cmd.cwd);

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

        let stdout_task = child
            .stdout
            .take()
            .map(|r| spawn_streaming_pipe_reader(r, on_line.clone()));
        let stderr_task = child
            .stderr
            .take()
            .map(|r| spawn_streaming_pipe_reader(r, on_line));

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
        let program = self.resolve_program(&launch_spec.program, &launch_spec.cwd);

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

    async fn graceful_stop(
        &self,
        handle_id: &SandboxHandleId,
        timeout_budget: Duration,
    ) -> Result<(), SandboxError> {
        if !timeout_budget.is_zero() {
            let pids = self.list_pids(handle_id).await?;
            if pids.is_empty() {
                let mut jobs = self
                    .active_jobs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                jobs.remove(handle_id);
                return Ok(());
            }
            let posted = post_wm_close_to_pids(&pids);
            if posted > 0 {
                let deadline = tokio::time::Instant::now() + timeout_budget;
                loop {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    match self.list_pids(handle_id).await {
                        Ok(remaining) if remaining.is_empty() => {
                            let mut jobs = self
                                .active_jobs
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            jobs.remove(handle_id);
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
        WinUserlandSandbox::update_settings(self, next);
    }
}

fn ensure_sandbox_dirs(sandbox_dir: &Path) -> Result<(), SandboxError> {
    let userdata = sandbox_dir.join("userdata");
    let home = userdata.join("home");
    for dir in [
        sandbox_dir.to_path_buf(),
        sandbox_dir.join("temp"),
        home.clone(),
        // Standard Windows Shell profile folders so native IFileOpenDialog / IFileSaveDialog
        // navigation links (Desktop, Documents, Downloads, etc.) never pop "Location is not available".
        home.join("Desktop"),
        home.join("Documents"),
        home.join("Downloads"),
        home.join("Pictures"),
        home.join("Music"),
        home.join("Videos"),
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

fn validate_python_version_spec(version: &str) -> Result<(), SandboxError> {
    if version.is_empty()
        || !version.as_bytes()[0].is_ascii_digit()
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
    {
        return Err(SandboxError::InvalidConfig(format!(
            "invalid managed Python version spec: {version:?}"
        )));
    }
    Ok(())
}

fn emit_python_progress(progress: &Option<ProgressSink>, stage: &str) {
    if let Some(sink) = progress {
        sink(ProgressEvent {
            runtime: "python".into(),
            stage: stage.into(),
            downloaded_bytes: 0,
            total_bytes: None,
        });
    }
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Searches `<FictilRoot>/store/uv-python/` for an installed standalone Python
/// executable (skipping symlinks/reparse points). When `version_prefix` is
/// provided (e.g. `"3.12"`), matches directory names like `cpython-3.12.*`.
fn find_managed_python_in_store(
    root: &FictilRoot,
    version_prefix: Option<&str>,
    exe_name: &str,
) -> Option<PathBuf> {
    let base = root.store_dir().join("uv-python");
    let entries = fs::read_dir(&base).ok()?;
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    let expected_tag = version_prefix.map(|v| format!("-{v}"));

    for entry in entries.flatten() {
        let dir_path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&dir_path) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) || !meta.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if let Some(ref tag) = expected_tag {
            let tag_lower = tag.to_ascii_lowercase();
            let matches_ver = dir_name.find(&tag_lower).is_some_and(|idx| {
                let after = &dir_name[idx + tag_lower.len()..];
                after.is_empty() || after.starts_with('.') || after.starts_with('-')
            });
            if !matches_ver {
                continue;
            }
        }
        let exe_path = dir_path.join(exe_name);
        if let Ok(exe_meta) = fs::symlink_metadata(&exe_path) {
            if !is_reparse_or_symlink(&exe_meta) && exe_meta.is_file() {
                candidates.push((dir_name, exe_path));
            }
        }
    }

    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates.into_iter().next().map(|(_, p)| p)
}

async fn run_uv_python_cmd(
    uv_bin: &Path,
    args: &[&str],
    env: &HashMap<String, String>,
    cmd_timeout: Duration,
) -> Result<CommandOutput, SandboxError> {
    let mut cmd = Command::new(uv_bin);
    cmd.args(args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .creation_flags(CREATE_NO_WINDOW.0);

    let mut child = cmd.spawn().map_err(|e| {
        SandboxError::ProcessSpawn(format!("failed to spawn {}: {e}", uv_bin.display()))
    })?;
    let stdout_task = child.stdout.take().map(spawn_pipe_reader);
    let stderr_task = child.stderr.take().map(spawn_pipe_reader);

    match timeout(cmd_timeout, child.wait()).await {
        Ok(Ok(status)) => {
            let stdout = finish_pipe_reader(stdout_task).await;
            let stderr = finish_pipe_reader(stderr_task).await;
            Ok(CommandOutput {
                exit_code: status.code().unwrap_or(-1),
                stdout,
                stderr,
            })
        }
        Ok(Err(err)) => {
            abort_pipe_reader(stdout_task);
            abort_pipe_reader(stderr_task);
            Err(SandboxError::Io(err))
        }
        Err(_) => {
            let _ = child.kill().await;
            abort_pipe_reader(stdout_task);
            abort_pipe_reader(stderr_task);
            Err(SandboxError::Timeout(format!(
                "uv {:?} timed out after {:?}",
                args, cmd_timeout
            )))
        }
    }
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

pub fn strip_ansi_escapes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if matches!(chars.peek(), Some('[')) {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            } else if matches!(chars.peek(), Some(']')) {
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' && matches!(chars.peek(), Some('\\')) {
                        chars.next();
                        break;
                    }
                }
            }
            continue;
        }
        if !ch.is_control() || ch == '\t' || ch == '\n' {
            out.push(ch);
        }
    }
    out
}

pub fn decode_console_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{
            MultiByteToWideChar, CP_ACP, CP_OEMCP, MB_ERR_INVALID_CHARS, MULTI_BYTE_TO_WIDE_CHAR_FLAGS,
        };
        let try_cp = |cp: u32, flags: MULTI_BYTE_TO_WIDE_CHAR_FLAGS| -> Option<String> {
            let needed = unsafe { MultiByteToWideChar(cp, flags, bytes, None) };
            if needed <= 0 {
                return None;
            }
            let mut wide = vec![0u16; needed as usize];
            let written = unsafe { MultiByteToWideChar(cp, flags, bytes, Some(&mut wide)) };
            if written <= 0 {
                return None;
            }
            Some(String::from_utf16_lossy(&wide[..written as usize]))
        };
        if let Some(decoded) = try_cp(CP_ACP, MB_ERR_INVALID_CHARS)
            .or_else(|| try_cp(CP_OEMCP, MB_ERR_INVALID_CHARS))
            .or_else(|| try_cp(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0)))
        {
            return decoded;
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn emit_cleaned_line(raw_line: &[u8], sink: &OutputLineSink, last_line: &mut String) {
    let text = decode_console_bytes(raw_line);
    let cleaned = strip_ansi_escapes(&text).trim().to_string();
    if cleaned.is_empty() || cleaned == *last_line {
        return;
    }
    *last_line = cleaned.clone();
    sink(&cleaned);
}

fn spawn_pipe_reader<R: AsyncRead + Unpin + Send + 'static>(
    reader: R,
) -> tokio::task::JoinHandle<Vec<u8>> {
    spawn_streaming_pipe_reader(reader, None)
}

fn spawn_streaming_pipe_reader<R: AsyncRead + Unpin + Send + 'static>(
    mut reader: R,
    on_line: Option<OutputLineSink>,
) -> tokio::task::JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let mut buf = Vec::new();
        let Some(sink) = on_line else {
            let _ = reader.read_to_end(&mut buf).await;
            return buf;
        };

        let mut chunk = [0u8; 4096];
        let mut line_buf = Vec::new();
        let mut last_line = String::new();
        loop {
            match reader.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => {
                    let slice = &chunk[..n];
                    buf.extend_from_slice(slice);
                    for &b in slice {
                        if b == b'\n' || b == b'\r' {
                            if !line_buf.is_empty() {
                                emit_cleaned_line(&line_buf, &sink, &mut last_line);
                                line_buf.clear();
                            }
                        } else if line_buf.len() < 4096 {
                            line_buf.push(b);
                        }
                    }
                }
                Err(_) => break,
            }
        }
        if !line_buf.is_empty() {
            emit_cleaned_line(&line_buf, &sink, &mut last_line);
        }
        buf
    })
}

async fn finish_pipe_reader(task: Option<tokio::task::JoinHandle<Vec<u8>>>) -> String {
    let Some(handle) = task else {
        return String::new();
    };
    match timeout(READER_DRAIN_TIMEOUT, handle).await {
        Ok(Ok(bytes)) => decode_console_bytes(&bytes),
        _ => String::new(),
    }
}

fn python_install_mirror_candidates(
    primary_mirror: Option<&str>,
    preset: fictil_core::MirrorPreset,
) -> Vec<Option<String>> {
    let trimmed_primary = primary_mirror
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(primary) = trimmed_primary else {
        return vec![None];
    };
    let mut out = vec![Some(primary.to_string())];
    if preset == fictil_core::MirrorPreset::China
        && !primary.eq_ignore_ascii_case(crate::env::CHINA_UV_PYTHON_MIRROR)
        && !primary.to_ascii_lowercase().contains("registry.npmmirror.com")
    {
        out.push(Some(crate::env::CHINA_UV_PYTHON_MIRROR.to_string()));
    }
    // Always fall back to upstream GitHub Releases if a mirror returns 404 or times out.
    out.push(None);
    out
}

fn abort_pipe_reader(task: Option<tokio::task::JoinHandle<Vec<u8>>>) {
    if let Some(handle) = task {
        handle.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fictil_core::MirrorPreset;

    #[test]
    fn strip_ansi_escapes_removes_sgr_and_osc_sequences() {
        assert_eq!(
            strip_ansi_escapes("\x1b[32mProgress:\x1b[0m resolved 42, downloaded 5"),
            "Progress: resolved 42, downloaded 5"
        );
        assert_eq!(
            strip_ansi_escapes("\x1b]0;title\x07+ react 19.0.0"),
            "+ react 19.0.0"
        );
    }

    #[test]
    fn decode_console_bytes_preserves_utf8_and_decodes_non_utf8_ansi() {
        assert_eq!(decode_console_bytes("正常 UTF-8 日志".as_bytes()), "正常 UTF-8 日志");
        // Non-UTF-8 bytes (e.g. GBK/CP936 PowerShell stderr on Chinese Windows) must decode cleanly without replacement chars when matching system ANSI codepage.
        let gbk_node_err = b"node : \xce\xde\xb7\xa8\xbd\xab\xa1\xb0node\xa1\xb1\xca\xb6\xb1\xf0";
        let decoded = decode_console_bytes(gbk_node_err);
        assert!(decoded.starts_with("node : "));
        assert!(
            !decoded.contains('\u{fffd}'),
            "expected native Windows ANSI decoding without U+FFFD mojibake, got: {decoded:?}"
        );
    }

    #[test]
    fn strip_exe_suffix_handles_non_ascii_without_panicking() {
        assert_eq!(strip_exe_suffix("工具"), "工具");
        assert_eq!(strip_exe_suffix("脚本.EXE"), "脚本");
        assert_eq!(strip_exe_suffix("node.exe"), "node");
        assert_eq!(strip_exe_suffix(".exe"), "");
        assert_eq!(strip_exe_suffix("uv"), "uv");
    }

    #[test]
    fn update_settings_mutates_existing_sandbox_and_preserves_active_jobs_map() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        let sandbox = WinUserlandSandbox::new(root, Settings::default());
        let jobs_ptr_before = Arc::as_ptr(&sandbox.active_jobs);

        let mut next = Settings::default();
        next.mirror_preset = MirrorPreset::China;
        next.mirror_config.uv_python_mirror = Some("https://mirror.example/uv".into());
        sandbox.update_settings(next.clone());

        assert_eq!(sandbox.current_settings().mirror_preset, MirrorPreset::China);
        assert_eq!(
            sandbox.current_settings().mirror_config.uv_python_mirror.as_deref(),
            Some("https://mirror.example/uv")
        );
        assert_eq!(Arc::as_ptr(&sandbox.active_jobs), jobs_ptr_before);
    }

    #[test]
    fn resolve_program_prefers_managed_python_under_store_uv_python() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let sandbox = WinUserlandSandbox::new(root.clone(), Settings::default());

        // Without managed Python installed, bare `python` falls back unchanged for parent PATH lookup.
        assert_eq!(
            sandbox.resolve_program(Path::new("python"), tmp.path()),
            PathBuf::from("python")
        );

        // Stage two managed Python versions; newest matching entry wins.
        let py311 = root
            .store_dir()
            .join("uv-python")
            .join("cpython-3.11.9-windows-x86_64-none");
        let py312 = root
            .store_dir()
            .join("uv-python")
            .join("cpython-3.12.7-windows-x86_64-none");
        fs::create_dir_all(&py311).unwrap();
        fs::create_dir_all(&py312).unwrap();
        fs::write(py311.join("python.exe"), b"py311").unwrap();
        fs::write(py312.join("python.exe"), b"py312").unwrap();
        fs::write(py312.join("pythonw.exe"), b"py312w").unwrap();

        assert_eq!(
            sandbox.resolve_program(Path::new("python"), tmp.path()),
            py312.join("python.exe")
        );
        assert_eq!(
            sandbox.resolve_program(Path::new("python3"), tmp.path()),
            py312.join("python.exe")
        );
        assert_eq!(
            sandbox.resolve_program(Path::new("pythonw"), tmp.path()),
            py312.join("pythonw.exe")
        );
        assert_eq!(
            find_managed_python_in_store(&root, Some("3.11"), "python.exe"),
            Some(py311.join("python.exe"))
        );
        assert_eq!(
            find_managed_python_in_store(&root, Some("3.13"), "python.exe"),
            None
        );
        assert!(validate_python_version_spec("3.12").is_ok());
        assert!(validate_python_version_spec("--flag").is_err());
    }

    #[test]
    fn python_install_mirror_candidates_fall_back_to_npmmirror_and_upstream() {
        let china_default = python_install_mirror_candidates(
            Some(crate::env::CHINA_UV_PYTHON_MIRROR),
            MirrorPreset::China,
        );
        assert_eq!(
            china_default,
            vec![Some(crate::env::CHINA_UV_PYTHON_MIRROR.to_string()), None]
        );

        let china_legacy_nju = python_install_mirror_candidates(
            Some("https://mirror.nju.edu.cn/github-release/astral-sh/python-build-standalone/"),
            MirrorPreset::China,
        );
        assert_eq!(
            china_legacy_nju,
            vec![
                Some(
                    "https://mirror.nju.edu.cn/github-release/astral-sh/python-build-standalone/"
                        .to_string()
                ),
                Some(crate::env::CHINA_UV_PYTHON_MIRROR.to_string()),
                None,
            ]
        );

        let custom = python_install_mirror_candidates(
            Some("https://custom.mirror.example/py/"),
            MirrorPreset::Custom,
        );
        assert_eq!(
            custom,
            vec![Some("https://custom.mirror.example/py/".to_string()), None]
        );

        assert_eq!(
            python_install_mirror_candidates(None, MirrorPreset::Global),
            vec![None]
        );
    }
}
