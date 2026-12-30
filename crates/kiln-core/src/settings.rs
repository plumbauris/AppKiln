use crate::error::KilnCoreError;
use crate::root::write_atomic;
use serde::{Deserialize, Serialize};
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

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderKind {
    #[default]
    #[serde(rename = "openai_compatible")]
    OpenAiCompatible,
    Anthropic,
    Gemini,
}

impl AiProviderKind {
    pub fn secret_key_name(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "OPENAI_API_KEY",
            Self::Anthropic => "ANTHROPIC_API_KEY",
            Self::Gemini => "GEMINI_API_KEY",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct AiConfig {
    pub provider: AiProviderKind,
    pub model: String,
    pub base_url: Option<String>,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            provider: AiProviderKind::OpenAiCompatible,
            model: "gpt-4o-mini".into(),
            base_url: None,
        }
    }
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
        }
    }
}

impl Settings {
    pub fn load_or_default(path: &Path) -> Result<Self, KilnCoreError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        let settings: Self = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
        Ok(settings)
    }

    pub fn save(&self, path: &Path) -> Result<(), KilnCoreError> {
        let bytes = serde_json::to_vec_pretty(self)?;
        write_atomic(path, &bytes)?;
        Ok(())
    }
}
