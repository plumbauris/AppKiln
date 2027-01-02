pub mod autostart;
pub mod disk_saver;
pub mod icon;
pub mod pe_inspect;
pub mod shortcut;
pub mod updater;

pub use autostart::{
    format_autostart_command, get_autostart_command_in_subkey, get_autostart_in_subkey,
    is_user_autostart_enabled, restore_autostart_command_in_subkey, set_autostart_in_subkey,
    set_user_autostart, AUTOSTART_RUN_SUBKEY, AUTOSTART_VALUE_NAME,
};
pub use disk_saver::{
    inspect_storage_usage, prune_disk_saver, AppStorageEntry, DiskSaverReport, StorageBreakdown,
};
pub use icon::{ensure_app_icon, is_generated_fallback_icon, AppIconResult, IconSource};
pub use pe_inspect::{
    extract_pe_icon_bytes, extract_pe_icon_to_ico, inspect_pe_file, PeMetadata, PeSignatureStatus,
    PeSubsystem,
};
pub use shortcut::{
    create_app_shortcuts, read_shortcut_info, remove_shortcuts, sanitize_shortcut_stem,
    ShortcutMetadata, ShortcutOptions, ShortcutRequest, ShortcutRoots,
};
pub use updater::{
    build_installer_command_line, build_installer_download_urls, check_github_releases,
    download_and_verify_installer, load_verified_cached_installer, parse_sha256sums_for_asset,
    updates_root_dir, verify_and_launch_installer, verify_downloaded_installer_on_disk, AppSemVer,
    ChecksumStatus, DownloadedUpdateRecord, InstallerAssetInfo, ReleaseCandidate,
    UpdateCheckOutcome, UpdateDownloadProgress, UpdateSourceConfig, DEFAULT_GITHUB_REPO_NAME,
    DEFAULT_GITHUB_REPO_OWNER, DEFAULT_RELEASES_API_URL,
};

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum HostError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid app id: {0}")]
    InvalidAppId(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("icon error: {0}")]
    Icon(String),
    #[error("shortcut error: {0}")]
    Shortcut(String),
    #[error("win32 com error: {0}")]
    Com(#[from] windows::core::Error),
    #[error("registry error: {0}")]
    Registry(String),
    #[error("path escapes allowed root or uses reparse point: {0}")]
    PathEscape(PathBuf),
    #[error("disk saver error: {0}")]
    DiskSaver(String),
    #[error("update error: {0}")]
    Update(String),
}

pub(crate) fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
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

pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("fictil-host-file");
    let tmp_path = path.with_file_name(format!("{file_name}.tmp.{}.{stamp}", std::process::id()));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(())
}
