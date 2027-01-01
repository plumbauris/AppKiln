use crate::{is_reparse_or_symlink, HostError};
use fictil_core::{FictilRoot, Settings};
use fictil_sandbox::{EnvBuilder, JobObjectGuard, RuntimeKind, RuntimeManager};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;

const PRUNE_TIMEOUT: Duration = Duration::from_secs(120);
const PRUNE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const PRUNE_TERMINATE_WAIT: Duration = Duration::from_millis(500);
const MAX_CAPTURED_LOG_BYTES: u64 = 16 * 1024;
const PRUNE_STAGE_PREFIX: &str = ".disk-saver-prune-";
const PRUNE_LOG_FILE: &str = "prune.log";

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
    #[serde(default)]
    pub toolchain_cache_bytes: u64,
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

/// Computes disk usage under `FictilRoot`, skipping symlinks and NTFS junctions.
pub fn inspect_storage_usage(root: &FictilRoot) -> Result<StorageBreakdown, HostError> {
    let store_dir = root.store_dir();
    let pnpm_store_bytes = dir_size_no_follow(&store_dir.join("pnpm-store"));
    let uv_cache_bytes = dir_size_no_follow(&store_dir.join("uv-cache"));
    let uv_python_bytes = dir_size_no_follow(&store_dir.join("uv-python"));
    let toolchain_cache_bytes = ["go", "go-mod", "go-build", "cargo", "sccache", "nuget"]
        .iter()
        .fold(0u64, |acc, dir| {
            acc.saturating_add(dir_size_no_follow(&store_dir.join(dir)))
        });
    let runtimes_bytes = dir_size_no_follow(&root.runtimes_dir());
    let root_temp_bytes = dir_size_no_follow(&root.temp_dir());

    let mut per_app_bytes = Vec::new();
    let mut sandboxes_total_bytes = 0u64;
    let mut apps_temp_bytes = 0u64;

    let sandboxes_dir = root.sandboxes_dir();
    if is_real_dir(&sandboxes_dir) {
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
    per_app_bytes.sort_by(|a, b| a.app_id.cmp(&b.app_id));

    let temp_bytes = root_temp_bytes.saturating_add(apps_temp_bytes);
    let total_bytes = dir_size_no_follow(root.root());

    Ok(StorageBreakdown {
        total_bytes,
        pnpm_store_bytes,
        uv_cache_bytes,
        uv_python_bytes,
        toolchain_cache_bytes,
        runtimes_bytes,
        sandboxes_total_bytes,
        temp_bytes,
        per_app_bytes,
    })
}

/// Runs `pnpm store prune`, `uv cache prune`, and cleans `<FictilRoot>/temp` plus
/// stopped apps' `sandboxes/<id>/temp` without following symlinks or NTFS junctions.
pub fn prune_disk_saver(
    root: &FictilRoot,
    runtimes: &RuntimeManager,
    settings: &Settings,
    running_app_ids: &[String],
) -> Result<DiskSaverReport, HostError> {
    let before = inspect_storage_usage(root)?;
    let mut warnings = Vec::new();
    let mut pnpm_pruned = false;
    let mut uv_pruned = false;

    let pnpm_store = root.store_dir().join("pnpm-store");
    if is_real_dir(&pnpm_store) {
        if let Some(pnpm_exe) = runtimes.resolve_installed(RuntimeKind::Pnpm) {
            match run_prune_command_with_timeout(
                &pnpm_exe,
                &["store".into(), "prune".into()],
                root,
                settings,
                PRUNE_TIMEOUT,
            ) {
                Ok(()) => pnpm_pruned = true,
                Err(msg) => warnings.push(format!("pnpm store prune warning: {msg}")),
            }
        }
    }

    let uv_cache = root.store_dir().join("uv-cache");
    if is_real_dir(&uv_cache) {
        if let Some(uv_exe) = runtimes.resolve_installed(RuntimeKind::Uv) {
            match run_prune_command_with_timeout(
                &uv_exe,
                &["cache".into(), "prune".into()],
                root,
                settings,
                PRUNE_TIMEOUT,
            ) {
                Ok(()) => uv_pruned = true,
                Err(msg) => warnings.push(format!("uv cache prune warning: {msg}")),
            }
        }
    }

    let mut temp_cleaned_bytes = 0u64;
    temp_cleaned_bytes = temp_cleaned_bytes
        .saturating_add(clean_dir_contents_no_follow(&root.temp_dir(), &mut warnings));

    // When no apps are running, also reclaim regenerable native build caches (`go-build`, `sccache`).
    if running_app_ids.is_empty() {
        for build_cache in ["go-build", "sccache"] {
            temp_cleaned_bytes = temp_cleaned_bytes.saturating_add(
                clean_dir_contents_no_follow(&root.store_dir().join(build_cache), &mut warnings),
            );
        }
    }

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

fn ensure_real_dir(path: &Path, label: &str) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                return Err(format!(
                    "{label} is not a real directory (symlink/junction or file): {}",
                    path.display()
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(path)
                .map_err(|e| format!("failed to create {label} {}: {e}", path.display()))?;
            if !is_real_dir(path) {
                return Err(format!(
                    "{label} is not a real directory after creation: {}",
                    path.display()
                ));
            }
            Ok(())
        }
        Err(err) => Err(format!(
            "failed to inspect {label} {}: {err}",
            path.display()
        )),
    }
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

struct PruneStageGuard(PathBuf);

impl PruneStageGuard {
    fn create(root: &FictilRoot) -> Result<Self, String> {
        let temp_root = root.temp_dir();
        ensure_real_dir(&temp_root, "temp dir")?;
        let stage_dir = temp_root.join(format!("{PRUNE_STAGE_PREFIX}{}", Uuid::new_v4()));
        fs::create_dir(&stage_dir)
            .map_err(|e| format!("failed to create prune staging dir: {e}"))?;
        let guard = Self(stage_dir);

        // Pre-create isolated profile and temp subdirectories matching EnvBuilder::build.
        for rel in [
            "temp",
            "userdata/home",
            "userdata/appdata/roaming",
            "userdata/appdata/local",
            "userdata/xdg/config",
            "userdata/xdg/data",
            "userdata/xdg/cache",
            "userdata/app",
        ] {
            fs::create_dir_all(guard.0.join(rel))
                .map_err(|e| format!("failed to create prune subdir {rel}: {e}"))?;
        }
        Ok(guard)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PruneStageGuard {
    fn drop(&mut self) {
        let mut ignored = Vec::new();
        let _ = clean_dir_contents_no_follow(&self.0, &mut ignored);
        let _ = fs::remove_dir(&self.0);
    }
}

fn read_bounded_log_tail(log_path: &Path, max_bytes: u64) -> String {
    let Ok(mut file) = File::open(log_path) else {
        return String::new();
    };
    if let Ok(meta) = file.metadata() {
        if meta.len() > max_bytes {
            let _ = file.seek(SeekFrom::Start(meta.len() - max_bytes));
        }
    }
    let mut buf = Vec::new();
    let _ = file.take(max_bytes).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).trim().to_string()
}

pub(crate) fn run_prune_command_with_timeout(
    exe: &Path,
    args: &[String],
    root: &FictilRoot,
    settings: &Settings,
    timeout: Duration,
) -> Result<(), String> {
    let stage = PruneStageGuard::create(root)?;
    let log_path = stage.path().join(PRUNE_LOG_FILE);

    // Reuse fictil_sandbox::EnvBuilder so prune tools receive isolated APPDATA/LOCALAPPDATA/
    // HOMEDRIVE/HOMEPATH/XDG_*/minimal PATH/cache vars identical to sandboxed executions.
    let env = EnvBuilder::build(root, stage.path(), settings, &HashMap::new());

    // Kill-on-close Job Object plus log-file handle redirection prevents any grandchild
    // process from surviving timeout or hanging stdout/stderr pipe joins.
    let job = JobObjectGuard::create()
        .map_err(|e| format!("failed to create job object for prune command: {e}"))?;
    let child = job
        .spawn_child_with_log(exe, args, stage.path(), &env, true, Some(&log_path))
        .map_err(|e| format!("failed to spawn {}: {e}", exe.display()))?;

    let start = Instant::now();
    let exit_code = loop {
        match child.try_wait() {
            Ok(Some(code)) => break Ok(code),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = job.terminate_tree();
                    wait_for_exit_bounded(&child, PRUNE_TERMINATE_WAIT);
                    let tail = read_bounded_log_tail(&log_path, MAX_CAPTURED_LOG_BYTES);
                    let msg = if tail.is_empty() {
                        format!("timed out after {:.2}s", timeout.as_secs_f32())
                    } else {
                        format!("timed out after {:.2}s: {tail}", timeout.as_secs_f32())
                    };
                    break Err(msg);
                }
                thread::sleep(PRUNE_POLL_INTERVAL);
            }
            Err(err) => {
                let _ = job.terminate_tree();
                wait_for_exit_bounded(&child, PRUNE_TERMINATE_WAIT);
                break Err(format!("wait failed: {err}"));
            }
        }
    };

    let exit_code = exit_code?;
    if exit_code != 0 {
        let detail = read_bounded_log_tail(&log_path, MAX_CAPTURED_LOG_BYTES);
        if detail.is_empty() {
            return Err(format!("exit status {exit_code}"));
        }
        return Err(detail);
    }

    Ok(())
}

fn wait_for_exit_bounded(child: &fictil_sandbox::SpawnedChild, limit: Duration) {
    let start = Instant::now();
    while start.elapsed() < limit {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => thread::sleep(Duration::from_millis(10)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fictil_sandbox::is_pid_alive;
    use std::process::Command;

    #[cfg(windows)]
    fn create_junction(link: &Path, target: &Path) {
        if let Some(parent) = link.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let status = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed for {}", link.display());
    }

    #[test]
    fn run_prune_command_rejects_junction_temp_dir_and_creates_missing_temp_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("FictilMissing")).unwrap();
        fs::create_dir_all(root.root()).unwrap();
        assert!(!root.temp_dir().exists());

        let cmd_exe = PathBuf::from(r"C:\Windows\System32\cmd.exe");
        let res = run_prune_command_with_timeout(
            &cmd_exe,
            &["/C".into(), "exit 0".into()],
            &root,
            &Settings::default(),
            Duration::from_secs(10),
        );
        assert!(res.is_ok(), "expected ok, got {res:?}");
        assert!(is_real_dir(&root.temp_dir()));

        #[cfg(windows)]
        {
            let root_junc = FictilRoot::new(tmp.path().join("FictilJunc")).unwrap();
            let external = tmp.path().join("external");
            fs::create_dir_all(root_junc.root()).unwrap();
            fs::create_dir_all(&external).unwrap();
            create_junction(&root_junc.temp_dir(), &external);

            let err = run_prune_command_with_timeout(
                &cmd_exe,
                &["/C".into(), "exit 0".into()],
                &root_junc,
                &Settings::default(),
                Duration::from_secs(10),
            )
            .unwrap_err();
            assert!(
                err.contains("not a real directory"),
                "expected real-dir rejection, got: {err}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn run_prune_command_kills_grandchild_on_timeout_without_hanging_and_caps_log() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("FictilTimeout")).unwrap();
        root.ensure_layout().unwrap();

        let pid_file = tmp.path().join("grandchild.pid");
        let ps_exe = PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
        let script = format!(
            "$p = Start-Process -FilePath 'C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe' -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 30' -PassThru -WindowStyle Hidden; Set-Content -Path '{}' -Value $p.Id; Write-Output ('x' * 30000); Start-Sleep -Seconds 30",
            pid_file.display()
        );

        let started = Instant::now();
        let err = run_prune_command_with_timeout(
            &ps_exe,
            &["-NoProfile".into(), "-Command".into(), script],
            &root,
            &Settings::default(),
            Duration::from_millis(2500),
        )
        .unwrap_err();
        let elapsed = started.elapsed();

        assert!(
            err.starts_with("timed out after"),
            "expected timeout error, got: {err}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "prune timeout hung for {elapsed:?}"
        );
        assert!(
            err.len() as u64 <= MAX_CAPTURED_LOG_BYTES + 128,
            "captured log output was not bounded: {} bytes",
            err.len()
        );

        let pid_raw = fs::read_to_string(&pid_file)
            .expect("expected PowerShell script to spawn grandchild and record its PID before timeout");
        let pid: u32 = pid_raw.trim().parse().expect("valid grandchild PID");
        // Give Windows kernel a moment to finish terminating job descendants.
        let deadline = Instant::now() + Duration::from_secs(2);
        while is_pid_alive(pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        assert!(
            !is_pid_alive(pid),
            "grandchild pid {pid} survived prune timeout!"
        );
    }
}
