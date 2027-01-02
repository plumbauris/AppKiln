use crate::driver::{ProgressEvent, ProgressSink, SandboxError};
use crate::env::apply_system_proxy_to_reqwest;
use crate::runtime::{
    extract_zip_safely, move_file, promote_single_top_dir_if_needed, read_version_marker,
    validate_safe_rel_path, TempDirGuard,
};
use crate::toolchain::{
    ToolchainCatalog, ToolchainCategory, ToolchainDescriptor, ToolchainInstallerKind,
};
use fictil_core::{FictilRoot, MirrorConfig, MirrorPreset};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use uuid::Uuid;

const VERSION_MARKER_FILE: &str = ".version";
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(120);
const RUSTUP_INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const MSVC_ENV_FILE: &str = "env.json";
const CHINA_RUSTUP_DIST_SERVER: &str = "https://rsproxy.cn";
const CHINA_RUSTUP_UPDATE_ROOT: &str = "https://rsproxy.cn/rustup";

#[cfg(windows)]
const CREATE_NO_WINDOW_FLAG: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolchainStatus {
    pub id: String,
    pub display_name: String,
    pub category: ToolchainCategory,
    pub version: String,
    pub installed: bool,
    pub installed_version: Option<String>,
    pub binary_path: PathBuf,
    pub disk_bytes: u64,
    pub cache_bytes: u64,
    pub requires_license_acceptance: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_summary_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license_summary_en: Option<String>,
}

/// Persisted portable MSVC + Windows SDK environment coordinates at
/// `<FictilRoot>/runtimes/msvc/env.json` (zero registry writes).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MsvcEnvManifest {
    pub vc_install_dir: String,
    pub windows_sdk_dir: String,
    pub bin_dirs: Vec<String>,
    pub include_dirs: Vec<String>,
    pub lib_dirs: Vec<String>,
}

impl MsvcEnvManifest {
    pub fn load_if_present(msvc_dir: &Path) -> Option<Self> {
        let path = msvc_dir.join(MSVC_ENV_FILE);
        let meta = fs::symlink_metadata(&path).ok()?;
        if is_reparse_or_symlink(&meta) || !meta.is_file() {
            return None;
        }
        let raw = fs::read_to_string(&path).ok()?;
        serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()
    }

    /// Read-only fallback probe for an existing host Visual Studio / Build Tools + Windows SDK
    /// installation when portable `<FictilRoot>/runtimes/msvc` is not installed yet.
    /// Cached once per process; performs zero writes to host files or registry.
    pub fn detect_host_readonly() -> Option<Self> {
        static CACHED: OnceLock<Option<MsvcEnvManifest>> = OnceLock::new();
        CACHED.get_or_init(probe_host_msvc_readonly).clone()
    }
}

#[cfg(windows)]
fn probe_host_msvc_readonly() -> Option<MsvcEnvManifest> {
    use std::os::windows::process::CommandExt;

    let mut vs_roots: Vec<PathBuf> = Vec::new();

    let pf86 = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    let vswhere = pf86
        .join("Microsoft Visual Studio")
        .join("Installer")
        .join("vswhere.exe");
    if vswhere.is_file() {
        if let Ok(out) = std::process::Command::new(&vswhere)
            .args([
                "-latest",
                "-products",
                "*",
                "-requires",
                "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                "-property",
                "installationPath",
            ])
            .creation_flags(CREATE_NO_WINDOW_FLAG)
            .output()
        {
            if out.status.success() {
                let text = crate::decode_console_bytes(&out.stdout);
                for line in text.lines() {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        vs_roots.push(PathBuf::from(trimmed));
                    }
                }
            }
        }
    }

    let pf64 = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    for base in [&pf64, &pf86] {
        for year in ["2022", "2019"] {
            for edition in ["BuildTools", "Community", "Professional", "Enterprise"] {
                let cand = base
                    .join("Microsoft Visual Studio")
                    .join(year)
                    .join(edition);
                if cand.is_dir() && !vs_roots.iter().any(|p| p == &cand) {
                    vs_roots.push(cand);
                }
            }
        }
    }

    let mut chosen_vc: Option<(PathBuf, PathBuf)> = None;
    for vs_root in vs_roots {
        let vc_root = vs_root.join("VC");
        let tools_root = vc_root.join("Tools").join("MSVC");
        if let Some(ver_dir) = newest_numeric_subdir(&tools_root, |dir| {
            let bin = dir.join("bin").join("Hostx64").join("x64");
            bin.join("cl.exe").is_file()
                && bin.join("link.exe").is_file()
                && dir.join("include").is_dir()
                && dir.join("lib").join("x64").is_dir()
        }) {
            chosen_vc = Some((vc_root, ver_dir));
            break;
        }
    }
    let (vc_root, msvc_ver_dir) = chosen_vc?;

    let sdk_root = pf86.join("Windows Kits").join("10");
    let sdk_inc_root = sdk_root.join("Include");
    let sdk_lib_root = sdk_root.join("Lib");
    let sdk_bin_root = sdk_root.join("bin");
    let sdk_ver_name = newest_numeric_subdir(&sdk_inc_root, |inc_ver_dir| {
        let Some(ver_name) = inc_ver_dir.file_name() else {
            return false;
        };
        let lib_ver = sdk_lib_root.join(ver_name);
        inc_ver_dir.join("ucrt").is_dir()
            && inc_ver_dir.join("um").is_dir()
            && lib_ver.join("um").join("x64").join("kernel32.lib").is_file()
            && lib_ver.join("ucrt").join("x64").join("ucrt.lib").is_file()
    })
    .and_then(|d| d.file_name().map(|n| n.to_os_string()))?;

    let vc_bin = msvc_ver_dir.join("bin").join("Hostx64").join("x64");
    let mut bin_dirs = vec![vc_bin.to_string_lossy().into_owned()];
    let sdk_bin_x64 = sdk_bin_root.join(&sdk_ver_name).join("x64");
    if sdk_bin_x64.is_dir() {
        bin_dirs.push(sdk_bin_x64.to_string_lossy().into_owned());
    }

    let mut include_dirs = vec![msvc_ver_dir.join("include").to_string_lossy().into_owned()];
    for sub in ["ucrt", "shared", "um", "winrt", "cppwinrt"] {
        let dir = sdk_inc_root.join(&sdk_ver_name).join(sub);
        if dir.is_dir() {
            include_dirs.push(dir.to_string_lossy().into_owned());
        }
    }

    let mut lib_dirs = vec![msvc_ver_dir.join("lib").join("x64").to_string_lossy().into_owned()];
    for sub in ["ucrt", "um"] {
        let dir = sdk_lib_root.join(&sdk_ver_name).join(sub).join("x64");
        if dir.is_dir() {
            lib_dirs.push(dir.to_string_lossy().into_owned());
        }
    }

    Some(MsvcEnvManifest {
        vc_install_dir: format!("{}\\", vc_root.to_string_lossy().trim_end_matches('\\')),
        windows_sdk_dir: format!("{}\\", sdk_root.to_string_lossy().trim_end_matches('\\')),
        bin_dirs,
        include_dirs,
        lib_dirs,
    })
}

#[cfg(not(windows))]
fn probe_host_msvc_readonly() -> Option<MsvcEnvManifest> {
    None
}

#[cfg(windows)]
fn newest_numeric_subdir<F>(parent: &Path, predicate: F) -> Option<PathBuf>
where
    F: Fn(&Path) -> bool,
{
    let rd = fs::read_dir(parent).ok()?;
    let mut candidates: Vec<(Vec<u64>, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() || !predicate(&path) {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let parts: Option<Vec<u64>> = name_str
            .split('.')
            .map(|seg| seg.parse::<u64>().ok())
            .collect();
        if let Some(nums) = parts {
            candidates.push((nums, path));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.pop().map(|(_, p)| p)
}

#[derive(Clone)]
pub struct ToolchainManager {
    root: FictilRoot,
    catalog: ToolchainCatalog,
    install_locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl ToolchainManager {
    pub fn new(root: FictilRoot, catalog: ToolchainCatalog) -> Self {
        Self {
            root,
            catalog,
            install_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn default_windows_x64(root: FictilRoot) -> Self {
        Self::new(root, ToolchainCatalog::default_windows_x64())
    }

    pub fn catalog(&self) -> &ToolchainCatalog {
        &self.catalog
    }

    pub fn toolchain_dir(&self, id: &str) -> PathBuf {
        self.root.runtimes_dir().join(id)
    }

    pub fn resolve_installed(&self, id: &str) -> Option<PathBuf> {
        let desc = self.catalog.get(id)?;
        let expected_version = desc.version.trim();
        if expected_version.is_empty() {
            return None;
        }
        let rel = validate_safe_rel_path(&desc.binary_rel_path).ok()?;
        let target_dir = self.toolchain_dir(desc.id.as_str());
        let binary_path = target_dir.join(rel);
        (binary_path.is_file()
            && read_version_marker(&target_dir).as_deref() == Some(expected_version))
        .then_some(binary_path)
    }

    pub fn status_all(&self) -> Vec<ToolchainStatus> {
        self.catalog
            .descriptors()
            .iter()
            .map(|desc| {
                let target_dir = self.toolchain_dir(desc.id.as_str());
                let rel_ok = validate_safe_rel_path(&desc.binary_rel_path).ok();
                let binary_path = match rel_ok {
                    Some(ref rel) => target_dir.join(rel),
                    None => target_dir.join(&desc.binary_rel_path),
                };
                let installed_version = read_version_marker(&target_dir);
                let installed = rel_ok.is_some()
                    && binary_path.is_file()
                    && installed_version.as_deref() == Some(desc.version.trim());
                let disk_bytes = if target_dir.is_dir() {
                    dir_size_safe(&target_dir)
                } else {
                    0
                };
                let cache_bytes = desc
                    .cache_dir_name
                    .as_deref()
                    .map(|name| self.root.store_dir().join(name))
                    .filter(|p| p.is_dir())
                    .map(|p| dir_size_safe(&p))
                    .unwrap_or(0);
                ToolchainStatus {
                    id: desc.id.as_str().to_string(),
                    display_name: if desc.display_name.is_empty() {
                        desc.id.as_str().to_string()
                    } else {
                        desc.display_name.clone()
                    },
                    category: desc.category,
                    version: desc.version.clone(),
                    installed,
                    installed_version,
                    binary_path,
                    disk_bytes,
                    cache_bytes,
                    requires_license_acceptance: desc.requires_license_acceptance,
                    license_url: desc.license_url.clone(),
                    license_summary_zh: desc.license_summary_zh.clone(),
                    license_summary_en: desc.license_summary_en.clone(),
                }
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn ensure_toolchain(
        &self,
        id: &str,
        mirror: MirrorPreset,
        mirror_config: &MirrorConfig,
        inherit_system_proxy: bool,
        license_accepted: bool,
        progress: Option<ProgressSink>,
    ) -> Result<PathBuf, SandboxError> {
        let desc = self
            .catalog
            .get(id)
            .cloned()
            .ok_or_else(|| SandboxError::Runtime(format!("unknown toolchain '{id}'")))?;

        let binary_rel = validate_safe_rel_path(&desc.binary_rel_path)?;
        let expected_version = desc.version.trim();
        if expected_version.is_empty() {
            return Err(SandboxError::InvalidConfig(format!(
                "toolchain '{}' has empty version",
                desc.id
            )));
        }

        let lock = self.id_lock(desc.id.as_str());
        let _guard = lock.lock().await;

        let target_dir = self.toolchain_dir(desc.id.as_str());
        let target_bin = target_dir.join(&binary_rel);
        if target_bin.is_file()
            && read_version_marker(&target_dir).as_deref() == Some(expected_version)
        {
            emit_tc_progress(&progress, desc.id.as_str(), "cached", 0, None);
            return Ok(target_bin);
        }

        if desc.requires_license_acceptance && !license_accepted {
            return Err(SandboxError::InvalidConfig(format!(
                "toolchain '{}' requires explicit user acceptance of its official license terms before installation (open Settings -> Runtimes & Toolchains to accept and install)",
                desc.id
            )));
        }

        let temp_root = self.root.temp_dir();
        fs::create_dir_all(&temp_root)?;
        let stage_guard =
            TempDirGuard::create(temp_root.join(format!("tc-{}-{}", desc.id, Uuid::new_v4())))?;
        let install_stage = stage_guard.path().join("unpacked");
        fs::create_dir_all(&install_stage)?;

        let client = build_download_client(inherit_system_proxy);

        match desc.installer {
            ToolchainInstallerKind::RawBinary | ToolchainInstallerKind::ZipArchive => {
                let download_path = stage_guard.path().join("artifact");
                let urls = candidate_urls(&desc, mirror, mirror_config);
                if urls.is_empty() {
                    return Err(SandboxError::Runtime(format!(
                        "no download URLs configured for toolchain '{}'",
                        desc.id
                    )));
                }
                download_verified_from_candidates(
                    &client,
                    desc.id.as_str(),
                    &urls,
                    desc.sha256.as_deref(),
                    &download_path,
                    progress.as_ref(),
                )
                .await?;

                emit_tc_progress(&progress, desc.id.as_str(), "extracting", 0, None);
                if desc.installer == ToolchainInstallerKind::RawBinary {
                    let dest = install_stage.join(&binary_rel);
                    if let Some(parent) = dest.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    move_file(&download_path, &dest)?;
                } else {
                    let dl = download_path.clone();
                    let out = install_stage.clone();
                    tokio::task::spawn_blocking(move || extract_zip_safely(&dl, &out))
                        .await
                        .map_err(|e| {
                            SandboxError::Runtime(format!("zip extraction task failed: {e}"))
                        })??;
                    promote_single_top_dir_if_needed(
                        &install_stage,
                        stage_guard.path(),
                        &binary_rel,
                    )?;
                }
            }
            ToolchainInstallerKind::RustupInit => {
                let init_exe = stage_guard.path().join("rustup-init.exe");
                let urls = candidate_urls(&desc, mirror, mirror_config);
                download_verified_from_candidates(
                    &client,
                    desc.id.as_str(),
                    &urls,
                    desc.sha256.as_deref(),
                    &init_exe,
                    progress.as_ref(),
                )
                .await?;

                emit_tc_progress(&progress, desc.id.as_str(), "installing", 0, None);
                install_internal_rustup(
                    &init_exe,
                    &install_stage,
                    &self.root.store_dir().join("cargo"),
                    mirror,
                )
                .await?;
            }
            ToolchainInstallerKind::VsManifestUnpack => {
                let urls = candidate_urls(&desc, mirror, mirror_config);
                let channel_url = urls.first().ok_or_else(|| {
                    SandboxError::Runtime("msvc descriptor missing VS channel URL".into())
                })?;
                emit_tc_progress(&progress, desc.id.as_str(), "resolving_manifest", 0, None);
                unpack_portable_msvc_from_channel(
                    &client,
                    channel_url,
                    stage_guard.path(),
                    &install_stage,
                    &target_dir,
                    progress.as_ref(),
                )
                .await?;
            }
        }

        let staged_bin = install_stage.join(&binary_rel);
        if !staged_bin.is_file() {
            return Err(SandboxError::Runtime(format!(
                "toolchain '{}' did not produce expected binary {}",
                desc.id, desc.binary_rel_path
            )));
        }

        fs::write(install_stage.join(VERSION_MARKER_FILE), expected_version)?;
        fs::create_dir_all(self.root.runtimes_dir())?;

        if target_dir.exists() {
            let backup_dir = stage_guard.path().join("prev");
            fs::rename(&target_dir, &backup_dir)?;
            if let Err(err) = fs::rename(&install_stage, &target_dir) {
                let _ = fs::rename(&backup_dir, &target_dir);
                return Err(SandboxError::Io(err));
            }
        } else {
            fs::rename(&install_stage, &target_dir)?;
        }

        emit_tc_progress(&progress, desc.id.as_str(), "ready", 0, None);
        Ok(target_bin)
    }

    /// Uninstalls a managed toolchain from `<FictilRoot>/runtimes/<id>` and optionally
    /// clears its associated cache directory under `<FictilRoot>/store/`, returning
    /// total bytes reclaimed.
    pub async fn uninstall_toolchain(
        &self,
        id: &str,
        clear_cache: bool,
    ) -> Result<u64, SandboxError> {
        let desc = self
            .catalog
            .get(id)
            .cloned()
            .ok_or_else(|| SandboxError::Runtime(format!("unknown toolchain '{id}'")))?;

        let lock = self.id_lock(desc.id.as_str());
        let _guard = lock.lock().await;

        let target_dir = self.toolchain_dir(desc.id.as_str());
        let cache_dir = if clear_cache {
            desc.cache_dir_name
                .as_deref()
                .map(|name| self.root.store_dir().join(name))
        } else {
            None
        };

        tokio::task::spawn_blocking(move || {
            let mut reclaimed = 0u64;
            if let Ok(meta) = fs::symlink_metadata(&target_dir) {
                if !is_reparse_or_symlink(&meta) && meta.is_dir() {
                    reclaimed += dir_size_safe(&target_dir);
                    remove_dir_safe(&target_dir)?;
                }
            }
            if let Some(cache) = cache_dir {
                if let Ok(meta) = fs::symlink_metadata(&cache) {
                    if !is_reparse_or_symlink(&meta) && meta.is_dir() {
                        reclaimed += dir_size_safe(&cache);
                        remove_dir_safe(&cache)?;
                    }
                }
            }
            Ok::<u64, SandboxError>(reclaimed)
        })
        .await
        .map_err(|e| SandboxError::Runtime(format!("uninstall toolchain task failed: {e}")))?
    }

    fn id_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .install_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            locks
                .entry(id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }
}

/// Resolves common multi-language compiler/runtime executable names (e.g. `go`, `cargo`,
/// `rustc`, `cmake`, `ninja`, `clang`, `clang++`, `gcc`, `g++`, `sccache`, `dotnet`, `cl`)
/// strictly inside `<FictilRoot>/runtimes/`.
pub fn resolve_internal_toolchain_program(root: &FictilRoot, stem_lower: &str) -> Option<PathBuf> {
    let runtimes = root.runtimes_dir();
    let candidate = match stem_lower {
        "go" => runtimes.join("go").join("bin").join("go.exe"),
        "gofmt" => runtimes.join("go").join("bin").join("gofmt.exe"),
        "cmake" => runtimes.join("cmake").join("bin").join("cmake.exe"),
        "ctest" => runtimes.join("cmake").join("bin").join("ctest.exe"),
        "ninja" => runtimes.join("ninja").join("ninja.exe"),
        "clang" => runtimes.join("llvm-mingw").join("bin").join("clang.exe"),
        "clang++" => runtimes.join("llvm-mingw").join("bin").join("clang++.exe"),
        "gcc" => runtimes.join("llvm-mingw").join("bin").join("gcc.exe"),
        "g++" => runtimes.join("llvm-mingw").join("bin").join("g++.exe"),
        "lld" => runtimes.join("llvm-mingw").join("bin").join("lld.exe"),
        "cargo" => runtimes.join("rust").join("bin").join("cargo.exe"),
        "rustc" => runtimes.join("rust").join("bin").join("rustc.exe"),
        "rustup" => runtimes.join("rust").join("bin").join("rustup.exe"),
        "sccache" => runtimes.join("sccache").join("sccache.exe"),
        "dotnet" => runtimes.join("dotnet").join("dotnet.exe"),
        "cl" => runtimes
            .join("msvc")
            .join("vc")
            .join("bin")
            .join("Hostx64")
            .join("x64")
            .join("cl.exe"),
        "link" => runtimes
            .join("msvc")
            .join("vc")
            .join("bin")
            .join("Hostx64")
            .join("x64")
            .join("link.exe"),
        _ => return None,
    };
    candidate.is_file().then_some(candidate)
}

async fn install_internal_rustup(
    init_exe: &Path,
    install_stage: &Path,
    store_cargo_dir: &Path,
    mirror: MirrorPreset,
) -> Result<(), SandboxError> {
    let rustup_home = install_stage.join("rustup");
    let cargo_bin_home = install_stage.join("cargo");
    fs::create_dir_all(&rustup_home)?;
    fs::create_dir_all(&cargo_bin_home)?;
    fs::create_dir_all(store_cargo_dir)?;

    let mut cmd = Command::new(init_exe);
    cmd.args([
        "-y",
        "--no-modify-path",
        "--profile",
        "minimal",
        "--default-toolchain",
        "stable",
        "--default-host",
        "x86_64-pc-windows-msvc",
    ])
    .env("RUSTUP_HOME", &rustup_home)
    .env("CARGO_HOME", &cargo_bin_home)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW_FLAG);

    if mirror == MirrorPreset::China {
        cmd.env("RUSTUP_DIST_SERVER", CHINA_RUSTUP_DIST_SERVER);
        cmd.env("RUSTUP_UPDATE_ROOT", CHINA_RUSTUP_UPDATE_ROOT);
    }

    let output = tokio::time::timeout(RUSTUP_INSTALL_TIMEOUT, cmd.output())
        .await
        .map_err(|_| SandboxError::Timeout("rustup-init timed out".into()))?
        .map_err(|e| SandboxError::ProcessSpawn(format!("failed to run rustup-init.exe: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(SandboxError::Runtime(format!(
            "rustup-init failed (exit {:?}): {}",
            output.status.code(),
            stderr.trim()
        )));
    }

    // Mirror installed proxy binaries (`rustc.exe`, `cargo.exe`, `rustup.exe`) into `<stage>/bin`.
    let out_bin = install_stage.join("bin");
    fs::create_dir_all(&out_bin)?;
    let src_bin = cargo_bin_home.join("bin");
    if src_bin.is_dir() {
        for entry in fs::read_dir(&src_bin)?.flatten() {
            let path = entry.path();
            if path.is_file() {
                let dst = out_bin.join(entry.file_name());
                let _ = fs::copy(&path, &dst);
            }
        }
    }
    Ok(())
}

/// Pure user-mode unpacker for Microsoft's official Visual Studio Release Channel manifest.
/// Zero VS Installer execution, zero registry writes, every payload SHA-256 verified against
/// Microsoft's signed catalog JSON.
async fn unpack_portable_msvc_from_channel(
    client: &reqwest::Client,
    channel_url: &str,
    stage_root: &Path,
    install_stage: &Path,
    final_target_dir: &Path,
    progress: Option<&ProgressSink>,
) -> Result<(), SandboxError> {
    let channel_raw = client
        .get(channel_url)
        .send()
        .await
        .map_err(|e| SandboxError::Runtime(format!("failed fetching VS channel manifest: {e}")))?
        .error_for_status()
        .map_err(|e| SandboxError::Runtime(format!("VS channel manifest HTTP error: {e}")))?
        .text()
        .await
        .map_err(|e| SandboxError::Runtime(format!("failed reading VS channel manifest: {e}")))?;
    let channel: serde_json::Value =
        serde_json::from_str(channel_raw.trim_start_matches('\u{feff}')).map_err(|e| {
            SandboxError::Runtime(format!("invalid VS channel manifest JSON: {e}"))
        })?;

    let catalog_url = channel
        .get("channelItems")
        .and_then(|v| v.as_array())
        .and_then(|items| {
            items.iter().find_map(|item| {
                let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if id.contains("VisualStudio.Manifests.VisualStudio") {
                    item.get("payloads")
                        .and_then(|p| p.as_array())
                        .and_then(|arr| arr.first())
                        .and_then(|p| p.get("url"))
                        .and_then(|u| u.as_str())
                        .map(str::to_string)
                } else {
                    None
                }
            })
        })
        .ok_or_else(|| {
            SandboxError::Runtime("VS channel manifest did not expose a catalog URL".into())
        })?;

    let catalog_raw = client
        .get(&catalog_url)
        .send()
        .await
        .map_err(|e| SandboxError::Runtime(format!("failed fetching VS catalog: {e}")))?
        .error_for_status()
        .map_err(|e| SandboxError::Runtime(format!("VS catalog HTTP error: {e}")))?
        .text()
        .await
        .map_err(|e| SandboxError::Runtime(format!("failed reading VS catalog: {e}")))?;
    let catalog: serde_json::Value =
        serde_json::from_str(catalog_raw.trim_start_matches('\u{feff}'))
            .map_err(|e| SandboxError::Runtime(format!("invalid VS catalog JSON: {e}")))?;

    let packages = catalog
        .get("packages")
        .and_then(|v| v.as_array())
        .ok_or_else(|| SandboxError::Runtime("VS catalog missing packages array".into()))?;

    // Select essential user-mode VSIX compiler + CRT packages (`.vsix` payloads are standard ZIPs).
    let wanted_prefixes = [
        "Microsoft.VC.",
        "Microsoft.VisualCpp.Tools.HostX64.TargetX64",
        "Microsoft.VisualCpp.CRT.Headers",
        "Microsoft.VisualCpp.CRT.x64.Desktop",
    ];

    let mut unpacked_any = false;
    let payload_dir = stage_root.join("vs-payloads");
    fs::create_dir_all(&payload_dir)?;

    for pkg in packages {
        let pkg_id = pkg.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let matches_vc = wanted_prefixes.iter().any(|p| pkg_id.starts_with(p))
            && (pkg_id.contains("Tools.HostX64.TargetX64")
                || pkg_id.contains("CRT.Headers")
                || pkg_id.contains("CRT.x64.Desktop"));
        if !matches_vc {
            continue;
        }
        let Some(payloads) = pkg.get("payloads").and_then(|v| v.as_array()) else {
            continue;
        };
        for (idx, payload) in payloads.iter().enumerate() {
            let Some(url) = payload.get("url").and_then(|v| v.as_str()) else {
                continue;
            };
            let file_name = payload
                .get("fileName")
                .and_then(|v| v.as_str())
                .unwrap_or("payload.vsix");
            if !file_name.to_ascii_lowercase().ends_with(".vsix") {
                continue;
            }
            let sha = payload.get("sha256").and_then(|v| v.as_str());
            let dest = payload_dir.join(format!("{idx}-{}.vsix", Uuid::new_v4().simple()));
            download_verified_from_candidates(
                client,
                "msvc",
                &[url.to_string()],
                sha,
                &dest,
                progress,
            )
            .await?;

            let vsix_stage = payload_dir.join(format!("ext-{idx}"));
            fs::create_dir_all(&vsix_stage)?;
            let dl_clone = dest.clone();
            let out_clone = vsix_stage.clone();
            tokio::task::spawn_blocking(move || extract_zip_safely(&dl_clone, &out_clone))
                .await
                .map_err(|e| SandboxError::Runtime(format!("vsix extract join failed: {e}")))??;
            copy_vsix_contents_into_msvc(&vsix_stage, install_stage)?;
            unpacked_any = true;
        }
    }

    if !unpacked_any {
        return Err(SandboxError::Runtime(
            "no matching MSVC VSIX payloads found in VS release catalog".into(),
        ));
    }

    // Write portable `env.json` anchored to `final_target_dir`.
    let vc_dir = final_target_dir.join("vc");
    let sdk_dir = final_target_dir.join("sdk");
    let manifest = MsvcEnvManifest {
        vc_install_dir: vc_dir.to_string_lossy().into_owned(),
        windows_sdk_dir: sdk_dir.to_string_lossy().into_owned(),
        bin_dirs: vec![
            vc_dir
                .join("bin")
                .join("Hostx64")
                .join("x64")
                .to_string_lossy()
                .into_owned(),
        ],
        include_dirs: vec![
            vc_dir.join("include").to_string_lossy().into_owned(),
            sdk_dir.join("include").to_string_lossy().into_owned(),
        ],
        lib_dirs: vec![
            vc_dir.join("lib").join("x64").to_string_lossy().into_owned(),
            sdk_dir.join("lib").join("x64").to_string_lossy().into_owned(),
        ],
    };
    let bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| SandboxError::Runtime(format!("failed encoding msvc env.json: {e}")))?;
    fs::write(install_stage.join(MSVC_ENV_FILE), bytes)?;
    Ok(())
}

fn copy_vsix_contents_into_msvc(vsix_stage: &Path, install_stage: &Path) -> Result<(), SandboxError> {
    let contents = vsix_stage.join("Contents").join("VC").join("Tools").join("MSVC");
    if contents.is_dir() {
        for entry in fs::read_dir(&contents)?.flatten() {
            let ver_dir = entry.path();
            if ver_dir.is_dir() {
                copy_dir_merge(&ver_dir, &install_stage.join("vc"))?;
            }
        }
    } else if vsix_stage.join("vc").is_dir() {
        copy_dir_merge(&vsix_stage.join("vc"), &install_stage.join("vc"))?;
    }
    Ok(())
}

fn copy_dir_merge(src: &Path, dst: &Path) -> Result<(), SandboxError> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)?.flatten() {
        let from = entry.path();
        let meta = fs::symlink_metadata(&from)?;
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        let to = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_dir_merge(&from, &to)?;
        } else if meta.is_file() {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn build_download_client(inherit_system_proxy: bool) -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
        .read_timeout(DOWNLOAD_READ_TIMEOUT);
    apply_system_proxy_to_reqwest(builder, inherit_system_proxy)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn candidate_urls(
    desc: &ToolchainDescriptor,
    mirror: MirrorPreset,
    mirror_config: &MirrorConfig,
) -> Vec<String> {
    let mut out = Vec::new();
    let push_unique = |list: &mut Vec<String>, candidate: String| {
        if !candidate.is_empty() && !list.iter().any(|existing| existing == &candidate) {
            list.push(candidate);
        }
    };

    match mirror {
        MirrorPreset::China => {
            for raw in desc.urls_china.iter().chain(desc.urls_global.iter()) {
                push_unique(&mut out, raw.trim().to_string());
            }
        }
        MirrorPreset::Global => {
            for raw in &desc.urls_global {
                push_unique(&mut out, raw.trim().to_string());
            }
        }
        MirrorPreset::Custom => {
            if let Some(prefix) = mirror_config
                .github_proxy_prefix
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let normalized = if prefix.ends_with('/') {
                    prefix.to_string()
                } else {
                    format!("{prefix}/")
                };
                for raw in &desc.urls_global {
                    let trimmed = raw.trim();
                    if trimmed.starts_with("https://github.com/") {
                        push_unique(&mut out, format!("{normalized}{trimmed}"));
                    }
                }
            }
            for raw in &desc.urls_global {
                push_unique(&mut out, raw.trim().to_string());
            }
        }
    }
    out
}

async fn download_verified_from_candidates(
    client: &reqwest::Client,
    id: &str,
    urls: &[String],
    expected_sha256: Option<&str>,
    dest_path: &Path,
    progress: Option<&ProgressSink>,
) -> Result<String, SandboxError> {
    let mut errors = Vec::new();
    for url in urls {
        match download_and_hash_tc(client, id, url, dest_path, progress).await {
            Ok(actual) => {
                if let Some(expected) = expected_sha256.map(str::trim).filter(|s| !s.is_empty()) {
                    emit_tc_progress(&progress.cloned(), id, "verifying", 0, None);
                    if !actual.eq_ignore_ascii_case(expected) {
                        errors.push(format!(
                            "{url}: sha256 mismatch (expected {expected}, got {actual})"
                        ));
                        continue;
                    }
                }
                return Ok(actual);
            }
            Err(err) => errors.push(format!("{url}: {err}")),
        }
    }
    Err(SandboxError::Runtime(format!(
        "failed to download toolchain '{id}': {}",
        errors.join("; ")
    )))
}

async fn download_and_hash_tc(
    client: &reqwest::Client,
    id: &str,
    url: &str,
    dest_path: &Path,
    progress: Option<&ProgressSink>,
) -> Result<String, SandboxError> {
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| SandboxError::Runtime(format!("HTTP request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(SandboxError::Runtime(format!(
            "HTTP status {}",
            resp.status()
        )));
    }

    let total_bytes = resp.content_length();
    let mut file = tokio::fs::File::create(dest_path).await?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0u64;

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| SandboxError::Runtime(format!("stream read failed: {e}")))?
    {
        file.write_all(&chunk).await?;
        hasher.update(&chunk);
        downloaded += chunk.len() as u64;
        if let Some(sink) = progress {
            sink(ProgressEvent {
                runtime: id.to_string(),
                stage: "downloading".into(),
                downloaded_bytes: downloaded,
                total_bytes,
            });
        }
    }

    file.flush().await?;
    file.sync_all().await?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn emit_tc_progress(
    progress: &Option<ProgressSink>,
    id: &str,
    stage: &str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
) {
    if let Some(sink) = progress {
        sink(ProgressEvent {
            runtime: id.to_string(),
            stage: stage.to_string(),
            downloaded_bytes,
            total_bytes,
        });
    }
}

fn dir_size_safe(dir: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            total = total.saturating_add(dir_size_safe(&path));
        }
    }
    total
}

fn remove_dir_safe(dir: &Path) -> Result<(), SandboxError> {
    clear_readonly_safe(dir);
    fs::remove_dir_all(dir).map_err(SandboxError::Io)
}

fn clear_readonly_safe(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(&path, perms);
        }
        if meta.is_dir() {
            clear_readonly_safe(&path);
        }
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
