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
/// (e.g. `"node"`, `"uv"`, `"go"`, `"rust"`, `"cmake"`, `"ninja"`, `"llvm-mingw"`, `"msvc"`, `"sccache"`, `"dotnet"`).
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolchainCategory {
    #[default]
    Core,
    Go,
    NativeBuild,
    Rust,
    DotNet,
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
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub category: ToolchainCategory,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_dir_name: Option<String>,
    #[serde(default)]
    pub requires_license_acceptance: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_summary_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_summary_en: Option<String>,
}

impl ToolchainDescriptor {
    pub fn from_runtime_asset(asset: &RuntimeAsset, target: TargetTriple) -> Self {
        let (display_name, cache_dir_name) = match asset.kind {
            RuntimeKind::Uv => ("uv (Python)", Some("uv-cache".to_string())),
            RuntimeKind::Node => ("Node.js", Some("npm-cache".to_string())),
            RuntimeKind::Pnpm => ("pnpm", Some("pnpm-store".to_string())),
            RuntimeKind::MinGit => ("MinGit", None),
        };
        Self {
            id: ToolchainId::from(asset.kind),
            display_name: display_name.to_string(),
            category: ToolchainCategory::Core,
            version: asset.version.clone(),
            target,
            installer: ToolchainInstallerKind::from(asset.archive_type),
            urls_global: asset.urls_global.clone(),
            urls_china: asset.urls_china.clone(),
            sha256: Some(asset.sha256.clone()),
            binary_rel_path: asset.binary_rel_path.clone(),
            cache_dir_name,
            requires_license_acceptance: false,
            license_url: None,
            license_summary_zh: None,
            license_summary_en: None,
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

    /// Full Windows x64 internal toolchain catalog covering:
    /// - Core: `uv`, `node`, `pnpm`, `git`
    /// - Wave 1: `go`
    /// - Wave 2: `cmake`, `ninja`, `llvm-mingw`, `msvc` (user-accepted official unpack), `rust`, `sccache`
    /// - Wave 3: `dotnet`
    pub fn default_windows_x64() -> Self {
        let mut descriptors =
            Self::from_runtime_catalog(&RuntimeCatalog::default_windows_x64(), TargetTriple::WindowsX64)
                .descriptors;

        descriptors.extend([
            ToolchainDescriptor {
                id: ToolchainId::new("go").expect("valid id"),
                display_name: "Go".into(),
                category: ToolchainCategory::Go,
                version: "1.24.2".into(),
                target: TargetTriple::WindowsX64,
                installer: ToolchainInstallerKind::ZipArchive,
                urls_global: vec![
                    "https://go.dev/dl/go1.24.2.windows-amd64.zip".into(),
                ],
                urls_china: vec![
                    "https://golang.google.cn/dl/go1.24.2.windows-amd64.zip".into(),
                    "https://mirrors.aliyun.com/golang/go1.24.2.windows-amd64.zip".into(),
                ],
                sha256: None,
                binary_rel_path: "bin/go.exe".into(),
                cache_dir_name: Some("go".into()),
                requires_license_acceptance: false,
                license_url: None,
                license_summary_zh: None,
                license_summary_en: None,
            },
            ToolchainDescriptor {
                id: ToolchainId::new("cmake").expect("valid id"),
                display_name: "CMake".into(),
                category: ToolchainCategory::NativeBuild,
                version: "3.31.6".into(),
                target: TargetTriple::WindowsX64,
                installer: ToolchainInstallerKind::ZipArchive,
                urls_global: vec![
                    "https://github.com/Kitware/CMake/releases/download/v3.31.6/cmake-3.31.6-windows-x86_64.zip".into(),
                ],
                urls_china: vec![],
                sha256: None,
                binary_rel_path: "bin/cmake.exe".into(),
                cache_dir_name: None,
                requires_license_acceptance: false,
                license_url: None,
                license_summary_zh: None,
                license_summary_en: None,
            },
            ToolchainDescriptor {
                id: ToolchainId::new("ninja").expect("valid id"),
                display_name: "Ninja".into(),
                category: ToolchainCategory::NativeBuild,
                version: "1.12.1".into(),
                target: TargetTriple::WindowsX64,
                installer: ToolchainInstallerKind::ZipArchive,
                urls_global: vec![
                    "https://github.com/ninja-build/ninja/releases/download/v1.12.1/ninja-win.zip".into(),
                ],
                urls_china: vec![],
                sha256: None,
                binary_rel_path: "ninja.exe".into(),
                cache_dir_name: None,
                requires_license_acceptance: false,
                license_url: None,
                license_summary_zh: None,
                license_summary_en: None,
            },
            ToolchainDescriptor {
                id: ToolchainId::new("llvm-mingw").expect("valid id"),
                display_name: "LLVM-MinGW (Clang/LLD)".into(),
                category: ToolchainCategory::NativeBuild,
                version: "20250402".into(),
                target: TargetTriple::WindowsX64,
                installer: ToolchainInstallerKind::ZipArchive,
                urls_global: vec![
                    "https://github.com/mstorsjo/llvm-mingw/releases/download/20250402/llvm-mingw-20250402-ucrt-x86_64.zip".into(),
                ],
                urls_china: vec![],
                sha256: None,
                binary_rel_path: "bin/clang.exe".into(),
                cache_dir_name: None,
                requires_license_acceptance: false,
                license_url: None,
                license_summary_zh: None,
                license_summary_en: None,
            },
            ToolchainDescriptor {
                id: ToolchainId::new("msvc").expect("valid id"),
                display_name: "MSVC + Windows SDK (Portable)".into(),
                category: ToolchainCategory::NativeBuild,
                version: "vs17-release".into(),
                target: TargetTriple::WindowsX64,
                installer: ToolchainInstallerKind::VsManifestUnpack,
                urls_global: vec![
                    "https://aka.ms/vs/17/release/channel".into(),
                ],
                urls_china: vec![],
                sha256: None,
                binary_rel_path: "vc/bin/Hostx64/x64/cl.exe".into(),
                cache_dir_name: None,
                requires_license_acceptance: true,
                license_url: Some(
                    "https://visualstudio.microsoft.com/license-terms/vs2022-ga-community/".into(),
                ),
                license_summary_zh: Some(
                    "软陶不包含或二次分发微软专有组件。勾选同意微软 Visual Studio Build Tools 与 Windows SDK 官方许可协议后，将直连微软官方通道在用户态按需解包至 FictilRoot\\runtimes\\msvc（零注册表、零 Visual Studio Installer）。".into(),
                ),
                license_summary_en: Some(
                    "Fictil does not bundle or redistribute Microsoft proprietary binaries. After accepting Microsoft's Visual Studio Build Tools & Windows SDK license terms, Fictil downloads official payloads directly from Microsoft and unpacks them user-mode into FictilRoot\\runtimes\\msvc (zero registry edits, no VS Installer).".into(),
                ),
            },
            ToolchainDescriptor {
                id: ToolchainId::new("rust").expect("valid id"),
                display_name: "Rust (rustup + cargo)".into(),
                category: ToolchainCategory::Rust,
                version: "stable".into(),
                target: TargetTriple::WindowsX64,
                installer: ToolchainInstallerKind::RustupInit,
                urls_global: vec![
                    "https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe".into(),
                ],
                urls_china: vec![
                    "https://rsproxy.cn/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe".into(),
                ],
                sha256: None,
                binary_rel_path: "bin/rustc.exe".into(),
                cache_dir_name: Some("cargo".into()),
                requires_license_acceptance: false,
                license_url: None,
                license_summary_zh: None,
                license_summary_en: None,
            },
            ToolchainDescriptor {
                id: ToolchainId::new("sccache").expect("valid id"),
                display_name: "sccache (Build Cache)".into(),
                category: ToolchainCategory::Rust,
                version: "0.10.0".into(),
                target: TargetTriple::WindowsX64,
                installer: ToolchainInstallerKind::ZipArchive,
                urls_global: vec![
                    "https://github.com/mozilla/sccache/releases/download/v0.10.0/sccache-v0.10.0-x86_64-pc-windows-msvc.zip".into(),
                ],
                urls_china: vec![],
                sha256: None,
                binary_rel_path: "sccache.exe".into(),
                cache_dir_name: Some("sccache".into()),
                requires_license_acceptance: false,
                license_url: None,
                license_summary_zh: None,
                license_summary_en: None,
            },
            ToolchainDescriptor {
                id: ToolchainId::new("dotnet").expect("valid id"),
                display_name: ".NET 9 SDK".into(),
                category: ToolchainCategory::DotNet,
                version: "9.0.203".into(),
                target: TargetTriple::WindowsX64,
                installer: ToolchainInstallerKind::ZipArchive,
                urls_global: vec![
                    "https://builds.dotnet.microsoft.com/dotnet/Sdk/9.0.203/dotnet-sdk-9.0.203-win-x64.zip".into(),
                ],
                urls_china: vec![],
                sha256: None,
                binary_rel_path: "dotnet.exe".into(),
                cache_dir_name: Some("nuget".into()),
                requires_license_acceptance: false,
                license_url: None,
                license_summary_zh: None,
                license_summary_en: None,
            },
        ]);

        Self {
            target: TargetTriple::WindowsX64,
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
        let canonical = match norm.as_str() {
            "mingit" | "min_git" => "git",
            "golang" => "go",
            "cargo" | "rustc" | "rustup" => "rust",
            "clang" | "mingw" => "llvm-mingw",
            "csharp" | "dotnet-sdk" => "dotnet",
            other => other,
        };
        self.descriptors.iter().find(|d| d.id.as_str() == canonical)
    }
}
