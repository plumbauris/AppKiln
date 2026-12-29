use crate::error::AgentError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    TrustSession,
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
    app_id: String,
    prompter: Arc<dyn ApprovalPrompter>,
    trusted_sessions: Mutex<HashSet<String>>,
}

impl ToolPolicyGate {
    pub fn new(sandbox_dir: PathBuf, app_id: String, prompter: Arc<dyn ApprovalPrompter>) -> Self {
        let workspace_dir = sandbox_dir.join("workspace");
        Self {
            sandbox_dir,
            workspace_dir,
            app_id,
            prompter,
            trusted_sessions: Mutex::new(HashSet::new()),
        }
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
        if self.is_session_trusted() {
            return Ok(());
        }
        match self.prompter.request_approval(req.clone()).await? {
            ApprovalDecision::AllowOnce => Ok(()),
            ApprovalDecision::TrustSession => {
                self.trusted_sessions
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(self.app_id.clone());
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
        let exe_full = command_basename(trimmed_cmd).to_ascii_lowercase();
        let exe_stem = strip_exe_suffix(&exe_full).to_string();
        let has_path_sep = trimmed_cmd.contains('/') || trimmed_cmd.contains('\\');

        // Tier 1: Red (always hard-denied, never bypassed by TrustSession).
        if let Some(reason) = check_red_rules(&exe_stem, trimmed_cmd, args) {
            return PolicyDecision::Deny { reason };
        }

        // Tier 2: Yellow (always require approval; never Green).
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
            if normalized == ".kiln" {
                return Err(AgentError::PolicyDenied(format!(
                    "access to .kiln metadata is forbidden: {raw:?}"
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
        // and verify canonical containment inside workspace_dir.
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
                                if real_norm == ".kiln"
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

        let mut rel = PathBuf::new();
        let mut abs = self.workspace_dir.clone();
        for seg in clean_segments {
            rel.push(&seg);
            abs.push(&seg);
        }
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

        // 2. Non-loopback bind addresses (0.0.0.0 or ::).
        if args.iter().any(|a| binds_non_loopback(a)) {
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
                "该程序不是由 AppKiln 托管的默认命令行工具名称。",
                "This executable path is not a bare AppKiln-managed runtime name.",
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

fn strip_exe_suffix(name: &str) -> &str {
    name.strip_suffix(".exe").unwrap_or(name)
}

fn check_red_rules(exe_stem: &str, cmd: &str, args: &[String]) -> Option<String> {
    // Privilege escalation binaries.
    if matches!(exe_stem, "runas" | "gsudo" | "sudo") {
        return Some(format!("privilege escalation command '{exe_stem}' is forbidden"));
    }

    // Registry, firewall, services, scheduled tasks, boot, disk, system admin tools.
    if matches!(exe_stem, "reg" | "regedit" | "regedt32") {
        return Some(format!("Windows registry command '{exe_stem}' is forbidden"));
    }
    if matches!(
        exe_stem,
        "netsh"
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
    ) {
        return Some(format!("system administration command '{exe_stem}' is forbidden"));
    }
    if exe_stem == "net" {
        if let Some(sub) = args.first().map(|s| s.to_ascii_lowercase()) {
            if matches!(
                sub.as_str(),
                "user" | "localgroup" | "share" | "stop" | "start" | "accounts" | "config"
            ) {
                return Some(format!("system administration command 'net {sub}' is forbidden"));
            }
        }
    }

    // `-Verb RunAs` in args (e.g. PowerShell Start-Process ... -Verb RunAs).
    let lower_args: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();
    let joined_lower = lower_args.join(" ");
    if joined_lower.contains("-verb runas")
        || joined_lower.contains("-verb:runas")
        || joined_lower.contains("-verb \"runas\"")
        || joined_lower.contains("-verb 'runas'")
    {
        return Some("privilege escalation via -Verb RunAs is forbidden".into());
    }
    for pair in lower_args.windows(2) {
        if pair[0] == "-verb" && pair[1].trim_matches(|c| c == '"' || c == '\'') == "runas" {
            return Some("privilege escalation via -Verb RunAs is forbidden".into());
        }
    }

    // Wrapped registry mutations inside shells/scripts.
    if joined_lower.contains("reg add")
        || joined_lower.contains("reg delete")
        || joined_lower.contains("reg import")
        || joined_lower.contains("regedit")
        || joined_lower.contains("hkcu:\\")
        || joined_lower.contains("hklm:\\")
    {
        return Some("Windows registry manipulation is forbidden".into());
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
        ("\\system32", "System32 directory"),
        (":\\program files", "Program Files directory"),
        ("%userprofile%", "%USERPROFILE%"),
        ("$env:userprofile", "$env:USERPROFILE"),
        ("%appdata%", "%APPDATA%"),
        ("$env:appdata", "$env:APPDATA"),
        ("%localappdata%", "%LOCALAPPDATA%"),
        ("$env:localappdata", "$env:LOCALAPPDATA"),
    ] {
        if normalized.contains(needle) {
            return Some(label);
        }
    }

    for seg in normalized.split(|c: char| {
        c == '\\'
            || c.is_whitespace()
            || matches!(c, '"' | '\'' | '=' | '(' | ')' | ';' | ',' | '&' | '|' | '>' | '<')
    }) {
        let trimmed = seg.trim_end_matches('.');
        match trimmed {
            ".ssh" => return Some(".ssh"),
            ".aws" => return Some(".aws"),
            ".gnupg" => return Some(".gnupg"),
            ".kiln" => return Some(".kiln"),
            "secrets.dpapi" => return Some("secrets.dpapi"),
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

fn binds_non_loopback(arg: &str) -> bool {
    let lower = arg.trim().to_ascii_lowercase();
    if lower.contains("0.0.0.0") {
        return true;
    }
    if lower == "::"
        || lower == "[::]"
        || lower.contains("[::]")
        || lower.ends_with("=::")
    {
        return true;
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
    if val == "~" || val.starts_with("~/") || val.starts_with("~\\") {
        return true;
    }
    if val.split(['/', '\\']).any(|seg| seg == "..") {
        return true;
    }

    // Check Windows drive or UNC path.
    let path = Path::new(val);
    let is_win_abs = path
        .components()
        .next()
        .is_some_and(|c| matches!(c, Component::Prefix(p) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_) | Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _))));
    if is_win_abs {
        if let (Ok(canon_ws), Ok(canon_target)) = (fs::canonicalize(workspace_dir), fs::canonicalize(path)) {
            return !canon_target.starts_with(&canon_ws);
        }
        return !path.starts_with(workspace_dir);
    }

    // Check common POSIX root paths.
    for prefix in [
        "/etc", "/usr", "/var", "/tmp", "/home", "/root", "/mnt", "/proc", "/sys", "/opt", "/bin",
        "/sbin",
    ] {
        if lower == prefix || lower.starts_with(&format!("{prefix}/")) {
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
        "pnpm" => match (first, second) {
            (Some("--version" | "-v"), None) => true,
            (Some("install" | "i" | "build" | "test" | "lint" | "typecheck" | "list" | "ls"), _) => true,
            (Some("run"), Some("build" | "test" | "lint" | "typecheck" | "check")) => true,
            _ => false,
        },
        "npm" => match (first, second) {
            (Some("--version" | "-v"), None) => true,
            (Some("install" | "ci" | "i" | "list" | "ls" | "test" | "audit"), _) => true,
            (Some("run"), Some("build" | "test" | "lint" | "typecheck" | "check")) => true,
            _ => false,
        },
        "npx" => match first {
            Some("--version" | "-v") => second.is_none(),
            Some("tsc" | "eslint" | "prettier" | "vitest") => true,
            Some("vite") => second == Some("build"),
            _ => false,
        },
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
            Some("status" | "diff" | "log" | "show" | "rev-parse" | "ls-files") => true,
            _ => false,
        },
        _ => false,
    }
}
