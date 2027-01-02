use crate::git::{
    has_git_component, is_sqlite_main_file, matches_any_userdata_pattern, normalize_rel_path,
    record_current_untracked, short_sha, SQLITE_SIDECAR_SUFFIXES,
};
use crate::{
    DataBackupResult, SnapshotEngine, SnapshotError, MAX_DATA_BACKUPS, USERDATA_DIR_REL,
    WEBVIEW2_INDEXED_DB_REL, WEBVIEW2_LOCAL_STORAGE_REL, WORKSPACE_DIR_REL,
};
use fictil_core::FictilManifest;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const BACKUP_META_FILE: &str = "backup-meta.json";
const SKIPPED_WORKSPACE_DIRS: &[&str] = &[
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    ".next",
    ".git",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupMeta {
    rev: String,
    raw_rev: String,
    seq: u64,
    created_at_ms: u128,
    total_bytes: u64,
    file_count: usize,
    has_userdata: bool,
    has_local_storage: bool,
    has_indexed_db: bool,
    workspace_files: Vec<String>,
}

#[derive(Debug)]
struct BackupPlan {
    userdata_files: Vec<PathBuf>,
    workspace_files: Vec<PathBuf>,
    local_storage_files: Vec<PathBuf>,
    indexed_db_files: Vec<PathBuf>,
    total_bytes: u64,
    file_count: usize,
}

pub(crate) fn backup_runtime_data(
    engine: &SnapshotEngine,
    rev_id: &str,
    manifest: &FictilManifest,
    max_bytes: u64,
) -> Result<DataBackupResult, SnapshotError> {
    let trimmed = rev_id.trim();
    if trimmed.is_empty() {
        return Err(SnapshotError::InvalidInput(
            "backup revision id must not be empty".into(),
        ));
    }

    // Record pre-AI-edit untracked files in workspace/ so subsequent snapshots and rollbacks
    // never delete user runtime files that pre-existed this edit turn.
    record_current_untracked(engine)?;

    let resolved_rev = engine
        .git()
        .resolve_commit_optional(trimmed)
        .unwrap_or_else(|| trimmed.to_string());

    let plan = collect_backup_plan(engine, manifest)?;
    let backups_root = engine.data_backups_dir();

    if plan.total_bytes > max_bytes {
        return Ok(DataBackupResult {
            created: false,
            rev: resolved_rev,
            backup_dir: backups_root,
            total_bytes: plan.total_bytes,
            file_count: plan.file_count,
            skipped_reason: Some(format!(
                "runtime data size {} bytes exceeds limit {} bytes",
                plan.total_bytes, max_bytes
            )),
        });
    }

    fs::create_dir_all(&backups_root)?;
    let now_ms = current_unix_ms();
    let seq = next_backup_seq(&backups_root)?;
    let safe_short = sanitize_id_segment(&short_sha(&resolved_rev));
    let final_dir_name = format!("{now_ms:013}-{seq:06}-{safe_short}");
    let final_dir = backups_root.join(&final_dir_name);
    let temp_dir = backups_root.join(format!(".tmp-{}-{}", Uuid::new_v4(), safe_short));

    let copy_result = (|| -> Result<(), SnapshotError> {
        fs::create_dir_all(&temp_dir)?;
        let sandbox = &engine.sandbox_dir;
        let userdata_src = sandbox.join(USERDATA_DIR_REL);
        let ws_src = sandbox.join(WORKSPACE_DIR_REL);
        let ls_src = sandbox.join(WEBVIEW2_LOCAL_STORAGE_REL);
        let idb_src = sandbox.join(WEBVIEW2_INDEXED_DB_REL);

        copy_relative_list(
            &userdata_src,
            &temp_dir.join(USERDATA_DIR_REL),
            &plan.userdata_files,
        )?;
        copy_relative_list(
            &ws_src,
            &temp_dir.join(WORKSPACE_DIR_REL),
            &plan.workspace_files,
        )?;
        copy_relative_list(
            &ls_src,
            &temp_dir.join(WEBVIEW2_LOCAL_STORAGE_REL),
            &plan.local_storage_files,
        )?;
        copy_relative_list(
            &idb_src,
            &temp_dir.join(WEBVIEW2_INDEXED_DB_REL),
            &plan.indexed_db_files,
        )?;

        let meta = BackupMeta {
            rev: resolved_rev.clone(),
            raw_rev: trimmed.to_string(),
            seq,
            created_at_ms: now_ms,
            total_bytes: plan.total_bytes,
            file_count: plan.file_count,
            has_userdata: userdata_src.is_dir(),
            has_local_storage: ls_src.is_dir(),
            has_indexed_db: idb_src.is_dir(),
            workspace_files: plan
                .workspace_files
                .iter()
                .map(|p| normalize_rel_path(&p.to_string_lossy()))
                .collect(),
        };
        let meta_bytes = serde_json::to_vec_pretty(&meta)?;
        fs::write(temp_dir.join(BACKUP_META_FILE), meta_bytes)?;
        fs::rename(&temp_dir, &final_dir)?;
        Ok(())
    })();

    if let Err(err) = copy_result {
        let _ = fs::remove_dir_all(&temp_dir);
        return Err(err);
    }

    prune_old_backups(&backups_root, MAX_DATA_BACKUPS)?;

    Ok(DataBackupResult {
        created: true,
        rev: resolved_rev,
        backup_dir: final_dir,
        total_bytes: plan.total_bytes,
        file_count: plan.file_count,
        skipped_reason: None,
    })
}

pub(crate) fn list_backed_up_revs(engine: &SnapshotEngine) -> Result<HashSet<String>, SnapshotError> {
    let backups_root = engine.data_backups_dir();
    if !backups_root.is_dir() {
        return Ok(HashSet::new());
    }
    let backups = list_completed_backups(&backups_root)?;
    Ok(backups.into_iter().map(|entry| entry.meta.rev).collect())
}

pub(crate) fn has_data_backup(engine: &SnapshotEngine, rev: &str) -> Result<bool, SnapshotError> {
    let resolved = engine.git().resolve_commit(rev)?;
    Ok(find_latest_backup(engine, &resolved, rev.trim())?.is_some())
}

pub(crate) fn find_latest_backup(
    engine: &SnapshotEngine,
    resolved_rev: &str,
    raw_rev: &str,
) -> Result<Option<PathBuf>, SnapshotError> {
    let backups_root = engine.data_backups_dir();
    if !backups_root.is_dir() {
        return Ok(None);
    }
    let mut backups = list_completed_backups(&backups_root)?;
    // Newest first.
    backups.sort_by(|a, b| {
        b.meta
            .seq
            .cmp(&a.meta.seq)
            .then_with(|| b.meta.created_at_ms.cmp(&a.meta.created_at_ms))
            .then_with(|| b.dir.cmp(&a.dir))
    });
    Ok(backups.into_iter().find_map(|entry| {
        if entry.meta.rev == resolved_rev
            || (!is_commit_sha(&entry.meta.rev) && entry.meta.raw_rev == raw_rev)
        {
            Some(entry.dir)
        } else {
            None
        }
    }))
}

pub(crate) fn restore_runtime_data(
    engine: &SnapshotEngine,
    backup_dir: &Path,
) -> Result<(), SnapshotError> {
    let meta = read_backup_meta(backup_dir)?;
    let sandbox = &engine.sandbox_dir;

    // Bucket 1: userdata/
    replace_bucket_dir(
        &backup_dir.join(USERDATA_DIR_REL),
        &sandbox.join(USERDATA_DIR_REL),
        meta.has_userdata,
    )?;

    // Bucket 2: workspace/<userdataPaths> (+ sibling SQLite -wal/-shm handling)
    let ws_src = backup_dir.join(WORKSPACE_DIR_REL);
    let ws_dst = sandbox.join(WORKSPACE_DIR_REL);
    // Clear stale SQLite WAL/SHM siblings before copying restored database files.
    for rel_str in &meta.workspace_files {
        if is_sqlite_main_file(rel_str) {
            remove_sqlite_siblings(&ws_dst.join(rel_str))?;
        }
    }
    for rel_str in &meta.workspace_files {
        let src = ws_src.join(rel_str);
        let dst = ws_dst.join(rel_str);
        if src.is_file() {
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&src, &dst)?;
        }
    }

    // Bucket 3: WebView2 Local Storage & IndexedDB (Cache directories are never touched/restored)
    replace_bucket_dir(
        &backup_dir.join(WEBVIEW2_LOCAL_STORAGE_REL),
        &sandbox.join(WEBVIEW2_LOCAL_STORAGE_REL),
        meta.has_local_storage,
    )?;
    replace_bucket_dir(
        &backup_dir.join(WEBVIEW2_INDEXED_DB_REL),
        &sandbox.join(WEBVIEW2_INDEXED_DB_REL),
        meta.has_indexed_db,
    )?;

    Ok(())
}

fn collect_backup_plan(
    engine: &SnapshotEngine,
    manifest: &FictilManifest,
) -> Result<BackupPlan, SnapshotError> {
    let sandbox = &engine.sandbox_dir;
    let userdata_dir = sandbox.join(USERDATA_DIR_REL);
    let ws_dir = sandbox.join(WORKSPACE_DIR_REL);
    let ls_dir = sandbox.join(WEBVIEW2_LOCAL_STORAGE_REL);
    let idb_dir = sandbox.join(WEBVIEW2_INDEXED_DB_REL);

    let userdata_files = collect_dir_files(&userdata_dir, false)?;
    let workspace_files = collect_workspace_userdata_files(&ws_dir, &manifest.userdata_paths)?;
    let local_storage_files = collect_dir_files(&ls_dir, true)?;
    let indexed_db_files = collect_dir_files(&idb_dir, true)?;

    let mut total_bytes = 0u64;
    let mut file_count = 0usize;
    for (root, files) in [
        (&userdata_dir, &userdata_files),
        (&ws_dir, &workspace_files),
        (&ls_dir, &local_storage_files),
        (&idb_dir, &indexed_db_files),
    ] {
        for rel in files {
            let meta = fs::symlink_metadata(root.join(rel))?;
            total_bytes = total_bytes.saturating_add(meta.len());
            file_count += 1;
        }
    }

    Ok(BackupPlan {
        userdata_files,
        workspace_files,
        local_storage_files,
        indexed_db_files,
        total_bytes,
        file_count,
    })
}

fn collect_dir_files(root: &Path, skip_webview_locks: bool) -> Result<Vec<PathBuf>, SnapshotError> {
    let mut files = BTreeSet::new();
    if root.is_dir() {
        walk_dir_files(root, root, false, skip_webview_locks, &mut files)?;
    }
    Ok(files.into_iter().collect())
}

fn collect_workspace_userdata_files(
    ws_dir: &Path,
    userdata_paths: &[String],
) -> Result<Vec<PathBuf>, SnapshotError> {
    if !ws_dir.is_dir() || userdata_paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut all_files = BTreeSet::new();
    walk_dir_files(ws_dir, ws_dir, true, false, &mut all_files)?;

    let mut matched = BTreeSet::new();
    for rel in all_files {
        let rel_str = normalize_rel_path(&rel.to_string_lossy());
        if has_git_component(&rel_str) {
            continue;
        }
        if matches_any_userdata_pattern(&rel_str, userdata_paths) {
            matched.insert(rel.clone());
            // Expand SQLite sibling -wal and -shm files automatically.
            if is_sqlite_main_file(&rel_str) {
                for suffix in SQLITE_SIDECAR_SUFFIXES {
                    let sib_rel = PathBuf::from(format!("{rel_str}{suffix}"));
                    let sib_abs = ws_dir.join(&sib_rel);
                    if let Ok(meta) = fs::symlink_metadata(&sib_abs) {
                        if meta.is_file() && !is_reparse_or_symlink(&meta) {
                            matched.insert(sib_rel);
                        }
                    }
                }
            }
        }
    }
    Ok(matched.into_iter().collect())
}

fn walk_dir_files(
    root: &Path,
    current: &Path,
    skip_workspace_dirs: bool,
    skip_webview_locks: bool,
    out: &mut BTreeSet<PathBuf>,
) -> Result<(), SnapshotError> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        // Never follow symlinks or Windows NTFS junctions/reparse points.
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if skip_workspace_dirs
            && SKIPPED_WORKSPACE_DIRS
                .iter()
                .any(|skip| name.eq_ignore_ascii_case(skip))
        {
            continue;
        }
        if meta.is_dir() {
            walk_dir_files(root, &path, skip_workspace_dirs, skip_webview_locks, out)?;
        } else if meta.is_file() {
            // Skip Chromium's live exclusive LevelDB lock sentinel and stale rotated log.
            if skip_webview_locks
                && (name.eq_ignore_ascii_case("LOCK") || name.eq_ignore_ascii_case("LOG.old"))
            {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(root) {
                out.insert(rel.to_path_buf());
            }
        }
    }
    Ok(())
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

fn copy_relative_list(src_root: &Path, dst_root: &Path, files: &[PathBuf]) -> Result<(), SnapshotError> {
    for rel in files {
        let src = src_root.join(rel);
        let dst = dst_root.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&src, &dst)?;
    }
    Ok(())
}

fn replace_bucket_dir(
    backup_bucket: &Path,
    target_bucket: &Path,
    existed_in_backup: bool,
) -> Result<(), SnapshotError> {
    if target_bucket.exists() {
        fs::remove_dir_all(target_bucket)?;
    }
    if !existed_in_backup {
        return Ok(());
    }
    fs::create_dir_all(target_bucket)?;
    if backup_bucket.is_dir() {
        let files = collect_dir_files(backup_bucket, false)?;
        copy_relative_list(backup_bucket, target_bucket, &files)?;
    }
    Ok(())
}

fn remove_sqlite_siblings(main_db_path: &Path) -> Result<(), SnapshotError> {
    let base = main_db_path.to_string_lossy();
    for suffix in SQLITE_SIDECAR_SUFFIXES {
        let sib = PathBuf::from(format!("{base}{suffix}"));
        if sib.exists() {
            fs::remove_file(&sib)?;
        }
    }
    Ok(())
}

fn is_commit_sha(raw: &str) -> bool {
    (raw.len() == 40 || raw.len() == 64) && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

struct CompletedBackup {
    dir: PathBuf,
    meta: BackupMeta,
}

fn list_completed_backups(backups_root: &Path) -> Result<Vec<CompletedBackup>, SnapshotError> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(backups_root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with(".tmp-") {
            continue;
        }
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if !path.join(BACKUP_META_FILE).is_file() {
            continue;
        }
        let meta = read_backup_meta(&path)?;
        entries.push(CompletedBackup { dir: path, meta });
    }
    Ok(entries)
}

fn prune_old_backups(backups_root: &Path, keep: usize) -> Result<(), SnapshotError> {
    let mut backups = list_completed_backups(backups_root)?;
    if backups.len() <= keep {
        return Ok(());
    }
    // Oldest first.
    backups.sort_by(|a, b| {
        a.meta
            .seq
            .cmp(&b.meta.seq)
            .then_with(|| a.meta.created_at_ms.cmp(&b.meta.created_at_ms))
            .then_with(|| a.dir.cmp(&b.dir))
    });
    let remove_count = backups.len() - keep;
    for old in backups.into_iter().take(remove_count) {
        fs::remove_dir_all(old.dir)?;
    }
    Ok(())
}

fn read_backup_meta(backup_dir: &Path) -> Result<BackupMeta, SnapshotError> {
    let raw = fs::read_to_string(backup_dir.join(BACKUP_META_FILE))?;
    Ok(serde_json::from_str(raw.trim_start_matches('\u{feff}'))?)
}

fn next_backup_seq(backups_root: &Path) -> Result<u64, SnapshotError> {
    let backups = list_completed_backups(backups_root)?;
    let max_seq = backups.into_iter().map(|b| b.meta.seq).max().unwrap_or(0);
    Ok(max_seq + 1)
}

fn current_unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn sanitize_id_segment(raw: &str) -> String {
    let filtered: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    if filtered.is_empty() {
        "rev".to_string()
    } else {
        filtered
    }
}
