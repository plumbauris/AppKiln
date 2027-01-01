use crate::error::FictilCoreError;
use crate::root::write_atomic;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub const MANIFEST_SCHEMA_URL: &str = "https://fictil.dev/schemas/manifest-v1.json";
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const MAX_APP_ID_LEN: usize = 64;
pub const DEFAULT_WIDGET_WIDTH: u32 = 320;
pub const DEFAULT_WIDGET_HEIGHT: u32 = 240;
pub const DEFAULT_WIDGET_MIN_WIDTH: u32 = 220;
pub const DEFAULT_WIDGET_MIN_HEIGHT: u32 = 140;
pub const DEFAULT_WIDGET_OPACITY: f64 = 0.92;
pub const MIN_WIDGET_WIDTH: u32 = 120;
pub const MIN_WIDGET_HEIGHT: u32 = 80;
pub const MAX_WIDGET_WIDTH: u32 = 3840;
pub const MAX_WIDGET_HEIGHT: u32 = 2160;

/// Environment variable names that manifests (`setup[*].env` and `start.env`)
/// must never set or override because they control sandbox isolation, dynamic
/// loaders, package registries/caches, proxies, TLS trust roots, or model
/// endpoints/credentials. Fictil's own trusted secret/BYOK layer injects
/// credentials separately via `SandboxContext.extra_env`.
pub const PROTECTED_MANIFEST_ENV_KEYS: &[&str] = &[
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "SYSTEMROOT",
    "WINDIR",
    "PROGRAMDATA",
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "FICTIL_DATA_DIR",
    "UV_CACHE_DIR",
    "UV_PYTHON_INSTALL_DIR",
    "UV_INDEX_URL",
    "UV_PYTHON_INSTALL_MIRROR",
    "PIP_CACHE_DIR",
    "PIP_INDEX_URL",
    "NPM_CONFIG_CACHE",
    "NPM_CONFIG_REGISTRY",
    "PNPM_HOME",
    "PNPM_STORE_DIR",
    "PNPM_STORE_PATH",
    "PNPM_CONFIG_STORE_DIR",
    "PNPM_CONFIG_CACHE_DIR",
    "PNPM_CONFIG_REGISTRY",
    "PNPM_CONFIG_BLOCK_EXOTIC_SUBDEPS",
    "PNPM_CONFIG_STRICT_DEP_BUILDS",
    "PNPM_CONFIG_VERIFY_DEPS_BEFORE_RUN",
    "PNPM_CONFIG_DANGEROUSLY_ALLOW_ALL_BUILDS",
    "PNPM_CONFIG_PM_ON_FAIL",
    "COREPACK_HOME",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "NODE_OPTIONS",
    "NODE_PATH",
    "NODE_EXTRA_CA_CERTS",
    "NODE_TLS_REJECT_UNAUTHORIZED",
    "PYTHONSTARTUP",
    "PYTHONHOME",
    "PYTHONPATH",
    "PYTHONUSERBASE",
    "PYTHONNOUSERSITE",
    "LD_PRELOAD",
    "DYLD_INSERT_LIBRARIES",
    "GIT_SSH_COMMAND",
    "GIT_EXEC_PATH",
    "GIT_TEMPLATE_DIR",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "OPENAI_BASE_URL",
    "OPENAI_API_BASE",
    "ANTHROPIC_BASE_URL",
    "GEMINI_API_BASE",
    "GOOGLE_GEMINI_BASE_URL",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
];

/// Returns `true` when `key` (trimmed, ASCII case-insensitive) is protected from
/// being set or overridden by untrusted manifest `env` maps.
pub fn is_protected_manifest_env_key(key: &str) -> bool {
    let trimmed = key.trim();
    PROTECTED_MANIFEST_ENV_KEYS
        .iter()
        .any(|protected| protected.eq_ignore_ascii_case(trimmed))
}

/// Validates a canonical Fictil `app_id`: non-empty, length <= 64 (keeping
/// `Fictil.App.<id>` well under the 128-char Windows AUMID limit), starts with
/// an ASCII letter or digit, and contains only ASCII alphanumeric characters,
/// `-`, or `_`.
pub fn validate_app_id(id: &str) -> Result<(), FictilCoreError> {
    if id.is_empty() {
        return Err(FictilCoreError::InvalidAppId("app_id must not be empty".into()));
    }
    if id.len() > MAX_APP_ID_LEN {
        return Err(FictilCoreError::InvalidAppId(format!(
            "app_id exceeds {MAX_APP_ID_LEN} characters (got {})",
            id.len()
        )));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(FictilCoreError::InvalidAppId(format!(
            "app_id must start with an ASCII letter or digit, got {id:?}"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
    {
        return Err(FictilCoreError::InvalidAppId(format!(
            "app_id must contain only ASCII letters, digits, '-' or '_', got {id:?}"
        )));
    }
    Ok(())
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AppKind {
    Web,
    NativeGui,
}

impl AppKind {
    pub(crate) fn as_db_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::NativeGui => "native_gui",
        }
    }

    pub(crate) fn from_db_str(raw: &str) -> Result<Self, FictilCoreError> {
        match raw {
            "web" => Ok(Self::Web),
            "native_gui" => Ok(Self::NativeGui),
            other => Err(FictilCoreError::InvalidManifest(format!(
                "unknown app kind: {other}"
            ))),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct RuntimeSpec {
    pub node: Option<String>,
    pub python: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SecretRequirement {
    pub env: String,
    pub label: String,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub supports_byok_proxy: bool,
    /// Optional additional environment variable name (e.g. `BASE_URL` for NextChat)
    /// that should also receive Fictil's local BYOK proxy URL when BYOK is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byok_base_url_env: Option<String>,
}

/// Returns `true` when `key` is a safe environment variable name for receiving
/// Fictil's local BYOK proxy base URL (ASCII identifier, not a protected
/// sandbox/OS/runtime variable other than `OPENAI_BASE_URL` / `OPENAI_API_BASE`).
pub fn is_valid_byok_base_url_env_key(key: &str) -> bool {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return false;
    }
    let bytes = trimmed.as_bytes();
    if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return false;
    }
    if trimmed.eq_ignore_ascii_case("OPENAI_BASE_URL")
        || trimmed.eq_ignore_ascii_case("OPENAI_API_BASE")
    {
        return true;
    }
    !is_protected_manifest_env_key(trimmed)
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ManifestCommand {
    pub cmd: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BuildSpec {
    pub cmd: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub static_dist: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReadinessSpec {
    #[serde(rename_all = "camelCase")]
    Http { url: String, timeout_sec: u32 },
    #[serde(rename_all = "camelCase")]
    Window { timeout_sec: u32 },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct WindowSpec {
    pub width: u32,
    pub height: u32,
    pub title: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WidgetLayer {
    #[default]
    Desktop,
    Top,
}

impl WidgetLayer {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Top => "top",
        }
    }

    pub fn from_db_str(raw: &str) -> Result<Self, FictilCoreError> {
        match raw.trim() {
            "desktop" => Ok(Self::Desktop),
            "top" => Ok(Self::Top),
            other => Err(FictilCoreError::InvalidManifest(format!(
                "unknown widget layer: {other:?}"
            ))),
        }
    }
}

fn default_widget_width() -> u32 {
    DEFAULT_WIDGET_WIDTH
}

fn default_widget_height() -> u32 {
    DEFAULT_WIDGET_HEIGHT
}

fn default_widget_min_width() -> u32 {
    DEFAULT_WIDGET_MIN_WIDTH
}

fn default_widget_min_height() -> u32 {
    DEFAULT_WIDGET_MIN_HEIGHT
}

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WidgetSpec {
    #[serde(default = "default_widget_width")]
    pub default_width: u32,
    #[serde(default = "default_widget_height")]
    pub default_height: u32,
    #[serde(default = "default_widget_min_width")]
    pub min_width: u32,
    #[serde(default = "default_widget_min_height")]
    pub min_height: u32,
    #[serde(default = "default_true")]
    pub transparent: bool,
    #[serde(default)]
    pub default_layer: WidgetLayer,
}

impl Default for WidgetSpec {
    fn default() -> Self {
        Self {
            default_width: DEFAULT_WIDGET_WIDTH,
            default_height: DEFAULT_WIDGET_HEIGHT,
            min_width: DEFAULT_WIDGET_MIN_WIDTH,
            min_height: DEFAULT_WIDGET_MIN_HEIGHT,
            transparent: true,
            default_layer: WidgetLayer::Desktop,
        }
    }
}

impl WidgetSpec {
    pub fn validate(&self) -> Result<(), FictilCoreError> {
        if self.min_width < MIN_WIDGET_WIDTH || self.min_width > MAX_WIDGET_WIDTH {
            return Err(FictilCoreError::InvalidManifest(format!(
                "widget.minWidth must be within {MIN_WIDGET_WIDTH}..={MAX_WIDGET_WIDTH}, got {}",
                self.min_width
            )));
        }
        if self.min_height < MIN_WIDGET_HEIGHT || self.min_height > MAX_WIDGET_HEIGHT {
            return Err(FictilCoreError::InvalidManifest(format!(
                "widget.minHeight must be within {MIN_WIDGET_HEIGHT}..={MAX_WIDGET_HEIGHT}, got {}",
                self.min_height
            )));
        }
        if self.default_width < self.min_width || self.default_width > MAX_WIDGET_WIDTH {
            return Err(FictilCoreError::InvalidManifest(format!(
                "widget.defaultWidth ({}) must be within minWidth ({})..={MAX_WIDGET_WIDTH}",
                self.default_width, self.min_width
            )));
        }
        if self.default_height < self.min_height || self.default_height > MAX_WIDGET_HEIGHT {
            return Err(FictilCoreError::InvalidManifest(format!(
                "widget.defaultHeight ({}) must be within minHeight ({})..={MAX_WIDGET_HEIGHT}",
                self.default_height, self.min_height
            )));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SourceMeta {
    #[serde(rename = "type")]
    pub source_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub imported_at: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FictilManifest {
    #[serde(rename = "$schema")]
    pub schema: String,
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub kind: AppKind,
    pub runtimes: RuntimeSpec,
    #[serde(default)]
    pub required_secrets: Vec<SecretRequirement>,
    #[serde(default)]
    pub setup: Vec<ManifestCommand>,
    pub start: ManifestCommand,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<BuildSpec>,
    pub readiness: ReadinessSpec,
    pub window: WindowSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widget: Option<WidgetSpec>,
    #[serde(default)]
    pub userdata_paths: Vec<String>,
    pub source: SourceMeta,
}

impl FictilManifest {
    pub fn effective_widget_spec(&self) -> WidgetSpec {
        self.widget.clone().unwrap_or_default()
    }

    pub fn validate(&self) -> Result<(), FictilCoreError> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(FictilCoreError::InvalidManifest(format!(
                "unsupported schemaVersion {}, expected {MANIFEST_SCHEMA_VERSION}",
                self.schema_version
            )));
        }
        validate_app_id(&self.id)
            .map_err(|e| FictilCoreError::InvalidManifest(e.to_string()))?;
        if self.name.trim().is_empty() {
            return Err(FictilCoreError::InvalidManifest(
                "name must not be empty".into(),
            ));
        }
        if self.start.cmd.trim().is_empty() {
            return Err(FictilCoreError::InvalidManifest(
                "start.cmd must not be empty".into(),
            ));
        }
        if let Some(build) = &self.build {
            if build.cmd.trim().is_empty() || build.static_dist.trim().is_empty() {
                return Err(FictilCoreError::InvalidManifest(
                    "build.cmd and build.staticDist must not be empty".into(),
                ));
            }
        }
        if let Some(widget) = &self.widget {
            widget.validate()?;
        }
        for req in &self.required_secrets {
            if let Some(ref alias) = req.byok_base_url_env {
                if !is_valid_byok_base_url_env_key(alias) {
                    return Err(FictilCoreError::InvalidManifest(format!(
                        "invalid or protected byokBaseUrlEnv key {alias:?}"
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, FictilCoreError> {
        let raw = fs::read_to_string(path)?;
        let manifest: Self = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn save(&self, path: &Path) -> Result<(), FictilCoreError> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self)?;
        write_atomic(path, &bytes)?;
        Ok(())
    }

    pub fn sample_web(id: &str, name: &str) -> Self {
        Self {
            schema: MANIFEST_SCHEMA_URL.into(),
            schema_version: MANIFEST_SCHEMA_VERSION,
            id: id.into(),
            name: name.into(),
            kind: AppKind::Web,
            runtimes: RuntimeSpec {
                node: Some("22".into()),
                python: None,
            },
            required_secrets: vec![],
            setup: vec![ManifestCommand {
                cmd: "pnpm".into(),
                args: vec!["install".into(), "--frozen-lockfile".into()],
                cwd: None,
                env: BTreeMap::new(),
            }],
            start: ManifestCommand {
                cmd: "pnpm".into(),
                args: vec![
                    "dev".into(),
                    "--host".into(),
                    "127.0.0.1".into(),
                    "--port".into(),
                    "{{PORT}}".into(),
                ],
                cwd: Some(".".into()),
                env: BTreeMap::new(),
            },
            build: Some(BuildSpec {
                cmd: "pnpm".into(),
                args: vec!["build".into()],
                static_dist: "dist".into(),
            }),
            readiness: ReadinessSpec::Http {
                url: "http://127.0.0.1:{{PORT}}/".into(),
                timeout_sec: 45,
            },
            window: WindowSpec {
                width: 1180,
                height: 780,
                title: name.into(),
            },
            widget: None,
            userdata_paths: vec!["data".into(), "*.sqlite".into(), "*.db".into()],
            source: SourceMeta {
                source_type: "template".into(),
                url: None,
                imported_at: "2026-12-30T00:00:00Z".into(),
            },
        }
    }
}
