use crate::error::AgentError;
use crate::provider::cli_detect::{
    apply_cli_proxy_env, cli_display_name, cli_login_command, resolve_cli_launch, ResolvedCliLaunch,
};
use crate::provider::{
    normalize_reasoning_param, ChatMessage, ContentPart, LlmProvider, LlmRequest, LlmResponse,
    LlmStreamEvent, Role, StreamSink, TokenUsage, ToolCall, ToolDefinition,
};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use fictil_core::{AiProviderKind, ResolvedAiTarget};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const TOOL_CALL_OPEN_TAG: &str = "<fictil_tool_call>";
const TOOL_CALL_CLOSE_TAG: &str = "</fictil_tool_call>";
const MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_STREAM_LINE_BYTES: usize = 4 * 1024 * 1024;
const CLI_TURN_TIMEOUT: Duration = Duration::from_secs(600);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug)]
pub struct CliBridgeProvider {
    protocol: AiProviderKind,
    model: String,
    cli_path: Option<String>,
    reasoning_param: Option<String>,
    inherit_system_proxy: bool,
}

impl CliBridgeProvider {
    pub fn new_from_target(
        target: &ResolvedAiTarget,
        inherit_system_proxy: bool,
    ) -> Result<Self, AgentError> {
        if !target.protocol.is_local_cli() {
            return Err(AgentError::InvalidConfig(format!(
                "protocol {:?} is not a local CLI bridge",
                target.protocol
            )));
        }
        let model = target.model_id.trim().to_string();
        if model.is_empty() {
            return Err(AgentError::InvalidConfig(
                "local CLI provider requires a selected model (use \"default\" to follow CLI default)"
                    .into(),
            ));
        }
        let cli_path = target
            .cli_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // Validate executable resolution eagerly so misconfigured CLI paths fail fast.
        let _ = resolve_cli_launch(target.protocol, cli_path.as_deref())?;
        Ok(Self {
            protocol: target.protocol,
            model,
            cli_path,
            reasoning_param: normalize_reasoning_param(target.resolved_reasoning_param.as_deref()),
            inherit_system_proxy,
        })
    }

    fn effective_model_arg(&self) -> Option<&str> {
        let trimmed = self.model.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
            None
        } else {
            Some(trimmed)
        }
    }
}

struct ScratchDirGuard(PathBuf);

impl ScratchDirGuard {
    fn create() -> Result<Self, AgentError> {
        let dir = std::env::temp_dir().join(format!("fictil-cli-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).map_err(|e| {
            AgentError::Transport(format!("failed to create isolated CLI scratch dir: {e}"))
        })?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct BuiltCliInvocation {
    args: Vec<String>,
    stdin_payload: Vec<u8>,
}

fn collect_request_images(messages: &[ChatMessage]) -> Vec<String> {
    let mut images = Vec::new();
    for msg in messages {
        for part in &msg.parts {
            if let ContentPart::ImagePngBase64 { data } = part {
                if !data.trim().is_empty() {
                    images.push(data.trim().to_string());
                }
            }
        }
    }
    images
}

fn render_tool_protocol_section(tools: &[ToolDefinition]) -> String {
    if tools.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    out.push_str("\n\n=== FICTIL TOOL CALLING PROTOCOL ===\n");
    out.push_str(
        "External CLI built-in tools are disabled for sandbox safety. To inspect files, edit code, write manifests, run commands, or manage apps, you MUST call Fictil's tools using this exact XML envelope:\n\
         <fictil_tool_call>\n\
         {\"name\": \"tool_name\", \"arguments\": { ... }}\n\
         </fictil_tool_call>\n\
         Rules:\n\
         - Emit valid JSON with \"name\" and \"arguments\" (an object matching the schema below) inside each <fictil_tool_call>...</fictil_tool_call> block.\n\
         - You may emit one or multiple <fictil_tool_call> blocks in a turn, optionally preceded by a brief user-facing sentence.\n\
         - After emitting <fictil_tool_call> block(s), stop immediately and wait for Fictil to execute the tool(s) and return [TOOL RESULT] entries in the next turn.\n\
         - Never fabricate tool results.\n\n\
         Available tools:\n",
    );
    for tool in tools {
        let schema_str =
            serde_json::to_string(&tool.parameters_schema).unwrap_or_else(|_| "{}".into());
        out.push_str(&format!(
            "- `{}`: {}\n  parameters: {}\n",
            tool.name, tool.description, schema_str
        ));
    }
    out
}

pub(crate) fn render_cli_prompt(req: &LlmRequest) -> String {
    let mut out = String::new();
    if let Some(sys) = req.system_prompt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str("=== SYSTEM INSTRUCTIONS ===\n");
        out.push_str(sys);
    }
    out.push_str(&render_tool_protocol_section(&req.tools));
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str("=== CONVERSATION ===\n");
    let mut image_counter = 0usize;
    for msg in &req.messages {
        let role_header = match msg.role {
            Role::System => "[SYSTEM]",
            Role::User => "[USER]",
            Role::Assistant => "[ASSISTANT]",
            Role::Tool => "[TOOL RESULTS]",
        };
        out.push_str(role_header);
        out.push('\n');
        for part in &msg.parts {
            match part {
                ContentPart::Text(text) | ContentPart::GeminiSignedText { text, .. } => {
                    out.push_str(text);
                    if !text.ends_with('\n') {
                        out.push('\n');
                    }
                }
                ContentPart::ImagePngBase64 { .. } => {
                    image_counter += 1;
                    out.push_str(&format!("[Attached PNG screenshot #{image_counter}]\n"));
                }
                ContentPart::ToolCall(tc) | ContentPart::GeminiSignedToolCall { call: tc, .. } => {
                    let payload = json!({
                        "name": tc.name,
                        "arguments": tc.arguments,
                    });
                    out.push_str(TOOL_CALL_OPEN_TAG);
                    out.push('\n');
                    out.push_str(&payload.to_string());
                    out.push('\n');
                    out.push_str(TOOL_CALL_CLOSE_TAG);
                    out.push('\n');
                }
                ContentPart::ToolResult(tr) => {
                    let status = if tr.is_error { "error" } else { "ok" };
                    out.push_str(&format!(
                        "[TOOL RESULT name=\"{}\" call_id=\"{}\" status=\"{}\"]\n{}\n[/TOOL RESULT]\n",
                        tr.name, tr.call_id, status, tr.content
                    ));
                }
                ContentPart::AnthropicThinking { .. }
                | ContentPart::AnthropicRedactedThinking { .. }
                | ContentPart::OpenAiReasoningContent(_)
                | ContentPart::GeminiThought { .. } => {}
            }
        }
        out.push('\n');
    }
    out.push_str("Respond as the assistant for the latest message above.");
    out
}

fn sanitize_toml_quoted(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

fn build_cli_invocation(
    provider: &CliBridgeProvider,
    req: &LlmRequest,
    scratch_dir: &Path,
) -> Result<BuiltCliInvocation, AgentError> {
    let prompt_text = render_cli_prompt(req);
    let images = collect_request_images(&req.messages);

    match provider.protocol {
        AiProviderKind::ClaudeCli => {
            let mut args = vec![
                "-p".into(),
                "--output-format".into(),
                "stream-json".into(),
                "--verbose".into(),
                "--include-partial-messages".into(),
                "--tools".into(),
                String::new(),
                "--strict-mcp-config".into(),
                "--no-session-persistence".into(),
                "--permission-mode".into(),
                "dontAsk".into(),
            ];
            if let Some(model) = provider.effective_model_arg() {
                args.push("--model".into());
                args.push(model.into());
            }
            if let Some(effort) = provider.reasoning_param.as_deref() {
                args.push("--effort".into());
                args.push(effort.into());
            }
            let stdin_payload = if images.is_empty() {
                prompt_text.into_bytes()
            } else {
                args.push("--input-format".into());
                args.push("stream-json".into());
                let mut content = Vec::with_capacity(images.len() + 1);
                for img in images {
                    content.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": "image/png",
                            "data": img,
                        }
                    }));
                }
                content.push(json!({
                    "type": "text",
                    "text": prompt_text,
                }));
                let mut line = json!({
                    "type": "user",
                    "message": {
                        "role": "user",
                        "content": content,
                    }
                })
                .to_string();
                line.push('\n');
                line.into_bytes()
            };
            Ok(BuiltCliInvocation {
                args,
                stdin_payload,
            })
        }
        AiProviderKind::CodexCli => {
            let mut args = vec![
                "exec".into(),
                "--json".into(),
                "--sandbox".into(),
                "read-only".into(),
                "--ephemeral".into(),
                "--skip-git-repo-check".into(),
                "--color".into(),
                "never".into(),
                "-C".into(),
                scratch_dir.to_string_lossy().into_owned(),
            ];
            if let Some(model) = provider.effective_model_arg() {
                args.push("--model".into());
                args.push(model.into());
            }
            if let Some(effort) = provider.reasoning_param.as_deref() {
                args.push("-c".into());
                args.push(format!(
                    "model_reasoning_effort=\"{}\"",
                    sanitize_toml_quoted(effort)
                ));
            }
            for (idx, b64) in images.iter().enumerate() {
                let bytes = BASE64_STANDARD.decode(b64).map_err(|e| {
                    AgentError::InvalidConfig(format!("invalid PNG screenshot base64: {e}"))
                })?;
                let img_path = scratch_dir.join(format!("screenshot-{idx}.png"));
                fs::write(&img_path, bytes).map_err(|e| {
                    AgentError::Transport(format!("failed staging screenshot for Codex CLI: {e}"))
                })?;
                args.push("--image".into());
                args.push(img_path.to_string_lossy().into_owned());
            }
            args.push("-".into());
            Ok(BuiltCliInvocation {
                args,
                stdin_payload: prompt_text.into_bytes(),
            })
        }
        AiProviderKind::GeminiCli => {
            if !images.is_empty() {
                return Err(AgentError::InvalidConfig(
                    "Google Gemini CLI bridge does not support screenshot image attachments when built-in CLI tools are disabled; remove the screenshot or use Claude Code CLI / Codex CLI.".into(),
                ));
            }
            let gemini_dir = scratch_dir.join(".gemini");
            fs::create_dir_all(&gemini_dir).map_err(|e| {
                AgentError::Transport(format!(
                    "failed preparing isolated .gemini directory: {e}"
                ))
            })?;
            let settings_json = json!({
                "tools": {
                    "core": [],
                    "exclude": [
                        "run_shell_command",
                        "read_file",
                        "write_file",
                        "replace",
                        "glob",
                        "grep_search",
                        "list_directory",
                        "web_fetch",
                        "google_web_search"
                    ]
                }
            });
            fs::write(
                gemini_dir.join("settings.json"),
                serde_json::to_vec_pretty(&settings_json).unwrap_or_default(),
            )
            .map_err(|e| {
                AgentError::Transport(format!(
                    "failed writing isolated .gemini/settings.json: {e}"
                ))
            })?;
            let mut args = vec![
                "-p".into(),
                String::new(),
                "--output-format".into(),
                "stream-json".into(),
                "--approval-mode".into(),
                "plan".into(),
                "--skip-trust".into(),
            ];
            if let Some(model) = provider.effective_model_arg() {
                args.push("-m".into());
                args.push(model.into());
            }
            Ok(BuiltCliInvocation {
                args,
                stdin_payload: prompt_text.into_bytes(),
            })
        }
        other => Err(AgentError::InvalidConfig(format!(
            "unsupported local CLI protocol: {other:?}"
        ))),
    }
}

/// Incremental UTF-8-safe parser that forwards visible assistant prose to `StreamSink`
/// while extracting `<fictil_tool_call>{...}</fictil_tool_call>` blocks into `ToolCall`s.
pub(crate) struct ToolCallStreamParser {
    allowed_tools: HashSet<String>,
    pending: String,
    in_tool_tag: bool,
    visible_text: String,
    tool_calls: Vec<ToolCall>,
    call_seq: u32,
}

impl ToolCallStreamParser {
    pub(crate) fn new(tools: &[ToolDefinition]) -> Self {
        Self {
            allowed_tools: tools.iter().map(|t| t.name.clone()).collect(),
            pending: String::new(),
            in_tool_tag: false,
            visible_text: String::new(),
            tool_calls: Vec::new(),
            call_seq: 0,
        }
    }

    pub(crate) fn push(&mut self, chunk: &str, sink: &StreamSink) {
        if chunk.is_empty() {
            return;
        }
        if self.allowed_tools.is_empty() {
            self.emit_text(chunk, sink);
            return;
        }
        self.pending.push_str(chunk);
        self.drain(sink, false);
    }

    pub(crate) fn finish(mut self, sink: &StreamSink) -> (String, Vec<ToolCall>) {
        self.drain(sink, true);
        if !self.pending.is_empty() {
            let tail = std::mem::take(&mut self.pending);
            self.emit_text(&tail, sink);
        }
        (self.visible_text, self.tool_calls)
    }

    fn emit_text(&mut self, text: &str, sink: &StreamSink) {
        if text.is_empty() {
            return;
        }
        self.visible_text.push_str(text);
        sink(LlmStreamEvent::TextDelta(text.to_string()));
    }

    fn drain(&mut self, sink: &StreamSink, eof: bool) {
        loop {
            if !self.in_tool_tag {
                if let Some(open_idx) = self.pending.find(TOOL_CALL_OPEN_TAG) {
                    if open_idx > 0 {
                        let before = self.pending[..open_idx].to_string();
                        self.emit_text(&before, sink);
                    }
                    self.pending.drain(..open_idx + TOOL_CALL_OPEN_TAG.len());
                    self.in_tool_tag = true;
                    continue;
                }
                if eof {
                    if !self.pending.is_empty() {
                        let rest = std::mem::take(&mut self.pending);
                        self.emit_text(&rest, sink);
                    }
                    break;
                }
                let keep = trailing_tag_prefix_len(&self.pending, TOOL_CALL_OPEN_TAG);
                let flush_len = self.pending.len().saturating_sub(keep);
                if flush_len > 0 {
                    let safe = self.pending[..flush_len].to_string();
                    self.pending.drain(..flush_len);
                    self.emit_text(&safe, sink);
                }
                break;
            } else if let Some(close_idx) = self.pending.find(TOOL_CALL_CLOSE_TAG) {
                let raw_inner = self.pending[..close_idx].to_string();
                self.pending.drain(..close_idx + TOOL_CALL_CLOSE_TAG.len());
                self.in_tool_tag = false;
                if let Some(call) = self.try_parse_tool_call(&raw_inner) {
                    sink(LlmStreamEvent::ToolCallReady(call.clone()));
                    self.tool_calls.push(call);
                } else {
                    // Malformed or unknown tool tag: fall back to literal text so nothing is lost.
                    let literal = format!(
                        "{TOOL_CALL_OPEN_TAG}{raw_inner}{TOOL_CALL_CLOSE_TAG}"
                    );
                    self.emit_text(&literal, sink);
                }
                continue;
            } else {
                if eof {
                    // Unclosed opening tag at EOF: restore as plain text.
                    let literal = format!("{TOOL_CALL_OPEN_TAG}{}", self.pending);
                    self.pending.clear();
                    self.in_tool_tag = false;
                    self.emit_text(&literal, sink);
                }
                break;
            }
        }
    }

    fn try_parse_tool_call(&mut self, raw_inner: &str) -> Option<ToolCall> {
        let trimmed = strip_optional_json_fence(raw_inner.trim());
        let val: Value = serde_json::from_str(trimmed).ok()?;
        let obj = val.as_object()?;
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        if !self.allowed_tools.contains(name) {
            return None;
        }
        let arguments = match obj.get("arguments").or_else(|| obj.get("input")) {
            Some(Value::Object(map)) => Value::Object(map.clone()),
            Some(Value::String(raw_args)) => serde_json::from_str::<Value>(raw_args)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({})),
            Some(Value::Null) | None => json!({}),
            Some(other) => other.clone(),
        };
        self.call_seq += 1;
        Some(ToolCall {
            id: format!("cli-call-{}", self.call_seq),
            name: name.to_string(),
            arguments,
        })
    }
}

fn strip_optional_json_fence(s: &str) -> &str {
    let trimmed = s.trim();
    if let Some(after_open) = trimmed.strip_prefix("```") {
        let after_lang = after_open
            .find('\n')
            .map(|idx| &after_open[idx + 1..])
            .unwrap_or(after_open);
        if let Some(inner) = after_lang.strip_suffix("```") {
            return inner.trim();
        }
    }
    trimmed
}

fn trailing_tag_prefix_len(buf: &str, tag: &str) -> usize {
    let max_check = buf.len().min(tag.len().saturating_sub(1));
    for len in (1..=max_check).rev() {
        let start = buf.len() - len;
        if buf.is_char_boundary(start) && tag.starts_with(&buf[start..]) {
            return len;
        }
    }
    0
}

#[derive(Default)]
struct CliStreamState {
    saw_partial_deltas: bool,
    emitted_any_text: bool,
    usage: TokenUsage,
    stop_reason: Option<String>,
    stream_error: Option<String>,
}

fn handle_ndjson_line(
    protocol: AiProviderKind,
    raw_line: &str,
    state: &mut CliStreamState,
    parser: &mut ToolCallStreamParser,
    sink: &StreamSink,
) {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() {
        return;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return;
    };
    let event_type = val.get("type").and_then(Value::as_str).unwrap_or("");

    match protocol {
        AiProviderKind::ClaudeCli => match event_type {
            "stream_event" => {
                if let Some(ev) = val.get("event") {
                    if ev.get("type").and_then(Value::as_str) == Some("content_block_delta") {
                        if let Some(delta) = ev.get("delta") {
                            if delta.get("type").and_then(Value::as_str) == Some("text_delta") {
                                if let Some(text) = delta.get("text").and_then(Value::as_str) {
                                    if !text.is_empty() {
                                        state.saw_partial_deltas = true;
                                        state.emitted_any_text = true;
                                        parser.push(text, sink);
                                    }
                                }
                            }
                        }
                    } else if ev.get("type").and_then(Value::as_str) == Some("message_delta") {
                        if let Some(sr) = ev
                            .get("delta")
                            .and_then(|d| d.get("stop_reason"))
                            .and_then(Value::as_str)
                        {
                            state.stop_reason = Some(sr.to_string());
                        }
                    }
                }
            }
            "assistant" => {
                if !state.saw_partial_deltas {
                    if let Some(blocks) = val
                        .get("message")
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_array)
                    {
                        for block in blocks {
                            if block.get("type").and_then(Value::as_str) == Some("text") {
                                if let Some(text) = block.get("text").and_then(Value::as_str) {
                                    if !text.is_empty() {
                                        state.emitted_any_text = true;
                                        parser.push(text, sink);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "result" => {
                if let Some(u) = val.get("usage") {
                    merge_claude_usage(&mut state.usage, u);
                }
                if let Some(sr) = val.get("stop_reason").and_then(Value::as_str) {
                    state.stop_reason = Some(sr.to_string());
                } else if let Some(sub) = val.get("subtype").and_then(Value::as_str) {
                    if state.stop_reason.is_none() {
                        state.stop_reason = Some(sub.to_string());
                    }
                }
                if val.get("is_error").and_then(Value::as_bool) == Some(true) {
                    let msg = val
                        .get("result")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            val.get("errors")
                                .and_then(Value::as_array)
                                .and_then(|arr| arr.first())
                                .and_then(Value::as_str)
                        })
                        .unwrap_or("Claude Code CLI returned an error result");
                    state.stream_error = Some(msg.to_string());
                } else if !state.emitted_any_text {
                    if let Some(res_text) = val.get("result").and_then(Value::as_str) {
                        if !res_text.is_empty() {
                            state.emitted_any_text = true;
                            parser.push(res_text, sink);
                        }
                    }
                }
            }
            "error" => {
                let msg = val
                    .get("error")
                    .and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str()))
                    .or_else(|| val.get("message").and_then(Value::as_str))
                    .unwrap_or("Claude Code CLI error");
                state.stream_error = Some(msg.to_string());
            }
            _ => {}
        },
        AiProviderKind::CodexCli => match event_type {
            "item.delta" | "response.output_text.delta" => {
                if let Some(delta) = val
                    .get("delta")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        val.get("delta")
                            .and_then(|d| d.get("text"))
                            .and_then(Value::as_str)
                    })
                {
                    if !delta.is_empty() {
                        state.saw_partial_deltas = true;
                        state.emitted_any_text = true;
                        parser.push(delta, sink);
                    }
                }
            }
            "item.completed" => {
                if !state.saw_partial_deltas {
                    if let Some(item) = val.get("item") {
                        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                        if matches!(item_type, "agent_message" | "message") {
                            if let Some(text) = item.get("text").and_then(Value::as_str) {
                                if !text.is_empty() {
                                    state.emitted_any_text = true;
                                    parser.push(text, sink);
                                }
                            } else if let Some(content) =
                                item.get("content").and_then(Value::as_array)
                            {
                                for part in content {
                                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                                        if !text.is_empty() {
                                            state.emitted_any_text = true;
                                            parser.push(text, sink);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "turn.completed" => {
                state.stop_reason = Some("turn.completed".into());
                if let Some(u) = val.get("usage") {
                    if let Some(v) = u.get("input_tokens").and_then(Value::as_u64) {
                        state.usage.input_tokens = v;
                    }
                    if let Some(v) = u.get("output_tokens").and_then(Value::as_u64) {
                        state.usage.output_tokens = v;
                    }
                    if let Some(v) = u.get("cached_input_tokens").and_then(Value::as_u64) {
                        state.usage.cache_read_tokens = v;
                    }
                }
            }
            "turn.failed" | "error" => {
                let msg = val
                    .get("error")
                    .and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str()))
                    .or_else(|| val.get("message").and_then(Value::as_str))
                    .unwrap_or("Codex CLI turn failed");
                state.stream_error = Some(msg.to_string());
            }
            _ => {}
        },
        AiProviderKind::GeminiCli => match event_type {
            "message" => {
                if val.get("role").and_then(Value::as_str) == Some("assistant") {
                    let is_delta = val.get("delta").and_then(Value::as_bool).unwrap_or(false);
                    if let Some(content) = val.get("content").and_then(Value::as_str) {
                        if !content.is_empty() && (is_delta || !state.saw_partial_deltas) {
                            if is_delta {
                                state.saw_partial_deltas = true;
                            }
                            state.emitted_any_text = true;
                            parser.push(content, sink);
                        }
                    }
                }
            }
            "result" => {
                let status = val.get("status").and_then(Value::as_str).unwrap_or("success");
                state.stop_reason = Some(status.to_string());
                if let Some(stats) = val.get("stats") {
                    if let Some(v) = stats
                        .get("input_tokens")
                        .or_else(|| stats.get("prompt_tokens"))
                        .and_then(Value::as_u64)
                    {
                        state.usage.input_tokens = v;
                    }
                    if let Some(v) = stats
                        .get("output_tokens")
                        .or_else(|| stats.get("response_tokens"))
                        .and_then(Value::as_u64)
                    {
                        state.usage.output_tokens = v;
                    }
                    if let Some(v) = stats.get("cached").and_then(Value::as_u64) {
                        state.usage.cache_read_tokens = v;
                    }
                }
                if status.eq_ignore_ascii_case("error") {
                    let msg = val
                        .get("error")
                        .and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str()))
                        .or_else(|| val.get("message").and_then(Value::as_str))
                        .unwrap_or("Gemini CLI returned an error result");
                    state.stream_error = Some(msg.to_string());
                } else if !state.emitted_any_text {
                    if let Some(resp) = val.get("response").and_then(Value::as_str) {
                        if !resp.is_empty() {
                            state.emitted_any_text = true;
                            parser.push(resp, sink);
                        }
                    }
                }
            }
            "error" => {
                let severity = val.get("severity").and_then(Value::as_str).unwrap_or("error");
                if !severity.eq_ignore_ascii_case("warning") {
                    let msg = val
                        .get("message")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            val.get("error")
                                .and_then(|e| e.get("message").and_then(Value::as_str))
                        })
                        .unwrap_or("Gemini CLI error");
                    state.stream_error = Some(msg.to_string());
                }
            }
            _ => {}
        },
        _ => {}
    }
}

fn merge_claude_usage(usage: &mut TokenUsage, u: &Value) {
    if let Some(v) = u.get("input_tokens").and_then(Value::as_u64) {
        usage.input_tokens = v;
    }
    if let Some(v) = u.get("output_tokens").and_then(Value::as_u64) {
        usage.output_tokens = v;
    }
    if let Some(v) = u.get("cache_read_input_tokens").and_then(Value::as_u64) {
        usage.cache_read_tokens = v;
    }
    if let Some(v) = u.get("cache_creation_input_tokens").and_then(Value::as_u64) {
        usage.cache_write_tokens = v;
    }
}

fn format_cli_failure(protocol: AiProviderKind, exit_code: i32, detail: &str) -> AgentError {
    let name = cli_display_name(protocol);
    let login_hint = cli_login_command(protocol);
    let lower = detail.to_ascii_lowercase();
    let trimmed = detail.trim();
    if lower.contains("not logged")
        || lower.contains("please login")
        || lower.contains("sign in")
        || lower.contains("unauthorized")
        || lower.contains("authentication")
        || lower.contains("auth method")
        || lower.contains("invalid api key")
        || lower.contains("401")
        || (protocol == AiProviderKind::GeminiCli && exit_code == 41)
    {
        return AgentError::Auth {
            provider: name.to_string(),
            message: format!(
                "{name} is not authenticated. Run `{login_hint}` in a terminal first. Details: {trimmed}"
            ),
        };
    }
    if lower.contains("rate limit") || lower.contains("quota") || lower.contains("429") {
        return AgentError::RateLimited {
            provider: name.to_string(),
            message: if trimmed.is_empty() {
                format!("{name} hit subscription/rate limit")
            } else {
                trimmed.to_string()
            },
        };
    }
    let summary = if trimmed.is_empty() {
        format!("{name} exited with code {exit_code}")
    } else {
        format!("{name} exited with code {exit_code}: {trimmed}")
    };
    AgentError::Transport(summary)
}

async fn read_line_capped<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> Result<usize, std::io::Error> {
    buf.clear();
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(nl) = available.iter().position(|&b| b == b'\n') {
            let take = nl + 1;
            let room = MAX_STREAM_LINE_BYTES.saturating_sub(buf.len());
            if room > 0 {
                buf.extend_from_slice(&available[..take.min(room)]);
            }
            reader.consume(take);
            total += take;
            return Ok(total);
        }
        let len = available.len();
        let room = MAX_STREAM_LINE_BYTES.saturating_sub(buf.len());
        if room > 0 {
            buf.extend_from_slice(&available[..len.min(room)]);
        }
        reader.consume(len);
        total += len;
    }
}

fn spawn_cli_command(
    launch: &ResolvedCliLaunch,
    args: &[String],
    scratch_dir: &Path,
    inherit_system_proxy: bool,
) -> Result<tokio::process::Child, AgentError> {
    let mut cmd = Command::new(&launch.program);
    cmd.args(&launch.prefix_args);
    cmd.args(args);
    cmd.current_dir(scratch_dir);
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);
    cmd.env("NO_COLOR", "1");
    cmd.env("CI", "1");
    apply_cli_proxy_env(&mut cmd, inherit_system_proxy);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    cmd.spawn().map_err(|e| {
        AgentError::Transport(format!(
            "failed to launch `{}`: {e}",
            launch.display_path.display()
        ))
    })
}

#[async_trait]
impl LlmProvider for CliBridgeProvider {
    fn provider_kind(&self) -> AiProviderKind {
        self.protocol
    }

    async fn stream_chat(
        &self,
        req: LlmRequest,
        sink: StreamSink,
        cancel: CancellationToken,
    ) -> Result<LlmResponse, AgentError> {
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }

        let launch = resolve_cli_launch(self.protocol, self.cli_path.as_deref())?;
        let scratch = ScratchDirGuard::create()?;
        let invocation = build_cli_invocation(self, &req, scratch.path())?;

        let mut child = spawn_cli_command(
            &launch,
            &invocation.args,
            scratch.path(),
            self.inherit_system_proxy,
        )?;

        #[cfg(windows)]
        let _job_guard = child.id().and_then(|pid| {
            let job = fictil_sandbox::JobObjectGuard::create().ok()?;
            job.assign_pid(pid).ok()?;
            Some(job)
        });

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| AgentError::Transport("failed to open CLI stdin pipe".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AgentError::Transport("failed to open CLI stdout pipe".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| AgentError::Transport("failed to open CLI stderr pipe".into()))?;

        // Feed stdin in a background task so large prompts never deadlock against stdout reads.
        let stdin_bytes = invocation.stdin_payload;
        let stdin_task = tokio::spawn(async move {
            let _ = stdin.write_all(&stdin_bytes).await;
            let _ = stdin.shutdown().await;
        });

        // Drain bounded stderr concurrently so the child never blocks on a full stderr pipe.
        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            let mut capped = stderr.take(MAX_STDERR_BYTES as u64);
            let _ = capped.read_to_end(&mut buf).await;
            String::from_utf8_lossy(&buf).into_owned()
        });

        let mut reader = BufReader::new(stdout);
        let mut line_buf = Vec::new();
        let mut state = CliStreamState::default();
        let mut parser = ToolCallStreamParser::new(&req.tools);
        let deadline = tokio::time::Instant::now() + CLI_TURN_TIMEOUT;

        loop {
            let read_res = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    stdin_task.abort();
                    stderr_task.abort();
                    return Err(AgentError::Cancelled);
                }
                _ = tokio::time::sleep_until(deadline) => {
                    let _ = child.kill().await;
                    stdin_task.abort();
                    stderr_task.abort();
                    return Err(AgentError::Transport(format!(
                        "{} timed out after {}s",
                        cli_display_name(self.protocol),
                        CLI_TURN_TIMEOUT.as_secs()
                    )));
                }
                res = read_line_capped(&mut reader, &mut line_buf) => res,
            };

            match read_res {
                Ok(0) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&line_buf);
                    handle_ndjson_line(self.protocol, &line, &mut state, &mut parser, &sink);
                }
                Err(err) => {
                    let _ = child.kill().await;
                    stdin_task.abort();
                    stderr_task.abort();
                    return Err(AgentError::Transport(format!(
                        "failed reading {} output stream: {err}",
                        cli_display_name(self.protocol)
                    )));
                }
            }
        }

        let status = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                stdin_task.abort();
                stderr_task.abort();
                return Err(AgentError::Cancelled);
            }
            res = child.wait() => res.map_err(|e| {
                AgentError::Transport(format!("failed waiting for CLI exit: {e}"))
            })?,
        };

        let _ = stdin_task.await;
        let stderr_text = stderr_task.await.unwrap_or_default();

        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }

        let (visible_text, tool_calls) = parser.finish(&sink);

        if let Some(stream_err) = state.stream_error {
            let detail = if stderr_text.trim().is_empty() {
                stream_err
            } else {
                format!("{stream_err} ({})", stderr_text.trim())
            };
            return Err(format_cli_failure(
                self.protocol,
                status.code().unwrap_or(1),
                &detail,
            ));
        }

        if !status.success() {
            return Err(format_cli_failure(
                self.protocol,
                status.code().unwrap_or(-1),
                &stderr_text,
            ));
        }

        if state.usage != TokenUsage::default() {
            sink(LlmStreamEvent::Usage(state.usage));
        }
        sink(LlmStreamEvent::Done);

        Ok(LlmResponse {
            text: visible_text,
            tool_calls,
            usage: state.usage,
            stop_reason: state.stop_reason,
            replay_parts: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn sample_tools() -> Vec<ToolDefinition> {
        vec![
            ToolDefinition {
                name: "read_file".into(),
                description: "Read a workspace file".into(),
                parameters_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            },
            ToolDefinition {
                name: "write_file".into(),
                description: "Write a workspace file".into(),
                parameters_schema: json!({"type": "object"}),
            },
        ]
    }

    #[test]
    fn tool_call_stream_parser_handles_split_tags_utf8_and_fenced_json() {
        let events: Arc<Mutex<Vec<LlmStreamEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink: StreamSink = {
            let events = Arc::clone(&events);
            Arc::new(move |ev| events.lock().unwrap().push(ev))
        };

        let mut parser = ToolCallStreamParser::new(&sample_tools());
        let full = "正在查看配置…<fictil_tool_call>\n```json\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"package.json\"}}\n```\n</fictil_tool_call>\n<fictil_tool_call>{\"name\":\"write_file\",\"arguments\":{\"path\":\"a.txt\"}}</fictil_tool_call>完成";
        // Feed 1 char at a time to stress tag-prefix holdback and UTF-8 boundaries.
        for ch in full.chars() {
            let mut buf = [0u8; 4];
            parser.push(ch.encode_utf8(&mut buf), &sink);
        }
        let (text, calls) = parser.finish(&sink);
        assert_eq!(text, "正在查看配置…\n完成");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments["path"], "package.json");
        assert_eq!(calls[1].name, "write_file");
        assert_eq!(calls[1].arguments["path"], "a.txt");

        let evs = events.lock().unwrap();
        let streamed_text: String = evs
            .iter()
            .filter_map(|e| match e {
                LlmStreamEvent::TextDelta(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed_text, "正在查看配置…\n完成");
        assert!(!streamed_text.contains("<fictil_tool_call>"));
    }

    #[test]
    fn tool_call_stream_parser_restores_unknown_or_unclosed_tags_as_text() {
        let events: Arc<Mutex<Vec<LlmStreamEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink: StreamSink = {
            let events = Arc::clone(&events);
            Arc::new(move |ev| events.lock().unwrap().push(ev))
        };

        let mut parser = ToolCallStreamParser::new(&sample_tools());
        parser.push(
            "prefix <fictil_tool_call>{\"name\":\"unknown_tool\",\"arguments\":{}}</fictil_tool_call> tail <fictil_tool_call>partial",
            &sink,
        );
        let (text, calls) = parser.finish(&sink);
        assert!(calls.is_empty());
        assert!(text.contains("unknown_tool"));
        assert!(text.contains("<fictil_tool_call>partial"));
    }

    #[test]
    fn ndjson_parsers_decode_claude_codex_and_gemini_streams_without_duplication() {
        let noop_sink: StreamSink = Arc::new(|_| {});

        // Claude: partial stream_event deltas + assistant summary + result usage.
        let mut c_state = CliStreamState::default();
        let mut c_parser = ToolCallStreamParser::new(&sample_tools());
        for line in [
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello "}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Claude!"}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hello Claude!"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"Hello Claude!","usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":3}}"#,
        ] {
            handle_ndjson_line(
                AiProviderKind::ClaudeCli,
                line,
                &mut c_state,
                &mut c_parser,
                &noop_sink,
            );
        }
        let (c_text, _) = c_parser.finish(&noop_sink);
        assert_eq!(c_text, "Hello Claude!");
        assert_eq!(c_state.usage.input_tokens, 10);
        assert_eq!(c_state.usage.output_tokens, 5);
        assert_eq!(c_state.usage.cache_read_tokens, 3);

        // Codex: thread.started + item.completed + turn.completed.
        let mut x_state = CliStreamState::default();
        let mut x_parser = ToolCallStreamParser::new(&sample_tools());
        for line in [
            r#"{"type":"thread.started","thread_id":"t-1"}"#,
            r#"{"type":"item.completed","item":{"id":"i-1","type":"agent_message","text":"Hello Codex!"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":42,"cached_input_tokens":12,"output_tokens":9}}"#,
        ] {
            handle_ndjson_line(
                AiProviderKind::CodexCli,
                line,
                &mut x_state,
                &mut x_parser,
                &noop_sink,
            );
        }
        let (x_text, _) = x_parser.finish(&noop_sink);
        assert_eq!(x_text, "Hello Codex!");
        assert_eq!(x_state.usage.input_tokens, 42);
        assert_eq!(x_state.usage.cache_read_tokens, 12);
        assert_eq!(x_state.usage.output_tokens, 9);

        // Gemini: init + message deltas + result stats.
        let mut g_state = CliStreamState::default();
        let mut g_parser = ToolCallStreamParser::new(&sample_tools());
        for line in [
            r#"{"type":"init","session_id":"s-1","model":"gemini-2.5-pro"}"#,
            r#"{"type":"message","role":"assistant","content":"Hello ","delta":true}"#,
            r#"{"type":"message","role":"assistant","content":"Gemini!","delta":true}"#,
            r#"{"type":"result","status":"success","response":"Hello Gemini!","stats":{"prompt_tokens":20,"response_tokens":8}}"#,
        ] {
            handle_ndjson_line(
                AiProviderKind::GeminiCli,
                line,
                &mut g_state,
                &mut g_parser,
                &noop_sink,
            );
        }
        let (g_text, _) = g_parser.finish(&noop_sink);
        assert_eq!(g_text, "Hello Gemini!");
        assert_eq!(g_state.usage.input_tokens, 20);
        assert_eq!(g_state.usage.output_tokens, 8);
    }
}
