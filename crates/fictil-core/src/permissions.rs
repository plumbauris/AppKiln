use crate::error::FictilCoreError;
use crate::root::write_atomic;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub const MAX_NETWORK_AUDIT_EVENTS_PER_APP: usize = 200;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IsolationLevel {
    #[default]
    #[serde(rename = "appcontainer")]
    AppContainer,
    UserlandCompat,
    HostUser,
    HostAdmin,
}

impl IsolationLevel {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::AppContainer => "appcontainer",
            Self::UserlandCompat => "userland_compat",
            Self::HostUser => "host_user",
            Self::HostAdmin => "host_admin",
        }
    }

    pub fn from_db_str(raw: &str) -> Result<Self, FictilCoreError> {
        match raw.trim() {
            "appcontainer" => Ok(Self::AppContainer),
            "userland_compat" => Ok(Self::UserlandCompat),
            "host_user" => Ok(Self::HostUser),
            "host_admin" => Ok(Self::HostAdmin),
            other => Err(FictilCoreError::InvalidManifest(format!(
                "unknown isolation level: {other:?}"
            ))),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicy {
    #[default]
    Offline,
    Allowlist,
    Full,
}

impl NetworkPolicy {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Allowlist => "allowlist",
            Self::Full => "full",
        }
    }

    pub fn from_db_str(raw: &str) -> Result<Self, FictilCoreError> {
        match raw.trim() {
            "offline" => Ok(Self::Offline),
            "allowlist" => Ok(Self::Allowlist),
            "full" => Ok(Self::Full),
            other => Err(FictilCoreError::InvalidManifest(format!(
                "unknown network policy: {other:?}"
            ))),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FolderAccessMode {
    #[default]
    ReadOnly,
    ReadWrite,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GrantedFolder {
    pub path: String,
    #[serde(default)]
    pub mode: FolderAccessMode,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct CapabilitySet {
    pub gpu: bool,
    pub audio: bool,
    pub camera: bool,
    pub microphone: bool,
    pub clipboard: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inter_app_scopes: Vec<String>,
}

/// Portable permission declaration inside `fictil.manifest.json`.
///
/// Expresses what an app blueprint requests; machine-local overrides, approved
/// host folders, and AppContainer SIDs live exclusively in `AppLocalState` and
/// `registry.db`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct DeclaredPermissions {
    pub isolation_level: IsolationLevel,
    pub network_policy: NetworkPolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_domains: Vec<String>,
    pub capabilities: CapabilitySet,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_associations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oauth_schemes: Vec<String>,
}

impl DeclaredPermissions {
    pub fn validate(&self) -> Result<(), FictilCoreError> {
        for domain in &self.allowed_domains {
            validate_domain_pattern(domain)?;
        }
        for ext in &self.file_associations {
            validate_file_extension(ext)?;
        }
        for scheme in &self.oauth_schemes {
            validate_uri_scheme(scheme)?;
        }
        for scope in &self.capabilities.inter_app_scopes {
            let trimmed = scope.trim();
            if trimmed.is_empty()
                || trimmed.len() > 128
                || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(FictilCoreError::InvalidManifest(format!(
                    "invalid interAppScopes entry: {scope:?}"
                )));
            }
        }
        Ok(())
    }
}

pub fn validate_domain_pattern(raw: &str) -> Result<(), FictilCoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err(FictilCoreError::InvalidManifest(format!(
            "invalid allowed domain pattern: {raw:?}"
        )));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains(':') {
        return Err(FictilCoreError::InvalidManifest(format!(
            "allowed domain pattern must be a host name without scheme or port: {raw:?}"
        )));
    }
    let host = trimmed.strip_prefix("*.").unwrap_or(trimmed);
    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return Err(FictilCoreError::InvalidManifest(format!(
            "invalid allowed domain pattern: {raw:?}"
        )));
    }
    Ok(())
}

pub fn validate_file_extension(raw: &str) -> Result<(), FictilCoreError> {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix('.') else {
        return Err(FictilCoreError::InvalidManifest(format!(
            "file extension must start with '.': {raw:?}"
        )));
    };
    if rest.is_empty()
        || rest.len() > 32
        || !rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(FictilCoreError::InvalidManifest(format!(
            "invalid file extension: {raw:?}"
        )));
    }
    Ok(())
}

pub fn validate_uri_scheme(raw: &str) -> Result<(), FictilCoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(FictilCoreError::InvalidManifest(format!(
            "invalid URI scheme: {raw:?}"
        )));
    }
    let bytes = trimmed.as_bytes();
    if !bytes[0].is_ascii_alphabetic()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return Err(FictilCoreError::InvalidManifest(format!(
            "invalid URI scheme: {raw:?}"
        )));
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "http" | "https" | "file" | "ms-settings" | "cmd" | "powershell" | "javascript" | "data"
    ) {
        return Err(FictilCoreError::InvalidManifest(format!(
            "reserved URI scheme cannot be claimed by an app: {raw:?}"
        )));
    }
    Ok(())
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppPermissionsRecord {
    pub app_id: String,
    pub isolation_level: IsolationLevel,
    pub network_policy: NetworkPolicy,
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    #[serde(default)]
    pub granted_folders: Vec<GrantedFolder>,
    #[serde(default)]
    pub capabilities: CapabilitySet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appcontainer_sid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_audit_json: Option<String>,
    pub updated_at: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NetworkAuditDecision {
    Blocked,
    Allowed,
}

impl NetworkAuditDecision {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::Allowed => "allowed",
        }
    }

    pub fn from_db_str(raw: &str) -> Result<Self, FictilCoreError> {
        match raw.trim() {
            "blocked" => Ok(Self::Blocked),
            "allowed" => Ok(Self::Allowed),
            other => Err(FictilCoreError::InvalidManifest(format!(
                "unknown network audit decision: {other:?}"
            ))),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NetworkAuditEvent {
    #[serde(default)]
    pub id: i64,
    pub app_id: String,
    pub timestamp: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub decision: NetworkAuditDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Machine-local runtime state stored at `<sandbox>/.fictil/local-state.json`.
///
/// Kept strictly separate from the portable `fictil.manifest.json` blueprint so
/// exporting or syncing recipes never leaks machine-specific paths, SIDs, or
/// local permission overrides.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct AppLocalState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appcontainer_sid: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub granted_folders: Vec<GrantedFolder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions_override: Option<DeclaredPermissions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_download_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_upstream_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_start_hash: Option<String>,
}

impl AppLocalState {
    pub fn load_or_default(path: &Path) -> Result<Self, FictilCoreError> {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return Ok(Self::default());
        };
        if is_reparse_or_symlink(&meta) || !meta.is_file() {
            return Err(FictilCoreError::InvalidManifest(format!(
                "local state path must be a regular non-symlink file: {}",
                path.display()
            )));
        }
        let raw = fs::read_to_string(path)?;
        let parsed: Self = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
        if let Some(perms) = &parsed.permissions_override {
            perms.validate()?;
        }
        Ok(parsed)
    }

    pub fn save(&self, path: &Path) -> Result<(), FictilCoreError> {
        if let Some(perms) = &self.permissions_override {
            perms.validate()?;
        }
        let bytes = serde_json::to_vec_pretty(self)?;
        write_atomic(path, &bytes)?;
        Ok(())
    }
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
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
