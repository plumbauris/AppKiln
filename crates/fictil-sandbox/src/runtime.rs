use crate::driver::{ProgressEvent, ProgressSink, SandboxError};
use crate::env::apply_system_proxy_to_reqwest;
use fictil_core::{FictilRoot, MirrorConfig, MirrorPreset};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;
use zip::ZipArchive;

const VERSION_MARKER_FILE: &str = ".version";
const HARDLINK_PROBE_PAYLOAD: &[u8] = b"fictil-hardlink-probe";
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeKind {
    Uv,
    Node,
    Pnpm,
    MinGit,
}

impl RuntimeKind {
    pub fn as_str(self) -> &'static str {
        self.dir_name()
    }

    pub fn dir_name(self) -> &'static str {
        match self {
            Self::Uv => "uv",
            Self::Node => "node",
            Self::Pnpm => "pnpm",
            Self::MinGit => "git",
        }
    }
}

impl fmt::Display for RuntimeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveType {
    RawBinary,
    Zip,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeAsset {
    pub kind: RuntimeKind,
    pub version: String,
    pub urls_global: Vec<String>,
    pub urls_china: Vec<String>,
    pub sha256: String,
    pub archive_type: ArchiveType,
    pub binary_rel_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeStatus {
    pub kind: RuntimeKind,
    pub version: String,
    pub installed: bool,
    pub installed_version: Option<String>,
    pub binary_path: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct RuntimeCatalog {
    assets: Vec<RuntimeAsset>,
}

impl RuntimeCatalog {
    pub fn from_assets(assets: Vec<RuntimeAsset>) -> Self {
        Self { assets }
    }

    /// Returns the default Windows x64 runtime catalog with verified upstream SHA-256 digests.
    ///
    /// Verification sources (checked 2026-12-29 / 2027-01-01):
    /// - uv 0.9.0:
    ///   - https://github.com/astral-sh/uv/releases/download/0.9.0/uv-x86_64-pc-windows-msvc.zip.sha256
    ///   - https://api.github.com/repos/astral-sh/uv/releases/tags/0.9.0 (asset digest)
    ///   - Also cross-checked by hashing the downloaded archive.
    /// - node 26.15.1 (Lithium LTS):
    ///   - https://nodejs.org/dist/v26.15.1/SHASUMS256.txt
    ///   - https://npmmirror.com/mirrors/node/v26.15.1/node-v26.15.1-win-x64.zip (200 OK)
    /// - pnpm 12.31.0:
    ///   - https://api.github.com/repos/pnpm/pnpm/releases/tags/v12.31.0 (asset digest)
    ///   - Cross-checked by local SHA-256 hash of downloaded `pnpm-win32-x64.zip` (27,381,207 bytes).
    /// - MinGit 2.48.1:
    ///   - https://api.github.com/repos/git-for-windows/git/releases/tags/v2.48.1.windows.1 (release body SHA-256 table)
    ///   - Also cross-checked by hashing the downloaded archive.
    pub fn default_windows_x64() -> Self {
        Self {
            assets: vec![
                RuntimeAsset {
                    kind: RuntimeKind::Uv,
                    version: "0.9.0".into(),
                    urls_global: vec![
                        "https://github.com/astral-sh/uv/releases/download/0.9.0/uv-x86_64-pc-windows-msvc.zip".into(),
                    ],
                    urls_china: vec![],
                    sha256: "4bad2c47dafb52ad774072fb7a260e5c9f3dbf73441658db1128eb2aec5818eb".into(),
                    archive_type: ArchiveType::Zip,
                    binary_rel_path: "uv.exe".into(),
                },
                RuntimeAsset {
                    kind: RuntimeKind::Node,
                    version: "26.15.1".into(),
                    urls_global: vec![
                        "https://nodejs.org/dist/v26.15.1/node-v26.15.1-win-x64.zip".into(),
                    ],
                    urls_china: vec![
                        "https://npmmirror.com/mirrors/node/v26.15.1/node-v26.15.1-win-x64.zip".into(),
                    ],
                    sha256: "d2547f11d5f9b9d227c73ae32ce7c47ea9acfdf1fe77421268909c5e0c37de1e".into(),
                    archive_type: ArchiveType::Zip,
                    binary_rel_path: "node.exe".into(),
                },
                RuntimeAsset {
                    kind: RuntimeKind::Pnpm,
                    version: "12.31.0".into(),
                    urls_global: vec![
                        "https://github.com/pnpm/pnpm/releases/download/v12.31.0/pnpm-win32-x64.zip".into(),
                    ],
                    urls_china: vec![],
                    sha256: "2ea653d3624705a915eb0e3b142909c54fd0fd49ab0398e3e5fff78f464bff31".into(),
                    archive_type: ArchiveType::Zip,
                    binary_rel_path: "pnpm.exe".into(),
                },
                RuntimeAsset {
                    kind: RuntimeKind::MinGit,
                    version: "2.48.1".into(),
                    urls_global: vec![
                        "https://github.com/git-for-windows/git/releases/download/v2.48.1.windows.1/MinGit-2.48.1-64-bit.zip".into(),
                    ],
                    urls_china: vec![
                        "https://npmmirror.com/mirrors/git-for-windows/v2.48.1.windows.1/MinGit-2.48.1-64-bit.zip".into(),
                    ],
                    sha256: "11e8f462726827acccc7ecdad541f2544cbe5506d70fef4fa1ffac7c16288709".into(),
                    archive_type: ArchiveType::Zip,
                    binary_rel_path: "cmd/git.exe".into(),
                },
            ],
        }
    }

    pub fn get(&self, kind: RuntimeKind) -> Option<&RuntimeAsset> {
        self.assets.iter().find(|a| a.kind == kind)
    }

    pub fn assets(&self) -> &[RuntimeAsset] {
        &self.assets
    }
}

#[derive(Clone)]
pub struct RuntimeManager {
    root: FictilRoot,
    catalog: RuntimeCatalog,
    install_locks: Arc<Mutex<HashMap<RuntimeKind, Arc<tokio::sync::Mutex<()>>>>>,
}

impl RuntimeManager {
    pub fn new(root: FictilRoot, catalog: RuntimeCatalog) -> Self {
        Self {
            root,
            catalog,
            install_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn has_asset(&self, kind: RuntimeKind) -> bool {
        self.catalog.get(kind).is_some()
    }

    fn build_download_client(inherit_system_proxy: bool) -> reqwest::Client {
        let builder = reqwest::Client::builder()
            .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
            .read_timeout(DOWNLOAD_READ_TIMEOUT);
        apply_system_proxy_to_reqwest(builder, inherit_system_proxy)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    }

    /// Returns the installed binary path for `kind` if it is present on disk
    /// with a `.version` marker matching the catalog version.
    pub fn resolve_installed(&self, kind: RuntimeKind) -> Option<PathBuf> {
        let asset = self.catalog.get(kind)?;
        let expected_version = asset.version.trim();
        if expected_version.is_empty() {
            return None;
        }
        let rel = validate_safe_rel_path(&asset.binary_rel_path).ok()?;
        let target_dir = self.runtime_dir(kind);
        let binary_path = target_dir.join(rel);
        (binary_path.is_file()
            && read_version_marker(&target_dir).as_deref() == Some(expected_version))
        .then_some(binary_path)
    }

    pub fn status_all(&self) -> Vec<RuntimeStatus> {
        self.catalog
            .assets()
            .iter()
            .map(|asset| {
                let target_dir = self.runtime_dir(asset.kind);
                let rel_ok = validate_safe_rel_path(&asset.binary_rel_path).ok();
                let binary_path = match rel_ok {
                    Some(ref rel) => target_dir.join(rel),
                    None => target_dir.join(&asset.binary_rel_path),
                };
                let installed_version = read_version_marker(&target_dir);
                let installed = rel_ok.is_some()
                    && binary_path.is_file()
                    && installed_version.as_deref() == Some(asset.version.trim());
                RuntimeStatus {
                    kind: asset.kind,
                    version: asset.version.clone(),
                    installed,
                    installed_version,
                    binary_path,
                }
            })
            .collect()
    }

    /// Ensures the requested runtime is present under `<FictilRoot>/runtimes/<kind>/`
    /// with a matching `.version` marker, downloading and verifying SHA256 if absent.
    pub async fn ensure_runtime(
        &self,
        kind: RuntimeKind,
        mirror: MirrorPreset,
        progress: Option<ProgressSink>,
    ) -> Result<PathBuf, SandboxError> {
        self.ensure_runtime_with_config(kind, mirror, &MirrorConfig::default(), progress)
            .await
    }

    /// Like `ensure_runtime`, also honoring `mirror_config.github_proxy_prefix`
    /// when `mirror` is `MirrorPreset::Custom`.
    pub async fn ensure_runtime_with_config(
        &self,
        kind: RuntimeKind,
        mirror: MirrorPreset,
        mirror_config: &MirrorConfig,
        progress: Option<ProgressSink>,
    ) -> Result<PathBuf, SandboxError> {
        self.ensure_runtime_with_options(kind, mirror, mirror_config, true, progress)
            .await
    }

    /// Like `ensure_runtime_with_config`, also controlling whether runtime
    /// archive downloads inherit Windows WinINET system proxy settings.
    pub async fn ensure_runtime_with_options(
        &self,
        kind: RuntimeKind,
        mirror: MirrorPreset,
        mirror_config: &MirrorConfig,
        inherit_system_proxy: bool,
        progress: Option<ProgressSink>,
    ) -> Result<PathBuf, SandboxError> {
        let asset = self
            .catalog
            .get(kind)
            .cloned()
            .ok_or_else(|| SandboxError::Runtime(format!("runtime {kind} not in catalog")))?;

        let binary_rel = validate_safe_rel_path(&asset.binary_rel_path)?;
        let expected_version = asset.version.trim();
        if expected_version.is_empty() {
            return Err(SandboxError::InvalidConfig(format!(
                "runtime {kind} has empty version"
            )));
        }

        let lock = self.kind_lock(kind);
        let _guard = lock.lock().await;

        let target_dir = self.runtime_dir(kind);
        let target_bin = target_dir.join(&binary_rel);
        if target_bin.is_file()
            && read_version_marker(&target_dir).as_deref() == Some(expected_version)
        {
            emit_progress(&progress, kind, "cached", 0, None);
            return Ok(target_bin);
        }

        let expected_sha256 = validate_sha256_hex(&asset.sha256, kind)?;
        let urls = candidate_urls_with_config(&asset, mirror, mirror_config);
        if urls.is_empty() {
            return Err(SandboxError::Runtime(format!(
                "no download URLs configured for runtime {kind}"
            )));
        }

        let temp_root = self.root.temp_dir();
        fs::create_dir_all(&temp_root)?;
        let stage_guard = TempDirGuard::create(temp_root.join(format!("dl-{}", Uuid::new_v4())))?;
        let download_path = stage_guard.path().join("artifact");

        let client = Self::build_download_client(inherit_system_proxy);
        let mut errors = Vec::new();
        let mut verified = false;
        for url in &urls {
            match download_and_hash(&client, kind, url, &download_path, progress.as_ref()).await {
                Ok(actual_sha256) => {
                    emit_progress(&progress, kind, "verifying", 0, None);
                    if actual_sha256.eq_ignore_ascii_case(expected_sha256) {
                        verified = true;
                        break;
                    }
                    errors.push(format!(
                        "{url}: sha256 mismatch (expected {expected_sha256}, got {actual_sha256})"
                    ));
                }
                Err(err) => {
                    errors.push(format!("{url}: {err}"));
                }
            }
        }

        if !verified {
            return Err(SandboxError::Runtime(format!(
                "failed to download verified runtime {kind} ({expected_version}): {}",
                errors.join("; ")
            )));
        }

        let install_stage = stage_guard.path().join("unpacked");
        fs::create_dir_all(&install_stage)?;
        emit_progress(&progress, kind, "extracting", 0, None);

        match asset.archive_type {
            ArchiveType::RawBinary => {
                let dest = install_stage.join(&binary_rel);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                move_file(&download_path, &dest)?;
            }
            ArchiveType::Zip => {
                let dl = download_path.clone();
                let out = install_stage.clone();
                tokio::task::spawn_blocking(move || extract_zip_safely(&dl, &out))
                    .await
                    .map_err(|e| {
                        SandboxError::Runtime(format!("zip extraction task failed: {e}"))
                    })??;
                promote_single_top_dir_if_needed(&install_stage, stage_guard.path(), &binary_rel)?;
            }
        }

        let staged_bin = install_stage.join(&binary_rel);
        if !staged_bin.is_file() {
            return Err(SandboxError::Runtime(format!(
                "runtime {kind} archive did not contain expected binary {}",
                asset.binary_rel_path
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

        emit_progress(&progress, kind, "ready", 0, None);
        Ok(target_bin)
    }

    fn runtime_dir(&self, kind: RuntimeKind) -> PathBuf {
        self.root.runtimes_dir().join(kind.dir_name())
    }

    fn kind_lock(&self, kind: RuntimeKind) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .install_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            locks
                .entry(kind)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }
}

/// Probes admin-free NTFS hardlink creation between `store_dir` and `sandbox_dir`,
/// cleaning up both temporary probe files even when an error occurs.
pub fn verify_same_volume_hardlink(
    store_dir: &Path,
    sandbox_dir: &Path,
) -> Result<(), SandboxError> {
    let token = Uuid::new_v4();
    let src_probe = store_dir.join(format!(".fictil-hl-src-{token}"));
    let dst_probe = sandbox_dir.join(format!(".fictil-hl-dst-{token}"));
    let _cleanup = ProbeFilesGuard {
        src: src_probe.clone(),
        dst: dst_probe.clone(),
    };

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&src_probe)
        .map_err(|e| {
            SandboxError::Runtime(format!(
                "failed to create hardlink probe in {}: {e}",
                store_dir.display()
            ))
        })?;
    file.write_all(HARDLINK_PROBE_PAYLOAD)?;
    file.sync_all()?;
    drop(file);

    fs::hard_link(&src_probe, &dst_probe).map_err(|e| {
        SandboxError::Runtime(format!(
            "same-volume NTFS hardlink probe failed between {} and {}: {e}",
            store_dir.display(),
            sandbox_dir.display()
        ))
    })?;

    if !src_probe.is_file() || !dst_probe.is_file() {
        return Err(SandboxError::Runtime(
            "hardlink probe succeeded but probe files were not visible".into(),
        ));
    }
    let read_back = fs::read(&dst_probe)?;
    if read_back != HARDLINK_PROBE_PAYLOAD {
        return Err(SandboxError::Runtime(
            "hardlink probe content verification mismatch".into(),
        ));
    }
    Ok(())
}

pub(crate) struct TempDirGuard(PathBuf);

impl TempDirGuard {
    pub(crate) fn create(path: PathBuf) -> Result<Self, io::Error> {
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ProbeFilesGuard {
    src: PathBuf,
    dst: PathBuf,
}

impl Drop for ProbeFilesGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.dst);
        let _ = fs::remove_file(&self.src);
    }
}

fn emit_progress(
    progress: &Option<ProgressSink>,
    kind: RuntimeKind,
    stage: &str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
) {
    if let Some(sink) = progress {
        sink(ProgressEvent {
            runtime: kind.to_string(),
            stage: stage.into(),
            downloaded_bytes,
            total_bytes,
        });
    }
}

pub(crate) fn read_version_marker(target_dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(target_dir.join(VERSION_MARKER_FILE)).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(test)]
fn candidate_urls(asset: &RuntimeAsset, mirror: MirrorPreset) -> Vec<String> {
    candidate_urls_with_config(asset, mirror, &MirrorConfig::default())
}

fn candidate_urls_with_config(
    asset: &RuntimeAsset,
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
            for raw in asset.urls_china.iter().chain(asset.urls_global.iter()) {
                push_unique(&mut out, raw.trim().to_string());
            }
        }
        MirrorPreset::Global => {
            for raw in &asset.urls_global {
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
                for raw in &asset.urls_global {
                    let trimmed = raw.trim();
                    if trimmed.starts_with("https://github.com/") {
                        push_unique(&mut out, format!("{normalized}{trimmed}"));
                    }
                }
            }
            for raw in &asset.urls_global {
                push_unique(&mut out, raw.trim().to_string());
            }
        }
    }

    out
}

fn validate_sha256_hex(raw: &str, kind: RuntimeKind) -> Result<&str, SandboxError> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(SandboxError::InvalidConfig(format!(
            "runtime {kind} requires a 64-character hex sha256 digest"
        )));
    }
    Ok(trimmed)
}

pub(crate) fn validate_safe_rel_path(raw: &str) -> Result<PathBuf, SandboxError> {
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(SandboxError::InvalidConfig(format!(
            "invalid runtime binary_rel_path: {raw:?}"
        )));
    }
    let path = Path::new(raw);
    let mut has_normal = false;
    for comp in path.components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(SandboxError::InvalidConfig(format!(
                    "runtime binary_rel_path must stay relative without traversal: {raw:?}"
                )));
            }
        }
    }
    if !has_normal {
        return Err(SandboxError::InvalidConfig(format!(
            "runtime binary_rel_path must name a file: {raw:?}"
        )));
    }
    Ok(path.to_path_buf())
}

async fn download_and_hash(
    client: &reqwest::Client,
    kind: RuntimeKind,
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
    let mut downloaded: u64 = 0;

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
                runtime: kind.to_string(),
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

pub(crate) fn move_file(src: &Path, dst: &Path) -> Result<(), SandboxError> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    fs::copy(src, dst)?;
    fs::remove_file(src)?;
    Ok(())
}

pub(crate) fn extract_zip_safely(zip_path: &Path, out_dir: &Path) -> Result<(), SandboxError> {
    let file = File::open(zip_path)?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| SandboxError::Runtime(format!("failed to open zip archive: {e}")))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| SandboxError::Runtime(format!("failed to read zip entry {i}: {e}")))?;
        let Some(rel_path) = entry.enclosed_name() else {
            return Err(SandboxError::Runtime(format!(
                "rejected unsafe zip entry (path traversal): {}",
                entry.name()
            )));
        };
        if entry.is_symlink() {
            return Err(SandboxError::Runtime(format!(
                "rejected symlink zip entry: {}",
                entry.name()
            )));
        }
        let dest = out_dir.join(rel_path);
        if entry.is_dir() {
            fs::create_dir_all(&dest)?;
        } else {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = File::create(&dest)?;
            io::copy(&mut entry, &mut out_file)?;
        }
    }

    Ok(())
}

pub(crate) fn promote_single_top_dir_if_needed(
    install_stage: &Path,
    stage_root: &Path,
    binary_rel: &Path,
) -> Result<(), SandboxError> {
    if install_stage.join(binary_rel).is_file() {
        return Ok(());
    }

    let mut entries = fs::read_dir(install_stage)?.collect::<Result<Vec<_>, io::Error>>()?;
    if entries.len() != 1 {
        return Ok(());
    }
    let only = entries.pop().expect("len checked == 1");
    if !only.file_type()?.is_dir() {
        return Ok(());
    }
    let wrapper_dir = only.path();
    if !wrapper_dir.join(binary_rel).is_file() {
        return Ok(());
    }

    // Move wrapper aside so child entries can never collide with the wrapper directory name.
    let moved_wrapper = stage_root.join(format!("flatten-{}", Uuid::new_v4()));
    fs::rename(&wrapper_dir, &moved_wrapper)?;
    for child in fs::read_dir(&moved_wrapper)? {
        let child = child?;
        fs::rename(child.path(), install_stage.join(child.file_name()))?;
    }
    let _ = fs::remove_dir(&moved_wrapper);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_and_deduplicates_candidate_urls_by_mirror_preset() {
        let asset = RuntimeAsset {
            kind: RuntimeKind::Node,
            version: "22.14.0".into(),
            urls_global: vec![
                "https://global.example/a".into(),
                "https://shared.example/b".into(),
            ],
            urls_china: vec![
                "https://shared.example/b".into(),
                "https://china.example/c".into(),
                "   ".into(),
            ],
            sha256: "a".repeat(64),
            archive_type: ArchiveType::Zip,
            binary_rel_path: "node.exe".into(),
        };

        assert_eq!(
            candidate_urls(&asset, MirrorPreset::China),
            vec![
                "https://shared.example/b",
                "https://china.example/c",
                "https://global.example/a",
            ]
        );
        assert_eq!(
            candidate_urls(&asset, MirrorPreset::Global),
            vec!["https://global.example/a", "https://shared.example/b"]
        );

        let gh_asset = RuntimeAsset {
            kind: RuntimeKind::Uv,
            version: "0.9.0".into(),
            urls_global: vec![
                "https://other.example/uv.zip".into(),
                "https://github.com/astral-sh/uv/releases/download/0.9.0/uv.zip".into(),
            ],
            urls_china: vec![],
            sha256: "a".repeat(64),
            archive_type: ArchiveType::Zip,
            binary_rel_path: "uv.exe".into(),
        };
        let cfg = MirrorConfig {
            github_proxy_prefix: Some("https://proxy.example".into()),
            ..MirrorConfig::default()
        };
        assert_eq!(
            candidate_urls_with_config(&gh_asset, MirrorPreset::Custom, &cfg),
            vec![
                "https://proxy.example/https://github.com/astral-sh/uv/releases/download/0.9.0/uv.zip",
                "https://other.example/uv.zip",
                "https://github.com/astral-sh/uv/releases/download/0.9.0/uv.zip",
            ]
        );
        let blank_cfg = MirrorConfig {
            github_proxy_prefix: Some("   ".into()),
            ..MirrorConfig::default()
        };
        assert_eq!(
            candidate_urls_with_config(&gh_asset, MirrorPreset::Custom, &blank_cfg),
            vec![
                "https://other.example/uv.zip",
                "https://github.com/astral-sh/uv/releases/download/0.9.0/uv.zip",
            ]
        );
    }

    #[test]
    fn rejects_invalid_binary_rel_paths_and_sha256() {
        assert!(validate_safe_rel_path("../uv.exe").is_err());
        assert!(validate_safe_rel_path(r"C:\uv.exe").is_err());
        assert!(validate_safe_rel_path("").is_err());
        assert!(validate_safe_rel_path(".").is_err());
        assert!(validate_safe_rel_path("cmd/git.exe").is_ok());

        assert!(validate_sha256_hex("", RuntimeKind::Uv).is_err());
        assert!(validate_sha256_hex("zzzz", RuntimeKind::Uv).is_err());
        assert!(validate_sha256_hex(&"0".repeat(64), RuntimeKind::Uv).is_ok());
    }
}
