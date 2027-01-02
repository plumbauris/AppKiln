use crate::supervisor::byok::redact_byok_token_patterns;
use crate::supervisor::state::{
    is_reparse_or_symlink, is_safe_file_within, load_and_normalize_manifest, merge_command_env,
    DenyAllPrompter, ManagedAppSupervisor, RebuildOutcome, ServeMode,
};
use fictil_agent::{
    ensure_tauri_custom_protocol_feature, is_compiled_build_step, resolve_trusted_runtime_stem,
    PolicyDecision, ToolPolicyGate,
};
use fictil_core::{
    is_protected_manifest_env_key, AppKind, AppState, DeclaredPermissions, FictilManifest,
    FictilRoot, IsolationLevel, NetworkPolicy, Settings,
};
use fictil_gateway::{AppEgressPolicy, UpstreamTarget};
use fictil_sandbox::{CommandSpec, SandboxContext};
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const DEFAULT_BUILD_TIMEOUT: Duration = Duration::from_secs(300);
const DEFAULT_SETUP_TIMEOUT: Duration = Duration::from_secs(300);
const COMPILED_SETUP_TIMEOUT: Duration = Duration::from_secs(1800);

/// Package registry and China-mirror domains permitted during Stage 1 dependency
/// fetch of a two-stage compiled build. Stage 2 (actual compilation) runs strictly
/// offline inside `WinAppContainerSandbox` (`NetworkPolicy::Offline`).
pub const BUILD_STAGE1_ALLOWED_REGISTRY_DOMAINS: &[&str] = &[
    "proxy.golang.org",
    "sum.golang.org",
    "goproxy.cn",
    "goproxy.io",
    "crates.io",
    "static.crates.io",
    "index.crates.io",
    "rsproxy.cn",
    "api.nuget.org",
    "registry.npmjs.org",
    "registry.npmmirror.com",
    "pypi.org",
    "files.pythonhosted.org",
    "pypi.tuna.tsinghua.edu.cn",
    "mirrors.tuna.tsinghua.edu.cn",
    "github.com",
    "objects.githubusercontent.com",
    "raw.githubusercontent.com",
];

impl ManagedAppSupervisor {
    pub async fn run_static_build(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
        manifest: &FictilManifest,
    ) -> Result<Result<PathBuf, String>, String> {
        self.run_static_build_with_timeout(root, settings, app_id, manifest, DEFAULT_BUILD_TIMEOUT)
            .await
    }

    pub(crate) async fn run_static_build_with_timeout(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
        manifest: &FictilManifest,
        timeout: Duration,
    ) -> Result<Result<PathBuf, String>, String> {
        let Some(build) = manifest.build.as_ref() else {
            return Err("app manifest does not define a build spec".into());
        };
        let driver = self
            .resolve_driver_for_app(root, app_id, manifest)
            .ok_or_else(|| "fictil_root is not configured".to_string())?;
        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        let policy = ToolPolicyGate::new(
            sandbox_dir.clone(),
            app_id.to_string(),
            Arc::new(DenyAllPrompter),
        );
        let mut build_args = build.args.clone();
        let workspace_dir = sandbox_dir.join("workspace");
        ensure_tauri_custom_protocol_feature(
            &workspace_dir,
            &workspace_dir,
            &build.cmd,
            &mut build_args,
        );
        let build_cwd = validate_manifest_command_for_exec(
            root,
            &sandbox_dir,
            &policy,
            &build.cmd,
            &build_args,
            ".",
        )?;
        let Some(static_dist) = build.static_dist_trimmed() else {
            return Err("app manifest build does not define staticDist".into());
        };
        // Validate staticDist containment BEFORE executing build so untrusted manifests
        // cannot direct static serving outside workspace/.
        validate_static_dist_target_lexical(&sandbox_dir, static_dist)?;

        let extra_env = self.load_app_extra_env(root, settings, app_id)?;
        let redactor = self.build_redactor_for_app(root, app_id);
        let sandbox_ctx = SandboxContext {
            app_id: app_id.to_string(),
            sandbox_dir: sandbox_dir.clone(),
            manifest: manifest.clone(),
            settings: settings.clone(),
            extra_env,
        };
        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }
        let output = match driver
            .exec_command(
                &sandbox_ctx,
                CommandSpec {
                    program: PathBuf::from(&build.cmd),
                    args: build.args.clone(),
                    cwd: build_cwd,
                    env: HashMap::new(),
                    timeout,
                    hide_window: true,
                },
            )
            .await
        {
            Ok(out) => out,
            Err(err) => {
                let scrubbed =
                    redact_byok_token_patterns(&redactor.redact(&format!("build failed: {err}")));
                return Ok(Err(scrubbed));
            }
        };

        if output.exit_code != 0 {
            let combined = format_command_output(&output.stdout, &output.stderr);
            let scrubbed = redact_byok_token_patterns(&redactor.redact(&combined));
            let msg = if scrubbed.trim().is_empty() {
                format!("build exited with code {}", output.exit_code)
            } else {
                format!("build exited with code {}: {scrubbed}", output.exit_code)
            };
            return Ok(Err(msg));
        }

        match resolve_safe_static_dist(&sandbox_dir, static_dist) {
            Ok(dist_dir) => Ok(Ok(dist_dir)),
            Err(err) => Ok(Err(redact_byok_token_patterns(&redactor.redact(&err)))),
        }
    }

    /// Atomically switches an already-running `DevServer` web app to `StaticDist`
    /// and terminates its dev server tree without re-running the build.
    /// Returns `Ok(true)` when a live `DevServer` was switched, `Ok(false)` otherwise.
    pub async fn switch_running_to_static_dir(
        &self,
        app_id: &str,
        dist_dir: PathBuf,
    ) -> Result<bool, String> {
        let launch_lock = self.app_launch_lock(app_id);
        let _guard = launch_lock.lock().await;

        if self.is_shutting_down() {
            return Err("daemon is shutting down".to_string());
        }
        if self.is_deleting(app_id) {
            return Err(format!("app '{app_id}' is being deleted"));
        }

        let default_driver = self
            .default_driver()
            .ok_or_else(|| "fictil_root is not configured".to_string())?;

        let detached = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.is_shutting_down() || self.is_deleting(app_id) {
                None
            } else if let Some(entry) = apps.get_mut(app_id) {
                if entry.kind == AppKind::Web && entry.serve_mode == ServeMode::DevServer {
                    self.gateway
                        .set_route(app_id, UpstreamTarget::StaticDir { path: dist_dir })?;
                    let old_driver = entry.driver.take().unwrap_or(default_driver);
                    let old_handle = entry.handle_id.take();
                    let old_watch_stop =
                        std::mem::replace(&mut entry.backend_watch_stop, CancellationToken::new());
                    let old_watch_task = entry.backend_watch_task.take();
                    entry.root_pid = 0;
                    entry.serve_mode = ServeMode::StaticDist;
                    Some((old_driver, old_handle, old_watch_stop, old_watch_task))
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some((old_driver, old_handle, old_watch_stop, old_watch_task)) = detached {
            old_watch_stop.cancel();
            if let Some(handle_id) = old_handle {
                let _ = old_driver.terminate_tree(&handle_id).await;
            }
            if let Some(task) = old_watch_task {
                task.abort();
                let _ = task.await;
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub async fn rebuild_and_switch_to_static(
        self: &Arc<Self>,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
    ) -> Result<RebuildOutcome, String> {
        let launch_lock = self.app_launch_lock(app_id);
        let _guard = launch_lock.lock().await;

        if self.is_shutting_down() {
            return Err("daemon is shutting down".to_string());
        }
        if self.is_deleting(app_id) {
            return Err(format!("app '{app_id}' is being deleted"));
        }

        let default_driver = self
            .default_driver()
            .ok_or_else(|| "fictil_root is not configured".to_string())?;
        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        if !sandbox_dir.is_dir() {
            return Err(format!("sandbox not found for app '{app_id}'"));
        }
        let manifest = load_and_normalize_manifest(&sandbox_dir, app_id)?;
        if let Some(build) = manifest.build.as_ref() {
            if build.output_binary_trimmed().is_some() {
                match self
                    .run_binary_build(root, settings, app_id, &manifest)
                    .await?
                {
                    Ok(bin_path) => {
                        return Ok(RebuildOutcome::RebuiltBinary {
                            binary_path: bin_path.to_string_lossy().into_owned(),
                        });
                    }
                    Err(error) => return Ok(RebuildOutcome::FallbackToDev { error }),
                }
            }
        }
        if manifest.kind != AppKind::Web || manifest.build.is_none() {
            return Ok(RebuildOutcome::NotApplicable);
        }

        let dist_dir = match self.run_static_build(root, settings, app_id, &manifest).await? {
            Ok(dir) => dir,
            Err(error) => return Ok(RebuildOutcome::FallbackToDev { error }),
        };

        // Atomically switch active route to StaticDir and terminate the dev server tree.
        let detached = {
            let mut apps = self
                .apps
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.is_shutting_down() || self.is_deleting(app_id) {
                None
            } else if let Some(entry) = apps.get_mut(app_id) {
                self.gateway.set_route(
                    app_id,
                    UpstreamTarget::StaticDir {
                        path: dist_dir.clone(),
                    },
                )?;
                let old_driver = entry.driver.take().unwrap_or(default_driver);
                let old_handle = entry.handle_id.take();
                let old_watch_stop =
                    std::mem::replace(&mut entry.backend_watch_stop, CancellationToken::new());
                let old_watch_task = entry.backend_watch_task.take();
                entry.root_pid = 0;
                entry.serve_mode = ServeMode::StaticDist;
                Some((old_driver, old_handle, old_watch_stop, old_watch_task))
            } else {
                None
            }
        };

        if let Some((old_driver, old_handle, old_watch_stop, old_watch_task)) = detached {
            old_watch_stop.cancel();
            if let Some(handle_id) = old_handle {
                let _ = old_driver.terminate_tree(&handle_id).await;
            }
            if let Some(task) = old_watch_task {
                task.abort();
                let _ = task.await;
            }
            Ok(RebuildOutcome::SwitchedToStatic {
                dist_dir: dist_dir.to_string_lossy().into_owned(),
            })
        } else {
            Ok(RebuildOutcome::NotApplicable)
        }
    }

    pub async fn run_setup_commands(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
        manifest: &FictilManifest,
    ) -> Result<(), String> {
        if manifest.setup.is_empty() {
            return Ok(());
        }
        let driver = self
            .resolve_driver_for_app(root, app_id, manifest)
            .ok_or_else(|| "fictil_root is not configured".to_string())?;
        driver
            .ensure_runtimes(&manifest.runtimes, None)
            .await
            .map_err(|e| format!("failed to provision required runtimes: {e}"))?;
        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        let workspace_dir = sandbox_dir.join("workspace");
        let policy = ToolPolicyGate::new(
            sandbox_dir.clone(),
            app_id.to_string(),
            Arc::new(DenyAllPrompter),
        );
        let extra_env = self.load_app_extra_env(root, settings, app_id)?;
        let redactor = self.build_redactor_for_app(root, app_id);
        let sandbox_ctx = SandboxContext {
            app_id: app_id.to_string(),
            sandbox_dir: sandbox_dir.clone(),
            manifest: manifest.clone(),
            settings: settings.clone(),
            extra_env: extra_env.clone(),
        };

        for (idx, step) in manifest.setup.iter().enumerate() {
            for key in step.env.keys() {
                if is_protected_manifest_env_key(key) {
                    return Err(format!(
                        "manifest setup[{idx}].env must not set protected environment variable {key:?}"
                    ));
                }
            }
            let cwd_rel = step.cwd.as_deref().unwrap_or(".");
            let cwd_preview = policy
                .check_read_path(cwd_rel)
                .map_err(|e| format!("invalid command cwd {cwd_rel:?}: {e}"))?;
            let mut step_args = step.args.clone();
            ensure_tauri_custom_protocol_feature(
                &cwd_preview,
                &workspace_dir,
                &step.cmd,
                &mut step_args,
            );
            let cwd = validate_manifest_command_for_exec(
                root,
                &sandbox_dir,
                &policy,
                &step.cmd,
                &step_args,
                cwd_rel,
            )?;
            let step_timeout = if is_compiled_build_step(&step.cmd, &step_args) {
                COMPILED_SETUP_TIMEOUT
            } else {
                DEFAULT_SETUP_TIMEOUT
            };
            let step_env = merge_command_env(&step.env, &extra_env);
            let output = driver
                .exec_command(
                    &sandbox_ctx,
                    CommandSpec {
                        program: PathBuf::from(&step.cmd),
                        args: step_args,
                        cwd,
                        env: step_env,
                        timeout: step_timeout,
                        hide_window: true,
                    },
                )
                .await
                .map_err(|e| {
                    redact_byok_token_patterns(
                        &redactor.redact(&format!("setup[{idx}] failed: {e}")),
                    )
                })?;
            if output.exit_code != 0 {
                let combined = format_command_output(&output.stdout, &output.stderr);
                let scrubbed = redact_byok_token_patterns(&redactor.redact(&combined));
                return Err(format!(
                    "setup[{idx}] exited with code {}: {scrubbed}",
                    output.exit_code
                ));
            }
        }
        Ok(())
    }

    /// Executes a two-stage isolated native/compiled binary build (`build.outputBinary`):
    /// - **Stage 1 (Dependency Fetch)**: Runs `manifest.setup` (when declared) with a
    ///   temporary gateway egress allowlist limited strictly to official & China mirror
    ///   package registries (`BUILD_STAGE1_ALLOWED_REGISTRY_DOMAINS`).
    /// - **Stage 2 (Offline Isolated Compile)**: Runs `manifest.build` inside
    ///   `WinAppContainerSandbox` with `NetworkPolicy::Offline` (zero outbound network)
    ///   so malicious `build.rs` / `CMakeLists.txt` / proc-macros cannot exfiltrate data.
    pub async fn run_binary_build(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
        manifest: &FictilManifest,
    ) -> Result<Result<PathBuf, String>, String> {
        let timeout = manifest
            .build
            .as_ref()
            .filter(|b| is_compiled_build_step(&b.cmd, &b.args))
            .map(|_| COMPILED_SETUP_TIMEOUT)
            .unwrap_or(DEFAULT_BUILD_TIMEOUT);
        self.run_binary_build_with_timeout(root, settings, app_id, manifest, timeout)
            .await
    }

    pub(crate) async fn run_binary_build_with_timeout(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
        manifest: &FictilManifest,
        timeout: Duration,
    ) -> Result<Result<PathBuf, String>, String> {
        let Some(build) = manifest.build.as_ref() else {
            return Err("app manifest does not define a build spec".into());
        };
        let Some(output_binary) = build.output_binary_trimmed() else {
            return Err("app manifest build does not define outputBinary".into());
        };
        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        validate_output_binary_target_lexical(&sandbox_dir, output_binary)?;

        let policy = ToolPolicyGate::new(
            sandbox_dir.clone(),
            app_id.to_string(),
            Arc::new(DenyAllPrompter),
        );
        let mut build_args = build.args.clone();
        let workspace_dir = sandbox_dir.join("workspace");
        ensure_tauri_custom_protocol_feature(
            &workspace_dir,
            &workspace_dir,
            &build.cmd,
            &mut build_args,
        );
        let build_cwd = validate_manifest_command_for_exec(
            root,
            &sandbox_dir,
            &policy,
            &build.cmd,
            &build_args,
            ".",
        )?;

        if self.is_shutting_down() {
            return Err("daemon is shutting down".into());
        }

        // Ensure all required internal toolchains are ready before Stage 1 / Stage 2.
        let fetch_driver = self
            .resolve_driver_for_app(root, app_id, manifest)
            .ok_or_else(|| "fictil_root is not configured".to_string())?;
        fetch_driver
            .ensure_runtimes(&manifest.runtimes, None)
            .await
            .map_err(|e| format!("failed to provision required toolchains: {e}"))?;

        let redactor = self.build_redactor_for_app(root, app_id);
        let extra_env = self.load_app_extra_env(root, settings, app_id)?;

        // Stage 1: Dependency fetch (only if `manifest.setup` is non-empty) restricted to
        // package registry domains through Fictil's local egress allowlist proxy.
        if !manifest.setup.is_empty() {
            let fetch_app_key = format!("{app_id}--build-fetch");
            let fetch_policy = AppEgressPolicy {
                policy: NetworkPolicy::Allowlist,
                allowed_domains: BUILD_STAGE1_ALLOWED_REGISTRY_DOMAINS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                session_allowed_domains: Vec::new(),
                blocked_domains: Vec::new(),
            };
            let lease = self
                .gateway
                .issue_or_update_egress_policy(&fetch_app_key, fetch_policy)?;
            let mut stage1_extra = extra_env.clone();
            stage1_extra.insert("HTTP_PROXY".into(), lease.proxy_url.clone());
            stage1_extra.insert("HTTPS_PROXY".into(), lease.proxy_url.clone());
            stage1_extra.insert("http_proxy".into(), lease.proxy_url.clone());
            stage1_extra.insert("https_proxy".into(), lease.proxy_url.clone());

            let stage1_ctx = SandboxContext {
                app_id: app_id.to_string(),
                sandbox_dir: sandbox_dir.clone(),
                manifest: manifest.clone(),
                settings: settings.clone(),
                extra_env: stage1_extra.clone(),
            };

            let stage1_res = async {
                for (idx, step) in manifest.setup.iter().enumerate() {
                    for key in step.env.keys() {
                        if is_protected_manifest_env_key(key) {
                            return Err(format!(
                                "manifest setup[{idx}].env must not set protected key {key:?}"
                            ));
                        }
                    }
                    let cwd_rel = step.cwd.as_deref().unwrap_or(".");
                    let cwd = validate_manifest_command_for_exec(
                        root,
                        &sandbox_dir,
                        &policy,
                        &step.cmd,
                        &step.args,
                        cwd_rel,
                    )?;
                    let step_env = merge_command_env(&step.env, &stage1_extra);
                    let output = fetch_driver
                        .exec_command(
                            &stage1_ctx,
                            CommandSpec {
                                program: PathBuf::from(&step.cmd),
                                args: step.args.clone(),
                                cwd,
                                env: step_env,
                                timeout: DEFAULT_SETUP_TIMEOUT,
                                hide_window: true,
                            },
                        )
                        .await
                        .map_err(|e| format!("stage1 fetch setup[{idx}] failed: {e}"))?;
                    if output.exit_code != 0 {
                        let combined = format_command_output(&output.stdout, &output.stderr);
                        return Err(format!(
                            "stage1 fetch setup[{idx}] exited with code {}: {combined}",
                            output.exit_code
                        ));
                    }
                }
                Ok(())
            }
            .await;

            self.gateway.revoke_egress_policy(&fetch_app_key);

            if let Err(err) = stage1_res {
                let scrubbed = redact_byok_token_patterns(&redactor.redact(&err));
                return Ok(Err(scrubbed));
            }
        }

        // Stage 2: Offline isolated compile inside WinAppContainerSandbox (`NetworkPolicy::Offline`)
        // when available, falling back to `fetch_driver` only in mock-driver unit test registries.
        let compile_driver = self.appcontainer_driver().unwrap_or(fetch_driver);
        let mut offline_manifest = manifest.clone();
        offline_manifest.declared_permissions = Some(DeclaredPermissions {
            isolation_level: IsolationLevel::AppContainer,
            network_policy: NetworkPolicy::Offline,
            ..Default::default()
        });

        let mut stage2_env = HashMap::new();
        if !manifest.setup.is_empty() {
            // Hint Cargo/Go/NuGet to resolve strictly from local cache without waiting on DNS.
            stage2_env.insert("CARGO_NET_OFFLINE".into(), "true".into());
            stage2_env.insert("GOPROXY".into(), "off".into());
        }
        let stage2_ctx = SandboxContext {
            app_id: app_id.to_string(),
            sandbox_dir: sandbox_dir.clone(),
            manifest: offline_manifest,
            settings: settings.clone(),
            extra_env,
        };

        let _ = compile_driver.prepare_sandbox(&stage2_ctx).await;

        let output = match compile_driver
            .exec_command(
                &stage2_ctx,
                CommandSpec {
                    program: PathBuf::from(&build.cmd),
                    args: build_args,
                    cwd: build_cwd,
                    env: stage2_env,
                    timeout,
                    hide_window: true,
                },
            )
            .await
        {
            Ok(out) => out,
            Err(err) => {
                let scrubbed = redact_byok_token_patterns(
                    &redactor.redact(&format!("offline compile failed: {err}")),
                );
                return Ok(Err(scrubbed));
            }
        };

        if output.exit_code != 0 {
            let combined = format_command_output(&output.stdout, &output.stderr);
            let scrubbed = redact_byok_token_patterns(&redactor.redact(&combined));
            let msg = if scrubbed.trim().is_empty() {
                format!("offline compile exited with code {}", output.exit_code)
            } else {
                format!(
                    "offline compile exited with code {}: {scrubbed}",
                    output.exit_code
                )
            };
            return Ok(Err(msg));
        }

        match resolve_safe_output_binary(&sandbox_dir, output_binary) {
            Ok(bin_path) => Ok(Ok(bin_path)),
            Err(err) => Ok(Err(redact_byok_token_patterns(&redactor.redact(&err)))),
        }
    }
}

pub(crate) fn validate_output_binary_target_lexical(
    sandbox_dir: &Path,
    output_binary_rel: &str,
) -> Result<PathBuf, String> {
    let trimmed = output_binary_rel.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("build.outputBinary must not be empty".into());
    }
    let rel_path = Path::new(trimmed);
    if rel_path.is_absolute() || trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(format!(
            "build.outputBinary must be relative to workspace: {trimmed:?}"
        ));
    }
    let mut clean = PathBuf::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                let norm = s.trim_end_matches(['.', ' ']);
                if norm.is_empty()
                    || s.contains(':')
                    || norm.eq_ignore_ascii_case(".git")
                    || norm.eq_ignore_ascii_case(".fictil")
                {
                    return Err(format!(
                        "build.outputBinary targets forbidden path segment: {trimmed:?}"
                    ));
                }
                clean.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "build.outputBinary escapes workspace boundary: {trimmed:?}"
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("build.outputBinary must point to a file inside workspace".into());
    }
    Ok(sandbox_dir.join("workspace").join(clean))
}

pub(crate) fn resolve_safe_output_binary(
    sandbox_dir: &Path,
    output_binary_rel: &str,
) -> Result<PathBuf, String> {
    let candidate = validate_output_binary_target_lexical(sandbox_dir, output_binary_rel)?;
    let workspace_dir = sandbox_dir.join("workspace");
    if !is_safe_file_within(&workspace_dir, &candidate)
        || !is_safe_file_within(sandbox_dir, &candidate)
    {
        return Err(format!(
            "compiled outputBinary is missing or escapes workspace: {output_binary_rel:?}"
        ));
    }
    Ok(candidate)
}

pub(super) fn validate_static_dist_target_lexical(
    sandbox_dir: &Path,
    static_dist_rel: &str,
) -> Result<PathBuf, String> {
    let trimmed = static_dist_rel.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("build.staticDist must not be empty".into());
    }
    let rel_path = Path::new(trimmed);
    if rel_path.is_absolute() || trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(format!(
            "build.staticDist must be relative to workspace: {trimmed:?}"
        ));
    }
    let mut clean = PathBuf::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                let norm = s.trim_end_matches(['.', ' ']);
                if norm.is_empty()
                    || s.contains(':')
                    || norm.eq_ignore_ascii_case(".git")
                    || norm.eq_ignore_ascii_case(".fictil")
                {
                    return Err(format!(
                        "build.staticDist targets forbidden path segment: {trimmed:?}"
                    ));
                }
                clean.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "build.staticDist escapes workspace boundary: {trimmed:?}"
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("build.staticDist must point to a subdirectory inside workspace".into());
    }
    Ok(sandbox_dir.join("workspace").join(clean))
}

pub(crate) fn app_requires_backend(
    sandbox_dir: &Path,
    manifest: &FictilManifest,
    app_state: Option<AppState>,
) -> bool {
    if manifest.kind != AppKind::Web || !manifest.services.is_empty() {
        return true;
    }
    if app_state == Some(AppState::Installed) {
        if let Some(static_dist) = manifest.build.as_ref().and_then(|b| b.static_dist_trimmed()) {
            if resolve_safe_static_dist(sandbox_dir, static_dist).is_ok() {
                return false;
            }
        }
    }
    true
}

pub(crate) fn resolve_safe_static_dist(
    sandbox_dir: &Path,
    static_dist_rel: &str,
) -> Result<PathBuf, String> {
    let candidate = validate_static_dist_target_lexical(sandbox_dir, static_dist_rel)?;
    let workspace_dir = sandbox_dir.join("workspace");
    let ws_meta = fs::symlink_metadata(&workspace_dir)
        .map_err(|_| "workspace directory not found".to_string())?;
    if is_reparse_or_symlink(&ws_meta) || !ws_meta.is_dir() {
        return Err("workspace directory must not be a symlink or reparse point".into());
    }
    let rel = candidate
        .strip_prefix(&workspace_dir)
        .map_err(|_| "build.staticDist escapes workspace boundary".to_string())?;
    let mut cur = workspace_dir.clone();
    for comp in rel.components() {
        cur.push(comp);
        let meta = fs::symlink_metadata(&cur)
            .map_err(|_| format!("staticDist path missing: {}", cur.display()))?;
        if is_reparse_or_symlink(&meta) {
            return Err("build.staticDist traverses symlink or reparse point".into());
        }
    }
    let dist_meta = fs::symlink_metadata(&candidate)
        .map_err(|_| "build.staticDist directory not found".to_string())?;
    if is_reparse_or_symlink(&dist_meta) || !dist_meta.is_dir() {
        return Err("build.staticDist must be a regular directory".into());
    }
    let canon_ws = fs::canonicalize(&workspace_dir)
        .map_err(|e| format!("cannot canonicalize workspace: {e}"))?;
    let canon_dist = fs::canonicalize(&candidate)
        .map_err(|e| format!("cannot canonicalize staticDist: {e}"))?;
    if !canon_dist.starts_with(&canon_ws) {
        return Err("build.staticDist canonical path escapes workspace".into());
    }
    let canon_rel = canon_dist
        .strip_prefix(&canon_ws)
        .map_err(|_| "build.staticDist canonical path escapes workspace".to_string())?;
    if canon_rel.as_os_str().is_empty() {
        return Err("build.staticDist must point to a subdirectory inside workspace".into());
    }
    for comp in canon_rel.components() {
        if let Component::Normal(seg) = comp {
            let s = seg.to_string_lossy();
            let norm = s.trim_end_matches(['.', ' ']);
            if norm.is_empty()
                || s.contains(':')
                || norm.eq_ignore_ascii_case(".git")
                || norm.eq_ignore_ascii_case(".fictil")
            {
                return Err(format!(
                    "build.staticDist targets forbidden path segment: {static_dist_rel:?}"
                ));
            }
        }
    }
    let index_html = candidate.join("index.html");
    if !is_safe_file_within(sandbox_dir, &index_html)
        || !is_safe_file_within(&workspace_dir, &index_html)
    {
        return Err("build.staticDist/index.html is missing or unsafe".into());
    }
    Ok(candidate)
}

fn validate_manifest_command_for_exec(
    root: &FictilRoot,
    sandbox_dir: &Path,
    policy: &ToolPolicyGate,
    cmd: &str,
    args: &[String],
    cwd_rel: &str,
) -> Result<PathBuf, String> {
    let cwd = policy
        .check_read_path(cwd_rel)
        .map_err(|e| format!("invalid command cwd {cwd_rel:?}: {e}"))?;
    let trusted_stem = resolve_trusted_runtime_stem(root, sandbox_dir, cmd);
    let classify_cmd = trusted_stem.as_deref().unwrap_or(cmd);
    match policy.classify_command(classify_cmd, args) {
        PolicyDecision::Allow => Ok(cwd),
        PolicyDecision::Deny { reason } => {
            Err(format!("manifest command denied by policy: {reason}"))
        }
        PolicyDecision::RequireApproval(req) => {
            if req.action_kind != "command_exec" {
                return Err(format!(
                    "manifest command requires approval ({}): {}",
                    req.action_kind, req.raw_command
                ));
            }
            let Some(stem) = trusted_stem.as_deref() else {
                return Err(format!(
                    "manifest command binary is not a trusted runtime: {}",
                    req.raw_command
                ));
            };
            let allowed = match stem {
                "node" | "python" | "python3" => first_non_flag_arg(args).is_some_and(|script| {
                    let rel = join_workspace_rel(cwd_rel, script);
                    policy
                        .check_read_path(&rel)
                        .is_ok_and(|abs| abs.is_file())
                }),
                "pnpm" | "npm" => {
                    let has_location_global = args.windows(2).any(|w| {
                        w[0].eq_ignore_ascii_case("--location")
                            && w[1].eq_ignore_ascii_case("global")
                    });
                    !has_location_global
                        && !args.iter().any(|a| is_unsafe_pkg_flag_for_exec(a))
                        && args.first().map(String::as_str) == Some("run")
                        && args
                            .get(1)
                            .is_some_and(|s| !s.is_empty() && !s.starts_with('-'))
                }
                _ => false,
            };
            if allowed {
                Ok(cwd)
            } else {
                Err(format!(
                    "manifest command requires approval: {}",
                    req.raw_command
                ))
            }
        }
    }
}

fn first_non_flag_arg(args: &[String]) -> Option<&str> {
    args.iter()
        .map(String::as_str)
        .find(|a| !a.is_empty() && !a.starts_with('-'))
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

fn is_unsafe_pkg_flag_for_exec(arg: &str) -> bool {
    let lower = arg.to_ascii_lowercase();
    lower == "--script-shell"
        || lower.starts_with("--script-shell=")
        || lower == "--dir"
        || lower.starts_with("--dir=")
        || lower == "--prefix"
        || lower.starts_with("--prefix=")
        || lower == "--global"
        || lower.starts_with("--global=")
        || lower == "--call"
        || lower.starts_with("--call=")
        || lower == "--package"
        || lower.starts_with("--package=")
        || lower == "--yes"
        || lower.starts_with("--yes=")
        || lower.starts_with("--config.")
        || lower == "--location=global"
        || arg == "-y"
        || arg == "-C"
        || (arg.starts_with("-C") && arg.len() > 2)
        || arg == "-g"
        || arg == "-c"
        || (arg.starts_with("-c") && arg.len() > 2 && arg.as_bytes()[2] != b'-')
        || arg == "-p"
        || (arg.starts_with("-p") && arg.len() > 2 && arg.as_bytes()[2] != b'-')
}

fn format_command_output(stdout: &str, stderr: &str) -> String {
    match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout.to_string(),
        (true, false) => stderr.to_string(),
        (false, false) => format!("{stdout}\n{stderr}"),
    }
}
