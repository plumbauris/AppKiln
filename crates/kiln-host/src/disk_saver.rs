use crate::{is_reparse_or_symlink, HostError};
use kiln_core::{KilnRoot, Settings};
use kiln_sandbox::{RuntimeKind, RuntimeManager};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const PRUNE_TIMEOUT: Duration = Duration::from_secs(120);
const PRUNE_POLL_INTERVAL: Duration = Duration::from_millis(50);

const HOST_SYSTEM_VARS: &[&str] = &[
    "SystemRoot",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "OS",
    "SYSTEMDRIVE",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppStorageEntry {
    pub app_id: String,
    pub total_bytes: u64,
    pub temp_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageBreakdown {
    pub total_bytes: u64,
    pub pnpm_store_bytes: u64,
    pub uv_cache_bytes: u64,
    pub uv_python_bytes: u64,
    pub runtimes_bytes: u64,
    pub sandboxes_total_bytes: u64,
    pub temp_bytes: u64,
    pub per_app_bytes: Vec<AppStorageEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskSaverReport {
    pub reclaimed_bytes: u64,
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub pnpm_pruned: bool,
    pub uv_pruned: bool,
    pub temp_cleaned_bytes: u64,
    pub warnings: Vec<String>,
}

/// Computes disk usage under `KilnRoot`, skipping symlinks and NTFS junctions.
pub fn inspect_storage_usage(root: &KilnRoot) -> Result<StorageBreakdown, HostError> {
    let store_dir = root.store_dir();
    let pnpm_store_bytes = dir_size_no_follow(&store_dir.join("pnpm-store"));
    let uv_cache_bytes = dir_size_no_follow(&store_dir.join("uv-cache"));
    let uv_python_bytes = dir_size_no_follow(&store_dir.join("uv-python"));
    let runtimes_bytes = dir_size_no_follow(&root.runtimes_dir());
    let root_temp_bytes = dir_size_no_follow(&root.temp_dir());

    let mut per_app_bytes = Vec::new();
    let mut sandboxes_total_bytes = 0u64;
    let mut apps_temp_bytes = 0u64;

    let sandboxes_dir = root.sandboxes_dir();
    if let Ok(meta) = fs::symlink_metadata(&sandboxes_dir) {
        if meta.is_dir() && !is_reparse_or_symlink(&meta) {
            if let Ok(entries) = fs::read_dir(&sandboxes_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Ok(entry_meta) = fs::symlink_metadata(&path) else {
                        continue;
                    };
                    if is_reparse_or_symlink(&entry_meta) || !entry_meta.is_dir() {
                        continue;
                    }
                    let app_id = entry.file_name().to_string_lossy().into_owned();
                    let total_bytes = dir_size_no_follow(&path);
                    let temp_bytes = dir_size_no_follow(&path.join("temp"));
                    sandboxes_total_bytes = sandboxes_total_bytes.saturating_add(total_bytes);
                    apps_temp_bytes = apps_temp_bytes.saturating_add(temp_bytes);
                    per_app_bytes.push(AppStorageEntry {
                        app_id,
                        total_bytes,
                        temp_bytes,
                    });
                }
            }
        }
    }
    per_app_bytes.sort_by(|a, b| a.app_id.cmp(&b.app_id));

    let temp_bytes = root_temp_bytes.saturating_add(apps_temp_bytes);
    let total_bytes = dir_size_no_follow(root.root());

    Ok(StorageBreakdown {
        total_bytes,
        pnpm_store_bytes,
        uv_cache_bytes,
        uv_python_bytes,
        runtimes_bytes,
        sandboxes_total_bytes,
        temp_bytes,
        per_app_bytes,
    })
}

/// Runs `pnpm store prune`, `uv cache prune`, and cleans `<KilnRoot>/temp` plus
/// stopped apps' `sandboxes/<id>/temp` without following symlinks or NTFS junctions.
pub fn prune_disk_saver(
    root: &KilnRoot,
    runtimes: &RuntimeManager,
    _settings: &Settings,
    running_app_ids: &[String],
) -> Result<DiskSaverReport, HostError> {
    let before = inspect_storage_usage(root)?;
    let mut warnings = Vec::new();
    let mut pnpm_pruned = false;
    let mut uv_pruned = false;

    let pnpm_store = root.store_dir().join("pnpm-store");
    if is_real_dir(&pnpm_store) {
        if let Some(pnpm_exe) = runtimes.resolve_installed(RuntimeKind::Pnpm) {
            match run_prune_command(&pnpm_exe, &["store", "prune"], root) {
                Ok(()) => pnpm_pruned = true,
                Err(msg) => warnings.push(format!("pnpm store prune warning: {msg}")),
            }
        }
    }

    let uv_cache = root.store_dir().join("uv-cache");
    if is_real_dir(&uv_cache) {
        if let Some(uv_exe) = runtimes.resolve_installed(RuntimeKind::Uv) {
            match run_prune_command(&uv_exe, &["cache", "prune"], root) {
                Ok(()) => uv_pruned = true,
                Err(msg) => warnings.push(format!("uv cache prune warning: {msg}")),
            }
        }
    }

    let mut temp_cleaned_bytes = 0u64;
    temp_cleaned_bytes = temp_cleaned_bytes
        .saturating_add(clean_dir_contents_no_follow(&root.temp_dir(), &mut warnings));

    let sandboxes_dir = root.sandboxes_dir();
    if is_real_dir(&sandboxes_dir) {
        match fs::read_dir(&sandboxes_dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let app_dir = entry.path();
                    let Ok(entry_meta) = fs::symlink_metadata(&app_dir) else {
                        continue;
                    };
                    if is_reparse_or_symlink(&entry_meta) || !entry_meta.is_dir() {
                        continue;
                    }
                    let app_id = entry.file_name().to_string_lossy().into_owned();
                    let is_running = running_app_ids
                        .iter()
                        .any(|id| id.eq_ignore_ascii_case(&app_id));
                    if is_running {
                        continue;
                    }
                    temp_cleaned_bytes = temp_cleaned_bytes.saturating_add(
                        clean_dir_contents_no_follow(&app_dir.join("temp"), &mut warnings),
                    );
                }
            }
            Err(err) => warnings.push(format!(
                "failed to enumerate sandboxes for temp cleanup: {err}"
            )),
        }
    }

    let after = inspect_storage_usage(root)?;
    let reclaimed_bytes = before.total_bytes.saturating_sub(after.total_bytes);

    Ok(DiskSaverReport {
        reclaimed_bytes,
        before_bytes: before.total_bytes,
        after_bytes: after.total_bytes,
        pnpm_pruned,
        uv_pruned,
        temp_cleaned_bytes,
        warnings,
    })
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.is_dir() && !is_reparse_or_symlink(&meta))
        .unwrap_or(false)
}

fn dir_size_no_follow(root: &Path) -> u64 {
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return 0;
    };
    if is_reparse_or_symlink(&root_meta) {
        return 0;
    }
    if root_meta.is_file() {
        return root_meta.len();
    }
    if !root_meta.is_dir() {
        return 0;
    }

    let mut total = 0u64;
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn clean_dir_contents_no_follow(dir: &Path, warnings: &mut Vec<String>) -> u64 {
    let Ok(dir_meta) = fs::symlink_metadata(dir) else {
        return 0;
    };
    if is_reparse_or_symlink(&dir_meta) || !dir_meta.is_dir() {
        return 0;
    }

    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) => {
            warnings.push(format!("failed to read {}: {err}", dir.display()));
            return 0;
        }
    };

    let mut cleaned = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        // Never traverse or remove symlinks / NTFS junctions or their targets.
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        if meta.is_dir() {
            cleaned = cleaned.saturating_add(clean_dir_contents_no_follow(&path, warnings));
            let _ = fs::remove_dir(&path);
        } else if meta.is_file() {
            match fs::remove_file(&path) {
                Ok(()) => cleaned = cleaned.saturating_add(meta.len()),
                Err(err) => warnings.push(format!("failed to remove {}: {err}", path.display())),
            }
        }
    }
    cleaned
}

fn run_prune_command(exe: &Path, args: &[&str], root: &KilnRoot) -> Result<(), String> {
    let store = root.store_dir();
    let temp_dir = root.temp_dir();
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    for key in HOST_SYSTEM_VARS {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }

    cmd.env("PNPM_STORE_DIR", store.join("pnpm-store"))
        .env("UV_CACHE_DIR", store.join("uv-cache"))
        .env("UV_PYTHON_INSTALL_DIR", store.join("uv-python"))
        .env("NPM_CONFIG_CACHE", store.join("npm-cache"))
        .env("PIP_CACHE_DIR", store.join("pip-cache"))
        .env("TEMP", &temp_dir)
        .env("TMP", &temp_dir)
        .env("HOME", &temp_dir)
        .env("USERPROFILE", &temp_dir);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {e}", exe.display()))?;

    let stdout_handle = child.stdout.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
        })
    });
    let stderr_handle = child.stderr.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {
                if start.elapsed() >= PRUNE_TIMEOUT {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(format!("timed out after {}s", PRUNE_TIMEOUT.as_secs()));
                }
                thread::sleep(PRUNE_POLL_INTERVAL);
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("wait failed: {err}"));
            }
        }
    };

    if let Some(h) = stdout_handle {
        let _ = h.join();
    }
    let stderr_text = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    let status = status?;
    if !status.success() {
        let detail = if stderr_text.is_empty() {
            format!("exit status {:?}", status.code())
        } else {
            stderr_text
        };
        return Err(detail);
    }
    Ok(())
}
