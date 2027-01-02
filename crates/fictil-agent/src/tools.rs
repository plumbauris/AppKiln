use crate::error::AgentError;
use crate::policy::{
    is_blocked_secret_filename, is_reparse_or_symlink, normalize_win_segment, OnboardingTrustMode,
    PolicyDecision, ToolPolicyGate,
};
use crate::provider::ToolDefinition;
use fictil_core::{is_protected_manifest_env_key, FictilManifest, SecretRedactor};
use fictil_sandbox::{CommandSpec, SandboxContext, SandboxDriver};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

const MAX_READ_BYTES: u64 = 1024 * 1024;
const MAX_WRITE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CMD_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_SEARCH_FILE_BYTES: u64 = 1024 * 1024;
const MAX_SEARCH_LINE_CHARS: usize = 400;
const BINARY_SNIFF_BYTES: usize = 8192;
const DEFAULT_LIST_DEPTH: usize = 4;
const MAX_LIST_DEPTH: usize = 10;
const DEFAULT_LIST_ENTRIES: usize = 500;
const MAX_LIST_ENTRIES: usize = 2000;
const DEFAULT_SEARCH_RESULTS: usize = 100;
const MAX_SEARCH_RESULTS: usize = 500;
const DEFAULT_CMD_TIMEOUT_SEC: u64 = 120;
const MAX_CMD_TIMEOUT_SEC: u64 = 600;

pub type BeforeFirstWriteHook = Arc<dyn Fn() -> Result<(), AgentError> + Send + Sync>;

pub struct WorkspaceToolbox {
    policy: Arc<ToolPolicyGate>,
    driver: Arc<dyn SandboxDriver>,
    sandbox_ctx: SandboxContext,
    current_manifest: Mutex<FictilManifest>,
    redactor: SecretRedactor,
    before_first_write: Option<BeforeFirstWriteHook>,
    before_write_ran: tokio::sync::Mutex<bool>,
    created_paths: Mutex<BTreeSet<PathBuf>>,
    modified_paths: Mutex<BTreeSet<PathBuf>>,
    has_written_files: AtomicBool,
    manifest_changed: AtomicBool,
}

impl WorkspaceToolbox {
    pub fn new(
        policy: Arc<ToolPolicyGate>,
        driver: Arc<dyn SandboxDriver>,
        sandbox_ctx: SandboxContext,
        redactor: SecretRedactor,
    ) -> Self {
        let manifest = sandbox_ctx.manifest.clone();
        Self {
            policy,
            driver,
            sandbox_ctx,
            current_manifest: Mutex::new(manifest),
            redactor,
            before_first_write: None,
            before_write_ran: tokio::sync::Mutex::new(false),
            created_paths: Mutex::new(BTreeSet::new()),
            modified_paths: Mutex::new(BTreeSet::new()),
            has_written_files: AtomicBool::new(false),
            manifest_changed: AtomicBool::new(false),
        }
    }

    pub fn with_before_first_write(mut self, hook: BeforeFirstWriteHook) -> Self {
        self.before_first_write = Some(hook);
        self
    }

    pub fn created_paths(&self) -> Vec<PathBuf> {
        self.created_paths
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn modified_paths(&self) -> Vec<PathBuf> {
        self.modified_paths
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn has_written_files(&self) -> bool {
        self.has_written_files.load(Ordering::Acquire)
    }

    pub fn manifest_changed(&self) -> bool {
        self.manifest_changed.load(Ordering::Acquire)
    }

    pub fn current_manifest(&self) -> FictilManifest {
        self.current_manifest
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    async fn ensure_before_first_write(&self) -> Result<(), AgentError> {
        let Some(ref hook) = self.before_first_write else {
            return Ok(());
        };
        let mut ran = self.before_write_ran.lock().await;
        if *ran {
            return Ok(());
        }
        let hook = Arc::clone(hook);
        tokio::task::spawn_blocking(move || hook())
            .await
            .map_err(|e| AgentError::ToolExecution(format!("pre-write hook task failed: {e}")))??;
        *ran = true;
        Ok(())
    }

    pub fn tool_definitions(&self) -> Vec<ToolDefinition> {
        vec![
            ToolDefinition {
                name: "list_files".into(),
                description: "List files and directories inside the app workspace (skips .git, .fictil, and symlinks/junctions).".into(),
                parameters_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Workspace-relative directory path (default '.')." },
                        "max_depth": { "type": "integer", "minimum": 1, "maximum": 10 },
                        "max_entries": { "type": "integer", "minimum": 1, "maximum": 2000 }
                    },
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: "read_file".into(),
                description: "Read a UTF-8 file inside the workspace (max 1 MiB per response; supports 1-indexed start_line/end_line pagination). Secret/.env files are blocked.".into(),
                parameters_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Workspace-relative file path." },
                        "start_line": { "type": "integer", "minimum": 1 },
                        "end_line": { "type": "integer", "minimum": 1 }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: "search_text".into(),
                description: "Search for literal text inside workspace text files (skips .git, .fictil, secret/.env files, symlinks/junctions, and binary files).".into(),
                parameters_schema: json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "minLength": 1 },
                        "path": { "type": "string", "description": "Workspace-relative file or directory path (default '.')." },
                        "case_sensitive": { "type": "boolean" },
                        "max_results": { "type": "integer", "minimum": 1, "maximum": 500 }
                    },
                    "required": ["query"],
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: "write_file".into(),
                description: "Create or overwrite a file inside the app workspace.".into(),
                parameters_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "content": { "type": "string" }
                    },
                    "required": ["path", "content"],
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: "patch_file".into(),
                description: "Apply an exact find/replace edit to an existing workspace file.".into(),
                parameters_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "find": { "type": "string", "minLength": 1 },
                        "replace": { "type": "string" },
                        "replace_all": { "type": "boolean" }
                    },
                    "required": ["path", "find", "replace"],
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: "delete_file".into(),
                description: "Delete one or more workspace files or directories. Blocks .git/ and manifest userdataPaths; directory or batch deletion requires user approval.".into(),
                parameters_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "paths": { "type": "array", "items": { "type": "string" } },
                        "recursive": { "type": "boolean" }
                    },
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: "run_command".into(),
                description: "Execute a command inside the isolated app sandbox, gated by ToolPolicyGate (Green allow / Yellow approval / Red hard deny).".into(),
                parameters_schema: json!({
                    "type": "object",
                    "properties": {
                        "cmd": { "type": "string" },
                        "args": { "type": "array", "items": { "type": "string" } },
                        "cwd": { "type": "string", "description": "Workspace-relative working directory (default '.')." },
                        "timeout_sec": { "type": "integer", "minimum": 1, "maximum": 600 }
                    },
                    "required": ["cmd"],
                    "additionalProperties": false
                }),
            },
            ToolDefinition {
                name: "write_manifest".into(),
                description: "Validate and atomically write fictil.manifest.json in the app sandbox root. The manifest id must match the sandbox app_id.".into(),
                parameters_schema: json!({
                    "type": "object",
                    "properties": {
                        "manifest": { "type": "object" }
                    },
                    "required": ["manifest"],
                    "additionalProperties": false
                }),
            },
        ]
    }

    pub async fn execute(&self, name: &str, args: Value) -> Result<String, AgentError> {
        match name {
            "list_files" => self.list_files(&args),
            "read_file" => self.read_file(&args),
            "search_text" => self.search_text(&args),
            "write_file" => self.write_file(&args).await,
            "patch_file" => self.patch_file(&args).await,
            "delete_file" => self.delete_file(&args).await,
            "run_command" => self.run_command(&args).await,
            "write_manifest" => self.write_manifest(&args).await,
            other => Err(AgentError::ToolExecution(format!("unknown tool: {other}"))),
        }
    }

    fn list_files(&self, args: &Value) -> Result<String, AgentError> {
        let rel = optional_str(args, "path").unwrap_or(".");
        let max_depth = optional_usize(args, "max_depth")
            .unwrap_or(DEFAULT_LIST_DEPTH)
            .clamp(1, MAX_LIST_DEPTH);
        let max_entries = optional_usize(args, "max_entries")
            .unwrap_or(DEFAULT_LIST_ENTRIES)
            .clamp(1, MAX_LIST_ENTRIES);

        let root = self.policy.check_read_path(rel)?;
        if !root.is_dir() {
            return Err(AgentError::ToolExecution(format!(
                "path is not a directory: {rel}"
            )));
        }

        let ws = self.policy.workspace_dir();
        let mut entries = Vec::new();
        let mut truncated = false;
        collect_dir_entries(ws, &root, 0, max_depth, max_entries, &mut entries, &mut truncated)?;

        let payload = json!({
            "entries": entries,
            "truncated": truncated,
        });
        let raw = serde_json::to_string_pretty(&payload)
            .map_err(|e| AgentError::ToolExecution(format!("json encode failed: {e}")))?;
        Ok(self.redactor.redact(&raw))
    }

    fn read_file(&self, args: &Value) -> Result<String, AgentError> {
        let path_arg = required_str(args, "path")?;
        let start_line = optional_usize(args, "start_line");
        let end_line = optional_usize(args, "end_line");

        if matches!(start_line, Some(0)) || matches!(end_line, Some(0)) {
            return Err(AgentError::ToolExecution(
                "start_line and end_line must be >= 1".into(),
            ));
        }
        if let (Some(s), Some(e)) = (start_line, end_line) {
            if e < s {
                return Err(AgentError::ToolExecution(
                    "end_line must be >= start_line".into(),
                ));
            }
        }

        let abs = self.policy.check_read_path(path_arg)?;
        let meta = fs::symlink_metadata(&abs)
            .map_err(|e| AgentError::ToolExecution(format!("cannot read {path_arg}: {e}")))?;
        if is_reparse_or_symlink(&meta) {
            return Err(AgentError::PolicyDenied(format!(
                "refusing to read symlink or NTFS reparse point: {path_arg}"
            )));
        }
        if meta.is_dir() {
            return Err(AgentError::ToolExecution(format!(
                "path is a directory, not a file: {path_arg}"
            )));
        }

        let file_len = meta.len();
        if start_line.is_none() && end_line.is_none() && file_len > MAX_READ_BYTES {
            return Err(AgentError::ToolExecution(format!(
                "file {path_arg} is {file_len} bytes (exceeds {MAX_READ_BYTES} byte limit); pass start_line/end_line to read a slice"
            )));
        }

        let file = File::open(&abs)
            .map_err(|e| AgentError::ToolExecution(format!("failed to open {path_arg}: {e}")))?;
        let mut reader = BufReader::new(file);
        let first = start_line.unwrap_or(1);
        let last = end_line.unwrap_or(usize::MAX);

        let mut out = String::new();
        let mut line_buf = String::new();
        let mut line_no = 0usize;
        let mut truncated = false;

        loop {
            line_buf.clear();
            let bytes = reader
                .read_line(&mut line_buf)
                .map_err(|e| AgentError::ToolExecution(format!("failed reading {path_arg}: {e}")))?;
            if bytes == 0 {
                break;
            }
            line_no += 1;
            if line_no < first {
                continue;
            }
            if line_no > last {
                break;
            }
            let formatted = format!("{line_no}: {line_buf}");
            if out.len().saturating_add(formatted.len()) > MAX_READ_BYTES as usize {
                truncated = true;
                break;
            }
            out.push_str(&formatted);
        }

        let mut scrubbed = self.redactor.redact(&out);
        if truncated {
            scrubbed.push_str("\n...[truncated at 1 MiB limit; narrow start_line/end_line]...");
        }
        Ok(scrubbed)
    }

    fn search_text(&self, args: &Value) -> Result<String, AgentError> {
        let query = required_str(args, "query")?;
        if query.is_empty() {
            return Err(AgentError::ToolExecution("query must not be empty".into()));
        }
        let rel = optional_str(args, "path").unwrap_or(".");
        let case_sensitive = args
            .get("case_sensitive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let max_results = optional_usize(args, "max_results")
            .unwrap_or(DEFAULT_SEARCH_RESULTS)
            .clamp(1, MAX_SEARCH_RESULTS);

        let target = self.policy.check_read_path(rel)?;
        let ws = self.policy.workspace_dir();
        let query_cmp = if case_sensitive {
            query.to_string()
        } else {
            query.to_lowercase()
        };

        let mut matches = Vec::new();
        let mut truncated = false;

        if target.is_file() {
            search_in_file(
                ws,
                &target,
                &query_cmp,
                case_sensitive,
                max_results,
                &self.redactor,
                &mut matches,
                &mut truncated,
            );
        } else if target.is_dir() {
            search_in_dir(
                ws,
                &target,
                &query_cmp,
                case_sensitive,
                max_results,
                &self.redactor,
                &mut matches,
                &mut truncated,
            )?;
        } else {
            return Err(AgentError::ToolExecution(format!("path not found: {rel}")));
        }

        let mut output = if matches.is_empty() {
            "No matches found.".to_string()
        } else {
            matches.join("\n")
        };
        if truncated {
            output.push_str("\n...[results truncated]...");
        }
        Ok(self.redactor.redact(&output))
    }

    async fn write_file(&self, args: &Value) -> Result<String, AgentError> {
        let path_arg = required_str(args, "path")?;
        let content = args
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| AgentError::ToolExecution("missing string field 'content'".into()))?;
        if content.len() > MAX_WRITE_BYTES {
            return Err(AgentError::ToolExecution(format!(
                "content size {} exceeds {MAX_WRITE_BYTES} byte limit",
                content.len()
            )));
        }

        let (abs, rel) = self.policy.check_write_path_with_rel(path_arg)?;
        let existed = match fs::symlink_metadata(&abs) {
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) {
                    return Err(AgentError::PolicyDenied(format!(
                        "refusing to overwrite symlink or NTFS reparse point: {path_arg}"
                    )));
                }
                if meta.is_dir() {
                    return Err(AgentError::ToolExecution(format!(
                        "target path is a directory: {path_arg}"
                    )));
                }
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => {
                return Err(AgentError::ToolExecution(format!(
                    "failed inspecting {path_arg}: {e}"
                )));
            }
        };

        self.ensure_before_first_write().await?;

        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                AgentError::ToolExecution(format!("failed creating parent directory: {e}"))
            })?;
        }
        write_file_atomic(&abs, content.as_bytes())?;

        if !existed {
            self.created_paths
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(rel.clone());
        }
        self.modified_paths
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(rel.clone());
        self.has_written_files.store(true, Ordering::Release);

        Ok(format!(
            "Wrote {} bytes to {}",
            content.len(),
            normalize_rel_slashes(&rel)
        ))
    }

    async fn patch_file(&self, args: &Value) -> Result<String, AgentError> {
        let path_arg = required_str(args, "path")?;
        let find = required_str(args, "find")?;
        if find.is_empty() {
            return Err(AgentError::ToolExecution("find must not be empty".into()));
        }
        let replace = args
            .get("replace")
            .and_then(Value::as_str)
            .ok_or_else(|| AgentError::ToolExecution("missing string field 'replace'".into()))?;
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // Enforce both read and write policy checks so patch_file cannot probe .env*/secrets.
        let abs = self.policy.check_read_path(path_arg)?;
        let (_, rel) = self.policy.check_write_path_with_rel(path_arg)?;

        let meta = fs::symlink_metadata(&abs)
            .map_err(|e| AgentError::ToolExecution(format!("cannot stat {path_arg}: {e}")))?;
        if is_reparse_or_symlink(&meta) {
            return Err(AgentError::PolicyDenied(format!(
                "refusing to patch symlink or NTFS reparse point: {path_arg}"
            )));
        }
        if !meta.is_file() {
            return Err(AgentError::ToolExecution(format!(
                "target path is not a regular file: {path_arg}"
            )));
        }
        if meta.len() > MAX_WRITE_BYTES as u64 {
            return Err(AgentError::ToolExecution(format!(
                "file {path_arg} exceeds {MAX_WRITE_BYTES} byte patch limit"
            )));
        }

        let original = fs::read_to_string(&abs)
            .map_err(|e| AgentError::ToolExecution(format!("failed reading {path_arg}: {e}")))?;
        let count = original.matches(find).count();
        if count == 0 {
            return Err(AgentError::ToolExecution(format!(
                "target text not found in {path_arg}"
            )));
        }
        if count > 1 && !replace_all {
            return Err(AgentError::ToolExecution(format!(
                "target text matched {count} times in {path_arg}; provide more context or set replace_all=true"
            )));
        }

        let updated = if replace_all {
            original.replace(find, replace)
        } else {
            original.replacen(find, replace, 1)
        };
        if updated.len() > MAX_WRITE_BYTES {
            return Err(AgentError::ToolExecution(format!(
                "patched file size {} exceeds {MAX_WRITE_BYTES} byte limit",
                updated.len()
            )));
        }

        self.ensure_before_first_write().await?;

        write_file_atomic(&abs, updated.as_bytes())?;
        self.modified_paths
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(rel.clone());
        self.has_written_files.store(true, Ordering::Release);

        Ok(format!(
            "Patched {} ({count} replacement(s))",
            normalize_rel_slashes(&rel)
        ))
    }

    async fn delete_file(&self, args: &Value) -> Result<String, AgentError> {
        let mut raw_paths = Vec::new();
        if let Some(single) = optional_str(args, "path") {
            raw_paths.push(single.to_string());
        }
        if let Some(arr) = args.get("paths") {
            let list = arr
                .as_array()
                .ok_or_else(|| AgentError::ToolExecution("'paths' must be an array of strings".into()))?;
            for item in list {
                let s = item
                    .as_str()
                    .ok_or_else(|| AgentError::ToolExecution("'paths' items must be strings".into()))?;
                raw_paths.push(s.to_string());
            }
        }
        if raw_paths.is_empty() {
            return Err(AgentError::ToolExecution(
                "provide 'path' or non-empty 'paths'".into(),
            ));
        }

        let recursive = args
            .get("recursive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let userdata_paths = self
            .current_manifest
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .userdata_paths
            .clone();
        let ws = self.policy.workspace_dir();

        // Fail-fast validate ALL targets before prompting or deleting anything.
        let mut targets = Vec::with_capacity(raw_paths.len());
        let mut has_dir = false;
        for raw in &raw_paths {
            let (abs, rel) = self.policy.check_write_path_with_rel(raw)?;
            let rel_str = normalize_rel_slashes(&rel);
            if matches_any_userdata_pattern(&rel_str, &userdata_paths) {
                return Err(AgentError::PolicyDenied(format!(
                    "cannot delete protected userdata path: {rel_str}"
                )));
            }
            let meta = fs::symlink_metadata(&abs)
                .map_err(|e| AgentError::ToolExecution(format!("cannot stat {rel_str}: {e}")))?;
            if is_reparse_or_symlink(&meta) {
                return Err(AgentError::PolicyDenied(format!(
                    "refusing to delete symlink or NTFS reparse point: {rel_str}"
                )));
            }
            let is_dir = meta.is_dir();
            if is_dir {
                if !recursive {
                    return Err(AgentError::ToolExecution(format!(
                        "refusing to delete directory '{rel_str}' without recursive=true"
                    )));
                }
                ensure_dir_safe_to_delete(ws, &abs, &userdata_paths)?;
                has_dir = true;
            }
            targets.push((abs, rel, rel_str, is_dir));
        }

        // Directory or batch multi-file delete requires Yellow approval outside Trusted mode.
        // Workspace confinement and userdataPaths protection above remain strictly enforced in all modes.
        if (has_dir || targets.len() > 1)
            && self.policy.trust_mode() != OnboardingTrustMode::Trusted
        {
            let display_list: Vec<&str> = targets.iter().map(|(_, _, s, _)| s.as_str()).collect();
            let raw_cmd = format!("delete {}", display_list.join(", "));
            let req = self.policy.new_approval_request(
                "bulk_delete",
                "需要确认删除目录或批量文件",
                "Confirm directory or batch file deletion",
                format!("应用助手希望删除以下内容：{}", display_list.join(", ")),
                format!("The assistant wants to delete: {}", display_list.join(", ")),
                "删除操作会永久移除工作区中的对应文件或目录。",
                "This action will permanently remove the selected files or directories from the workspace.",
                raw_cmd,
            );
            self.policy.request_approval(req).await?;
        }

        self.ensure_before_first_write().await?;

        let mut deleted = Vec::with_capacity(targets.len());
        let mut created = self.created_paths.lock().unwrap_or_else(|p| p.into_inner());
        let mut modified = self.modified_paths.lock().unwrap_or_else(|p| p.into_inner());
        for (abs, rel, rel_str, is_dir) in targets {
            if is_dir {
                remove_safe_dir_tree(ws, &abs, &userdata_paths)?;
                created.retain(|p| !p.starts_with(&rel));
            } else {
                fs::remove_file(&abs)
                    .map_err(|e| AgentError::ToolExecution(format!("failed deleting {rel_str}: {e}")))?;
                created.remove(&rel);
            }
            modified.insert(rel);
            self.has_written_files.store(true, Ordering::Release);
            deleted.push(rel_str);
        }
        drop(modified);
        drop(created);

        Ok(format!("Deleted: {}", deleted.join(", ")))
    }

    async fn run_command(&self, args: &Value) -> Result<String, AgentError> {
        let cmd = required_str(args, "cmd")?;
        let cmd_args = match args.get("args") {
            None => Vec::new(),
            Some(v) => {
                let arr = v.as_array().ok_or_else(|| {
                    AgentError::ToolExecution("'args' must be an array of strings".into())
                })?;
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item.as_str().ok_or_else(|| {
                        AgentError::ToolExecution("'args' items must be strings".into())
                    })?;
                    out.push(s.to_string());
                }
                out
            }
        };
        let cwd_rel = optional_str(args, "cwd").unwrap_or(".");
        let timeout_sec = args
            .get("timeout_sec")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_CMD_TIMEOUT_SEC)
            .clamp(1, MAX_CMD_TIMEOUT_SEC);

        // Enforce deterministic 3-tier command policy gate BEFORE touching the sandbox.
        self.policy.authorize_command(cmd, &cmd_args).await?;

        let cwd = self.policy.check_read_path(cwd_rel)?;
        if !cwd.is_dir() {
            return Err(AgentError::ToolExecution(format!(
                "cwd is not an existing directory: {cwd_rel}"
            )));
        }

        let mut cmd_env = HashMap::new();
        crate::onboarding::inject_pnpm_compat_env(
            &cwd,
            self.policy.workspace_dir(),
            cmd,
            &mut cmd_env,
        );
        let spec = CommandSpec {
            program: PathBuf::from(cmd),
            args: cmd_args,
            cwd,
            env: cmd_env,
            timeout: Duration::from_secs(timeout_sec),
            hide_window: true,
        };

        let output = self
            .driver
            .exec_command(&self.sandbox_ctx, spec)
            .await
            .map_err(|e| {
                let scrubbed = self.redactor.redact(&e.to_string());
                AgentError::ToolExecution(format!("command execution failed: {scrubbed}"))
            })?;

        // ALWAYS redact BEFORE truncating so secrets crossing the truncation boundary never leak.
        let stdout = truncate_output(&self.redactor.redact(&output.stdout), MAX_CMD_OUTPUT_BYTES);
        let stderr = truncate_output(&self.redactor.redact(&output.stderr), MAX_CMD_OUTPUT_BYTES);

        let payload = json!({
            "exit_code": output.exit_code,
            "stdout": stdout,
            "stderr": stderr,
        });
        serde_json::to_string_pretty(&payload)
            .map_err(|e| AgentError::ToolExecution(format!("json encode failed: {e}")))
    }

    async fn write_manifest(&self, args: &Value) -> Result<String, AgentError> {
        let manifest_val = args
            .get("manifest")
            .ok_or_else(|| AgentError::ToolExecution("missing object field 'manifest'".into()))?;
        let manifest: FictilManifest = serde_json::from_value(manifest_val.clone())
            .map_err(|e| AgentError::ToolExecution(format!("invalid FictilManifest JSON: {e}")))?;

        if manifest.id != self.policy.app_id() {
            return Err(AgentError::PolicyDenied(format!(
                "manifest id {:?} does not match sandbox app_id {:?}",
                manifest.id,
                self.policy.app_id()
            )));
        }
        manifest
            .validate()
            .map_err(|e| AgentError::ToolExecution(format!("manifest validation failed: {e}")))?;

        // Block untrusted manifest env overrides for sandbox isolation, loader, proxy, or model keys.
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

        // Prevent erasing existing protected userdata_paths entries.
        let existing_userdata = self
            .current_manifest
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .userdata_paths
            .clone();
        let new_userdata_norm: BTreeSet<String> = manifest
            .userdata_paths
            .iter()
            .map(|p| normalize_userdata_entry(p))
            .filter(|p| !p.is_empty())
            .collect();
        for protected in &existing_userdata {
            let norm = normalize_userdata_entry(protected);
            if !norm.is_empty() && !new_userdata_norm.contains(&norm) {
                return Err(AgentError::PolicyDenied(format!(
                    "manifest update must not remove existing userdataPaths entry: {protected:?}"
                )));
            }
        }

        // Validate manifest cwd and build.staticDist paths stay inside workspace/.
        if let Some(cwd) = &manifest.start.cwd {
            self.policy.check_read_path(cwd)?;
        }
        for step in &manifest.setup {
            if let Some(cwd) = &step.cwd {
                self.policy.check_read_path(cwd)?;
            }
        }
        if let Some(build) = &manifest.build {
            if let Some(static_dist) = build.static_dist_trimmed() {
                let (_, rel) = self
                    .policy
                    .check_read_path(static_dist)
                    .and_then(|_| self.policy.check_write_path_with_rel(static_dist))?;
                if rel.as_os_str().is_empty() {
                    return Err(AgentError::PolicyDenied(
                        "build.staticDist must not point to workspace root".into(),
                    ));
                }
            }
            if let Some(output_binary) = build.output_binary_trimmed() {
                let (_, rel) = self
                    .policy
                    .check_read_path(output_binary)
                    .and_then(|_| self.policy.check_write_path_with_rel(output_binary))?;
                if rel.as_os_str().is_empty() {
                    return Err(AgentError::PolicyDenied(
                        "build.outputBinary must not point to workspace root".into(),
                    ));
                }
            }
        }

        // Verify manifest commands are never Red-classified.
        let mut manifest_cmds: Vec<(String, &str, &[String])> = vec![(
            "start".into(),
            manifest.start.cmd.as_str(),
            manifest.start.args.as_slice(),
        )];
        for (i, step) in manifest.setup.iter().enumerate() {
            manifest_cmds.push((format!("setup[{i}]"), step.cmd.as_str(), step.args.as_slice()));
        }
        if let Some(build) = &manifest.build {
            manifest_cmds.push(("build".into(), build.cmd.as_str(), build.args.as_slice()));
        }
        for (label, cmd, cmd_args) in manifest_cmds {
            if let PolicyDecision::Deny { reason } = self.policy.classify_command(cmd, cmd_args) {
                return Err(AgentError::PolicyDenied(format!(
                    "manifest {label} command denied by policy: {reason}"
                )));
            }
        }

        let sandbox_dir = self.policy.sandbox_dir();
        if let Ok(sb_meta) = fs::symlink_metadata(sandbox_dir) {
            if is_reparse_or_symlink(&sb_meta) {
                return Err(AgentError::PolicyDenied(
                    "sandbox directory must not be a symlink or NTFS reparse point".into(),
                ));
            }
        }
        let manifest_path = sandbox_dir.join("fictil.manifest.json");
        if let Ok(mf_meta) = fs::symlink_metadata(&manifest_path) {
            if is_reparse_or_symlink(&mf_meta) {
                return Err(AgentError::PolicyDenied(
                    "fictil.manifest.json must not be a symlink or NTFS reparse point".into(),
                ));
            }
        }

        self.ensure_before_first_write().await?;

        manifest
            .save(&manifest_path)
            .map_err(|e| AgentError::ToolExecution(format!("failed to save manifest: {e}")))?;

        *self
            .current_manifest
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = manifest;
        self.manifest_changed.store(true, Ordering::Release);
        self.has_written_files.store(true, Ordering::Release);

        Ok("Saved fictil.manifest.json".into())
    }
}

fn required_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, AgentError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| AgentError::ToolExecution(format!("missing string field '{key}'")))
}

fn optional_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn optional_usize(args: &Value, key: &str) -> Option<usize> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
}

fn normalize_rel_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn collect_dir_entries(
    ws: &Path,
    dir: &Path,
    depth: usize,
    max_depth: usize,
    max_entries: usize,
    out: &mut Vec<String>,
    truncated: &mut bool,
) -> Result<(), AgentError> {
    let mut items = Vec::new();
    let rd = fs::read_dir(dir)
        .map_err(|e| AgentError::ToolExecution(format!("failed listing directory: {e}")))?;
    for entry in rd {
        let entry = entry
            .map_err(|e| AgentError::ToolExecution(format!("failed reading directory entry: {e}")))?;
        items.push(entry);
    }
    items.sort_by_key(|e| e.file_name());

    for entry in items {
        if out.len() >= max_entries {
            *truncated = true;
            return Ok(());
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let name_norm = normalize_win_segment(&name);
        if name_norm == ".git" || name_norm == ".fictil" {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        let Ok(rel) = path.strip_prefix(ws) else {
            continue;
        };
        let rel_str = normalize_rel_slashes(rel);
        if meta.is_dir() {
            out.push(format!("{rel_str}/"));
            if depth + 1 < max_depth {
                collect_dir_entries(ws, &path, depth + 1, max_depth, max_entries, out, truncated)?;
            }
        } else {
            out.push(rel_str);
        }
    }
    Ok(())
}

fn search_in_dir(
    ws: &Path,
    dir: &Path,
    query_cmp: &str,
    case_sensitive: bool,
    max_results: usize,
    redactor: &SecretRedactor,
    matches: &mut Vec<String>,
    truncated: &mut bool,
) -> Result<(), AgentError> {
    let mut items = Vec::new();
    let rd = fs::read_dir(dir)
        .map_err(|e| AgentError::ToolExecution(format!("failed searching directory: {e}")))?;
    for entry in rd {
        let entry = entry
            .map_err(|e| AgentError::ToolExecution(format!("failed reading directory entry: {e}")))?;
        items.push(entry);
    }
    items.sort_by_key(|e| e.file_name());

    for entry in items {
        if matches.len() >= max_results {
            *truncated = true;
            return Ok(());
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let name_norm = normalize_win_segment(&name);
        if name_norm == ".git" || name_norm == ".fictil" {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        if meta.is_dir() {
            search_in_dir(
                ws,
                &path,
                query_cmp,
                case_sensitive,
                max_results,
                redactor,
                matches,
                truncated,
            )?;
        } else if meta.is_file() && !is_blocked_secret_filename(&name) {
            search_in_file(
                ws,
                &path,
                query_cmp,
                case_sensitive,
                max_results,
                redactor,
                matches,
                truncated,
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn search_in_file(
    ws: &Path,
    path: &Path,
    query_cmp: &str,
    case_sensitive: bool,
    max_results: usize,
    redactor: &SecretRedactor,
    matches: &mut Vec<String>,
    truncated: &mut bool,
) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if is_reparse_or_symlink(&meta) || meta.len() > MAX_SEARCH_FILE_BYTES {
        return;
    }
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if is_blocked_secret_filename(file_name) {
        return;
    }
    let Ok(mut file) = File::open(path) else {
        return;
    };
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return;
    }
    let sniff_len = buf.len().min(BINARY_SNIFF_BYTES);
    if buf[..sniff_len].contains(&0) {
        return;
    }
    let Ok(text) = String::from_utf8(buf) else {
        return;
    };
    let Ok(rel) = path.strip_prefix(ws) else {
        return;
    };
    let rel_str = normalize_rel_slashes(rel);

    for (idx, line) in text.lines().enumerate() {
        let hit = if case_sensitive {
            line.contains(query_cmp)
        } else {
            line.to_lowercase().contains(query_cmp)
        };
        if hit {
            if matches.len() >= max_results {
                *truncated = true;
                return;
            }
            // ALWAYS redact BEFORE truncating so secrets spanning column 400 never leak.
            let redacted = redactor.redact(line);
            let snippet = truncate_chars(&redacted, MAX_SEARCH_LINE_CHARS);
            matches.push(format!("{rel_str}:{}: {snippet}", idx + 1));
        }
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let prefix: String = s.chars().take(max_chars).collect();
    format!("{prefix}...")
}

fn truncate_output(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n...[output truncated at {max_bytes} bytes]...",
        &s[..end]
    )
}

fn write_file_atomic(path: &Path, data: &[u8]) -> Result<(), AgentError> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("fictil-file");
    let tmp_path = path.with_file_name(format!(
        ".{file_name}.fictil-tmp.{}.{}",
        std::process::id(),
        Uuid::new_v4().simple()
    ));
    if let Err(e) = fs::write(&tmp_path, data) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AgentError::ToolExecution(format!(
            "failed writing temp file: {e}"
        )));
    }
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AgentError::ToolExecution(format!(
            "failed finalizing file write: {e}"
        )));
    }
    Ok(())
}

fn ensure_dir_safe_to_delete(
    ws: &Path,
    dir: &Path,
    userdata_paths: &[String],
) -> Result<(), AgentError> {
    let rd = fs::read_dir(dir)
        .map_err(|e| AgentError::ToolExecution(format!("failed inspecting directory: {e}")))?;
    for entry in rd {
        let entry = entry
            .map_err(|e| AgentError::ToolExecution(format!("failed reading directory entry: {e}")))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| AgentError::ToolExecution(format!("failed inspecting entry: {e}")))?;
        if is_reparse_or_symlink(&meta) {
            return Err(AgentError::PolicyDenied(format!(
                "refusing to delete directory containing symlink or NTFS reparse point: {}",
                path.display()
            )));
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let name_norm = normalize_win_segment(&name);
        if name_norm == ".git" || name_norm == ".fictil" {
            return Err(AgentError::PolicyDenied(format!(
                "refusing to delete directory containing protected metadata: {name}"
            )));
        }
        let rel = path
            .strip_prefix(ws)
            .map_err(|_| AgentError::PolicyDenied("path escaped workspace during delete check".into()))?;
        let rel_str = normalize_rel_slashes(rel);
        if matches_any_userdata_pattern(&rel_str, userdata_paths) {
            return Err(AgentError::PolicyDenied(format!(
                "refusing to delete directory containing protected userdata path: {rel_str}"
            )));
        }
        if meta.is_dir() {
            ensure_dir_safe_to_delete(ws, &path, userdata_paths)?;
        }
    }
    Ok(())
}

fn remove_safe_dir_tree(
    ws: &Path,
    dir: &Path,
    userdata_paths: &[String],
) -> Result<(), AgentError> {
    let rd = fs::read_dir(dir)
        .map_err(|e| AgentError::ToolExecution(format!("failed reading directory: {e}")))?;
    for entry in rd {
        let entry = entry
            .map_err(|e| AgentError::ToolExecution(format!("failed reading directory entry: {e}")))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| AgentError::ToolExecution(format!("failed inspecting entry: {e}")))?;
        if is_reparse_or_symlink(&meta) {
            return Err(AgentError::PolicyDenied(format!(
                "refusing to delete symlink or NTFS reparse point: {}",
                path.display()
            )));
        }
        let rel = path
            .strip_prefix(ws)
            .map_err(|_| AgentError::PolicyDenied("path escaped workspace during delete".into()))?;
        let rel_str = normalize_rel_slashes(rel);
        let name_norm = normalize_win_segment(&entry.file_name().to_string_lossy());
        if name_norm == ".git"
            || name_norm == ".fictil"
            || matches_any_userdata_pattern(&rel_str, userdata_paths)
        {
            return Err(AgentError::PolicyDenied(format!(
                "refusing to delete protected path: {rel_str}"
            )));
        }
        if meta.is_dir() {
            remove_safe_dir_tree(ws, &path, userdata_paths)?;
        } else {
            fs::remove_file(&path)
                .map_err(|e| AgentError::ToolExecution(format!("failed deleting {rel_str}: {e}")))?;
        }
    }
    fs::remove_dir(dir)
        .map_err(|e| AgentError::ToolExecution(format!("failed removing directory: {e}")))
}

fn matches_any_userdata_pattern(rel_path: &str, patterns: &[String]) -> bool {
    patterns
        .iter()
        .any(|pat| matches_userdata_pattern(rel_path, pat))
}

fn normalize_userdata_entry(raw: &str) -> String {
    let unified = raw.trim().replace('\\', "/");
    let trimmed = unified.trim_start_matches("./").trim_end_matches('/');
    trimmed
        .split('/')
        .filter(|s| !s.is_empty())
        .map(normalize_win_segment)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

fn matches_userdata_pattern(rel_path: &str, pattern: &str) -> bool {
    let pat_cmp = normalize_userdata_entry(pattern);
    if pat_cmp.is_empty() {
        return false;
    }
    let rel_cmp = normalize_userdata_entry(rel_path);
    if rel_cmp.is_empty() {
        return false;
    }

    if !pat_cmp.contains('/') {
        let has_glob = pat_cmp.contains('*') || pat_cmp.contains('?');
        let segments: Vec<&str> = rel_cmp.split('/').collect();
        if has_glob {
            return segments
                .last()
                .is_some_and(|name| wildcard_match(&pat_cmp, name));
        }
        return segments.iter().any(|seg| *seg == pat_cmp);
    }

    let pat_segs: Vec<&str> = pat_cmp.split('/').filter(|s| !s.is_empty()).collect();
    let rel_segs: Vec<&str> = rel_cmp.split('/').filter(|s| !s.is_empty()).collect();
    glob_segments_match(&pat_segs, &rel_segs, true)
        || glob_segments_match(&pat_segs, &rel_segs, false)
}

fn glob_segments_match(pat: &[&str], path: &[&str], exact: bool) -> bool {
    if pat.is_empty() {
        return if exact { path.is_empty() } else { !path.is_empty() };
    }
    if pat[0] == "**" {
        if glob_segments_match(&pat[1..], path, exact) {
            return true;
        }
        return !path.is_empty() && glob_segments_match(pat, &path[1..], exact);
    }
    if path.is_empty() {
        return false;
    }
    wildcard_match(pat[0], path[0]) && glob_segments_match(&pat[1..], &path[1..], exact)
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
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
