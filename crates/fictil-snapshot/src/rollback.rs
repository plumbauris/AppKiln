use crate::backup::{find_latest_backup, is_reparse_or_symlink, restore_runtime_data};
use crate::git::{has_git_component, matches_any_userdata_pattern, normalize_rel_path, short_sha};
use crate::{RollbackReport, SnapshotEngine, SnapshotError};
use fictil_core::FictilManifest;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub(crate) fn rollback(
    engine: &SnapshotEngine,
    target_rev: &str,
    manifest: &FictilManifest,
    restore_data: bool,
    uncommitted_ai_paths: &[PathBuf],
) -> Result<RollbackReport, SnapshotError> {
    let runner = engine.git();
    let workspace = engine.workspace_dir();

    // Fail-fast validations BEFORE mutating any file, ref, or index state.
    let resolved_target = runner.resolve_commit(target_rev)?;
    let validated_uncommitted =
        validate_uncommitted_paths(&workspace, uncommitted_ai_paths, &manifest.userdata_paths)?;

    let backup_dir = if restore_data {
        let found = find_latest_backup(engine, &resolved_target, target_rev.trim())?
            .ok_or_else(|| SnapshotError::BackupNotFound(resolved_target.clone()))?;
        Some(found)
    } else {
        None
    };

    // Capture HEAD BEFORE creating the safety recovery commit, because
    // save_safety_recovery_ref() stages & commits untracked workspace files
    // not listed in .fictil/preserved-untracked.json into safety_rev.
    let pre_rollback_head = runner.resolve_commit_optional("HEAD");

    // 1. Save a recovery commit/ref of the current workspace state so rollback can be undone.
    let safety_rev = save_safety_recovery_ref(engine, &resolved_target)?;

    // 2. Compute exact delta between target and pre-rollback HEAD (NOT safety_rev).
    //    Use --no-renames so renames appear cleanly as D old + A new.
    let mut paths_to_remove = BTreeSet::new();
    if let Some(ref current_head) = pre_rollback_head {
        let diff_entries = runner.diff_name_status_no_renames(&resolved_target, current_head)?;
        for (status, rel) in diff_entries {
            if status == "A"
                && !has_git_component(&rel)
                && !matches_any_userdata_pattern(&rel, &manifest.userdata_paths)
            {
                let validated = validate_relative_workspace_path(&workspace, Path::new(&rel))?;
                paths_to_remove.insert(validated);
            }
        }
    }
    for rel in validated_uncommitted {
        paths_to_remove.insert(rel);
    }

    // 3. Remove ONLY AI-added files (never `git clean -fd` or blind `remove_dir_all`).
    let mut removed_paths = Vec::new();
    for rel in paths_to_remove {
        let abs = workspace.join(&rel);
        if let Ok(meta) = fs::symlink_metadata(&abs) {
            if meta.is_dir() && !is_reparse_or_symlink(&meta) {
                remove_safe_dir_tree(&workspace, &abs, &manifest.userdata_paths)?;
            } else {
                fs::remove_file(&abs)?;
            }
            removed_paths.push(rel.clone());
            prune_empty_parents(&workspace, &abs, &manifest.userdata_paths);
        }
    }

    // 4. Move HEAD/index to target_rev without touching the working tree, then restore ONLY
    //    non-userdata tracked files from target_rev so seed DBs and unlisted user files stay intact.
    let target_files = runner.list_tree_files(&resolved_target)?;
    let files_to_checkout: Vec<String> = target_files
        .iter()
        .filter(|rel| {
            !has_git_component(rel) && !matches_any_userdata_pattern(rel, &manifest.userdata_paths)
        })
        .cloned()
        .collect();
    let target_userdata_files: Vec<String> = target_files
        .into_iter()
        .filter(|rel| {
            !has_git_component(rel) && matches_any_userdata_pattern(rel, &manifest.userdata_paths)
        })
        .collect();

    runner.reset_mixed(&resolved_target)?;
    runner.checkout_paths(&resolved_target, &files_to_checkout)?;
    runner.mark_skip_worktree(&target_userdata_files)?;

    // 5. Restore 3-bucket runtime data backup ONLY when explicitly requested.
    let restored_backup_dir = if let Some(dir) = backup_dir {
        restore_runtime_data(engine, &dir)?;
        Some(dir)
    } else {
        None
    };

    Ok(RollbackReport {
        target_rev: resolved_target,
        safety_rev,
        removed_paths,
        restored_data: restored_backup_dir.is_some(),
        restored_backup_dir,
    })
}

fn save_safety_recovery_ref(
    engine: &SnapshotEngine,
    target_rev: &str,
) -> Result<Option<String>, SnapshotError> {
    let runner = engine.git();
    if !runner.has_head()? {
        return Ok(None);
    }
    runner.stage_workspace_changes(engine)?;
    let safety_sha = if runner.has_staged_changes()? {
        let info = runner.commit_with_message(
            &format!("Safety snapshot before rollback to {}", short_sha(target_rev)),
            false,
        )?;
        info.rev
    } else {
        runner.resolve_commit("HEAD")?
    };

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let recovery_ref = format!("refs/fictil/recovery/{ts}-{}", Uuid::new_v4().simple());
    runner.update_ref(&recovery_ref, &safety_sha)?;
    Ok(Some(safety_sha))
}

fn validate_uncommitted_paths(
    workspace: &Path,
    paths: &[PathBuf],
    userdata_paths: &[String],
) -> Result<Vec<PathBuf>, SnapshotError> {
    let mut validated = Vec::with_capacity(paths.len());
    for raw in paths {
        let clean = validate_relative_workspace_path(workspace, raw)?;
        let rel_str = normalize_rel_path(&clean.to_string_lossy());
        if matches_any_userdata_pattern(&rel_str, userdata_paths) {
            return Err(SnapshotError::PathEscape(raw.to_path_buf()));
        }
        let abs = workspace.join(&clean);
        if let Ok(meta) = fs::symlink_metadata(&abs) {
            if is_reparse_or_symlink(&meta) {
                let canonical_ws = fs::canonicalize(workspace)?;
                let target_ok = fs::canonicalize(&abs)
                    .map(|p| p.starts_with(&canonical_ws))
                    .unwrap_or(false);
                if !target_ok {
                    return Err(SnapshotError::PathEscape(raw.to_path_buf()));
                }
                if meta.is_dir() {
                    // Refuse deleting a directory symlink/junction blindly.
                    return Err(SnapshotError::PathEscape(raw.to_path_buf()));
                }
            } else if meta.is_dir() {
                ensure_dir_contains_no_protected(workspace, &abs, raw, userdata_paths)?;
            }
        }
        validated.push(clean);
    }
    Ok(validated)
}

fn ensure_dir_contains_no_protected(
    workspace: &Path,
    dir: &Path,
    orig_path: &Path,
    userdata_paths: &[String],
) -> Result<(), SnapshotError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_reparse_or_symlink(&meta) {
            return Err(SnapshotError::PathEscape(orig_path.to_path_buf()));
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.eq_ignore_ascii_case(".git") {
            return Err(SnapshotError::PathEscape(orig_path.to_path_buf()));
        }
        if let Ok(rel) = path.strip_prefix(workspace) {
            let rel_str = normalize_rel_path(&rel.to_string_lossy());
            if has_git_component(&rel_str) || matches_any_userdata_pattern(&rel_str, userdata_paths)
            {
                return Err(SnapshotError::PathEscape(orig_path.to_path_buf()));
            }
        }
        if meta.is_dir() {
            ensure_dir_contains_no_protected(workspace, &path, orig_path, userdata_paths)?;
        }
    }
    Ok(())
}

fn remove_safe_dir_tree(
    workspace: &Path,
    dir: &Path,
    userdata_paths: &[String],
) -> Result<(), SnapshotError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_reparse_or_symlink(&meta) {
            return Err(SnapshotError::PathEscape(path));
        }
        let rel = path
            .strip_prefix(workspace)
            .map_err(|_| SnapshotError::PathEscape(path.clone()))?;
        let rel_str = normalize_rel_path(&rel.to_string_lossy());
        if has_git_component(&rel_str) || matches_any_userdata_pattern(&rel_str, userdata_paths) {
            return Err(SnapshotError::PathEscape(path));
        }
        if meta.is_dir() {
            remove_safe_dir_tree(workspace, &path, userdata_paths)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    fs::remove_dir(dir)?;
    Ok(())
}

fn validate_relative_workspace_path(
    workspace: &Path,
    raw: &Path,
) -> Result<PathBuf, SnapshotError> {
    if raw.is_absolute() || raw.as_os_str().is_empty() {
        return Err(SnapshotError::PathEscape(raw.to_path_buf()));
    }

    let mut clean = PathBuf::new();
    for comp in raw.components() {
        match comp {
            Component::Normal(seg) => {
                if seg.to_string_lossy().eq_ignore_ascii_case(".git") {
                    return Err(SnapshotError::PathEscape(raw.to_path_buf()));
                }
                clean.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(SnapshotError::PathEscape(raw.to_path_buf()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(SnapshotError::PathEscape(raw.to_path_buf()));
    }

    // Verify no existing parent directory is a symlink/junction escaping workspace/.
    if workspace.is_dir() {
        let canonical_ws = fs::canonicalize(workspace)?;
        let candidate = workspace.join(&clean);
        let mut cursor = candidate.parent();
        while let Some(dir) = cursor {
            if dir.exists() {
                let canonical_dir = fs::canonicalize(dir)?;
                if !canonical_dir.starts_with(&canonical_ws) {
                    return Err(SnapshotError::PathEscape(raw.to_path_buf()));
                }
                break;
            }
            if dir == workspace {
                break;
            }
            cursor = dir.parent();
        }
    }
    Ok(clean)
}

fn prune_empty_parents(workspace: &Path, removed_file: &Path, userdata_paths: &[String]) {
    let mut current = removed_file.parent();
    while let Some(dir) = current {
        if dir == workspace {
            break;
        }
        let Ok(rel) = dir.strip_prefix(workspace) else {
            break;
        };
        let rel_str = normalize_rel_path(&rel.to_string_lossy());
        if has_git_component(&rel_str) || matches_any_userdata_pattern(&rel_str, userdata_paths) {
            break;
        }
        match fs::remove_dir(dir) {
            Ok(()) => current = dir.parent(),
            Err(_) => break,
        }
    }
}
