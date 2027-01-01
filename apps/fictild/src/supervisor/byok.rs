use crate::supervisor::state::{insert_env_case_insensitive, ManagedAppSupervisor};
use fictil_core::{
    AiProviderKind, AppLocalState, FictilManifest, FictilRoot, NetworkPolicy, SecretStore,
    Settings, REDACTED_PLACEHOLDER,
};
use fictil_gateway::{AppEgressPolicy, ByokLease, ByokUpstreamConfig};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const BYOK_MARKER_FILE: &str = "byok_enabled";
const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";

impl ManagedAppSupervisor {
    pub fn byok_marker_path(root: &FictilRoot, app_id: &str) -> Result<PathBuf, String> {
        let sandbox_dir = root
            .try_sandbox_dir(app_id)
            .map_err(|e| format!("invalid app_id: {e}"))?;
        Ok(sandbox_dir.join(".fictil").join(BYOK_MARKER_FILE))
    }

    pub fn is_byok_enabled(&self, root: &FictilRoot, app_id: &str) -> bool {
        if self.gateway.has_byok_token(app_id) {
            return true;
        }
        Self::byok_marker_path(root, app_id)
            .map(|p| p.is_file())
            .unwrap_or(false)
    }

    pub fn enable_byok_proxy(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
    ) -> Result<ByokLease, String> {
        let marker = Self::byok_marker_path(root, app_id)?;
        let upstream = build_byok_upstream_config(root, settings)?;

        let lease = self.gateway.issue_byok_token(app_id, upstream)?;
        if let Some(parent) = marker.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create .fictil directory: {e}"))?;
        }
        if let Err(err) = fs::write(&marker, b"1") {
            self.gateway.revoke_byok_token(app_id);
            return Err(format!("failed to persist BYOK marker: {err}"));
        }

        {
            let mut tokens_map = self
                .byok_tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let history = tokens_map.entry(app_id.to_string()).or_default();
            if !history.iter().any(|existing| existing == &lease.token) {
                history.push(lease.token.clone());
            }
        }
        Ok(lease)
    }

    pub fn sync_byok_upstreams(&self, root: &FictilRoot, settings: &Settings) -> Result<(), String> {
        let upstream = build_byok_upstream_config(root, settings)?;
        self.gateway.update_all_byok_upstreams(upstream)
    }

    pub fn get_or_enable_byok_proxy(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
    ) -> Result<ByokLease, String> {
        if self.gateway.has_byok_token(app_id) {
            let cached = self
                .byok_tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(app_id)
                .and_then(|list| list.last().cloned());
            if let Some(token) = cached {
                let upstream = build_byok_upstream_config(root, settings)?;
                self.gateway.update_byok_upstream(app_id, upstream)?;
                return Ok(ByokLease {
                    app_id: app_id.to_string(),
                    token,
                    base_url: format!(
                        "http://127.0.0.1:{}/v1/byok/{app_id}",
                        self.gateway.port()
                    ),
                });
            }
        }
        self.enable_byok_proxy(root, settings, app_id)
    }

    pub fn revoke_byok_proxy(&self, root: &FictilRoot, app_id: &str) {
        self.gateway.revoke_byok_token(app_id);
        // Retain issued tokens in `self.byok_tokens` until `delete_app` so
        // historical log reads continue redacting revoked tokens.
        if let Ok(marker) = Self::byok_marker_path(root, app_id) {
            if marker.exists() {
                let _ = fs::remove_file(marker);
            }
        }
    }

    pub(crate) fn load_app_extra_env(
        &self,
        root: &FictilRoot,
        settings: &Settings,
        app_id: &str,
    ) -> Result<HashMap<String, String>, String> {
        let secrets_path = root
            .try_app_secrets_path(app_id)
            .map_err(|e| format!("invalid app secrets path: {e}"))?;
        let mut extra_env: HashMap<String, String> = SecretStore::load_all(&secrets_path)
            .map_err(|e| format!("failed to load app secrets: {e}"))?
            .into_iter()
            .collect();
        if self.is_byok_enabled(root, app_id) {
            let lease = self.enable_byok_proxy(root, settings, app_id)?;
            let base_url = lease.base_url.clone();
            insert_env_case_insensitive(&mut extra_env, "OPENAI_BASE_URL", lease.base_url);
            insert_env_case_insensitive(&mut extra_env, "OPENAI_API_KEY", lease.token);
            if let Ok(sandbox_dir) = root.try_sandbox_dir(app_id) {
                inject_manifest_byok_base_url_aliases(&mut extra_env, &sandbox_dir, &base_url);
            }
        }

        // Inject per-app authenticated egress proxy env vars whenever the app's
        // effective network policy restricts outbound traffic (`Offline` / `Allowlist`).
        if let Some(egress_policy) = resolve_disk_egress_policy(root, app_id) {
            if matches!(
                egress_policy.policy,
                NetworkPolicy::Offline | NetworkPolicy::Allowlist
            ) {
                if let Ok(lease) = self
                    .gateway
                    .issue_or_update_egress_policy(app_id, egress_policy)
                {
                    let no_proxy = "127.0.0.1,localhost,::1,*.fictil.local".to_string();
                    insert_env_case_insensitive(&mut extra_env, "HTTP_PROXY", lease.proxy_url.clone());
                    insert_env_case_insensitive(&mut extra_env, "http_proxy", lease.proxy_url.clone());
                    insert_env_case_insensitive(&mut extra_env, "HTTPS_PROXY", lease.proxy_url.clone());
                    insert_env_case_insensitive(&mut extra_env, "https_proxy", lease.proxy_url);
                    insert_env_case_insensitive(&mut extra_env, "NO_PROXY", no_proxy.clone());
                    insert_env_case_insensitive(&mut extra_env, "no_proxy", no_proxy);
                    let mut tokens_map = self
                        .byok_tokens
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let history = tokens_map.entry(app_id.to_string()).or_default();
                    if !history.iter().any(|existing| existing == &lease.token) {
                        history.push(lease.token);
                    }
                }
            }
        }
        Ok(extra_env)
    }
}

fn resolve_disk_egress_policy(root: &FictilRoot, app_id: &str) -> Option<AppEgressPolicy> {
    let local_perms = root
        .try_app_local_state_path(app_id)
        .ok()
        .and_then(|p| AppLocalState::load_or_default(&p).ok())
        .and_then(|s| s.permissions_override);
    let manifest_perms = root
        .try_sandbox_dir(app_id)
        .ok()
        .and_then(|sb| FictilManifest::load(&sb.join("fictil.manifest.json")).ok())
        .and_then(|m| m.declared_permissions);
    let effective = local_perms.or(manifest_perms)?;
    Some(AppEgressPolicy {
        policy: effective.network_policy,
        allowed_domains: effective.allowed_domains,
        session_allowed_domains: Vec::new(),
        blocked_domains: Vec::new(),
    })
}

pub(crate) fn inject_manifest_byok_base_url_aliases(
    extra_env: &mut HashMap<String, String>,
    sandbox_dir: &Path,
    base_url: &str,
) {
    let manifest_path = sandbox_dir.join("fictil.manifest.json");
    let Ok(manifest) = FictilManifest::load(&manifest_path) else {
        return;
    };
    for req in &manifest.required_secrets {
        if !req.supports_byok_proxy {
            continue;
        }
        if let Some(alias) = req.byok_base_url_env.as_deref().map(str::trim) {
            if fictil_core::manifest::is_valid_byok_base_url_env_key(alias) {
                insert_env_case_insensitive(extra_env, alias, base_url.to_string());
            }
        }
    }
}

fn build_byok_upstream_config(
    root: &FictilRoot,
    settings: &Settings,
) -> Result<ByokUpstreamConfig, String> {
    let resolved = settings.ai.resolve_active();
    let api_key = if resolved.protocol.is_local_cli() {
        String::new()
    } else {
        SecretStore::get_secret(&root.secrets_path(), &resolved.secret_key_name)
            .map_err(|e| format!("failed to read global AI secret: {e}"))?
            .unwrap_or_default()
    };

    let base_url = resolved
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_byok_base_url(resolved.protocol))
        .to_string();

    Ok(ByokUpstreamConfig {
        provider: resolved.protocol,
        base_url,
        api_key,
        default_model: (!resolved.model_id.trim().is_empty()).then_some(resolved.model_id),
    })
}

fn default_byok_base_url(provider: AiProviderKind) -> &'static str {
    match provider {
        AiProviderKind::OpenAiCompatible => DEFAULT_OPENAI_BASE_URL,
        AiProviderKind::Anthropic => DEFAULT_ANTHROPIC_BASE_URL,
        AiProviderKind::Gemini => DEFAULT_GEMINI_BASE_URL,
        AiProviderKind::ClaudeCli | AiProviderKind::CodexCli | AiProviderKind::GeminiCli => "",
    }
}

/// Defense-in-depth pattern scrubber replacing any `fictil-tok-[A-Za-z0-9_-]+`
/// ephemeral BYOK token even after revocation or daemon restart.
pub(crate) fn redact_byok_token_patterns(input: &str) -> String {
    const PREFIX: &str = "fictil-tok-";
    if !input.contains(PREFIX) {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(PREFIX) {
        out.push_str(&rest[..idx]);
        let after_prefix = &rest[idx + PREFIX.len()..];
        let token_tail_len = after_prefix
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
            .count();
        if token_tail_len > 0 {
            out.push_str(REDACTED_PLACEHOLDER);
            rest = &after_prefix[token_tail_len..];
        } else {
            out.push_str(PREFIX);
            rest = after_prefix;
        }
    }
    out.push_str(rest);
    out
}
