use crate::error::AgentError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{Arc, Mutex, RwLock};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingTrustMode {
    /// Strict sandbox audit: every shell metachar, script, inline code, downloader, or non-allowlist command asks.
    #[default]
    Strict,
    /// Standard managed onboarding: auto-allows in-workspace build commands, scripts, and shell probes,
    /// while still requiring approval for downloaders, bulk deletes, non-loopback binds, unsafe git flags, and path escapes.
    Standard,
    /// Trusted project (e.g. user's own source code): unattended in-workspace onboarding without shell/script/build prompts,
    /// while still enforcing all Red rules and asking on path escapes, unsafe git flags, or non-loopback binds.
    Trusted,
}

pub const NON_TRUSTABLE_ACTION_KINDS: &[&str] = &[
    "shell_metachar",
    "network_bind",
    "git_unsafe",
    "inline_code",
    "downloader",
    "script_or_shell",
    "path_escape",
    "bulk_delete",
    "uninstall_app",
    "manifest_start_change",
];

fn default_true() -> bool {
    true
}

pub fn is_trust_session_allowed(action_kind: &str) -> bool {
    let trimmed = action_kind.trim();
    !NON_TRUSTABLE_ACTION_KINDS
        .iter()
        .any(|k| k.eq_ignore_ascii_case(trimmed))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub app_id: String,
    pub action_kind: String,
    pub title_zh: String,
    pub title_en: String,
    pub summary_zh: String,
    pub summary_en: String,
    pub impact_zh: String,
    pub impact_en: String,
    pub raw_command: String,
    #[serde(default = "default_true")]
    pub allow_trust_session: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    TrustSession,
    UpgradeToTrusted,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    RequireApproval(ApprovalRequest),
    Deny { reason: String },
}

#[async_trait]
pub trait ApprovalPrompter: Send + Sync {
    async fn request_approval(&self, req: ApprovalRequest) -> Result<ApprovalDecision, AgentError>;
}

pub struct ToolPolicyGate {
    sandbox_dir: PathBuf,
    workspace_dir: PathBuf,
    fictil_root: Option<PathBuf>,
    app_id: String,
    prompter: Arc<dyn ApprovalPrompter>,
    trusted_sessions: Mutex<HashSet<String>>,
    trust_mode: RwLock<OnboardingTrustMode>,
}

impl ToolPolicyGate {
    pub fn new(sandbox_dir: PathBuf, app_id: String, prompter: Arc<dyn ApprovalPrompter>) -> Self {
        let workspace_dir = sandbox_dir.join("workspace");
        Self {
            sandbox_dir,
            workspace_dir,
            fictil_root: None,
            app_id,
            prompter,
            trusted_sessions: Mutex::new(HashSet::new()),
            trust_mode: RwLock::new(OnboardingTrustMode::Strict),
        }
    }

    pub fn with_fictil_root(mut self, root: PathBuf) -> Self {
        self.fictil_root = Some(root);
        self
    }

    pub fn with_trust_mode(self, mode: OnboardingTrustMode) -> Self {
        self.set_trust_mode(mode);
        self
    }

    pub fn trust_mode(&self) -> OnboardingTrustMode {
        *self.trust_mode.read().unwrap_or_else(|p| p.into_inner())
    }

    pub fn set_trust_mode(&self, mode: OnboardingTrustMode) {
        *self.trust_mode.write().unwrap_or_else(|p| p.into_inner()) = mode;
    }

    pub fn sandbox_dir(&self) -> &Path {
        &self.sandbox_dir
    }

    pub fn workspace_dir(&self) -> &Path {
        &self.workspace_dir
    }

    pub fn app_id(&self) -> &str {
        &self.app_id
    }

    pub fn check_read_path(&self, rel_path: &str) -> Result<PathBuf, AgentError> {
        self.validate_workspace_path(rel_path, PathAccess::Read)
            .map(|(abs, _)| abs)
    }

    pub fn check_write_path(&self, rel_path: &str) -> Result<PathBuf, AgentError> {
        self.validate_workspace_path(rel_path, PathAccess::Write)
            .map(|(abs, _)| abs)
    }

    pub(crate) fn check_write_path_with_rel(
        &self,
        rel_path: &str,
    ) -> Result<(PathBuf, PathBuf), AgentError> {
        self.validate_workspace_path(rel_path, PathAccess::Write)
    }

    pub(crate) fn is_session_trusted(&self) -> bool {
        self.trusted_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&self.app_id)
    }

    pub(crate) async fn request_approval(&self, req: ApprovalRequest) -> Result<(), AgentError> {
        if req.allow_trust_session && self.is_session_trusted() {
            return Ok(());
        }
        match self.prompter.request_approval(req.clone()).await? {
            ApprovalDecision::AllowOnce => Ok(()),
            ApprovalDecision::TrustSession => {
                if req.allow_trust_session {
                    self.trusted_sessions
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(self.app_id.clone());
                }
                Ok(())
            }
            ApprovalDecision::UpgradeToTrusted => {
                self.set_trust_mode(OnboardingTrustMode::Trusted);
                Ok(())
            }
            ApprovalDecision::Deny => Err(AgentError::ApprovalDenied(format!(
                "{} ({})",
                req.summary_en, req.raw_command
            ))),
        }
    }

    pub(crate) fn new_approval_request(
        &self,
        action_kind: &str,
        title_zh: impl Into<String>,
        title_en: impl Into<String>,
        summary_zh: impl Into<String>,
        summary_en: impl Into<String>,
        impact_zh: impl Into<String>,
        impact_en: impl Into<String>,
        raw_command: impl Into<String>,
    ) -> ApprovalRequest {
        ApprovalRequest {
            id: Uuid::new_v4().to_string(),
            app_id: self.app_id.clone(),
            action_kind: action_kind.to_string(),
            title_zh: title_zh.into(),
            title_en: title_en.into(),
            summary_zh: summary_zh.into(),
            summary_en: summary_en.into(),
            impact_zh: impact_zh.into(),
            impact_en: impact_en.into(),
            raw_command: raw_command.into(),
            allow_trust_session: is_trust_session_allowed(action_kind),
        }
    }

    pub fn classify_command(&self, cmd: &str, args: &[String]) -> PolicyDecision {
        let trimmed_cmd = cmd.trim();
        if trimmed_cmd.is_empty() {
            return PolicyDecision::Deny {
                reason: "empty command is not allowed".into(),
            };
        }
        if trimmed_cmd.contains('\0') || args.iter().any(|a| a.contains('\0')) {
            return PolicyDecision::Deny {
                reason: "command contains NUL byte".into(),
            };
        }

        let raw_command = format_raw_command(trimmed_cmd, args);
        let exe_full = normalize_win_segment(command_basename(trimmed_cmd));
        let exe_stem = strip_exe_or_com_suffix(&exe_full).to_string();
        let has_path_sep = trimmed_cmd.contains('/') || trimmed_cmd.contains('\\');

        // Tier 1: Red (always hard-denied in ALL trust modes, never bypassed by TrustSession or Trusted).
        if let Some(reason) = check_red_rules(&exe_stem, &exe_full, trimmed_cmd, args) {
            return PolicyDecision::Deny { reason };
        }

        let mode = self.trust_mode();

        // Standard / Trusted modes enforce high-boundary rules first (including inside wrapped shells)
        // and auto-allow routine in-workspace build/probe commands without approval spam.
        if mode != OnboardingTrustMode::Strict {
            if let Some(req) = self.check_elevated_mode_yellow_rules(
                mode,
                &exe_stem,
                &exe_full,
                args,
                &raw_command,
            ) {
                return PolicyDecision::RequireApproval(req);
            }
            return PolicyDecision::Allow;
        }

        // Tier 2 (Strict mode): Yellow (always require approval; never Green).
        if let Some(req) = self.check_yellow_rules(&exe_stem, &exe_full, has_path_sep, trimmed_cmd, args, &raw_command) {
            return PolicyDecision::RequireApproval(req);
        }

        // Tier 3: Green (strict managed-tool allowlist only).
        if !has_path_sep && is_green_command(&exe_stem, args) {
            return PolicyDecision::Allow;
        }

        // Default fail-safe: require explicit approval for unrecognized commands.
        PolicyDecision::RequireApproval(self.new_approval_request(
            "command_exec",
            "需要确认执行外部命令",
            "Confirm external command execution",
            format!("应用助手请求运行命令：{exe_stem}"),
            format!("The assistant wants to run the command: {exe_stem}"),
            "该命令不在安全自动放行白名单中，可能会修改项目文件或运行自定义代码。",
            "This command is outside the automatic safe allowlist and may modify project files or run custom code.",
            raw_command,
        ))
    }

    pub async fn authorize_command(&self, cmd: &str, args: &[String]) -> Result<(), AgentError> {
        match self.classify_command(cmd, args) {
            PolicyDecision::Allow => Ok(()),
            PolicyDecision::RequireApproval(req) => self.request_approval(req).await,
            PolicyDecision::Deny { reason } => Err(AgentError::PolicyDenied(reason)),
        }
    }

    fn validate_workspace_path(
        &self,
        raw: &str,
        access: PathAccess,
    ) -> Result<(PathBuf, PathBuf), AgentError> {
        if raw.is_empty() {
            return Err(AgentError::PolicyDenied("path must not be empty".into()));
        }
        if raw.contains('\0') {
            return Err(AgentError::PolicyDenied(
                "path must not contain NUL bytes".into(),
            ));
        }
        if raw.starts_with('/') || raw.starts_with('\\') {
            return Err(AgentError::PolicyDenied(format!(
                "absolute or rooted paths are not allowed: {raw:?}"
            )));
        }
        if Path::new(raw).is_absolute() {
            return Err(AgentError::PolicyDenied(format!(
                "absolute paths are not allowed: {raw:?}"
            )));
        }
        // Check Rust path prefix components as an extra guard against drive/UNC syntax.
        if Path::new(raw)
            .components()
            .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir | Component::ParentDir))
        {
            return Err(AgentError::PolicyDenied(format!(
                "path escapes workspace boundary: {raw:?}"
            )));
        }

        let mut clean_segments = Vec::new();
        for seg in raw.split(['/', '\\']) {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                return Err(AgentError::PolicyDenied(format!(
                    "parent traversal '..' is not allowed: {raw:?}"
                )));
            }
            if seg.contains(':') {
                return Err(AgentError::PolicyDenied(format!(
                    "colon / drive prefix / NTFS ADS is not allowed: {raw:?}"
                )));
            }
            let normalized = normalize_win_segment(seg);
            if normalized.is_empty() {
                return Err(AgentError::PolicyDenied(format!(
                    "invalid path segment in: {raw:?}"
                )));
            }
            if normalized == ".fictil" {
                return Err(AgentError::PolicyDenied(format!(
                    "access to .fictil metadata is forbidden: {raw:?}"
                )));
            }
            if normalized == "secrets.dpapi" || normalized.ends_with(".dpapi") {
                return Err(AgentError::PolicyDenied(format!(
                    "access to DPAPI secret files is forbidden: {raw:?}"
                )));
            }
            if access == PathAccess::Write && normalized == ".git" {
                return Err(AgentError::PolicyDenied(format!(
                    "modifying .git metadata is forbidden: {raw:?}"
                )));
            }
            clean_segments.push(seg.to_string());
        }

        if clean_segments.is_empty() {
            if access == PathAccess::Write {
                return Err(AgentError::PolicyDenied(
                    "write or delete target must not be workspace root".into(),
                ));
            }
        } else if access == PathAccess::Read {
            if let Some(last) = clean_segments.last() {
                if is_blocked_secret_filename(last) {
                    return Err(AgentError::PolicyDenied(format!(
                        "reading secret or .env file is forbidden: {raw:?}"
                    )));
                }
            }
        }

        // Check workspace root and every existing ancestor down to the target for symlinks/junctions
        // and verify canonical containment inside workspace_dir. Capture the canonical relative
        // prefix so trailing dots/spaces and NTFS 8.3 short names cannot bypass downstream guards.
        let mut canonical_rel: Option<PathBuf> = None;
        let mut matched_len = 0usize;
        match fs::symlink_metadata(&self.workspace_dir) {
            Ok(ws_meta) => {
                if is_reparse_or_symlink(&ws_meta) {
                    return Err(AgentError::PolicyDenied(
                        "workspace directory must not be a symlink or NTFS reparse point".into(),
                    ));
                }
                let canonical_ws = fs::canonicalize(&self.workspace_dir).map_err(|e| {
                    AgentError::PolicyDenied(format!("cannot canonicalize workspace directory: {e}"))
                })?;

                let mut current = self.workspace_dir.clone();
                for (idx, seg) in clean_segments.iter().enumerate() {
                    current.push(seg);
                    match fs::symlink_metadata(&current) {
                        Ok(meta) => {
                            if is_reparse_or_symlink(&meta) {
                                return Err(AgentError::PolicyDenied(format!(
                                    "path traverses symlink or NTFS reparse point: {raw:?}"
                                )));
                            }
                            let canonical_cur = fs::canonicalize(&current).map_err(|e| {
                                AgentError::PolicyDenied(format!(
                                    "cannot canonicalize path {raw:?}: {e}"
                                ))
                            })?;
                            if !canonical_cur.starts_with(&canonical_ws) {
                                return Err(AgentError::PolicyDenied(format!(
                                    "path escapes workspace boundary: {raw:?}"
                                )));
                            }
                            if let Some(real_name) =
                                canonical_cur.file_name().and_then(|n| n.to_str())
                            {
                                let real_norm = normalize_win_segment(real_name);
                                if real_norm == ".fictil"
                                    || real_norm == "secrets.dpapi"
                                    || real_norm.ends_with(".dpapi")
                                    || (access == PathAccess::Write && real_norm == ".git")
                                {
                                    return Err(AgentError::PolicyDenied(format!(
                                        "canonical path targets protected file or metadata: {raw:?}"
                                    )));
                                }
                                if access == PathAccess::Read
                                    && idx + 1 == clean_segments.len()
                                    && is_blocked_secret_filename(real_name)
                                {
                                    return Err(AgentError::PolicyDenied(format!(
                                        "reading secret or .env file is forbidden: {raw:?}"
                                    )));
                                }
                            }
                            canonical_rel = canonical_cur
                                .strip_prefix(&canonical_ws)
                                .ok()
                                .map(Path::to_path_buf);
                            matched_len = idx + 1;
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                        Err(e) => {
                            return Err(AgentError::PolicyDenied(format!(
                                "cannot inspect path metadata for {raw:?}: {e}"
                            )));
                        }
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Workspace directory has not been created yet; lexical checks above already passed.
            }
            Err(e) => {
                return Err(AgentError::PolicyDenied(format!(
                    "cannot inspect workspace directory metadata: {e}"
                )));
            }
        }

        let mut rel = canonical_rel.unwrap_or_default();
        for seg in &clean_segments[matched_len..] {
            rel.push(seg.trim_end_matches(|c: char| c == ' ' || c == '.'));
        }
        let abs = if rel.as_os_str().is_empty() {
            self.workspace_dir.clone()
        } else {
            self.workspace_dir.join(&rel)
        };
        Ok((abs, rel))
    }

    fn check_yellow_rules(
        &self,
        exe_stem: &str,
        exe_full: &str,
        has_path_sep: bool,
        cmd: &str,
        args: &[String],
        raw_command: &str,
    ) -> Option<ApprovalRequest> {
        // 1. Shell metacharacters, chaining, redirection, command substitution, env expansion.
        if contains_shell_metachar(cmd) || args.iter().any(|a| contains_shell_metachar(a)) {
            return Some(self.new_approval_request(
                "shell_metachar",
                "需要确认包含特殊符号的命令",
                "Confirm command with shell control characters",
                "该命令包含命令连接、重定向或变量替换符号，不会自动放行。",
                "This command contains chaining, redirection, or substitution operators and cannot run automatically.",
                "它可能串联执行额外命令或读写意外位置。",
                "It may chain additional commands or redirect input/output to unexpected targets.",
                raw_command,
            ));
        }

        // 2. Non-loopback bind addresses (0.0.0.0, ::, ::0, 0:0:0:0:0:0:0:0, *, :<port>).
        if args_bind_non_loopback(args) {
            return Some(self.new_approval_request(
                "network_bind",
                "需要确认监听局域网地址",
                "Confirm binding to non-loopback network address",
                "该命令试图监听 0.0.0.0 或 ::，可能将服务暴露给同一网络的其他设备。",
                "This command binds to 0.0.0.0 or ::, which can expose the service beyond localhost.",
                "局域网中的其他设备可能会访问此应用。",
                "Other devices on your local network may be able to reach this app.",
                raw_command,
            ));
        }

        // 3. Dangerous git flags.
        if exe_stem == "git" && has_dangerous_git_flag(args) {
            return Some(self.new_approval_request(
                "git_unsafe",
                "需要确认高风险 Git 参数",
                "Confirm potentially unsafe Git options",
                "该 Git 命令包含可执行外部命令或覆盖配置的参数。",
                "This Git command contains options that can execute external commands or override configuration.",
                "可能在你的电脑上执行未受限的程序。",
                "It could execute arbitrary programs on your computer.",
                raw_command,
            ));
        }

        // 4. Inline code execution (node -e / --eval / -p / python -c).
        if is_inline_code_exec(exe_stem, args) {
            return Some(self.new_approval_request(
                "inline_code",
                "需要确认执行内联代码",
                "Confirm inline code execution",
                format!("应用助手希望通过 {exe_stem} 直接运行一段内联代码。"),
                format!("The assistant wants to run inline code directly via {exe_stem}."),
                "内联代码可以读写文件或发起网络请求。",
                "Inline code can read/write files or make network requests.",
                raw_command,
            ));
        }

        // 5. Unknown shells, script interpreters, and downloaders.
        if is_downloader(exe_stem) || args.iter().any(|a| {
            let l = a.to_ascii_lowercase();
            l.contains("invoke-webrequest") || l.contains("invoke-restmethod") || l.contains("bitsadmin")
        }) {
            return Some(self.new_approval_request(
                "downloader",
                "需要确认下载外部文件",
                "Confirm external file download",
                format!("该命令使用 {exe_stem} 从网络下载文件。"),
                format!("This command uses {exe_stem} to download content from the network."),
                "可能会将外部可执行文件或脚本保存到项目目录。",
                "It may save external executables or scripts into the project folder.",
                raw_command,
            ));
        }
        if is_shell_or_script(exe_stem, exe_full) {
            return Some(self.new_approval_request(
                "script_or_shell",
                "需要确认运行脚本或命令行解释器",
                "Confirm shell or script execution",
                format!("应用助手希望运行脚本或系统解释器：{exe_full}"),
                format!("The assistant wants to run a shell or script: {exe_full}"),
                "脚本可以执行任意系统命令或修改文件。",
                "Scripts can execute arbitrary commands or modify files.",
                raw_command,
            ));
        }

        // 6. Path arguments attempting to escape the workspace directory.
        if args
            .iter()
            .any(|a| arg_escapes_workspace(a, &self.workspace_dir))
        {
            return Some(self.new_approval_request(
                "path_escape",
                "需要确认访问工作区外路径",
                "Confirm path access outside workspace",
                "该命令引用了应用工作区以外的路径。",
                "This command references a path outside the app workspace.",
                "可能读取或修改沙盒以外的文件。",
                "It may read or modify files outside the app sandbox.",
                raw_command,
            ));
        }

        // 7. Explicit executable path outside bare managed runtime names.
        if has_path_sep {
            return Some(self.new_approval_request(
                "command_exec",
                "需要确认运行指定路径程序",
                "Confirm explicit executable path",
                format!("应用助手希望直接运行：{cmd}"),
                format!("The assistant wants to run an explicit path: {cmd}"),
                "该程序不是由 Fictil 托管的默认命令行工具名称。",
                "This executable path is not a bare Fictil-managed runtime name.",
                raw_command,
            ));
        }

        // 8. Bulk delete commands.
        if is_bulk_delete_cmd(exe_stem) {
            return Some(self.new_approval_request(
                "bulk_delete",
                "需要确认批量删除文件",
                "Confirm file or folder deletion command",
                format!("该命令（{exe_stem}）可能会批量删除文件或目录。"),
                format!("This command ({exe_stem}) may delete multiple files or directories."),
                "被删除的文件可能无法直接恢复。",
                "Deleted files may not be easily recoverable.",
                raw_command,
            ));
        }

        None
    }

    fn check_elevated_mode_yellow_rules(
        &self,
        mode: OnboardingTrustMode,
        exe_stem: &str,
        exe_full: &str,
        args: &[String],
        raw_command: &str,
    ) -> Option<ApprovalRequest> {
        // 1. Dangerous git flags always require confirmation in both Standard and Trusted modes.
        if exe_stem == "git" && has_dangerous_git_flag(args) {
            return Some(self.new_approval_request(
                "git_unsafe",
                "需要确认高风险 Git 参数",
                "Confirm potentially unsafe Git options",
                "该 Git 命令包含可执行外部命令或覆盖配置的参数。",
                "This Git command contains options that can execute external commands or override configuration.",
                "可能在你的电脑上执行未受限的程序。",
                "It could execute arbitrary programs on your computer.",
                raw_command,
            ));
        }

        // Trusted mode: all Red security rules already ran and hard-denied above;
        // do not interrupt unattended onboarding on network_bind, bulk_delete, downloader, or non-Red paths.
        if mode == OnboardingTrustMode::Trusted {
            return None;
        }

        let wrapped_shell = is_shell_or_script(exe_stem, exe_full);
        let shell_tokens: Vec<String> = if wrapped_shell {
            split_wrapped_shell_tokens(args)
        } else {
            Vec::new()
        };

        // 2. Non-loopback bind addresses (ask in Standard mode).
        let binds_external = if wrapped_shell {
            args_bind_non_loopback(&shell_tokens)
        } else {
            args_bind_non_loopback(args)
        };
        if binds_external {
            return Some(self.new_approval_request(
                "network_bind",
                "需要确认监听局域网地址",
                "Confirm binding to non-loopback network address",
                "该命令试图监听 0.0.0.0 或 ::，可能将服务暴露给同一网络的其他设备。",
                "This command binds to 0.0.0.0 or ::, which can expose the service beyond localhost.",
                "局域网中的其他设备可能会访问此应用。",
                "Other devices on your local network may be able to reach this app.",
                raw_command,
            ));
        }

        // 3. Path arguments escaping workspace (excluding this sandbox's own temp/userdata and
        //    Fictil's managed runtimes/store directories in Standard mode).
        let allowed_extra_roots = self.managed_non_workspace_roots();
        let escapes_ws = if wrapped_shell {
            shell_tokens.iter().any(|tok| {
                !is_bare_backslash_token(tok)
                    && arg_escapes_workspace_with_extras(
                        tok,
                        &self.workspace_dir,
                        &allowed_extra_roots,
                    )
            })
        } else {
            args.iter().any(|a| {
                arg_escapes_workspace_with_extras(a, &self.workspace_dir, &allowed_extra_roots)
            })
        };
        if escapes_ws {
            return Some(self.new_approval_request(
                "path_escape",
                "需要确认访问工作区外路径",
                "Confirm path access outside workspace",
                "该命令引用了应用工作区以外的路径。",
                "This command references a path outside the app workspace.",
                "可能读取或修改沙盒以外的文件。",
                "It may read or modify files outside the app sandbox.",
                raw_command,
            ));
        }

        // 4. External downloaders (ask in Standard mode).
        let has_downloader_call = is_downloader(exe_stem)
            || args.iter().any(|a| {
                let l = a.to_ascii_lowercase();
                l.contains("invoke-webrequest")
                    || l.contains("invoke-restmethod")
                    || l.contains("bitsadmin")
                    || l.contains("downloadfile")
                    || l.contains("downloadstring")
            })
            || (wrapped_shell
                && shell_tokens.iter().any(|tok| {
                    let norm = normalize_win_segment(command_basename(tok));
                    let stem = strip_exe_or_com_suffix(&norm);
                    is_downloader(stem)
                }));
        if has_downloader_call {
            return Some(self.new_approval_request(
                "downloader",
                "需要确认下载外部文件",
                "Confirm external file download",
                format!("该命令使用 {exe_stem} 从网络下载文件。"),
                format!("This command uses {exe_stem} to download content from the network."),
                "可能会将外部可执行文件或脚本保存到项目目录。",
                "It may save external executables or scripts into the project folder.",
                raw_command,
            ));
        }

        // 5. Bulk delete commands (ask in Standard mode).
        let has_bulk_delete = is_bulk_delete_cmd(exe_stem)
            || (wrapped_shell
                && shell_tokens.iter().any(|tok| {
                    let norm = normalize_win_segment(command_basename(tok));
                    let stem = strip_exe_or_com_suffix(&norm);
                    is_bulk_delete_cmd(stem) || stem == "ri"
                }));
        if has_bulk_delete {
            return Some(self.new_approval_request(
                "bulk_delete",
                "需要确认批量删除文件",
                "Confirm file or folder deletion command",
                format!("该命令（{exe_stem}）可能会批量删除文件或目录。"),
                format!("This command ({exe_stem}) may delete multiple files or directories."),
                "被删除的文件可能无法直接恢复。",
                "Deleted files may not be easily recoverable.",
                raw_command,
            ));
        }

        None
    }

    fn managed_non_workspace_roots(&self) -> Vec<PathBuf> {
        let mut roots = vec![
            self.sandbox_dir.join("temp"),
            self.sandbox_dir.join("userdata"),
        ];
        if let Some(root) = &self.fictil_root {
            roots.push(root.join("runtimes"));
            roots.push(root.join("store"));
        }
        roots
    }
}

fn is_bare_backslash_token(tok: &str) -> bool {
    let trimmed = tok.trim().trim_matches(|c| c == '"' || c == '\'');
    !trimmed.is_empty() && trimmed.chars().all(|c| c == '\\')
}

fn arg_escapes_workspace_with_extras(
    arg: &str,
    workspace_dir: &Path,
    extra_roots: &[PathBuf],
) -> bool {
    if !arg_escapes_workspace(arg, workspace_dir) {
        return false;
    }
    let candidate = arg.trim().trim_matches(|c| c == '"' || c == '\'');
    let path_str = candidate
        .split_once('=')
        .map(|(_, v)| v.trim().trim_matches(|c| c == '"' || c == '\''))
        .unwrap_or(candidate);
    let path = Path::new(path_str);
    if !path.is_absolute() {
        return true;
    }
    !extra_roots
        .iter()
        .any(|root| !win_abs_escapes_workspace(path, root))
}

fn split_wrapped_shell_tokens(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw_arg in args {
        for tok in raw_arg.split(|c: char| {
            c.is_whitespace()
                || matches!(c, '&' | '|' | ';' | '(' | ')' | '`' | '<' | '>' | '\r' | '\n')
        }) {
            let trimmed = tok.trim().trim_matches(|c| c == '"' || c == '\'');
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathAccess {
    Read,
    Write,
}

pub(crate) fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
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

pub(crate) fn normalize_win_segment(seg: &str) -> String {
    seg.trim_end_matches(|c: char| c == ' ' || c == '.')
        .to_ascii_lowercase()
}

pub(crate) fn is_blocked_secret_filename(name: &str) -> bool {
    let normalized = normalize_win_segment(name);
    if normalized == "secrets.dpapi" || normalized.ends_with(".dpapi") {
        return true;
    }
    if normalized == ".env" {
        return true;
    }
    if normalized.starts_with(".env.") {
        return !matches!(
            normalized.as_str(),
            ".env.example" | ".env.template" | ".env.sample"
        );
    }
    false
}

fn format_raw_command(cmd: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(quote_display(cmd));
    for arg in args {
        parts.push(quote_display(arg));
    }
    parts.join(" ")
}

fn quote_display(token: &str) -> String {
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        format!("\"{}\"", token.replace('"', "\\\""))
    } else {
        token.to_string()
    }
}

fn command_basename(cmd: &str) -> &str {
    cmd.rsplit(['/', '\\']).next().unwrap_or(cmd)
}

fn strip_exe_or_com_suffix(name: &str) -> &str {
    name.strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".com"))
        .unwrap_or(name)
}

fn collapse_whitespace_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() && !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            in_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn is_red_binary(stem: &str) -> bool {
    matches!(
        stem,
        "runas"
            | "gsudo"
            | "sudo"
            | "reg"
            | "regedit"
            | "regedt32"
            | "netsh"
            | "net1"
            | "schtasks"
            | "sc"
            | "bcdedit"
            | "diskpart"
            | "format"
            | "wmic"
            | "cacls"
            | "icacls"
            | "takeown"
            | "sfc"
            | "dism"
            | "vssadmin"
            | "pnputil"
            | "wevtutil"
    )
}

fn git_arg_references_secret(arg: &str) -> bool {
    for part in arg.split([':', '=']) {
        for seg in part.split(['/', '\\']) {
            if seg.is_empty() {
                continue;
            }
            if is_blocked_secret_filename(seg) {
                return true;
            }
            let norm = normalize_win_segment(seg);
            if norm.ends_with(".dpapi") {
                return true;
            }
            if norm.contains('*') || norm.contains('?') {
                if [
                    ".env",
                    ".env.local",
                    ".env.production",
                    ".env.development",
                    ".env.secret",
                    "secrets.dpapi",
                    "app.dpapi",
                ]
                .iter()
                .any(|sample| wildcard_match_simple(&norm, sample))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn wildcard_match_simple(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn is_net_admin_subcommand(sub: &str) -> bool {
    matches!(
        sub,
        "user"
            | "localgroup"
            | "group"
            | "accounts"
            | "share"
            | "stop"
            | "start"
            | "pause"
            | "continue"
            | "config"
    )
}

fn check_red_rules(exe_stem: &str, exe_full: &str, cmd: &str, args: &[String]) -> Option<String> {
    // Privilege escalation, registry, firewall, services, scheduled tasks, boot, disk, admin tools.
    if is_red_binary(exe_stem) {
        return Some(format!("forbidden system or privilege command '{exe_stem}'"));
    }
    if exe_stem == "net" {
        if let Some(sub) = args.first().map(|s| normalize_win_segment(s)) {
            if is_net_admin_subcommand(&sub) {
                return Some(format!("system administration command 'net {sub}' is forbidden"));
            }
        }
    }

    // Prevent git commands (including rev-specs like `HEAD:.env`, `:.env`, `--no-index .env`,
    // and glob pathspecs like `.env*` / `.en?`) from reading blocked secret/.env files.
    if exe_stem == "git" && args.iter().any(|a| git_arg_references_secret(a)) {
        return Some("git command referencing secret or .env file is forbidden".into());
    }

    // Collapse runs of whitespace across args so `-Verb  RunAs` and wrapped strings are caught.
    let collapsed_args: Vec<String> = args.iter().map(|a| collapse_whitespace_lower(a)).collect();
    let joined_collapsed = collapse_whitespace_lower(&args.join(" "));
    let joined_unquoted = joined_collapsed.replace(['"', '\''], "");

    if joined_unquoted.contains("-verb runas") || joined_unquoted.contains("-verb:runas") {
        return Some("privilege escalation via -Verb RunAs is forbidden".into());
    }
    for pair in collapsed_args.windows(2) {
        if pair[0] == "-verb" && pair[1].trim_matches(|c| c == '"' || c == '\'') == "runas" {
            return Some("privilege escalation via -Verb RunAs is forbidden".into());
        }
    }

    // Wrapped registry mutations / hive references inside any command string.
    let normalized_joined = joined_unquoted.replace('/', "\\");
    if normalized_joined.contains("reg add")
        || normalized_joined.contains("reg delete")
        || normalized_joined.contains("reg import")
        || normalized_joined.contains("regedit")
        || normalized_joined.contains("hkcu\\")
        || normalized_joined.contains("hklm\\")
        || normalized_joined.contains("hkcu:\\")
        || normalized_joined.contains("hklm:\\")
        || normalized_joined.contains("hkey_current_user")
        || normalized_joined.contains("hkey_local_machine")
    {
        return Some("Windows registry manipulation is forbidden".into());
    }

    // Scan wrapped shell command strings with word-boundary checks for Red binaries,
    // slash-joined invocations (e.g. `schtasks/create`), and `net <admin-subcommand>`
    // even when split across separate `args` entries.
    if is_shell_or_script(exe_stem, exe_full) {
        let mut prev_is_net = false;
        for raw_arg in args {
            for token in raw_arg.split(|c: char| {
                c.is_whitespace()
                    || matches!(c, '&' | '|' | ';' | '(' | ')' | '"' | '\'' | '`' | '<' | '>' | ',' | '=')
            }) {
                if token.is_empty() {
                    continue;
                }
                let tok_norm = normalize_win_segment(command_basename(token));
                let tok_stem = strip_exe_or_com_suffix(&tok_norm);
                if is_red_binary(tok_stem) {
                    return Some(format!(
                        "wrapped shell invocation of forbidden command '{tok_stem}' is forbidden"
                    ));
                }
                if prev_is_net && is_net_admin_subcommand(tok_stem) {
                    return Some(format!(
                        "wrapped shell invocation of 'net {tok_stem}' is forbidden"
                    ));
                }
                // Check only the leading slash segment (with any backslash directory stripped)
                // so `schtasks/create`, `runas/user:admin`, `netsh/advfirewall`, `net/user`, and
                // `C:\dir\schtasks.exe/create` stay Red without flagging `src/format/main.ts`.
                if let Some((first_slash, rest_slash)) = token.split_once('/') {
                    let first_norm = normalize_win_segment(
                        first_slash.rsplit('\\').next().unwrap_or(first_slash),
                    );
                    let first_stem = strip_exe_or_com_suffix(&first_norm);
                    if is_red_binary(first_stem) {
                        return Some(format!(
                            "wrapped shell invocation of forbidden command '{first_stem}' is forbidden"
                        ));
                    }
                    if first_stem == "net" {
                        if let Some(sub_part) = rest_slash.split('/').find(|s| !s.is_empty()) {
                            let sub_norm = normalize_win_segment(sub_part);
                            if is_net_admin_subcommand(&sub_norm) {
                                return Some(format!(
                                    "wrapped shell invocation of 'net {sub_norm}' is forbidden"
                                ));
                            }
                        }
                    }
                }
                prev_is_net = tok_stem == "net";
            }
        }
    }

    // Sensitive host paths in cmd or any argument.
    for token in std::iter::once(cmd).chain(args.iter().map(String::as_str)) {
        if let Some(matched) = find_sensitive_host_path(token) {
            return Some(format!("access to sensitive host path ({matched}) is forbidden"));
        }
    }

    None
}

fn find_sensitive_host_path(raw: &str) -> Option<&'static str> {
    let mut normalized = String::with_capacity(raw.len());
    let mut prev_slash = false;
    for ch in raw.chars() {
        let mapped = if ch == '/' { '\\' } else { ch.to_ascii_lowercase() };
        if mapped == '\\' {
            if !prev_slash {
                normalized.push('\\');
                prev_slash = true;
            }
        } else {
            normalized.push(mapped);
            prev_slash = false;
        }
    }

    for (needle, label) in [
        ("appdata\\local\\google\\chrome", "Chrome profile data"),
        ("appdata\\local\\microsoft\\edge", "Edge profile data"),
        ("login data", "browser Login Data"),
        (":\\windows", "Windows system directory"),
        (":windows\\", "Windows system directory"),
        ("\\windows\\", "Windows system directory"),
        ("\\system32", "System32 directory"),
        (":\\program files", "Program Files directory"),
        ("progra~1", "Program Files directory"),
        ("progra~2", "Program Files (x86) directory"),
        ("%userprofile%", "%USERPROFILE%"),
        ("$env:userprofile", "$env:USERPROFILE"),
        ("${env:userprofile}", "${env:USERPROFILE}"),
        ("%appdata%", "%APPDATA%"),
        ("$env:appdata", "$env:APPDATA"),
        ("${env:appdata}", "${env:APPDATA}"),
        ("%localappdata%", "%LOCALAPPDATA%"),
        ("$env:localappdata", "$env:LOCALAPPDATA"),
        ("${env:localappdata}", "${env:LOCALAPPDATA}"),
        ("%systemroot%", "%SystemRoot%"),
        ("$env:systemroot", "$env:SystemRoot"),
        ("${env:systemroot}", "${env:SystemRoot}"),
        ("%windir%", "%WINDIR%"),
        ("$env:windir", "$env:WINDIR"),
        ("${env:windir}", "${env:WINDIR}"),
        ("%programfiles%", "%ProgramFiles%"),
        ("$env:programfiles", "$env:ProgramFiles"),
        ("${env:programfiles}", "${env:ProgramFiles}"),
        ("%programfiles(x86)%", "%ProgramFiles(x86)%"),
        ("$env:programfiles(x86)", "$env:ProgramFiles(x86)"),
        ("${env:programfiles(x86)}", "${env:ProgramFiles(x86)}"),
        ("%home%", "%HOME%"),
        ("${home}", "${HOME}"),
        ("$env:home", "$env:HOME"),
        ("${env:home}", "${env:HOME}"),
    ] {
        if normalized.contains(needle) {
            return Some(label);
        }
    }
    let norm_trimmed = normalized.trim_end_matches(|c| matches!(c, '"' | '\'' | ' ' | '.'));
    if norm_trimmed.ends_with("\\windows") || norm_trimmed.ends_with(":windows") {
        return Some("Windows system directory");
    }

    for seg in normalized.split(|c: char| {
        c == '\\'
            || c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '=' | '(' | ')' | ';' | ',' | '&' | '|' | '>' | '<' | ':' | '`'
            )
    }) {
        let trimmed = seg.trim_end_matches('.');
        if trimmed.ends_with(".dpapi") {
            return Some("DPAPI secret file");
        }
        match trimmed {
            ".ssh" => return Some(".ssh"),
            ".aws" => return Some(".aws"),
            ".gnupg" => return Some(".gnupg"),
            ".fictil" => return Some(".fictil"),
            "secrets.dpapi" => return Some("secrets.dpapi"),
            "cookies" | "cookies-journal" | "cookies.sqlite" => return Some("browser Cookies"),
            "$home" => return Some("$HOME"),
            _ => {}
        }
    }

    None
}

fn contains_shell_metachar(s: &str) -> bool {
    s.contains('&')
        || s.contains('|')
        || s.contains(';')
        || s.contains('>')
        || s.contains('<')
        || s.contains('`')
        || s.contains("$(")
        || s.contains('%')
        || s.contains('\r')
        || s.contains('\n')
}

fn args_bind_non_loopback(args: &[String]) -> bool {
    let mut prev_is_bind_flag = false;
    for arg in args {
        if binds_non_loopback(arg) {
            return true;
        }
        let unquoted = arg.trim().trim_matches(|c| c == '"' || c == '\'');
        if prev_is_bind_flag && is_wildcard_or_bare_port_value(unquoted) {
            return true;
        }
        let lower = unquoted.to_ascii_lowercase();
        prev_is_bind_flag = matches!(
            lower.as_str(),
            "--host" | "--bind" | "-b" | "--listen" | "--addr"
        ) || unquoted == "-H";
    }
    false
}

fn is_wildcard_or_bare_port_value(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "*" || lower.starts_with("*:") {
        return true;
    }
    if lower.starts_with(':')
        && lower != "::1"
        && !lower.starts_with("::1:")
        && lower != "[::1]"
        && !lower.starts_with("[::1]:")
    {
        return true;
    }
    false
}

fn is_star_port_token(lower: &str) -> bool {
    lower
        .strip_prefix("*:")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn binds_non_loopback(arg: &str) -> bool {
    let lower = arg
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .to_ascii_lowercase();
    if lower.contains("0.0.0.0")
        || lower.contains("0:0:0:0:0:0:0:0")
        || lower.contains("[::]")
        || lower.contains("[::0]")
        || lower.contains("*=")
    {
        return true;
    }
    if lower == "::"
        || lower == "::0"
        || lower.starts_with("::0:")
        || lower.ends_with("=::")
        || lower.ends_with("=::0")
        || is_star_port_token(&lower)
    {
        return true;
    }
    if let Some((flag, val)) = lower.split_once('=') {
        let trimmed_flag = flag.trim();
        let trimmed_val = val.trim().trim_matches(|c| c == '"' || c == '\'');
        if matches!(trimmed_flag, "--host" | "--bind" | "--listen" | "--addr")
            && is_wildcard_or_bare_port_value(trimmed_val)
        {
            return true;
        }
    }
    false
}

fn has_dangerous_git_flag(args: &[String]) -> bool {
    for arg in args {
        let lower = arg.to_ascii_lowercase();
        if lower == "-c"
            || lower.starts_with("-c") && arg.len() > 2 && arg.as_bytes()[2] != b'-'
            || lower.starts_with("--upload-pack")
            || lower.starts_with("--receive-pack")
            || lower.starts_with("--exec")
            || lower.contains("ext::")
            || lower.starts_with("--git-dir")
            || lower.starts_with("--work-tree")
            || lower.starts_with("--config-env")
            || lower.starts_with("--output")
            || lower == "--ext-diff"
            || lower == "--no-index"
            || lower.starts_with("--no-index=")
            || lower == "--exclude-from"
            || lower.starts_with("--exclude-from=")
        {
            return true;
        }
    }
    false
}

fn is_inline_code_exec(exe_stem: &str, args: &[String]) -> bool {
    match exe_stem {
        "node" | "nodejs" => args.iter().any(|a| {
            let l = a.to_ascii_lowercase();
            matches!(l.as_str(), "-e" | "--eval" | "-p" | "--print" | "-r" | "--require" | "--import" | "--loader")
                || l.starts_with("--eval=")
                || l.starts_with("--print=")
                || l.starts_with("--require=")
                || l.starts_with("--import=")
                || l.starts_with("--loader=")
        }),
        "python" | "python3" => args.iter().any(|a| {
            if a == "-c" {
                return true;
            }
            if let Some(rest) = a.strip_prefix('-') {
                return !rest.starts_with('-') && rest.contains('c');
            }
            false
        }),
        _ => false,
    }
}

fn is_downloader(exe_stem: &str) -> bool {
    matches!(
        exe_stem,
        "curl" | "wget" | "invoke-webrequest" | "iwr" | "invoke-restmethod" | "irm" | "bitsadmin" | "certutil"
    )
}

fn is_shell_or_script(exe_stem: &str, exe_full: &str) -> bool {
    if matches!(
        exe_stem,
        "powershell" | "pwsh" | "cmd" | "wscript" | "cscript" | "mshta" | "bash" | "sh" | "zsh"
    ) {
        return true;
    }
    matches!(
        Path::new(exe_full)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("ps1" | "bat" | "cmd" | "vbs" | "vbe" | "js" | "jse" | "wsf" | "hta" | "msi")
    )
}

fn is_bulk_delete_cmd(exe_stem: &str) -> bool {
    matches!(
        exe_stem,
        "rm" | "del" | "erase" | "rmdir" | "rd" | "remove-item"
    )
}

fn has_windows_drive_prefix(val: &str) -> bool {
    let bytes = val.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn arg_escapes_workspace(arg: &str, workspace_dir: &Path) -> bool {
    let candidate = arg.trim().trim_matches(|c| c == '"' || c == '\'');
    if single_value_escapes_workspace(candidate, workspace_dir) {
        return true;
    }
    if let Some((_, val)) = candidate.split_once('=') {
        let val_trimmed = val.trim().trim_matches(|c| c == '"' || c == '\'');
        if single_value_escapes_workspace(val_trimmed, workspace_dir) {
            return true;
        }
    }
    let lower = candidate.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        // Never split a Windows drive-prefix path on its own `C:` colon, or valid
        // workspace paths like `C:\ws\index.js` become `\ws\index.js` and false-positive.
        // Still inspect every subsequent colon position so `--flag:foo:C:\outside` and
        // `C:\ws\ok:D:\outside` are caught.
        let start = if has_windows_drive_prefix(candidate) {
            2
        } else {
            0
        };
        for (rel_idx, _) in candidate[start..].match_indices(':') {
            let suffix = candidate[start + rel_idx + 1..]
                .trim()
                .trim_matches(|c| c == '"' || c == '\'');
            if single_value_escapes_workspace(suffix, workspace_dir) {
                return true;
            }
        }
    }
    // Check short-flag prefixes such as `-I..\outside` or `-oC:\other`.
    // Guard byte 1 with `is_ascii_alphabetic()` so byte index 2 is always a UTF-8 boundary.
    if candidate.len() > 2
        && candidate.as_bytes()[0] == b'-'
        && candidate.as_bytes()[1].is_ascii_alphabetic()
    {
        let rest = candidate[2..].trim().trim_matches(|c| c == '"' || c == '\'');
        if single_value_escapes_workspace(rest, workspace_dir) {
            return true;
        }
    }
    false
}

fn single_value_escapes_workspace(val: &str, workspace_dir: &Path) -> bool {
    if val.is_empty() {
        return false;
    }
    let lower = val.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return false;
    }
    if lower.starts_with("file:") {
        return true;
    }
    if val == "~" || val.starts_with("~/") || val.starts_with("~\\") {
        return true;
    }
    if val.starts_with('\\') {
        return true;
    }
    if val.split(['/', '\\']).any(|seg| seg == "..") {
        return true;
    }

    // Check Windows drive or UNC path by walking existing ancestors for reparse points
    // and canonical containment (so nonexistent tails under a workspace junction cannot slip by).
    let path = Path::new(val);
    let is_win_abs = path.components().next().is_some_and(|c| {
        matches!(
            c,
            Component::Prefix(p)
                if matches!(
                    p.kind(),
                    Prefix::Disk(_)
                        | Prefix::VerbatimDisk(_)
                        | Prefix::UNC(_, _)
                        | Prefix::VerbatimUNC(_, _)
                )
        )
    });
    if is_win_abs {
        return win_abs_escapes_workspace(path, workspace_dir);
    }

    // Check common POSIX root paths.
    for prefix in [
        "/dev", "/etc", "/usr", "/var", "/tmp", "/home", "/root", "/mnt", "/proc", "/sys", "/opt",
        "/bin", "/sbin", "/users",
    ] {
        if lower == prefix || lower.starts_with(&format!("{prefix}/")) {
            return true;
        }
    }
    false
}

fn win_abs_escapes_workspace(path: &Path, workspace_dir: &Path) -> bool {
    let Ok(ws_meta) = fs::symlink_metadata(workspace_dir) else {
        return true;
    };
    if is_reparse_or_symlink(&ws_meta) {
        return true;
    }
    let Ok(canon_ws) = fs::canonicalize(workspace_dir) else {
        return true;
    };

    // Walk up until we find the deepest existing ancestor of `path`.
    let mut cursor = Some(path);
    while let Some(cur) = cursor {
        match fs::symlink_metadata(cur) {
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) {
                    return true;
                }
                let Ok(canon_cur) = fs::canonicalize(cur) else {
                    return true;
                };
                if !canon_cur.starts_with(&canon_ws) {
                    return true;
                }
                // Verify no intermediate ancestor between `canon_ws` and `canon_cur` is a reparse point.
                if let Ok(rel) = canon_cur.strip_prefix(&canon_ws) {
                    let mut check = workspace_dir.to_path_buf();
                    for comp in rel.components() {
                        check.push(comp);
                        match fs::symlink_metadata(&check) {
                            Ok(m) if !is_reparse_or_symlink(&m) => {}
                            _ => return true,
                        }
                    }
                }
                return false;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                cursor = cur.parent();
            }
            Err(_) => return true,
        }
    }
    true
}

fn has_unsafe_pkg_manager_flag(args: &[String]) -> bool {
    for (idx, arg) in args.iter().enumerate() {
        let lower = arg.to_ascii_lowercase();
        if lower == "--script-shell"
            || lower.starts_with("--script-shell=")
            || lower == "--config.script-shell"
            || lower.starts_with("--config.script-shell=")
            || (lower.starts_with("--config.") && lower.contains("script-shell"))
            || lower == "--dir"
            || lower.starts_with("--dir=")
            || lower == "--config.dir"
            || lower.starts_with("--config.dir=")
            || lower == "--prefix"
            || lower.starts_with("--prefix=")
            || lower == "--config.prefix"
            || lower.starts_with("--config.prefix=")
            || lower == "--global"
            || lower.starts_with("--global=")
            || lower == "--config.global"
            || lower.starts_with("--config.global=")
            || lower == "--call"
            || lower.starts_with("--call=")
            || lower == "--package"
            || lower.starts_with("--package=")
            || lower == "--location=global"
            || (lower == "--location"
                && args
                    .get(idx + 1)
                    .is_some_and(|next| next.eq_ignore_ascii_case("global")))
            || (lower.starts_with("--yes=") && !matches!(lower.as_str(), "--yes=false" | "--yes=0"))
            || arg == "-C"
            || (arg.starts_with("-C") && arg.len() > 2)
            || arg == "-g"
            || arg == "-c"
            || (arg.starts_with("-c") && arg.len() > 2 && arg.as_bytes()[2] != b'-')
            || arg == "-p"
            || (arg.starts_with("-p") && arg.len() > 2 && arg.as_bytes()[2] != b'-')
        {
            return true;
        }
    }
    false
}

fn is_green_command(exe_stem: &str, args: &[String]) -> bool {
    let first = args.first().map(String::as_str);
    let second = args.get(1).map(String::as_str);

    match exe_stem {
        "uv" => match (first, second) {
            (Some("--version" | "-V"), None) => true,
            (Some("sync" | "venv" | "lock"), _) => true,
            (Some("pip"), Some("install" | "list" | "show" | "check" | "freeze" | "compile")) => true,
            _ => false,
        },
        "pnpm" | "npm" => {
            if has_unsafe_pkg_manager_flag(args) {
                return false;
            }
            match (first, second) {
                (Some("--version" | "-v" | "version"), None) => true,
                (
                    Some(
                        "install" | "i" | "add" | "remove" | "ci" | "list" | "ls" | "outdated"
                        | "audit" | "build" | "typecheck",
                    ),
                    _,
                ) => true,
                (Some("exec"), Some("vite"))
                    if exe_stem == "pnpm"
                        && args.get(2).map(String::as_str) == Some("build") =>
                {
                    true
                }
                _ => false,
            }
        }
        "npx" => {
            if has_unsafe_pkg_manager_flag(args) {
                return false;
            }
            if matches!(first, Some("--version" | "-v")) && second.is_none() {
                return true;
            }
            let has_no_install = args.iter().any(|a| a == "--no-install" || a == "--no");
            let has_yes = args.iter().any(|a| {
                let l = a.to_ascii_lowercase();
                l == "-y" || l == "--yes" || l.starts_with("--yes=")
            });
            if !has_no_install || has_yes {
                return false;
            }
            let mut non_flags = args.iter().filter(|a| !a.starts_with('-')).map(String::as_str);
            match (non_flags.next(), non_flags.next()) {
                (Some("tsc" | "eslint" | "prettier" | "vitest"), _) => true,
                (Some("vite"), Some("build")) => true,
                _ => false,
            }
        }
        "node" => match first {
            Some("--version" | "-v") => second.is_none(),
            Some("--check") => args.len() == 2,
            _ => false,
        },
        "python" | "python3" => match (first, second) {
            (Some("--version" | "-V"), None) => true,
            (Some("-m"), Some("py_compile" | "compileall")) => true,
            (Some("-m"), Some("pip")) => matches!(
                args.get(2).map(String::as_str),
                Some("list" | "show" | "check" | "freeze" | "install")
            ),
            _ => false,
        },
        "git" => match first {
            Some("--version") => second.is_none(),
            Some("status" | "rev-parse" | "ls-files") => true,
            Some("branch") => args[1..].iter().all(|a| {
                matches!(
                    a.as_str(),
                    "--show-current" | "--list" | "-a" | "--all" | "-r" | "--remotes"
                )
            }),
            Some("diff") => is_metadata_only_git_flags(&args[1..]),
            Some("log") => is_metadata_only_git_log_flags(&args[1..]),
            _ => false,
        },
        "go" => match (first, second) {
            (Some("version" | "env" | "build" | "test" | "vet" | "fmt" | "list"), _) => true,
            (Some("mod"), Some("tidy" | "download" | "verify" | "graph")) => true,
            _ => false,
        },
        "cargo" => match first {
            Some(
                "--version" | "-V" | "check" | "build" | "test" | "fetch" | "metadata" | "tree"
                | "fmt" | "clippy" | "clean",
            ) => true,
            _ => false,
        },
        "rustc" => matches!(first, Some("--version" | "-V")),
        "rustup" => matches!(first, Some("--version" | "-V" | "show" | "which"))
            || matches!(
                (first, second),
                (Some("toolchain" | "target" | "component"), Some("list"))
            ),
        "cmake" => {
            // Never auto-allow `-P` (arbitrary CMake script execution) or `-E` (shell-like file ops).
            if args.iter().any(|a| a == "-P" || a == "-E") {
                return false;
            }
            matches!(
                first,
                Some("--version" | "-S" | "-B" | "--build" | "--install")
            )
        }
        "ninja" => true,
        "clang" | "clang++" | "gcc" | "g++" => {
            matches!(first, Some("--version" | "-v"))
                || args.iter().any(|a| a == "-c" || a == "-o")
        }
        "dotnet" => match first {
            Some("--version" | "--info" | "restore" | "build" | "publish" | "test" | "clean") => {
                true
            }
            _ => false,
        },
        "sccache" => matches!(first, Some("--version" | "-V" | "--show-stats" | "-s")),
        _ => false,
    }
}

fn is_metadata_only_git_flags(args: &[String]) -> bool {
    let mut has_meta = false;
    let mut after_double_dash = false;
    for a in args {
        if after_double_dash {
            continue;
        }
        if a == "--" {
            after_double_dash = true;
            continue;
        }
        if a.starts_with('-') {
            match a.as_str() {
                "--stat" | "--name-only" | "--name-status" | "--numstat" | "--shortstat" => {
                    has_meta = true;
                }
                "--cached" | "--staged" | "--no-color" | "--no-renames" => {}
                _ => return false,
            }
        }
    }
    has_meta
}

fn is_metadata_only_git_log_flags(args: &[String]) -> bool {
    let mut has_meta = false;
    let mut after_double_dash = false;
    let mut expect_count = false;
    for a in args {
        if after_double_dash {
            continue;
        }
        if expect_count {
            if a.is_empty() || !a.chars().all(|c| c.is_ascii_digit()) {
                return false;
            }
            expect_count = false;
            continue;
        }
        if a == "--" {
            after_double_dash = true;
            continue;
        }
        if a.starts_with('-') {
            match a.as_str() {
                "--oneline" | "--stat" | "--name-only" | "--name-status" => {
                    has_meta = true;
                }
                "--no-color" | "--decorate" => {}
                "-n" | "--max-count" => {
                    expect_count = true;
                }
                other => {
                    if let Some(digits) = other
                        .strip_prefix("-n")
                        .or_else(|| other.strip_prefix("--max-count="))
                    {
                        if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
                            return false;
                        }
                    } else {
                        return false;
                    }
                }
            }
        }
    }
    has_meta && !expect_count
}

#[cfg(test)]
mod trust_mode_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FixedPrompter {
        decision: ApprovalDecision,
        calls: AtomicUsize,
    }

    #[async_trait]
    impl ApprovalPrompter for FixedPrompter {
        async fn request_approval(
            &self,
            _req: ApprovalRequest,
        ) -> Result<ApprovalDecision, AgentError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.decision)
        }
    }

    fn make_gate(mode: OnboardingTrustMode, decision: ApprovalDecision) -> (tempfile::TempDir, ToolPolicyGate, Arc<FixedPrompter>) {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("workspace");
        fs::create_dir_all(&ws).unwrap();
        let prompter = Arc::new(FixedPrompter {
            decision,
            calls: AtomicUsize::new(0),
        });
        let gate = ToolPolicyGate::new(
            tmp.path().to_path_buf(),
            "demo-app".into(),
            prompter.clone(),
        )
        .with_trust_mode(mode);
        (tmp, gate, prompter)
    }

    #[test]
    fn trust_modes_differentiate_shell_downloaders_and_preserve_red_lines() {
        // Strict: powershell chaining requires approval.
        let (_tmp1, strict, _) = make_gate(OnboardingTrustMode::Strict, ApprovalDecision::Deny);
        assert!(matches!(
            strict.classify_command(
                "powershell",
                &["-Command".into(), "cargo --version; node -v".into()]
            ),
            PolicyDecision::RequireApproval(ref req) if req.action_kind == "shell_metachar"
        ));

        // Standard: in-workspace powershell chaining auto-allows, but wrapped downloader/delete/escape still ask, and Red still denies.
        let (_tmp2, standard, _) = make_gate(OnboardingTrustMode::Standard, ApprovalDecision::Deny);
        assert_eq!(
            standard.classify_command(
                "powershell",
                &["-Command".into(), "cargo --version; node -v".into()]
            ),
            PolicyDecision::Allow
        );
        assert!(matches!(
            standard.classify_command(
                "powershell",
                &["-Command".into(), "curl https://example.com/x.exe -o x.exe".into()]
            ),
            PolicyDecision::RequireApproval(ref req) if req.action_kind == "downloader"
        ));
        assert!(matches!(
            standard.classify_command(
                "powershell",
                &["-Command".into(), "Remove-Item -Recurse dist".into()]
            ),
            PolicyDecision::RequireApproval(ref req) if req.action_kind == "bulk_delete"
        ));
        assert!(matches!(
            standard.classify_command(
                "powershell",
                &["-Command".into(), "Get-Content ..\\outside.txt".into()]
            ),
            PolicyDecision::RequireApproval(ref req) if req.action_kind == "path_escape"
        ));
        assert!(matches!(
            standard.classify_command(
                "powershell",
                &["-Command".into(), "reg add HKCU\\Software\\Test".into()]
            ),
            PolicyDecision::Deny { .. }
        ));

        // Trusted: unattended onboarding auto-allows shell, downloader, bulk delete, network_bind,
        // and non-Red paths, while git_unsafe still asks and Red rules ALWAYS hard-deny.
        let (_tmp3, trusted, _) = make_gate(OnboardingTrustMode::Trusted, ApprovalDecision::Deny);
        assert_eq!(
            trusted.classify_command(
                "powershell",
                &["-Command".into(), "cargo build --release; Remove-Item -Recurse temp".into()]
            ),
            PolicyDecision::Allow
        );
        assert_eq!(
            trusted.classify_command(
                "curl",
                &["-s".into(), "https://example.com/data.json".into()]
            ),
            PolicyDecision::Allow
        );
        assert_eq!(
            trusted.classify_command(
                "powershell",
                &["-Command".into(), "Get-Content ..\\temp\\build.log".into()]
            ),
            PolicyDecision::Allow
        );
        assert_eq!(
            trusted.classify_command("node", &["server.js".into(), "--host".into(), "0.0.0.0".into()]),
            PolicyDecision::Allow
        );
        assert!(matches!(
            trusted.classify_command(
                "git",
                &["-c".into(), "core.sshCommand=calc".into(), "status".into()]
            ),
            PolicyDecision::RequireApproval(ref req) if req.action_kind == "git_unsafe"
        ));
        assert!(matches!(
            trusted.classify_command(
                "powershell",
                &["-Command".into(), "Start-Process cmd -Verb RunAs".into()]
            ),
            PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            trusted.classify_command(
                "powershell",
                &["-Command".into(), "Get-Content $env:USERPROFILE\\.ssh\\id_rsa".into()]
            ),
            PolicyDecision::Deny { .. }
        ));
    }

    #[tokio::test]
    async fn upgrade_to_trusted_decision_switches_gate_for_subsequent_commands() {
        let (_tmp, gate, prompter) =
            make_gate(OnboardingTrustMode::Strict, ApprovalDecision::UpgradeToTrusted);
        assert_eq!(gate.trust_mode(), OnboardingTrustMode::Strict);

        gate.authorize_command(
            "powershell",
            &["-Command".into(), "cargo --version; node -v".into()],
        )
        .await
        .unwrap();
        assert_eq!(prompter.calls.load(Ordering::SeqCst), 1);
        assert_eq!(gate.trust_mode(), OnboardingTrustMode::Trusted);

        // Subsequent in-workspace shell commands run without prompting again.
        gate.authorize_command(
            "powershell",
            &["-Command".into(), "pnpm -v; rustc -V".into()],
        )
        .await
        .unwrap();
        assert_eq!(prompter.calls.load(Ordering::SeqCst), 1);
    }
}
