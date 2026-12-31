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

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    WallpaperDynamic,
    WarmClay,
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

/// Validates and normalizes an optional custom download directory path.
///
/// Empty or whitespace-only values resolve to `Ok(None)` (meaning the system
/// default Windows Downloads folder should be used). Non-empty values must be
/// absolute Windows drive paths (Unicode/Chinese characters are allowed) with
/// no control characters, `..` traversal segments, or illegal Windows filename
/// characters.
pub fn normalize_download_dir(raw: Option<&str>) -> Result<Option<String>, KilnCoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > 240 {
        return Err(KilnCoreError::InvalidSetting(
            "download_dir must be at most 240 characters".into(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(KilnCoreError::InvalidSetting(
            "download_dir must not contain control characters".into(),
        ));
    }
    let bytes = trimmed.as_bytes();
    let has_drive_prefix = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if !has_drive_prefix {
        return Err(KilnCoreError::InvalidSetting(
            "download_dir must be an absolute Windows drive path (e.g. D:\\Downloads)".into(),
        ));
    }
    let rest = &trimmed[3..];
    for seg in rest.split(['\\', '/']) {
        if seg == ".." {
            return Err(KilnCoreError::InvalidSetting(
                "download_dir must not contain '..' path segments".into(),
            ));
        }
        if seg.contains(['<', '>', ':', '"', '|', '?', '*']) {
            return Err(KilnCoreError::InvalidSetting(format!(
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
            normalize_download_dir(Some("D:/我的下载/AppKiln")).unwrap(),
            Some(r"D:\我的下载\AppKiln".into())
        );
        assert!(normalize_download_dir(Some("Downloads")).is_err());
        assert!(normalize_download_dir(Some(r"D:\foo\..\bar")).is_err());
        assert!(normalize_download_dir(Some(r"D:\bad?dir")).is_err());
        assert!(normalize_download_dir(Some("D:\\bad\ndir")).is_err());
    }
}
