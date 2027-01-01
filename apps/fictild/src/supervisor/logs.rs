use crate::supervisor::byok::redact_byok_token_patterns;
use crate::supervisor::state::{
    is_safe_file_within, ManagedAppSupervisor, MAX_LOG_BUFFER_LINES,
};
use fictil_core::{FictilRoot, SecretRedactor, SecretStore};
use fictil_sandbox::strip_ansi_escapes;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const DEFAULT_LOG_TAIL_LINES: usize = 200;
pub(super) const MAX_LOG_READ_BYTES: u64 = 512 * 1024;
pub(super) const OVERSIZED_LOG_LINE_PLACEHOLDER: &str =
    "...[single log line exceeded tail buffer; omitted for secret safety]...";

impl ManagedAppSupervisor {
    pub fn build_redactor_for_app(&self, root: &FictilRoot, app_id: &str) -> SecretRedactor {
        let mut secrets = Vec::new();
        if let Ok(app_secrets_path) = root.try_app_secrets_path(app_id) {
            if let Ok(map) = SecretStore::load_all(&app_secrets_path) {
                secrets.extend(map.into_values());
            }
        }
        if let Ok(global_map) = SecretStore::load_all(&root.secrets_path()) {
            secrets.extend(global_map.into_values());
        }
        if let Some(tokens) = self
            .byok_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(app_id)
            .cloned()
        {
            secrets.extend(tokens);
        }
        SecretRedactor::new(secrets)
    }

    pub fn redact_text(&self, root: &FictilRoot, app_id: &str, text: &str) -> String {
        let scrubbed = self.build_redactor_for_app(root, app_id).redact(text);
        redact_byok_token_patterns(&scrubbed)
    }

    pub fn get_app_logs(
        &self,
        root: &FictilRoot,
        app_id: &str,
        tail: Option<usize>,
    ) -> Result<Vec<String>, String> {
        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        let log_path = sandbox_dir.join(".fictil").join("logs").join("app.log");
        let limit = tail
            .unwrap_or(DEFAULT_LOG_TAIL_LINES)
            .clamp(1, MAX_LOG_BUFFER_LINES);
        let redactor = self.build_redactor_for_app(root, app_id);

        let file_lines =
            read_log_lines_redacted(&sandbox_dir, &log_path, &redactor, MAX_LOG_BUFFER_LINES);
        if !file_lines.is_empty() {
            {
                let mut buffers = self
                    .log_buffers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let ring = buffers.entry(app_id.to_string()).or_default();
                ring.clear();
                for line in &file_lines {
                    ring.push_back(line.clone());
                }
            }
            let start = file_lines.len().saturating_sub(limit);
            return Ok(file_lines[start..].to_vec());
        }

        let buffers = self
            .log_buffers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(ring) = buffers.get(app_id) else {
            return Ok(Vec::new());
        };
        let start = ring.len().saturating_sub(limit);
        Ok(ring
            .iter()
            .skip(start)
            .map(|line| strip_ansi_escapes(&redact_byok_token_patterns(&redactor.redact(line))))
            .collect())
    }
}

pub(super) fn read_log_lines_redacted(
    sandbox_dir: &Path,
    path: &Path,
    redactor: &SecretRedactor,
    max_lines: usize,
) -> Vec<String> {
    if !is_safe_file_within(sandbox_dir, path) {
        return Vec::new();
    }
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    let file_len = meta.len();
    let skip_partial_first = file_len > MAX_LOG_READ_BYTES;
    if skip_partial_first {
        let offset = file_len - MAX_LOG_READ_BYTES;
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return Vec::new();
        }
    }
    let mut buf = Vec::new();
    if file.take(MAX_LOG_READ_BYTES).read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let slice = if skip_partial_first {
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            &buf[pos + 1..]
        } else {
            return vec![OVERSIZED_LOG_LINE_PLACEHOLDER.to_string()];
        }
    } else {
        &buf[..]
    };
    let raw = String::from_utf8_lossy(slice);
    // Redact before stripping ANSI or truncating lines so secrets spanning escape sequences or bounds never leak.
    let redacted = redact_byok_token_patterns(&redactor.redact(&raw));
    let cleaned = strip_ansi_escapes(&redacted);
    let lines: Vec<String> = cleaned.lines().map(str::to_string).collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].to_vec()
}
