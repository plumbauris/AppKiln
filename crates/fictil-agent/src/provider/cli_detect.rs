use crate::error::AgentError;
use crate::provider::FetchedModelInfo;
use fictil_core::AiProviderKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SHIM_BYTES: usize = 16 * 1024;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliAuthStatus {
    Authenticated,
    Unauthenticated,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalCliStatus {
    pub protocol: AiProviderKind,
    pub command: String,
    pub display_name: String,
    pub installed: bool,
    pub executable_path: Option<String>,
    pub version: Option<String>,
    pub auth_status: CliAuthStatus,
    pub auth_detail: Option<String>,
    pub login_command: String,
    pub suggested_models: Vec<FetchedModelInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedCliLaunch {
    pub display_path: PathBuf,
    pub program: PathBuf,
    pub prefix_args: Vec<String>,
}

pub fn suggested_models_for_cli(protocol: AiProviderKind) -> Vec<FetchedModelInfo> {
    match protocol {
        AiProviderKind::ClaudeCli => vec![
            FetchedModelInfo {
                id: "default".into(),
                display_name: "CLI Default (Recommended)".into(),
            },
            FetchedModelInfo {
                id: "claude-sonnet-4-6".into(),
                display_name: "Claude Sonnet 4.6".into(),
            },
            FetchedModelInfo {
                id: "claude-opus-4-6".into(),
                display_name: "Claude Opus 4.6".into(),
            },
            FetchedModelInfo {
                id: "claude-haiku-4-5".into(),
                display_name: "Claude Haiku 4.5".into(),
            },
            FetchedModelInfo {
                id: "sonnet".into(),
                display_name: "Claude Sonnet (CLI Alias)".into(),
            },
            FetchedModelInfo {
                id: "opus".into(),
                display_name: "Claude Opus (CLI Alias)".into(),
            },
        ],
        AiProviderKind::CodexCli => vec![
            FetchedModelInfo {
                id: "default".into(),
                display_name: "CLI Default (Recommended)".into(),
            },
            FetchedModelInfo {
                id: "gpt-5.4".into(),
                display_name: "GPT-5.4".into(),
            },
            FetchedModelInfo {
                id: "gpt-5.3-codex".into(),
                display_name: "GPT-5.3 Codex".into(),
            },
            FetchedModelInfo {
                id: "gpt-5.2-codex".into(),
                display_name: "GPT-5.2 Codex".into(),
            },
            FetchedModelInfo {
                id: "o3".into(),
                display_name: "o3".into(),
            },
        ],
        AiProviderKind::GeminiCli => vec![
            FetchedModelInfo {
                id: "default".into(),
                display_name: "CLI Default (Recommended)".into(),
            },
            FetchedModelInfo {
                id: "auto".into(),
                display_name: "Auto (CLI Routing)".into(),
            },
            FetchedModelInfo {
                id: "gemini-2.5-pro".into(),
                display_name: "Gemini 2.5 Pro".into(),
            },
            FetchedModelInfo {
                id: "gemini-3.5-flash".into(),
                display_name: "Gemini 3.5 Flash".into(),
            },
            FetchedModelInfo {
                id: "gemini-3.1-flash-lite".into(),
                display_name: "Gemini 3.1 Flash-Lite".into(),
            },
        ],
        AiProviderKind::OpenAiCompatible | AiProviderKind::Anthropic | AiProviderKind::Gemini => {
            Vec::new()
        }
    }
}

pub fn cli_display_name(protocol: AiProviderKind) -> &'static str {
    match protocol {
        AiProviderKind::ClaudeCli => "Claude Code CLI",
        AiProviderKind::CodexCli => "OpenAI Codex CLI",
        AiProviderKind::GeminiCli => "Google Gemini CLI",
        AiProviderKind::OpenAiCompatible => "OpenAI",
        AiProviderKind::Anthropic => "Anthropic",
        AiProviderKind::Gemini => "Google Gemini",
    }
}

pub fn cli_login_command(protocol: AiProviderKind) -> &'static str {
    match protocol {
        AiProviderKind::ClaudeCli => "claude auth login",
        AiProviderKind::CodexCli => "codex login",
        AiProviderKind::GeminiCli => "gemini",
        AiProviderKind::OpenAiCompatible | AiProviderKind::Anthropic | AiProviderKind::Gemini => "",
    }
}

pub(crate) fn resolve_cli_launch(
    protocol: AiProviderKind,
    custom_path: Option<&str>,
) -> Result<ResolvedCliLaunch, AgentError> {
    let cmd_name = protocol.default_cli_command().ok_or_else(|| {
        AgentError::InvalidConfig(format!("{protocol:?} is not a local CLI bridge protocol"))
    })?;

    if let Some(raw) = custom_path.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.chars().count() > 512 || raw.chars().any(|c| c.is_control()) {
            return Err(AgentError::InvalidConfig(
                "custom CLI path contains control characters or exceeds 512 chars".into(),
            ));
        }
        let path = PathBuf::from(raw);
        if !path.is_file() {
            return Err(AgentError::InvalidConfig(format!(
                "configured CLI executable not found: {}",
                path.display()
            )));
        }
        return Ok(unwrap_windows_cmd_shim(&path));
    }

    if let Some(found) = find_cli_in_standard_locations(cmd_name) {
        return Ok(unwrap_windows_cmd_shim(&found));
    }

    Err(AgentError::InvalidConfig(format!(
        "{} (`{cmd_name}`) was not found on PATH or standard Windows install paths. Install it first or set a custom CLI path in AI Settings.",
        cli_display_name(protocol)
    )))
}

fn find_cli_in_standard_locations(cmd_name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path_var));
    }

    #[cfg(windows)]
    {
        if let Some(user_profile) = std::env::var_os("USERPROFILE") {
            let home = PathBuf::from(user_profile);
            dirs.push(home.join(".local").join("bin"));
            dirs.push(home.join(".bun").join("bin"));
            dirs.push(home.join("scoop").join("shims"));
        }
        if let Some(appdata) = std::env::var_os("APPDATA") {
            dirs.push(PathBuf::from(appdata).join("npm"));
        }
        if let Some(local_appdata) = std::env::var_os("LOCALAPPDATA") {
            let local = PathBuf::from(local_appdata);
            dirs.push(local.join("pnpm"));
            dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
            dirs.push(local.join("Programs").join("claude-code"));
            dirs.push(local.join("Claude"));
        }
    }

    #[cfg(windows)]
    let candidates = [
        format!("{cmd_name}.exe"),
        format!("{cmd_name}.cmd"),
        format!("{cmd_name}.bat"),
    ];
    #[cfg(not(windows))]
    let candidates = [cmd_name.to_string()];

    // Prefer native `.exe` across all directories before falling back to `.cmd`/`.bat` shims.
    for candidate in &candidates {
        for dir in &dirs {
            let full = dir.join(candidate);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

fn find_node_executable(near_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = near_dir {
        #[cfg(windows)]
        let local_node = dir.join("node.exe");
        #[cfg(not(windows))]
        let local_node = dir.join("node");
        if local_node.is_file() {
            return Some(local_node);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            #[cfg(windows)]
            let candidate = dir.join("node.exe");
            #[cfg(not(windows))]
            let candidate = dir.join("node");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Unwraps standard npm/pnpm `.cmd` shims on Windows into `(node.exe, [script.js])`
/// so arguments (including empty strings like `--tools ""` or special characters)
/// bypass `cmd.exe` quoting and process-tree termination kills `node.exe` directly.
pub(crate) fn unwrap_windows_cmd_shim(path: &Path) -> ResolvedCliLaunch {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if matches!(ext.as_deref(), Some("cmd") | Some("bat")) {
        if let Some(script_path) = extract_node_script_from_cmd_shim(path) {
            if let Some(node_exe) = find_node_executable(path.parent()) {
                return ResolvedCliLaunch {
                    display_path: path.to_path_buf(),
                    program: node_exe,
                    prefix_args: vec![script_path.to_string_lossy().into_owned()],
                };
            }
        }
    }
    ResolvedCliLaunch {
        display_path: path.to_path_buf(),
        program: path.to_path_buf(),
        prefix_args: Vec::new(),
    }
}

pub(crate) fn extract_node_script_from_cmd_shim(shim_path: &Path) -> Option<PathBuf> {
    let meta = fs::metadata(shim_path).ok()?;
    if meta.len() > MAX_SHIM_BYTES as u64 {
        return None;
    }
    let content = fs::read_to_string(shim_path).ok()?;
    let shim_dir = shim_path.parent()?;
    parse_npm_cmd_shim_script(&content, shim_dir)
}

fn parse_npm_cmd_shim_script(content: &str, shim_dir: &Path) -> Option<PathBuf> {
    for marker in ["%dp0%\\", "%~dp0\\", "%~dp0"] {
        let mut rest = content;
        while let Some(idx) = rest.find(marker) {
            let after = &rest[idx + marker.len()..];
            let end = after
                .find(['"', '\r', '\n', ' '])
                .unwrap_or(after.len());
            let rel = after[..end].trim_start_matches(['\\', '/']);
            let lower = rel.to_ascii_lowercase();
            if lower.ends_with(".js") || lower.ends_with(".mjs") || lower.ends_with(".cjs") {
                let candidate = shim_dir.join(rel.replace('/', "\\"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            rest = &after[end..];
        }
    }
    None
}

pub async fn detect_all_local_clis(
    custom_paths: &HashMap<AiProviderKind, String>,
    inherit_system_proxy: bool,
) -> Vec<LocalCliStatus> {
    let claude = detect_local_cli(
        AiProviderKind::ClaudeCli,
        custom_paths.get(&AiProviderKind::ClaudeCli).map(String::as_str),
        inherit_system_proxy,
    );
    let codex = detect_local_cli(
        AiProviderKind::CodexCli,
        custom_paths.get(&AiProviderKind::CodexCli).map(String::as_str),
        inherit_system_proxy,
    );
    let gemini = detect_local_cli(
        AiProviderKind::GeminiCli,
        custom_paths.get(&AiProviderKind::GeminiCli).map(String::as_str),
        inherit_system_proxy,
    );
    let (c1, c2, c3) = tokio::join!(claude, codex, gemini);
    vec![c1, c2, c3]
}

pub async fn detect_local_cli(
    protocol: AiProviderKind,
    custom_path: Option<&str>,
    inherit_system_proxy: bool,
) -> LocalCliStatus {
    let command = protocol.default_cli_command().unwrap_or("").to_string();
    let display_name = cli_display_name(protocol).to_string();
    let login_command = cli_login_command(protocol).to_string();
    let suggested_models = suggested_models_for_cli(protocol);

    let Ok(launch) = resolve_cli_launch(protocol, custom_path) else {
        return LocalCliStatus {
            protocol,
            command,
            display_name,
            installed: false,
            executable_path: None,
            version: None,
            auth_status: CliAuthStatus::Unknown,
            auth_detail: None,
            login_command,
            suggested_models,
        };
    };

    let version = probe_cli_version(&launch, inherit_system_proxy).await;
    let (auth_status, auth_detail) =
        probe_cli_auth(protocol, &launch, inherit_system_proxy).await;
    let suggested_models = if protocol == AiProviderKind::GeminiCli {
        probe_gemini_models(&launch, inherit_system_proxy)
            .await
            .unwrap_or(suggested_models)
    } else {
        suggested_models
    };

    LocalCliStatus {
        protocol,
        command,
        display_name,
        installed: true,
        executable_path: Some(launch.display_path.to_string_lossy().into_owned()),
        version,
        auth_status,
        auth_detail,
        login_command,
        suggested_models,
    }
}

async fn run_probe_command(
    launch: &ResolvedCliLaunch,
    args: &[&str],
    inherit_system_proxy: bool,
) -> Option<(i32, String, String)> {
    let mut cmd = Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    cmd.args(args);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);
    cmd.env("NO_COLOR", "1");
    cmd.env("CI", "1");
    apply_cli_proxy_env(&mut cmd, inherit_system_proxy);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let child = cmd.spawn().ok()?;
    let output = tokio::time::timeout(PROBE_TIMEOUT, child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    Some((code, stdout, stderr))
}

pub(crate) fn apply_cli_proxy_env(cmd: &mut Command, inherit_system_proxy: bool) {
    if !inherit_system_proxy {
        for key in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            cmd.env_remove(key);
        }
        return;
    }
    let overrides = fictil_sandbox::resolve_proxy_env_overrides(true);
    for (k, v) in overrides.set {
        cmd.env(k, v);
    }
}

async fn probe_cli_version(
    launch: &ResolvedCliLaunch,
    inherit_system_proxy: bool,
) -> Option<String> {
    let (code, stdout, stderr) =
        run_probe_command(launch, &["--version"], inherit_system_proxy).await?;
    if code != 0 {
        return None;
    }
    let text = if !stdout.trim().is_empty() {
        stdout
    } else {
        stderr
    };
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| truncate_detail(line, 96))
}

async fn probe_gemini_models(
    launch: &ResolvedCliLaunch,
    inherit_system_proxy: bool,
) -> Option<Vec<FetchedModelInfo>> {
    let (code, stdout, _) =
        run_probe_command(launch, &["--list-models"], inherit_system_proxy).await?;
    if code != 0 {
        return None;
    }
    let parsed = parse_gemini_list_models(&stdout);
    if parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

fn parse_gemini_list_models(output: &str) -> Vec<FetchedModelInfo> {
    let mut models = vec![FetchedModelInfo {
        id: "default".into(),
        display_name: "CLI Default (Recommended)".into(),
    }];
    let mut seen: std::collections::HashSet<String> =
        ["default".to_string()].into_iter().collect();

    for raw_line in output.lines() {
        // Model headers in `gemini --list-models` are unindented lines like:
        //   `auto (Auto)` or `gemini-2.5-pro (gemini-2.5-pro)`
        if raw_line.starts_with(' ') || raw_line.starts_with('\t') {
            continue;
        }
        let line = raw_line.trim();
        if line.is_empty() || line.ends_with(':') {
            continue;
        }
        let (id_part, label_part) = if let Some((left, rest)) = line.split_once(" (") {
            let label = rest.strip_suffix(')').unwrap_or(rest).trim();
            (left.trim(), label)
        } else {
            (line, line)
        };
        if id_part.is_empty()
            || id_part.contains(' ')
            || !id_part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            continue;
        }
        if seen.insert(id_part.to_string()) {
            models.push(FetchedModelInfo {
                id: id_part.to_string(),
                display_name: if label_part.is_empty() {
                    id_part.to_string()
                } else {
                    label_part.to_string()
                },
            });
        }
    }

    if models.len() <= 1 {
        Vec::new()
    } else {
        models
    }
}

async fn probe_cli_auth(
    protocol: AiProviderKind,
    launch: &ResolvedCliLaunch,
    inherit_system_proxy: bool,
) -> (CliAuthStatus, Option<String>) {
    match protocol {
        AiProviderKind::ClaudeCli => {
            let Some((code, stdout, stderr)) =
                run_probe_command(launch, &["auth", "status"], inherit_system_proxy).await
            else {
                return (CliAuthStatus::Unknown, None);
            };
            parse_claude_auth_status(code, &stdout, &stderr)
        }
        AiProviderKind::CodexCli => {
            let Some((code, stdout, stderr)) =
                run_probe_command(launch, &["login", "status"], inherit_system_proxy).await
            else {
                return (CliAuthStatus::Unknown, None);
            };
            parse_codex_auth_status(code, &stdout, &stderr)
        }
        AiProviderKind::GeminiCli => probe_gemini_auth_presence(),
        AiProviderKind::OpenAiCompatible | AiProviderKind::Anthropic | AiProviderKind::Gemini => {
            (CliAuthStatus::Unknown, None)
        }
    }
}

fn parse_claude_auth_status(code: i32, stdout: &str, stderr: &str) -> (CliAuthStatus, Option<String>) {
    if let Ok(val) = serde_json::from_str::<Value>(stdout.trim()) {
        if let Some(logged_in) = val.get("loggedIn").and_then(Value::as_bool) {
            if logged_in {
                let method = val
                    .get("authMethod")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let sub = val
                    .get("subscriptionType")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let detail = match (method, sub) {
                    (Some(m), Some(s)) => Some(format!("{m} ({s})")),
                    (Some(m), None) => Some(m.to_string()),
                    (None, Some(s)) => Some(s.to_string()),
                    (None, None) => None,
                };
                return (CliAuthStatus::Authenticated, detail);
            }
            return (CliAuthStatus::Unauthenticated, None);
        }
    }
    let combined = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    if combined.contains("unknown command") || combined.contains("unrecognized") {
        return (CliAuthStatus::Unknown, None);
    }
    if code == 0 {
        let line = stdout
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(|l| truncate_detail(l, 96));
        (CliAuthStatus::Authenticated, line)
    } else if combined.contains("not logged") || combined.contains("logged out") || code == 1 {
        (CliAuthStatus::Unauthenticated, None)
    } else {
        (CliAuthStatus::Unknown, None)
    }
}

fn parse_codex_auth_status(code: i32, stdout: &str, stderr: &str) -> (CliAuthStatus, Option<String>) {
    let combined_raw = if !stdout.trim().is_empty() {
        stdout
    } else {
        stderr
    };
    let lower = combined_raw.to_ascii_lowercase();
    if lower.contains("not logged") || lower.contains("logged out") || lower.contains("unauthenticated")
    {
        return (CliAuthStatus::Unauthenticated, None);
    }
    if code == 0 {
        let line = combined_raw
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(|l| truncate_detail(l, 96));
        return (CliAuthStatus::Authenticated, line);
    }
    if lower.contains("unknown") || lower.contains("unrecognized") {
        (CliAuthStatus::Unknown, None)
    } else {
        (CliAuthStatus::Unauthenticated, None)
    }
}

/// Checks non-secret presence of Gemini CLI session files or environment configuration
/// without ever reading any OAuth token or API key contents.
fn probe_gemini_auth_presence() -> (CliAuthStatus, Option<String>) {
    for env_key in ["GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_GENAI_USE_VERTEXAI"] {
        if std::env::var(env_key)
            .ok()
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
        {
            return (
                CliAuthStatus::Authenticated,
                Some(format!("Environment ({env_key})")),
            );
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    if let Some(home_dir) = home {
        let gemini_dir = home_dir.join(".gemini");
        if gemini_dir.join("oauth_creds.json").is_file()
            || gemini_dir.join("google_accounts.json").is_file()
        {
            return (
                CliAuthStatus::Authenticated,
                Some("Local Google OAuth session".into()),
            );
        }
    }
    (CliAuthStatus::Unauthenticated, None)
}

fn truncate_detail(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let prefix: String = s.chars().take(max_chars).collect();
    format!("{prefix}...")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_npm_cmd_shim_and_resolves_script_path() {
        let tmp = tempfile::tempdir().unwrap();
        let script_dir = tmp
            .path()
            .join("node_modules")
            .join("@anthropic-ai")
            .join("claude-code");
        fs::create_dir_all(&script_dir).unwrap();
        let cli_js = script_dir.join("cli.js");
        fs::write(&cli_js, "console.log('ok');\n").unwrap();

        let shim_path = tmp.path().join("claude.cmd");
        let shim_body = "@ECHO off\r\nGOTO start\r\n:start\r\nSETLOCAL\r\n\"%_prog%\"  \"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\cli.js\" %*\r\n";
        fs::write(&shim_path, shim_body).unwrap();

        let extracted = extract_node_script_from_cmd_shim(&shim_path).expect("should find cli.js");
        assert_eq!(extracted, cli_js);
    }

    #[test]
    fn parses_claude_and_codex_auth_status_safely() {
        assert_eq!(
            parse_claude_auth_status(
                0,
                r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max"}"#,
                ""
            ),
            (
                CliAuthStatus::Authenticated,
                Some("claude.ai (max)".into())
            )
        );
        assert_eq!(
            parse_claude_auth_status(1, r#"{"loggedIn":false}"#, ""),
            (CliAuthStatus::Unauthenticated, None)
        );
        assert_eq!(
            parse_codex_auth_status(0, "Logged in using ChatGPT\n", ""),
            (
                CliAuthStatus::Authenticated,
                Some("Logged in using ChatGPT".into())
            )
        );
        assert_eq!(
            parse_codex_auth_status(1, "", "Not logged in\n"),
            (CliAuthStatus::Unauthenticated, None)
        );
    }

    #[test]
    fn parses_gemini_list_models_output() {
        let sample = "\
Available Gemini Models:\n\
\n\
auto (Auto)\n\
  Description:   Let Gemini CLI decide\n\
  Context limit: 1,048,576 input tokens / 65,536 output tokens\n\
\n\
gemini-2.5-pro (gemini-2.5-pro)\n\
  Context limit: 1,048,576 input tokens / 65,536 output tokens\n\
\n\
gemini-3.5-flash (gemini-3.5-flash)\n";
        let models = parse_gemini_list_models(sample);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["default", "auto", "gemini-2.5-pro", "gemini-3.5-flash"]);
        assert_eq!(models[1].display_name, "Auto");
    }
}
