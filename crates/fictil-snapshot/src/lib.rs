pub mod backup;
pub mod git;
pub mod rollback;

use fictil_core::FictilManifest;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use thiserror::Error;

pub const HISTORY_DIR_REL: &str = ".fictil/history.git";
pub const UPSTREAM_REF: &str = "refs/fictil/upstream";
pub const DATA_BACKUPS_DIR_REL: &str = ".fictil/data-backups";
pub const PRESERVED_UNTRACKED_REL: &str = ".fictil/preserved-untracked.json";
pub const WORKSPACE_DIR_REL: &str = "workspace";
pub const USERDATA_DIR_REL: &str = "userdata";
pub const WEBVIEW2_LOCAL_STORAGE_REL: &str = "webview2/EBWebView/Default/Local Storage";
pub const WEBVIEW2_INDEXED_DB_REL: &str = "webview2/EBWebView/Default/IndexedDB";
pub const MAX_DATA_BACKUPS: usize = 10;

#[derive(Debug, Error)]
pub enum SnapshotError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("git command failed ({args}, exit={code:?}): {stderr}")]
    Git {
        args: String,
        code: Option<i32>,
        stderr: String,
    },
    #[error("invalid snapshot input: {0}")]
    InvalidInput(String),
    #[error("revision not found: {0}")]
    RevisionNotFound(String),
    #[error("path escapes workspace or targets protected metadata: {0}")]
    PathEscape(PathBuf),
    #[error("no data backup found for revision: {0}")]
    BackupNotFound(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInfo {
    pub rev: String,
    pub short_rev: String,
    pub summary: String,
    pub timestamp: String,
    pub tags: Vec<String>,
    #[serde(default)]
    pub has_data_backup: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataBackupResult {
    pub created: bool,
    pub rev: String,
    pub backup_dir: PathBuf,
    pub total_bytes: u64,
    pub file_count: usize,
    pub skipped_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackReport {
    pub target_rev: String,
    pub safety_rev: Option<String>,
    pub removed_paths: Vec<PathBuf>,
    pub restored_data: bool,
    pub restored_backup_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamSyncStatus {
    AlreadyUpToDate,
    Merged,
    Conflicts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamSyncReport {
    pub status: UpstreamSyncStatus,
    pub safety_rev: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_rev: Option<String>,
    pub upstream_rev: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incoming_rev: Option<String>,
    pub changed_files: Vec<String>,
    pub conflict_files: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SnapshotEngine {
    pub(crate) sandbox_dir: PathBuf,
    pub(crate) git_exe: PathBuf,
}

impl SnapshotEngine {
    pub fn new(sandbox_dir: PathBuf, git_exe: PathBuf) -> Self {
        Self {
            sandbox_dir,
            git_exe,
        }
    }

    pub fn init_or_sync(&self, manifest: &FictilManifest) -> Result<(), SnapshotError> {
        git::init_or_sync(self, manifest)
    }

    pub fn commit_snapshot(&self, summary: &str) -> Result<SnapshotInfo, SnapshotError> {
        git::commit_snapshot(self, summary)
    }

    /// Initializes/syncs excludes, stages workspace changes, and commits only if
    /// there is no `HEAD` yet or staged changes differ from `HEAD`.
    /// Returns `Ok(Some(rev))` when a commit was created, or `Ok(None)` when clean.
    pub fn commit_if_dirty(
        &self,
        message: &str,
        manifest: &FictilManifest,
    ) -> Result<Option<String>, SnapshotError> {
        git::commit_if_dirty(self, message, manifest)
    }

    pub fn tag_milestone(&self, tag: &str) -> Result<(), SnapshotError> {
        git::tag_milestone(self, tag)
    }

    /// Creates a milestone tag at `HEAD` if it does not already exist.
    /// Returns `Ok(true)` when created, or `Ok(false)` when preserved unchanged.
    pub fn ensure_milestone_tag(&self, tag: &str) -> Result<bool, SnapshotError> {
        git::ensure_milestone_tag(self, tag)
    }

    /// Anchors `refs/fictil/upstream` to `rev` (or `HEAD` when omitted) if not
    /// already pinned, returning the pinned commit SHA idempotently.
    pub fn pin_upstream_ref(&self, rev: Option<&str>) -> Result<String, SnapshotError> {
        git::pin_upstream_ref(self, rev)
    }

    /// Returns the commit SHA anchored at `refs/fictil/upstream`, if present.
    pub fn upstream_rev(&self) -> Option<String> {
        git::upstream_rev(self)
    }

    /// Exports the unified diff patch between `refs/fictil/upstream` and `HEAD`
    /// representing the user's AI customizations (returns `Ok(None)` when clean
    /// or when `refs/fictil/upstream` is not pinned).
    pub fn export_upstream_patch(&self) -> Result<Option<String>, SnapshotError> {
        git::export_upstream_patch(self)
    }

    /// Clones the latest upstream revision from `repo_url` into a temporary staging
    /// directory and performs a three-way merge against `refs/fictil/upstream` and `HEAD`,
    /// always creating a pre-sync safety snapshot commit first.
    pub fn sync_upstream_and_merge(
        &self,
        repo_url: &str,
        manifest: &FictilManifest,
        proxy_env: &[(String, String)],
    ) -> Result<UpstreamSyncReport, SnapshotError> {
        git::sync_upstream_and_merge(self, repo_url, manifest, proxy_env)
    }

    pub fn list_snapshots(&self) -> Result<Vec<SnapshotInfo>, SnapshotError> {
        git::list_snapshots(self)
    }

    pub fn has_data_backup(&self, rev: &str) -> Result<bool, SnapshotError> {
        backup::has_data_backup(self, rev)
    }

    pub fn changed_files_between(
        &self,
        from_rev: &str,
        to_rev: &str,
    ) -> Result<Vec<String>, SnapshotError> {
        git::changed_files_between(self, from_rev, to_rev)
    }

    pub fn backup_runtime_data(
        &self,
        rev_id: &str,
        manifest: &FictilManifest,
        max_bytes: u64,
    ) -> Result<DataBackupResult, SnapshotError> {
        backup::backup_runtime_data(self, rev_id, manifest, max_bytes)
    }

    pub fn rollback(
        &self,
        target_rev: &str,
        manifest: &FictilManifest,
        restore_data: bool,
        uncommitted_ai_paths: &[PathBuf],
    ) -> Result<RollbackReport, SnapshotError> {
        rollback::rollback(self, target_rev, manifest, restore_data, uncommitted_ai_paths)
    }

    pub(crate) fn history_dir(&self) -> PathBuf {
        self.sandbox_dir.join(HISTORY_DIR_REL)
    }

    pub(crate) fn workspace_dir(&self) -> PathBuf {
        self.sandbox_dir.join(WORKSPACE_DIR_REL)
    }

    pub(crate) fn data_backups_dir(&self) -> PathBuf {
        self.sandbox_dir.join(DATA_BACKUPS_DIR_REL)
    }

    pub(crate) fn preserved_untracked_path(&self) -> PathBuf {
        self.sandbox_dir.join(PRESERVED_UNTRACKED_REL)
    }

    pub(crate) fn git(&self) -> git::GitRunner<'_> {
        git::GitRunner::new(self)
    }
}
