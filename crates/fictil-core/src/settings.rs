use crate::error::FictilCoreError;
use crate::root::write_atomic;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UiLanguage {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en")]
    En,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MirrorPreset {
    #[default]
    Global,
    China,
    Custom,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct MirrorConfig {
    pub npm_registry: Option<String>,
    pub pypi_index_url: Option<String>,
    pub uv_python_mirror: Option<String>,
    pub github_proxy_prefix: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderKind {
    #[default]
    #[serde(rename = "openai_compatible")]
    OpenAiCompatible,
    Anthropic,
    Gemini,
    /// Local Claude Code CLI (`claude -p`) bridged via user's local subscription login.
    ClaudeCli,
    /// Local OpenAI Codex CLI (`codex exec`) bridged via user's local subscription login.
    CodexCli,
    /// Local Google Gemini CLI (`gemini -p`) bridged via user's local subscription login.
    GeminiCli,
}

impl AiProviderKind {
    pub fn is_local_cli(self) -> bool {
        matches!(self, Self::ClaudeCli | Self::CodexCli | Self::GeminiCli)
    }

    pub fn default_cli_command(self) -> Option<&'static str> {
        match self {
            Self::ClaudeCli => Some("claude"),
            Self::CodexCli => Some("codex"),
            Self::GeminiCli => Some("gemini"),
            Self::OpenAiCompatible | Self::Anthropic | Self::Gemini => None,
        }
    }

    pub fn secret_key_name(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "OPENAI_API_KEY",
            Self::Anthropic => "ANTHROPIC_API_KEY",
            Self::Gemini => "GEMINI_API_KEY",
            Self::ClaudeCli => "CLAUDE_CLI_AUTH",
            Self::CodexCli => "CODEX_CLI_AUTH",
            Self::GeminiCli => "GEMINI_CLI_AUTH",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiRetryPolicy {
    #[default]
    DefaultTransient,
    None,
    Aggressive,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct AiModelInputs {
    pub text: bool,
    pub image: bool,
}

impl Default for AiModelInputs {
    fn default() -> Self {
        Self {
            text: true,
            image: true,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct AiReasoningLevelOption {
    pub level: String,
    pub api_value: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct AiModelEntry {
    pub id: String,
    pub display_name: String,
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u32>,
    pub inputs: AiModelInputs,
    pub reasoning_enabled: bool,
    pub reasoning_levels: Vec<AiReasoningLevelOption>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct AiProviderProfile {
    pub id: String,
    pub display_name: String,
    pub protocol: AiProviderKind,
    pub base_url: Option<String>,
    /// Optional explicit executable path for local CLI bridge protocols (`claude_cli`,
    /// `codex_cli`, `gemini_cli`). When omitted, Fictil auto-detects the CLI on PATH
    /// and standard Windows installation locations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_path: Option<String>,
    pub secret_key_name: String,
    pub retry_policy: AiRetryPolicy,
    pub template_id: Option<String>,
    pub models: Vec<AiModelEntry>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct ResolvedAiTarget {
    pub provider_id: String,
    pub protocol: AiProviderKind,
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_path: Option<String>,
    pub secret_key_name: String,
    pub retry_policy: AiRetryPolicy,
    pub model_id: String,
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u32>,
    pub inputs: AiModelInputs,
    pub reasoning_enabled: bool,
    pub active_reasoning_level: Option<String>,
    pub resolved_reasoning_param: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AiConfig {
    #[serde(default)]
    pub provider: AiProviderKind,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub active_provider_id: String,
    #[serde(default)]
    pub active_model_id: String,
    #[serde(default)]
    pub active_reasoning_level: Option<String>,
    #[serde(default)]
    pub providers: Vec<AiProviderProfile>,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            provider: AiProviderKind::OpenAiCompatible,
            model: String::new(),
            base_url: None,
            active_provider_id: String::new(),
            active_model_id: String::new(),
            active_reasoning_level: None,
            providers: Vec::new(),
        }
    }
}

fn default_provider_id_for_protocol(protocol: AiProviderKind) -> &'static str {
    match protocol {
        AiProviderKind::OpenAiCompatible => "openai",
        AiProviderKind::Anthropic => "anthropic",
        AiProviderKind::Gemini => "gemini",
        AiProviderKind::ClaudeCli => "claude-cli",
        AiProviderKind::CodexCli => "codex-cli",
        AiProviderKind::GeminiCli => "gemini-cli",
    }
}

fn blank_provider_for_protocol(protocol: AiProviderKind) -> AiProviderProfile {
    let id = default_provider_id_for_protocol(protocol);
    let display_name = match protocol {
        AiProviderKind::OpenAiCompatible => "OpenAI",
        AiProviderKind::Anthropic => "Anthropic",
        AiProviderKind::Gemini => "Google Gemini",
        AiProviderKind::ClaudeCli => "Claude Code CLI",
        AiProviderKind::CodexCli => "Codex CLI",
        AiProviderKind::GeminiCli => "Gemini CLI",
    };
    AiProviderProfile {
        id: id.into(),
        display_name: display_name.into(),
        protocol,
        base_url: None,
        cli_path: None,
        secret_key_name: protocol.secret_key_name().into(),
        retry_policy: AiRetryPolicy::DefaultTransient,
        template_id: Some(id.into()),
        models: Vec::new(),
    }
}

fn clean_optional_string(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn validate_optional_cli_path(
    value: Option<String>,
    provider_id: &str,
) -> Result<Option<String>, FictilCoreError> {
    let Some(cleaned) = clean_optional_string(value) else {
        return Ok(None);
    };
    if cleaned.chars().count() > 512 || cleaned.chars().any(|c| c.is_control()) {
        return Err(FictilCoreError::InvalidSetting(format!(
            "invalid cliPath on provider '{provider_id}': must be <= 512 chars without control characters"
        )));
    }
    Ok(Some(cleaned))
}

fn normalize_reasoning_levels(levels: Vec<AiReasoningLevelOption>) -> Vec<AiReasoningLevelOption> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(levels.len());
    for opt in levels {
        let level = opt.level.trim().to_string();
        if level.is_empty() || !seen.insert(level.to_ascii_lowercase()) {
            continue;
        }
        out.push(AiReasoningLevelOption {
            level,
            api_value: opt.api_value.trim().to_string(),
        });
    }
    out
}

fn is_valid_provider_slug(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn is_valid_secret_key_name(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 96
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl AiConfig {
    pub fn from_legacy(
        provider: AiProviderKind,
        model: impl Into<String>,
        base_url: Option<String>,
    ) -> Self {
        let mut cfg = Self {
            provider,
            model: model.into(),
            base_url,
            active_provider_id: String::new(),
            active_model_id: String::new(),
            active_reasoning_level: None,
            providers: Vec::new(),
        };
        cfg.normalize_in_place();
        cfg
    }

    pub fn normalize_in_place(&mut self) {
        if self.providers.is_empty()
            && self.active_provider_id.trim().is_empty()
            && self.active_model_id.trim().is_empty()
            && (!self.model.trim().is_empty()
                || self
                    .base_url
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty()))
        {
            self.upgrade_legacy_providers();
        }

        let mut seen_provider_ids = HashSet::new();
        for (idx, profile) in self.providers.iter_mut().enumerate() {
            let mut id = profile.id.trim().to_string();
            if id.is_empty() {
                id = default_provider_id_for_protocol(profile.protocol).to_string();
            }
            if !seen_provider_ids.insert(id.clone()) {
                id = format!("{id}-{}", idx + 1);
                seen_provider_ids.insert(id.clone());
            }
            profile.id = id;

            let display = profile.display_name.trim().to_string();
            profile.display_name = if display.is_empty() {
                profile.id.clone()
            } else {
                display
            };
            profile.base_url = clean_optional_string(profile.base_url.take());
            profile.cli_path =
                validate_optional_cli_path(profile.cli_path.take(), &profile.id).unwrap_or(None);
            profile.template_id = clean_optional_string(profile.template_id.take());

            let secret = profile.secret_key_name.trim().to_string();
            profile.secret_key_name = if secret.is_empty() {
                profile.protocol.secret_key_name().to_string()
            } else {
                secret
            };

            let mut seen_models = HashSet::new();
            let raw_models = std::mem::take(&mut profile.models);
            for mut model in raw_models {
                model.id = model.id.trim().to_string();
                if model.id.is_empty() || !seen_models.insert(model.id.clone()) {
                    continue;
                }
                let model_display = model.display_name.trim().to_string();
                model.display_name = if model_display.is_empty() {
                    model.id.clone()
                } else {
                    model_display
                };
                model.reasoning_levels =
                    normalize_reasoning_levels(std::mem::take(&mut model.reasoning_levels));
                profile.models.push(model);
            }
        }

        self.ensure_active_pointers();
        self.active_reasoning_level = clean_optional_string(self.active_reasoning_level.take());
        self.mirror_active_to_flat();
    }

    pub fn normalize_and_validate(&mut self) -> Result<(), FictilCoreError> {
        let mut seen_provider_ids = HashSet::new();
        for profile in &mut self.providers {
            profile.id = profile.id.trim().to_string();
            if !is_valid_provider_slug(&profile.id) {
                return Err(FictilCoreError::InvalidSetting(format!(
                    "invalid provider id '{}': must match [a-z0-9_-]{{1,64}}",
                    profile.id
                )));
            }
            if !seen_provider_ids.insert(profile.id.clone()) {
                return Err(FictilCoreError::InvalidSetting(format!(
                    "duplicate provider id '{}'",
                    profile.id
                )));
            }

            let display = profile.display_name.trim().to_string();
            profile.display_name = if display.is_empty() {
                profile.id.clone()
            } else {
                display
            };
            profile.base_url = clean_optional_string(profile.base_url.take());
            profile.cli_path =
                validate_optional_cli_path(profile.cli_path.take(), &profile.id)?;
            profile.template_id = clean_optional_string(profile.template_id.take());

            profile.secret_key_name = profile.secret_key_name.trim().to_string();
            if !is_valid_secret_key_name(&profile.secret_key_name) {
                return Err(FictilCoreError::InvalidSetting(format!(
                    "invalid secretKeyName '{}' on provider '{}'",
                    profile.secret_key_name, profile.id
                )));
            }

            let mut seen_model_ids = HashSet::new();
            for model in &mut profile.models {
                model.id = model.id.trim().to_string();
                let char_count = model.id.chars().count();
                if model.id.is_empty()
                    || char_count > 160
                    || model.id.chars().any(|c| c.is_control())
                {
                    return Err(FictilCoreError::InvalidSetting(format!(
                        "invalid model id '{}' in provider '{}'",
                        model.id, profile.id
                    )));
                }
                if !seen_model_ids.insert(model.id.clone()) {
                    return Err(FictilCoreError::InvalidSetting(format!(
                        "duplicate model id '{}' in provider '{}'",
                        model.id, profile.id
                    )));
                }

                let model_display = model.display_name.trim().to_string();
                model.display_name = if model_display.is_empty() {
                    model.id.clone()
                } else {
                    model_display
                };

                if let Some(cw) = model.context_window {
                    if !(1024..=100_000_000).contains(&cw) {
                        return Err(FictilCoreError::InvalidSetting(format!(
                            "contextWindow {cw} for model '{}' must be within 1024..=100000000",
                            model.id
                        )));
                    }
                }
                if let Some(mo) = model.max_output_tokens {
                    if !(64..=2_000_000).contains(&mo) {
                        return Err(FictilCoreError::InvalidSetting(format!(
                            "maxOutputTokens {mo} for model '{}' must be within 64..=2000000",
                            model.id
                        )));
                    }
                }
                if let (Some(cw), Some(mo)) = (model.context_window, model.max_output_tokens) {
                    if u64::from(mo) > cw {
                        return Err(FictilCoreError::InvalidSetting(format!(
                            "maxOutputTokens ({mo}) cannot exceed contextWindow ({cw}) for model '{}'",
                            model.id
                        )));
                    }
                }

                model.reasoning_levels =
                    normalize_reasoning_levels(std::mem::take(&mut model.reasoning_levels));
            }
        }

        self.ensure_active_pointers();
        self.active_reasoning_level = clean_optional_string(self.active_reasoning_level.take());
        self.mirror_active_to_flat();
        Ok(())
    }

    pub fn apply_legacy_flat_patch(
        &mut self,
        provider: Option<AiProviderKind>,
        model: Option<String>,
        base_url: Option<Option<String>>,
    ) {
        if self.providers.is_empty() {
            self.normalize_in_place();
        }

        let target_idx = match provider {
            Some(target_protocol) => {
                let builtin_id = default_provider_id_for_protocol(target_protocol);
                if let Some(idx) = self.providers.iter().position(|p| p.id == builtin_id) {
                    idx
                } else if let Some(idx) = self
                    .providers
                    .iter()
                    .position(|p| p.protocol == target_protocol)
                {
                    idx
                } else {
                    let fallback = blank_provider_for_protocol(target_protocol);
                    self.providers.push(fallback);
                    self.providers.len() - 1
                }
            }
            None => {
                if self.providers.is_empty() {
                    self.providers
                        .push(blank_provider_for_protocol(self.provider));
                    0
                } else {
                    self.providers
                        .iter()
                        .position(|p| p.id == self.active_provider_id.trim())
                        .unwrap_or(0)
                }
            }
        };

        let profile = &mut self.providers[target_idx];
        self.active_provider_id = profile.id.clone();

        if let Some(next_base_url) = base_url {
            profile.base_url = clean_optional_string(next_base_url);
        }

        if let Some(next_model) = model {
            let trimmed = next_model.trim().to_string();
            if !trimmed.is_empty() {
                if !profile.models.iter().any(|m| m.id == trimmed) {
                    profile.models.insert(
                        0,
                        AiModelEntry {
                            id: trimmed.clone(),
                            display_name: trimmed.clone(),
                            ..Default::default()
                        },
                    );
                }
                self.active_model_id = trimmed;
            }
        }

        if !profile
            .models
            .iter()
            .any(|m| m.id == self.active_model_id.trim())
        {
            if let Some(first) = profile.models.first() {
                self.active_model_id = first.id.clone();
            }
        }

        self.normalize_in_place();
    }

    pub fn resolve_active(&self) -> ResolvedAiTarget {
        let active_reasoning_level = clean_optional_string(self.active_reasoning_level.clone());

        if self.providers.is_empty() {
            return ResolvedAiTarget {
                provider_id: default_provider_id_for_protocol(self.provider).to_string(),
                protocol: self.provider,
                base_url: clean_optional_string(self.base_url.clone()),
                cli_path: None,
                secret_key_name: self.provider.secret_key_name().to_string(),
                retry_policy: AiRetryPolicy::DefaultTransient,
                model_id: self.model.trim().to_string(),
                context_window: None,
                max_output_tokens: None,
                inputs: AiModelInputs::default(),
                reasoning_enabled: false,
                active_reasoning_level,
                resolved_reasoning_param: None,
            };
        }

        let provider = self
            .providers
            .iter()
            .find(|p| p.id == self.active_provider_id.trim())
            .unwrap_or(&self.providers[0]);

        let model = provider
            .models
            .iter()
            .find(|m| m.id == self.active_model_id.trim())
            .or_else(|| provider.models.first());

        let (model_id, context_window, max_output_tokens, inputs, reasoning_enabled, levels) =
            match model {
                Some(m) => (
                    m.id.clone(),
                    m.context_window,
                    m.max_output_tokens,
                    m.inputs,
                    m.reasoning_enabled,
                    m.reasoning_levels.as_slice(),
                ),
                None => (
                    String::new(),
                    None,
                    None,
                    AiModelInputs::default(),
                    false,
                    &[][..],
                ),
            };

        let resolved_reasoning_param = if reasoning_enabled {
            active_reasoning_level.as_deref().and_then(|lvl| {
                levels
                    .iter()
                    .find(|opt| opt.level.trim().eq_ignore_ascii_case(lvl))
                    .map(|opt| opt.api_value.trim())
                    .filter(|val| !val.is_empty())
                    .map(str::to_string)
            })
        } else {
            None
        };

        ResolvedAiTarget {
            provider_id: provider.id.clone(),
            protocol: provider.protocol,
            base_url: clean_optional_string(provider.base_url.clone()),
            cli_path: clean_optional_string(provider.cli_path.clone()),
            secret_key_name: if provider.secret_key_name.trim().is_empty() {
                provider.protocol.secret_key_name().to_string()
            } else {
                provider.secret_key_name.trim().to_string()
            },
            retry_policy: provider.retry_policy,
            model_id,
            context_window,
            max_output_tokens,
            inputs,
            reasoning_enabled,
            active_reasoning_level,
            resolved_reasoning_param,
        }
    }

    pub fn is_valid_provider_secret_key_for_delete(key: &str) -> bool {
        const PREFIX: &str = "AI_PROVIDER_KEY_";
        key.starts_with(PREFIX)
            && key.len() > PREFIX.len()
            && is_valid_secret_key_name(key)
    }

    pub fn references_secret_key(&self, key: &str) -> bool {
        self.providers
            .iter()
            .any(|profile| profile.secret_key_name == key)
    }

    fn upgrade_legacy_providers(&mut self) {
        let mut profile = blank_provider_for_protocol(self.provider);
        let legacy_model = self.model.trim().to_string();
        profile.base_url = clean_optional_string(self.base_url.take());
        if !legacy_model.is_empty() {
            profile.models.push(AiModelEntry {
                id: legacy_model.clone(),
                display_name: legacy_model.clone(),
                ..Default::default()
            });
            self.active_model_id = legacy_model;
        } else {
            self.active_model_id.clear();
        }
        self.active_provider_id = profile.id.clone();
        self.providers = vec![profile];
    }

    fn ensure_active_pointers(&mut self) {
        if self.providers.is_empty() {
            self.active_provider_id.clear();
            self.active_model_id.clear();
            return;
        }

        let trimmed_provider = self.active_provider_id.trim().to_string();
        let active_idx = if let Some(idx) = self.providers.iter().position(|p| p.id == trimmed_provider)
        {
            idx
        } else if let Some(idx) = self
            .providers
            .iter()
            .position(|p| p.protocol == self.provider)
        {
            idx
        } else {
            0
        };
        self.active_provider_id = self.providers[active_idx].id.clone();

        let models = &self.providers[active_idx].models;
        if models.is_empty() {
            self.active_model_id.clear();
            self.active_reasoning_level = None;
            return;
        }
        let trimmed_model = self.active_model_id.trim().to_string();
        if !trimmed_model.is_empty() && models.iter().any(|m| m.id == trimmed_model) {
            self.active_model_id = trimmed_model;
        } else {
            let flat_model = self.model.trim().to_string();
            if !flat_model.is_empty() && models.iter().any(|m| m.id == flat_model) {
                self.active_model_id = flat_model;
            } else if let Some(first) = models.first() {
                self.active_model_id = first.id.clone();
            }
        }
    }

    fn mirror_active_to_flat(&mut self) {
        if let Some(active_provider) = self
            .providers
            .iter()
            .find(|p| p.id == self.active_provider_id)
            .or_else(|| self.providers.first())
        {
            self.provider = active_provider.protocol;
            self.base_url = active_provider.base_url.clone();
            if let Some(active_model) = active_provider
                .models
                .iter()
                .find(|m| m.id == self.active_model_id)
                .or_else(|| active_provider.models.first())
            {
                self.model = active_model.id.clone();
            } else {
                self.model.clear();
                self.active_reasoning_level = None;
            }
        } else {
            self.active_provider_id.clear();
            self.active_model_id.clear();
            self.model.clear();
            self.base_url = None;
            self.active_reasoning_level = None;
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    WallpaperDynamic,
    WarmClay,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Preview,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub language: UiLanguage,
    pub mirror_preset: MirrorPreset,
    pub mirror_config: MirrorConfig,
    pub ai: AiConfig,
    pub inherit_system_proxy: bool,
    pub idle_exit_secs: u64,
    pub tray_keep_alive: bool,
    pub border_width_px: u32,
    pub border_visible: bool,
    pub download_dir: Option<String>,
    pub theme_mode: ThemeMode,
    pub pill_enabled: bool,
    pub pill_auto_hide: bool,
    pub pill_hotkey: String,
    pub autostart_enabled: bool,
    pub auto_tile_companion: bool,
    pub auto_update_enabled: bool,
    pub update_channel: UpdateChannel,
    pub skipped_update_version: Option<String>,
    /// Gates high-risk host-tool modes (`host_user` / `host_admin`). Hidden and disabled by default.
    #[serde(default)]
    pub advanced_developer_mode: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: UiLanguage::Auto,
            mirror_preset: MirrorPreset::Global,
            mirror_config: MirrorConfig::default(),
            ai: AiConfig::default(),
            inherit_system_proxy: true,
            idle_exit_secs: 10,
            tray_keep_alive: false,
            border_width_px: 2,
            border_visible: true,
            download_dir: None,
            theme_mode: ThemeMode::WallpaperDynamic,
            pill_enabled: true,
            pill_auto_hide: false,
            pill_hotkey: "Alt+Shift+K".into(),
            autostart_enabled: false,
            auto_tile_companion: true,
            auto_update_enabled: true,
            update_channel: UpdateChannel::Stable,
            skipped_update_version: None,
            advanced_developer_mode: false,
        }
    }
}

impl Settings {
    pub fn load_or_default(path: &Path) -> Result<Self, FictilCoreError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let mut settings: Self = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
        settings.ai.normalize_in_place();
        settings.skipped_update_version =
            normalize_skipped_update_version(settings.skipped_update_version.as_deref())
                .unwrap_or(None);
        Ok(settings)
    }

    pub fn save(&self, path: &Path) -> Result<(), FictilCoreError> {
        let bytes = serde_json::to_vec_pretty(self)?;
        write_atomic(path, &bytes)?;
        Ok(())
    }

    /// Projects this `Settings` into a machine-independent portable snapshot
    /// safe for future cross-device sync (stripping machine-local paths such as
    /// `download_dir`, `autostart_enabled`, `skipped_update_version`, and per-
    /// provider local `cli_path`).
    pub fn to_portable(&self) -> PortableSettings {
        PortableSettings {
            language: self.language,
            mirror_preset: self.mirror_preset,
            mirror_config: self.mirror_config.clone(),
            ai: PortableAiConfig {
                provider: self.ai.provider,
                model: self.ai.model.clone(),
                base_url: self.ai.base_url.clone(),
                active_provider_id: self.ai.active_provider_id.clone(),
                active_model_id: self.ai.active_model_id.clone(),
                active_reasoning_level: self.ai.active_reasoning_level.clone(),
                providers: self
                    .ai
                    .providers
                    .iter()
                    .map(|p| PortableAiProviderProfile {
                        id: p.id.clone(),
                        display_name: p.display_name.clone(),
                        protocol: p.protocol,
                        base_url: p.base_url.clone(),
                        secret_key_name: p.secret_key_name.clone(),
                        retry_policy: p.retry_policy,
                        template_id: p.template_id.clone(),
                        models: p.models.clone(),
                    })
                    .collect(),
            },
            inherit_system_proxy: self.inherit_system_proxy,
            idle_exit_secs: self.idle_exit_secs,
            tray_keep_alive: self.tray_keep_alive,
            border_width_px: self.border_width_px,
            border_visible: self.border_visible,
            theme_mode: self.theme_mode,
            pill_enabled: self.pill_enabled,
            pill_auto_hide: self.pill_auto_hide,
            pill_hotkey: self.pill_hotkey.clone(),
            auto_tile_companion: self.auto_tile_companion,
            auto_update_enabled: self.auto_update_enabled,
            update_channel: self.update_channel,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct PortableAiProviderProfile {
    pub id: String,
    pub display_name: String,
    pub protocol: AiProviderKind,
    pub base_url: Option<String>,
    pub secret_key_name: String,
    pub retry_policy: AiRetryPolicy,
    pub template_id: Option<String>,
    pub models: Vec<AiModelEntry>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct PortableAiConfig {
    pub provider: AiProviderKind,
    pub model: String,
    pub base_url: Option<String>,
    pub active_provider_id: String,
    pub active_model_id: String,
    pub active_reasoning_level: Option<String>,
    pub providers: Vec<PortableAiProviderProfile>,
}

/// Cross-device portable subset of `Settings`, excluding machine-local fields
/// (`download_dir`, `autostart_enabled`, `skipped_update_version`, `cli_path`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct PortableSettings {
    pub language: UiLanguage,
    pub mirror_preset: MirrorPreset,
    pub mirror_config: MirrorConfig,
    pub ai: PortableAiConfig,
    pub inherit_system_proxy: bool,
    pub idle_exit_secs: u64,
    pub tray_keep_alive: bool,
    pub border_width_px: u32,
    pub border_visible: bool,
    pub theme_mode: ThemeMode,
    pub pill_enabled: bool,
    pub pill_auto_hide: bool,
    pub pill_hotkey: String,
    pub auto_tile_companion: bool,
    pub auto_update_enabled: bool,
    pub update_channel: UpdateChannel,
}

impl Default for PortableSettings {
    fn default() -> Self {
        Settings::default().to_portable()
    }
}

/// Validates and normalizes an optional skipped update version string.
///
/// Empty or whitespace-only values resolve to `Ok(None)`. Non-empty values are
/// trimmed and must be at most 64 characters with no control characters.
pub fn normalize_skipped_update_version(
    raw: Option<&str>,
) -> Result<Option<String>, FictilCoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > 64 {
        return Err(FictilCoreError::InvalidSetting(
            "skipped_update_version must be at most 64 characters".into(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(FictilCoreError::InvalidSetting(
            "skipped_update_version must not contain control characters".into(),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// Validates and normalizes an optional custom download directory path.
///
/// Empty or whitespace-only values resolve to `Ok(None)` (meaning the system
/// default Windows Downloads folder should be used). Non-empty values must be
/// absolute Windows drive paths (Unicode/Chinese characters are allowed) with
/// no control characters, `..` traversal segments, or illegal Windows filename
/// characters.
pub fn normalize_download_dir(raw: Option<&str>) -> Result<Option<String>, FictilCoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > 240 {
        return Err(FictilCoreError::InvalidSetting(
            "download_dir must be at most 240 characters".into(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(FictilCoreError::InvalidSetting(
            "download_dir must not contain control characters".into(),
        ));
    }
    let bytes = trimmed.as_bytes();
    let has_drive_prefix = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if !has_drive_prefix {
        return Err(FictilCoreError::InvalidSetting(
            "download_dir must be an absolute Windows drive path (e.g. D:\\Downloads)".into(),
        ));
    }
    let rest = &trimmed[3..];
    for seg in rest.split(['\\', '/']) {
        if seg == ".." {
            return Err(FictilCoreError::InvalidSetting(
                "download_dir must not contain '..' path segments".into(),
            ));
        }
        if seg.contains(['<', '>', ':', '"', '|', '?', '*']) {
            return Err(FictilCoreError::InvalidSetting(format!(
                "download_dir contains invalid Windows path character in '{seg}'"
            )));
        }
    }
    let normalized = trimmed.replace('/', "\\");
    Ok(Some(normalized))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn v01_settings_json_with_and_without_bom_populates_v02_defaults() {
        let dir = tempdir().unwrap();
        let v01_json = r#"{
  "language": "zh-CN",
  "mirrorPreset": "china",
  "mirrorConfig": {
    "npmRegistry": "https://registry.npmmirror.com"
  },
  "ai": {
    "provider": "openai_compatible",
    "model": "gpt-4o-mini",
    "baseUrl": null
  },
  "inheritSystemProxy": true,
  "idleExitSecs": 15,
  "trayKeepAlive": true,
  "borderWidthPx": 3,
  "borderVisible": false
}"#;

        let plain_path = dir.path().join("settings-plain.json");
        fs::write(&plain_path, v01_json).unwrap();

        let bom_path = dir.path().join("settings-bom.json");
        fs::write(&bom_path, format!("\u{feff}{v01_json}")).unwrap();

        for path in [&plain_path, &bom_path] {
            let loaded = Settings::load_or_default(path).unwrap();
            assert_eq!(loaded.language, UiLanguage::ZhCn);
            assert_eq!(loaded.mirror_preset, MirrorPreset::China);
            assert_eq!(loaded.idle_exit_secs, 15);
            assert!(loaded.tray_keep_alive);
            assert_eq!(loaded.border_width_px, 3);
            assert!(!loaded.border_visible);

            assert_eq!(loaded.theme_mode, ThemeMode::WallpaperDynamic);
            assert!(loaded.pill_enabled);
            assert!(!loaded.pill_auto_hide);
            assert_eq!(loaded.pill_hotkey, "Alt+Shift+K");
            assert!(!loaded.autostart_enabled);
            assert!(loaded.auto_tile_companion);
        }
    }

    #[test]
    fn v02_settings_roundtrip_camel_case_fields() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("settings.json");

        let settings = Settings {
            theme_mode: ThemeMode::WarmClay,
            pill_enabled: false,
            pill_auto_hide: true,
            pill_hotkey: "Ctrl+Alt+P".into(),
            autostart_enabled: true,
            auto_tile_companion: false,
            ..Settings::default()
        };

        settings.save(&path).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();

        assert_eq!(value["themeMode"], "warm_clay");
        assert_eq!(value["pillEnabled"], false);
        assert_eq!(value["pillAutoHide"], true);
        assert_eq!(value["pillHotkey"], "Ctrl+Alt+P");
        assert_eq!(value["autostartEnabled"], true);
        assert_eq!(value["autoTileCompanion"], false);

        let reloaded = Settings::load_or_default(&path).unwrap();
        assert_eq!(reloaded, settings);
    }

    #[test]
    fn normalize_download_dir_accepts_unicode_paths_and_rejects_unsafe_values() {
        assert_eq!(normalize_download_dir(None).unwrap(), None);
        assert_eq!(normalize_download_dir(Some("   ")).unwrap(), None);
        assert_eq!(
            normalize_download_dir(Some("D:/我的下载/Fictil")).unwrap(),
            Some(r"D:\我的下载\Fictil".into())
        );
        assert!(normalize_download_dir(Some("Downloads")).is_err());
        assert!(normalize_download_dir(Some(r"D:\foo\..\bar")).is_err());
        assert!(normalize_download_dir(Some(r"D:\bad?dir")).is_err());
        assert!(normalize_download_dir(Some("D:\\bad\ndir")).is_err());
    }

    #[test]
    fn legacy_settings_with_custom_base_url_and_model_upgrades_without_data_loss() {
        let dir = tempdir().unwrap();
        let legacy_json = r#"{
  "language": "zh-CN",
  "ai": {
    "provider": "openai_compatible",
    "model": "deepseek-chat",
    "baseUrl": "https://api.deepseek.com/v1"
  }
}"#;
        let plain_path = dir.path().join("legacy-plain.json");
        fs::write(&plain_path, legacy_json).unwrap();
        let bom_path = dir.path().join("legacy-bom.json");
        fs::write(&bom_path, format!("\u{feff}{legacy_json}")).unwrap();

        for path in [&plain_path, &bom_path] {
            let loaded = Settings::load_or_default(path).unwrap();
            assert_eq!(loaded.ai.providers.len(), 1);
            assert_eq!(loaded.ai.providers[0].id, "openai");
            assert_eq!(loaded.ai.providers[0].models.len(), 1);
            assert_eq!(loaded.ai.providers[0].models[0].id, "deepseek-chat");
            assert_eq!(loaded.ai.active_provider_id, "openai");
            assert_eq!(loaded.ai.active_model_id, "deepseek-chat");
            assert_eq!(loaded.ai.provider, AiProviderKind::OpenAiCompatible);
            assert_eq!(loaded.ai.model, "deepseek-chat");
            assert_eq!(
                loaded.ai.base_url.as_deref(),
                Some("https://api.deepseek.com/v1")
            );

            let resolved = loaded.ai.resolve_active();
            assert_eq!(resolved.provider_id, "openai");
            assert_eq!(resolved.protocol, AiProviderKind::OpenAiCompatible);
            assert_eq!(resolved.model_id, "deepseek-chat");
            assert_eq!(
                resolved.base_url.as_deref(),
                Some("https://api.deepseek.com/v1")
            );
            assert_eq!(resolved.secret_key_name, "OPENAI_API_KEY");
        }

        // Verify anthropic and gemini legacy flat configs migrate into a single matching provider.
        for (protocol_str, expected_id, expected_protocol, model_id, expected_key) in [
            (
                "anthropic",
                "anthropic",
                AiProviderKind::Anthropic,
                "claude-test-model",
                "ANTHROPIC_API_KEY",
            ),
            (
                "gemini",
                "gemini",
                AiProviderKind::Gemini,
                "gemini-test-model",
                "GEMINI_API_KEY",
            ),
        ] {
            let path = dir.path().join(format!("legacy-{expected_id}.json"));
            fs::write(
                &path,
                format!(
                    r#"{{"ai": {{"provider": "{protocol_str}", "model": "{model_id}", "baseUrl": null}}}}"#
                ),
            )
            .unwrap();
            let loaded = Settings::load_or_default(&path).unwrap();
            assert_eq!(loaded.ai.providers.len(), 1);
            assert_eq!(loaded.ai.providers[0].id, expected_id);
            assert_eq!(loaded.ai.providers[0].protocol, expected_protocol);
            assert_eq!(loaded.ai.providers[0].models.len(), 1);
            assert_eq!(loaded.ai.providers[0].models[0].id, model_id);
            assert_eq!(loaded.ai.resolve_active().secret_key_name, expected_key);
        }
    }

    #[test]
    fn ai_config_default_starts_empty_and_roundtrips_with_and_without_bom() {
        let mut cfg = AiConfig::default();
        assert!(cfg.providers.is_empty());
        assert_eq!(cfg.active_provider_id, "");
        assert_eq!(cfg.active_model_id, "");
        assert_eq!(cfg.model, "");
        assert_eq!(cfg.base_url, None);
        assert!(cfg.normalize_and_validate().is_ok());

        let dir = tempdir().unwrap();
        let settings = Settings::default();
        let plain_path = dir.path().join("empty-plain.json");
        settings.save(&plain_path).unwrap();

        let raw = fs::read_to_string(&plain_path).unwrap();
        let bom_path = dir.path().join("empty-bom.json");
        fs::write(&bom_path, format!("\u{feff}{raw}")).unwrap();

        for path in [&plain_path, &bom_path] {
            let loaded = Settings::load_or_default(path).unwrap();
            assert!(loaded.ai.providers.is_empty());
            assert_eq!(loaded.ai.active_provider_id, "");
            assert_eq!(loaded.ai.active_model_id, "");
            assert_eq!(loaded.ai.model, "");
            assert_eq!(loaded.ai.base_url, None);
        }
    }

    #[test]
    fn ai_config_allows_empty_models_on_saved_provider() {
        let mut cfg = AiConfig {
            provider: AiProviderKind::OpenAiCompatible,
            model: "stale-model".into(),
            base_url: None,
            active_provider_id: "openai".into(),
            active_model_id: "stale-model".into(),
            active_reasoning_level: Some("high".into()),
            providers: vec![AiProviderProfile {
                id: "openai".into(),
                display_name: "OpenAI".into(),
                protocol: AiProviderKind::OpenAiCompatible,
                base_url: None,
                cli_path: None,
                secret_key_name: "OPENAI_API_KEY".into(),
                retry_policy: AiRetryPolicy::DefaultTransient,
                template_id: Some("openai".into()),
                models: Vec::new(),
            }],
        };

        assert!(cfg.normalize_and_validate().is_ok());
        assert_eq!(cfg.providers.len(), 1);
        assert!(cfg.providers[0].models.is_empty());
        assert_eq!(cfg.active_provider_id, "openai");
        assert_eq!(cfg.active_model_id, "");
        assert_eq!(cfg.model, "");
        assert_eq!(cfg.active_reasoning_level, None);
        assert_eq!(cfg.resolve_active().model_id, "");

        let dir = tempdir().unwrap();
        let settings = Settings {
            ai: cfg,
            ..Settings::default()
        };
        let plain_path = dir.path().join("empty-models-plain.json");
        settings.save(&plain_path).unwrap();
        let raw = fs::read_to_string(&plain_path).unwrap();
        let bom_path = dir.path().join("empty-models-bom.json");
        fs::write(&bom_path, format!("\u{feff}{raw}")).unwrap();

        for path in [&plain_path, &bom_path] {
            let loaded = Settings::load_or_default(path).unwrap();
            assert_eq!(loaded.ai.providers.len(), 1);
            assert!(loaded.ai.providers[0].models.is_empty());
            assert_eq!(loaded.ai.active_model_id, "");
            assert_eq!(loaded.ai.model, "");
            assert_eq!(loaded.ai.active_reasoning_level, None);
            assert_eq!(loaded.ai.resolve_active().model_id, "");
        }
    }

    #[test]
    fn ai_config_validation_rejects_invalid_slug_bounds_and_output_exceeding_context() {
        let base = AiConfig::from_legacy(AiProviderKind::OpenAiCompatible, "gpt-4o-mini", None);

        let mut empty_providers = base.clone();
        empty_providers.providers.clear();
        assert!(empty_providers.normalize_and_validate().is_ok());
        assert_eq!(empty_providers.active_provider_id, "");
        assert_eq!(empty_providers.active_model_id, "");
        assert_eq!(empty_providers.model, "");
        assert_eq!(empty_providers.base_url, None);

        for bad_slug in ["", "bad slug", "中文", "UpperCase"] {
            let mut cfg = base.clone();
            cfg.providers[0].id = bad_slug.into();
            assert!(
                matches!(
                    cfg.normalize_and_validate(),
                    Err(FictilCoreError::InvalidSetting(_))
                ),
                "expected invalid slug {bad_slug:?} to fail"
            );
        }

        let mut empty_models = base.clone();
        empty_models.providers[0].models.clear();
        assert!(empty_models.normalize_and_validate().is_ok());
        assert_eq!(empty_models.active_model_id, "");
        assert_eq!(empty_models.model, "");

        let mut dup_models = base.clone();
        let first_model = dup_models.providers[0].models[0].clone();
        dup_models.providers[0].models.push(first_model);
        assert!(matches!(
            dup_models.normalize_and_validate(),
            Err(FictilCoreError::InvalidSetting(_))
        ));

        let mut too_small_ctx = base.clone();
        too_small_ctx.providers[0].models[0].context_window = Some(512);
        assert!(matches!(
            too_small_ctx.normalize_and_validate(),
            Err(FictilCoreError::InvalidSetting(_))
        ));

        let mut output_exceeds_ctx = base.clone();
        output_exceeds_ctx.providers[0].models[0].context_window = Some(4096);
        output_exceeds_ctx.providers[0].models[0].max_output_tokens = Some(8192);
        assert!(matches!(
            output_exceeds_ctx.normalize_and_validate(),
            Err(FictilCoreError::InvalidSetting(_))
        ));

        let mut too_large_ctx = base.clone();
        too_large_ctx.providers[0].models[0].context_window = Some(100_000_001);
        assert!(matches!(
            too_large_ctx.normalize_and_validate(),
            Err(FictilCoreError::InvalidSetting(_))
        ));

        let mut too_small_out = base.clone();
        too_small_out.providers[0].models[0].max_output_tokens = Some(32);
        assert!(matches!(
            too_small_out.normalize_and_validate(),
            Err(FictilCoreError::InvalidSetting(_))
        ));

        let mut too_large_out = base.clone();
        too_large_out.providers[0].models[0].context_window = None;
        too_large_out.providers[0].models[0].max_output_tokens = Some(2_000_001);
        assert!(matches!(
            too_large_out.normalize_and_validate(),
            Err(FictilCoreError::InvalidSetting(_))
        ));

        let mut bad_secret_slot = base.clone();
        bad_secret_slot.providers[0].secret_key_name = "bad slot!".into();
        assert!(matches!(
            bad_secret_slot.normalize_and_validate(),
            Err(FictilCoreError::InvalidSetting(_))
        ));

        let mut long_model_id = base.clone();
        long_model_id.providers[0].models[0].id = "m".repeat(161);
        assert!(matches!(
            long_model_id.normalize_and_validate(),
            Err(FictilCoreError::InvalidSetting(_))
        ));

        let mut dup_provider = base.clone();
        let p0 = dup_provider.providers[0].clone();
        dup_provider.providers.push(p0);
        assert!(matches!(
            dup_provider.normalize_and_validate(),
            Err(FictilCoreError::InvalidSetting(_))
        ));

        // Verify normalization trims/dedupes reasoning levels and falls back missing active IDs.
        let mut norm_ok = base.clone();
        norm_ok.active_provider_id = "missing-provider".into();
        norm_ok.active_model_id = "missing-model".into();
        norm_ok.providers[0].display_name = "   ".into();
        norm_ok.providers[0].models[0].reasoning_levels = vec![
            AiReasoningLevelOption {
                level: "  ".into(),
                api_value: "x".into(),
            },
            AiReasoningLevelOption {
                level: " Low ".into(),
                api_value: " low ".into(),
            },
            AiReasoningLevelOption {
                level: "low".into(),
                api_value: "dup".into(),
            },
        ];
        norm_ok.normalize_and_validate().unwrap();
        assert_eq!(norm_ok.providers[0].display_name, "openai");
        assert_eq!(norm_ok.active_provider_id, "openai");
        assert_eq!(norm_ok.active_model_id, "gpt-4o-mini");
        assert_eq!(norm_ok.providers[0].models[0].reasoning_levels.len(), 1);
        assert_eq!(norm_ok.providers[0].models[0].reasoning_levels[0].level, "Low");
        assert_eq!(
            norm_ok.providers[0].models[0].reasoning_levels[0].api_value,
            "low"
        );

        assert!(!AiConfig::is_valid_provider_secret_key_for_delete("OPENAI_API_KEY"));
        assert!(!AiConfig::is_valid_provider_secret_key_for_delete("AI_PROVIDER_KEY_"));
        assert!(AiConfig::is_valid_provider_secret_key_for_delete(
            "AI_PROVIDER_KEY_DEEPSEEK"
        ));
        assert!(base.references_secret_key("OPENAI_API_KEY"));
        assert!(!base.references_secret_key("AI_PROVIDER_KEY_DEEPSEEK"));
    }

    #[test]
    fn apply_legacy_flat_patch_updates_active_profile_and_mirrors_fields() {
        let mut cfg = AiConfig::default();
        cfg.apply_legacy_flat_patch(
            Some(AiProviderKind::Anthropic),
            Some("claude-opus-4-1".into()),
            Some(None),
        );
        assert_eq!(cfg.providers.len(), 1);
        assert_eq!(cfg.active_provider_id, "anthropic");
        assert_eq!(cfg.active_model_id, "claude-opus-4-1");
        assert_eq!(cfg.provider, AiProviderKind::Anthropic);
        assert_eq!(cfg.model, "claude-opus-4-1");
        assert_eq!(cfg.base_url, None);

        let resolved = cfg.resolve_active();
        assert_eq!(resolved.provider_id, "anthropic");
        assert_eq!(resolved.protocol, AiProviderKind::Anthropic);
        assert_eq!(resolved.model_id, "claude-opus-4-1");
        assert_eq!(resolved.secret_key_name, "ANTHROPIC_API_KEY");

        // Patching with provider=None on an empty config creates only the single target protocol provider.
        let mut empty_cfg = AiConfig::default();
        empty_cfg.apply_legacy_flat_patch(None, None, Some(Some("https://example.test/v1".into())));
        assert_eq!(empty_cfg.providers.len(), 1);
        assert_eq!(empty_cfg.providers[0].id, "openai");
        assert!(empty_cfg.providers[0].models.is_empty());
        assert_eq!(empty_cfg.active_model_id, "");
        assert_eq!(empty_cfg.model, "");
        assert_eq!(empty_cfg.base_url.as_deref(), Some("https://example.test/v1"));
    }

    #[test]
    fn resolve_active_maps_reasoning_param_and_omits_blank_off() {
        let mut cfg = AiConfig {
            provider: AiProviderKind::OpenAiCompatible,
            model: "reasoning-model".into(),
            base_url: None,
            active_provider_id: "openai".into(),
            active_model_id: "reasoning-model".into(),
            active_reasoning_level: Some("Medium".into()),
            providers: vec![AiProviderProfile {
                id: "openai".into(),
                display_name: "OpenAI".into(),
                protocol: AiProviderKind::OpenAiCompatible,
                base_url: None,
                cli_path: None,
                secret_key_name: "OPENAI_API_KEY".into(),
                retry_policy: AiRetryPolicy::DefaultTransient,
                template_id: Some("openai".into()),
                models: vec![AiModelEntry {
                    id: "reasoning-model".into(),
                    display_name: "Reasoning Model".into(),
                    context_window: Some(128_000),
                    max_output_tokens: Some(16_384),
                    inputs: AiModelInputs::default(),
                    reasoning_enabled: true,
                    reasoning_levels: vec![
                        AiReasoningLevelOption {
                            level: "off".into(),
                            api_value: "".into(),
                        },
                        AiReasoningLevelOption {
                            level: "medium".into(),
                            api_value: "medium".into(),
                        },
                    ],
                }],
            }],
        };

        assert_eq!(
            cfg.resolve_active().resolved_reasoning_param.as_deref(),
            Some("medium")
        );

        cfg.active_reasoning_level = Some("off".into());
        assert_eq!(cfg.resolve_active().resolved_reasoning_param, None);

        cfg.active_reasoning_level = Some("medium".into());
        cfg.providers[0].models[0].reasoning_enabled = false;
        assert_eq!(cfg.resolve_active().resolved_reasoning_param, None);

        // Verify unnormalized empty-providers fallback in resolve_active().
        let unnormalized = AiConfig {
            provider: AiProviderKind::Anthropic,
            model: "claude-sonnet-4-5".into(),
            base_url: Some("https://proxy.example/anthropic".into()),
            active_provider_id: String::new(),
            active_model_id: String::new(),
            active_reasoning_level: Some("high".into()),
            providers: Vec::new(),
        };
        let fallback = unnormalized.resolve_active();
        assert_eq!(fallback.provider_id, "anthropic");
        assert_eq!(fallback.protocol, AiProviderKind::Anthropic);
        assert_eq!(fallback.model_id, "claude-sonnet-4-5");
        assert_eq!(
            fallback.base_url.as_deref(),
            Some("https://proxy.example/anthropic")
        );
        assert_eq!(fallback.secret_key_name, "ANTHROPIC_API_KEY");
        assert_eq!(fallback.resolved_reasoning_param, None);
    }

    #[test]
    fn v01_settings_json_defaults_update_fields_with_and_without_bom() {
        let dir = tempdir().unwrap();
        let legacy_json = r#"{
  "language": "zh-CN",
  "mirrorPreset": "global"
}"#;

        let plain_path = dir.path().join("update-defaults-plain.json");
        fs::write(&plain_path, legacy_json).unwrap();

        let bom_path = dir.path().join("update-defaults-bom.json");
        fs::write(&bom_path, format!("\u{feff}{legacy_json}")).unwrap();

        for path in [&plain_path, &bom_path] {
            let loaded = Settings::load_or_default(path).unwrap();
            assert!(loaded.auto_update_enabled);
            assert_eq!(loaded.update_channel, UpdateChannel::Stable);
            assert_eq!(loaded.skipped_update_version, None);
        }

        let roundtrip_path = dir.path().join("update-roundtrip.json");
        let custom_json = r#"{
  "autoUpdateEnabled": false,
  "updateChannel": "preview",
  "skippedUpdateVersion": "0.2.0-beta.1"
}"#;
        fs::write(&roundtrip_path, custom_json).unwrap();
        let loaded_custom = Settings::load_or_default(&roundtrip_path).unwrap();
        assert!(!loaded_custom.auto_update_enabled);
        assert_eq!(loaded_custom.update_channel, UpdateChannel::Preview);
        assert_eq!(
            loaded_custom.skipped_update_version.as_deref(),
            Some("0.2.0-beta.1")
        );

        let saved_path = dir.path().join("update-saved.json");
        loaded_custom.save(&saved_path).unwrap();
        let raw = fs::read_to_string(&saved_path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["autoUpdateEnabled"], false);
        assert_eq!(value["updateChannel"], "preview");
        assert_eq!(value["skippedUpdateVersion"], "0.2.0-beta.1");

        let reloaded = Settings::load_or_default(&saved_path).unwrap();
        assert_eq!(reloaded, loaded_custom);

        // Invalid skippedUpdateVersion in an existing file must normalize to None without blocking load.
        let bad_skip_path = dir.path().join("update-bad-skip.json");
        fs::write(
            &bad_skip_path,
            r#"{"skippedUpdateVersion": "bad\nversion"}"#,
        )
        .unwrap();
        let loaded_bad_skip = Settings::load_or_default(&bad_skip_path).unwrap();
        assert_eq!(loaded_bad_skip.skipped_update_version, None);
    }

    #[test]
    fn normalize_skipped_update_version_validates_and_trims() {
        assert_eq!(normalize_skipped_update_version(None).unwrap(), None);
        assert_eq!(normalize_skipped_update_version(Some("   ")).unwrap(), None);
        assert_eq!(
            normalize_skipped_update_version(Some(" v0.2.0-beta.1 ")).unwrap(),
            Some("v0.2.0-beta.1".into())
        );

        let at_limit = "a".repeat(64);
        assert_eq!(
            normalize_skipped_update_version(Some(&at_limit)).unwrap(),
            Some(at_limit)
        );

        let too_long = "a".repeat(65);
        assert!(matches!(
            normalize_skipped_update_version(Some(&too_long)),
            Err(FictilCoreError::InvalidSetting(_))
        ));
        assert!(matches!(
            normalize_skipped_update_version(Some("0.2.0\n1")),
            Err(FictilCoreError::InvalidSetting(_))
        ));
        assert!(matches!(
            normalize_skipped_update_version(Some("0.2.0\0")),
            Err(FictilCoreError::InvalidSetting(_))
        ));
    }

    #[test]
    fn local_cli_protocols_and_cli_path_validate_and_roundtrip() {
        assert!(!AiProviderKind::OpenAiCompatible.is_local_cli());
        assert!(!AiProviderKind::Anthropic.is_local_cli());
        assert!(!AiProviderKind::Gemini.is_local_cli());
        assert!(AiProviderKind::ClaudeCli.is_local_cli());
        assert!(AiProviderKind::CodexCli.is_local_cli());
        assert!(AiProviderKind::GeminiCli.is_local_cli());
        assert_eq!(AiProviderKind::ClaudeCli.default_cli_command(), Some("claude"));
        assert_eq!(AiProviderKind::CodexCli.default_cli_command(), Some("codex"));
        assert_eq!(AiProviderKind::GeminiCli.default_cli_command(), Some("gemini"));

        let mut cfg = AiConfig {
            provider: AiProviderKind::ClaudeCli,
            model: "default".into(),
            base_url: None,
            active_provider_id: "claude-cli".into(),
            active_model_id: "default".into(),
            active_reasoning_level: Some("high".into()),
            providers: vec![AiProviderProfile {
                id: "claude-cli".into(),
                display_name: "Claude Code CLI".into(),
                protocol: AiProviderKind::ClaudeCli,
                base_url: None,
                cli_path: Some(r"  C:\Users\demo\.local\bin\claude.exe  ".into()),
                secret_key_name: "CLAUDE_CLI_AUTH".into(),
                retry_policy: AiRetryPolicy::DefaultTransient,
                template_id: Some("claude-cli".into()),
                models: vec![AiModelEntry {
                    id: "default".into(),
                    display_name: "CLI Default".into(),
                    context_window: None,
                    max_output_tokens: None,
                    inputs: AiModelInputs {
                        text: true,
                        image: true,
                    },
                    reasoning_enabled: true,
                    reasoning_levels: vec![AiReasoningLevelOption {
                        level: "high".into(),
                        api_value: "high".into(),
                    }],
                }],
            }],
        };
        cfg.normalize_and_validate().unwrap();
        let resolved = cfg.resolve_active();
        assert_eq!(resolved.protocol, AiProviderKind::ClaudeCli);
        assert_eq!(
            resolved.cli_path.as_deref(),
            Some(r"C:\Users\demo\.local\bin\claude.exe")
        );
        assert_eq!(resolved.resolved_reasoning_param.as_deref(), Some("high"));

        let encoded = serde_json::to_value(&cfg).unwrap();
        assert_eq!(encoded["provider"], "claude_cli");
        assert_eq!(
            encoded["providers"][0]["cliPath"],
            r"C:\Users\demo\.local\bin\claude.exe"
        );
        let decoded: AiConfig = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, cfg);

        // Reject control characters in cliPath.
        let mut bad = cfg.clone();
        bad.providers[0].cli_path = Some("C:\\bad\npath.exe".into());
        assert!(matches!(
            bad.normalize_and_validate(),
            Err(FictilCoreError::InvalidSetting(_))
        ));
    }
}
