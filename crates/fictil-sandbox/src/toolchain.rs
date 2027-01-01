use crate::driver::SandboxError;
use crate::runtime::{ArchiveType, RuntimeAsset, RuntimeCatalog, RuntimeKind};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetTriple {
    WindowsX64,
    WindowsArm64,
    MacosArm64,
    LinuxX64,
}

impl TargetTriple {
    pub fn current() -> Self {
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            Self::WindowsX64
        }
        #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
        {
            Self::WindowsArm64
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            Self::MacosArm64
        }
        #[cfg(not(any(
            all(target_os = "windows", target_arch = "x86_64"),
            all(target_os = "windows", target_arch = "aarch64"),
            all(target_os = "macos", target_arch = "aarch64")
        )))]
        {
            Self::LinuxX64
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::WindowsX64 => "x86_64-pc-windows-msvc",
            Self::WindowsArm64 => "aarch64-pc-windows-msvc",
            Self::MacosArm64 => "aarch64-apple-darwin",
            Self::LinuxX64 => "x86_64-unknown-linux-gnu",
        }
    }
}

/// Validated, data-driven identifier for a managed runtime or compiler toolchain
/// (e.g. `"node"`, `"uv"`, `"go"`, `"rust"`, `"msvc"`, `"llvm-mingw"`, `"dotnet"`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ToolchainId(String);

impl ToolchainId {
    pub fn new(raw: impl AsRef<str>) -> Result<Self, SandboxError> {
        let normalized = raw.as_ref().trim().to_ascii_lowercase();
        if normalized.is_empty() || normalized.len() > 32 {
            return Err(SandboxError::InvalidConfig(format!(
                "toolchain id must be 1..=32 ASCII characters, got {:?}",
                raw.as_ref()
            )));
        }
        let bytes = normalized.as_bytes();
        if !bytes[0].is_ascii_alphanumeric()
            || !bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
        {
            return Err(SandboxError::InvalidConfig(format!(
                "invalid toolchain id {:?}: only ASCII letters, digits, '-' and '_' are allowed",
                raw.as_ref()
            )));
        }
        Ok(Self(normalized))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolchainId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<RuntimeKind> for ToolchainId {
    fn from(kind: RuntimeKind) -> Self {
        Self(kind.dir_name().to_string())
    }
}

impl TryFrom<&ToolchainId> for RuntimeKind {
    type Error = SandboxError;

    fn try_from(id: &ToolchainId) -> Result<Self, Self::Error> {
        match id.as_str() {
            "uv" => Ok(RuntimeKind::Uv),
            "node" => Ok(RuntimeKind::Node),
            "pnpm" => Ok(RuntimeKind::Pnpm),
            "git" | "mingit" | "min_git" => Ok(RuntimeKind::MinGit),
            other => Err(SandboxError::Runtime(format!(
                "toolchain '{other}' has no legacy RuntimeKind mapping"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolchainInstallerKind {
    RawBinary,
    ZipArchive,
    RustupInit,
    VsManifestUnpack,
}

impl From<ArchiveType> for ToolchainInstallerKind {
    fn from(archive: ArchiveType) -> Self {
        match archive {
            ArchiveType::RawBinary => Self::RawBinary,
            ArchiveType::Zip => Self::ZipArchive,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolchainDescriptor {
    pub id: ToolchainId,
    pub version: String,
    pub target: TargetTriple,
    pub installer: ToolchainInstallerKind,
    #[serde(default)]
    pub urls_global: Vec<String>,
    #[serde(default)]
    pub urls_china: Vec<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    pub binary_rel_path: String,
    #[serde(default)]
    pub requires_license_acceptance: bool,
}

impl ToolchainDescriptor {
    pub fn from_runtime_asset(asset: &RuntimeAsset, target: TargetTriple) -> Self {
        Self {
            id: ToolchainId::from(asset.kind),
            version: asset.version.clone(),
            target,
            installer: ToolchainInstallerKind::from(asset.archive_type),
            urls_global: asset.urls_global.clone(),
            urls_china: asset.urls_china.clone(),
            sha256: Some(asset.sha256.clone()),
            binary_rel_path: asset.binary_rel_path.clone(),
            requires_license_acceptance: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolchainCatalog {
    target: TargetTriple,
    descriptors: Vec<ToolchainDescriptor>,
}

impl ToolchainCatalog {
    pub fn new(target: TargetTriple, descriptors: Vec<ToolchainDescriptor>) -> Self {
        Self {
            target,
            descriptors,
        }
    }

    pub fn from_runtime_catalog(catalog: &RuntimeCatalog, target: TargetTriple) -> Self {
        let descriptors = catalog
            .assets()
            .iter()
            .map(|a| ToolchainDescriptor::from_runtime_asset(a, target))
            .collect();
        Self {
            target,
            descriptors,
        }
    }

    pub fn load_json(path: &Path) -> Result<Self, SandboxError> {
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(raw.trim_start_matches('\u{feff}'))
            .map_err(|e| SandboxError::InvalidConfig(format!("invalid toolchain catalog JSON: {e}")))
    }

    pub fn target(&self) -> TargetTriple {
        self.target
    }

    pub fn descriptors(&self) -> &[ToolchainDescriptor] {
        &self.descriptors
    }

    pub fn get(&self, id: &str) -> Option<&ToolchainDescriptor> {
        let norm = id.trim().to_ascii_lowercase();
        self.descriptors.iter().find(|d| d.id.as_str() == norm)
    }
}
