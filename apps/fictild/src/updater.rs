use crate::daemon::current_utc_rfc3339;
use fictil_core::{FictilRoot, Settings, UpdateChannel};
use fictil_host::{
    check_github_releases, download_and_verify_installer, load_verified_cached_installer,
    updates_root_dir, verify_downloaded_installer_on_disk, ChecksumStatus, DownloadedUpdateRecord,
    InstallerAssetInfo, ReleaseCandidate, UpdateDownloadProgress, UpdateSourceConfig,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const AUTO_CHECK_MIN_INTERVAL: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCoordinatorError {
    InvalidRequest(String),
}

impl UpdateCoordinatorError {
    pub fn into_message(self) -> String {
        match self {
            Self::InvalidRequest(msg) => msg,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    ReadyToInstall,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInstallerAssetSummary {
    pub name: String,
    pub size_bytes: u64,
    pub has_checksum_anchor: bool,
}

impl From<&InstallerAssetInfo> for UpdateInstallerAssetSummary {
    fn from(asset: &InstallerAssetInfo) -> Self {
        Self {
            name: asset.name.clone(),
            size_bytes: asset.size_bytes,
            has_checksum_anchor: asset.has_checksum_anchor,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAvailableReleaseSummary {
    pub version: String,
    pub tag_name: String,
    pub name: String,
    pub notes: String,
    pub published_at: Option<String>,
    pub html_url: String,
    pub is_prerelease: bool,
    pub installer_asset: Option<UpdateInstallerAssetSummary>,
}

impl From<&ReleaseCandidate> for UpdateAvailableReleaseSummary {
    fn from(release: &ReleaseCandidate) -> Self {
        Self {
            version: release.version.clone(),
            tag_name: release.tag_name.clone(),
            name: release.name.clone(),
            notes: release.notes.clone(),
            published_at: release.published_at.clone(),
            html_url: release.html_url.clone(),
            is_prerelease: release.is_prerelease,
            installer_asset: release
                .installer_asset
                .as_ref()
                .map(UpdateInstallerAssetSummary::from),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDownloadedSummary {
    pub version: String,
    pub file_path: String,
    pub file_size_bytes: u64,
    pub sha256: String,
    pub checksum_status: ChecksumStatus,
}

impl From<&DownloadedUpdateRecord> for UpdateDownloadedSummary {
    fn from(record: &DownloadedUpdateRecord) -> Self {
        Self {
            version: record.version.clone(),
            file_path: record.file_path.clone(),
            file_size_bytes: record.file_size_bytes,
            sha256: record.sha256.clone(),
            checksum_status: record.checksum_status,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStateSnapshot {
    pub current_version: String,
    pub channel: UpdateChannel,
    pub auto_update_enabled: bool,
    pub skipped_version: Option<String>,
    pub status: UpdateStateStatus,
    pub no_releases_for_channel: bool,
    pub last_checked_at: Option<String>,
    pub available_release: Option<UpdateAvailableReleaseSummary>,
    pub download_progress: Option<UpdateDownloadProgress>,
    pub downloaded_update: Option<UpdateDownloadedSummary>,
    pub error: Option<String>,
}

struct InnerState {
    generation: u64,
    current_version: String,
    channel: UpdateChannel,
    auto_update_enabled: bool,
    skipped_version: Option<String>,
    status: UpdateStateStatus,
    no_releases_for_channel: bool,
    last_checked_at: Option<String>,
    last_checked_instant: Option<Instant>,
    etag: Option<String>,
    available_release: Option<ReleaseCandidate>,
    download_progress: Option<UpdateDownloadProgress>,
    downloaded_update: Option<DownloadedUpdateRecord>,
    error: Option<String>,
    active_download_cancel: Option<CancellationToken>,
}

impl InnerState {
    fn snapshot(&self) -> UpdateStateSnapshot {
        UpdateStateSnapshot {
            current_version: self.current_version.clone(),
            channel: self.channel,
            auto_update_enabled: self.auto_update_enabled,
            skipped_version: self.skipped_version.clone(),
            status: self.status,
            no_releases_for_channel: self.no_releases_for_channel,
            last_checked_at: self.last_checked_at.clone(),
            available_release: self
                .available_release
                .as_ref()
                .map(UpdateAvailableReleaseSummary::from),
            download_progress: self.download_progress.clone(),
            downloaded_update: self
                .downloaded_update
                .as_ref()
                .map(UpdateDownloadedSummary::from),
            error: self.error.clone(),
        }
    }

    fn reconcile_on_disk(&mut self, root: &FictilRoot) {
        if self.status == UpdateStateStatus::ReadyToInstall {
            let valid = self.downloaded_update.as_ref().is_some_and(|rec| {
                Path::new(&rec.file_path).is_file()
                    && is_path_confined_to_updates_root(root, &rec.file_path)
            });
            if !valid {
                self.downloaded_update = None;
                self.status = if self.available_release.is_some() {
                    UpdateStateStatus::Available
                } else {
                    UpdateStateStatus::Idle
                };
            }
        }
    }
}

fn is_path_confined_to_updates_root(root: &FictilRoot, file_path: &str) -> bool {
    if file_path.trim().is_empty() {
        return false;
    }
    let updates_root = updates_root_dir(root);
    let Ok(updates_canon) = fs::canonicalize(&updates_root) else {
        return false;
    };
    let Ok(candidate_canon) = fs::canonicalize(Path::new(file_path)) else {
        return false;
    };
    candidate_canon.starts_with(&updates_canon) && candidate_canon != updates_canon
}

pub struct UpdateCoordinator {
    inner: Arc<StdMutex<InnerState>>,
    source: UpdateSourceConfig,
}

impl UpdateCoordinator {
    pub fn new(current_version: &str, settings: &Settings, source: UpdateSourceConfig) -> Self {
        Self {
            inner: Arc::new(StdMutex::new(InnerState {
                generation: 0,
                current_version: current_version.trim().to_string(),
                channel: settings.update_channel,
                auto_update_enabled: settings.auto_update_enabled,
                skipped_version: settings.skipped_update_version.clone(),
                status: UpdateStateStatus::Idle,
                no_releases_for_channel: false,
                last_checked_at: None,
                last_checked_instant: None,
                etag: None,
                available_release: None,
                download_progress: None,
                downloaded_update: None,
                error: None,
                active_download_cancel: None,
            })),
            source,
        }
    }

    pub fn source_config(&self) -> &UpdateSourceConfig {
        &self.source
    }

    pub fn is_downloading(&self) -> bool {
        let state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.status == UpdateStateStatus::Downloading || state.active_download_cancel.is_some()
    }

    pub fn snapshot(&self, root: Option<&FictilRoot>) -> UpdateStateSnapshot {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(root) = root {
            state.reconcile_on_disk(root);
        }
        state.snapshot()
    }

    pub async fn reconcile_verified_on_disk(&self, root: &FictilRoot) {
        let (expected_gen, candidate) = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.reconcile_on_disk(root);
            if state.status != UpdateStateStatus::ReadyToInstall {
                return;
            }
            (state.generation, state.downloaded_update.clone())
        };
        let Some(record) = candidate else {
            return;
        };
        let root_clone = root.clone();
        let record_clone = record.clone();
        let min_bytes = self.source.min_installer_bytes;
        let is_valid = tokio::task::spawn_blocking(move || {
            verify_downloaded_installer_on_disk(&root_clone, &record_clone, min_bytes).is_ok()
        })
        .await
        .unwrap_or(false);
        if !is_valid {
            self.invalidate_downloaded_update_matching(expected_gen, &record);
        }
    }

    pub fn invalidate_downloaded_update_matching(
        &self,
        expected_gen: u64,
        expected: &DownloadedUpdateRecord,
    ) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.generation != expected_gen || state.status != UpdateStateStatus::ReadyToInstall {
            return;
        }
        let matches = state.downloaded_update.as_ref().is_some_and(|rec| {
            rec.file_path == expected.file_path && rec.sha256 == expected.sha256
        });
        if matches {
            state.downloaded_update = None;
            state.download_progress = None;
            state.status = if state.available_release.is_some() {
                UpdateStateStatus::Available
            } else {
                UpdateStateStatus::Idle
            };
        }
    }

    pub fn reset_for_root_change(&self, next: &Settings) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.channel = next.update_channel;
        state.auto_update_enabled = next.auto_update_enabled;
        state.skipped_version = next.skipped_update_version.clone();
        state.generation = state.generation.saturating_add(1);
        if let Some(cancel) = state.active_download_cancel.take() {
            cancel.cancel();
        }
        state.etag = None;
        state.last_checked_at = None;
        state.last_checked_instant = None;
        state.available_release = None;
        state.downloaded_update = None;
        state.download_progress = None;
        state.error = None;
        state.no_releases_for_channel = false;
        state.status = UpdateStateStatus::Idle;
    }

    pub fn on_settings_updated(&self, next: &Settings) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.auto_update_enabled = next.auto_update_enabled;
        state.skipped_version = next.skipped_update_version.clone();
        if next.update_channel != state.channel {
            state.channel = next.update_channel;
            state.generation = state.generation.saturating_add(1);
            if let Some(cancel) = state.active_download_cancel.take() {
                cancel.cancel();
            }
            state.etag = None;
            state.last_checked_at = None;
            state.last_checked_instant = None;
            state.available_release = None;
            state.downloaded_update = None;
            state.download_progress = None;
            state.error = None;
            state.no_releases_for_channel = false;
            state.status = UpdateStateStatus::Idle;
        }
    }

    pub fn should_auto_check(&self, settings: &Settings) -> bool {
        if !settings.auto_update_enabled {
            return false;
        }
        let state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !matches!(
            state.status,
            UpdateStateStatus::Idle | UpdateStateStatus::UpToDate | UpdateStateStatus::Error
        ) {
            return false;
        }
        state
            .last_checked_instant
            .is_none_or(|t| t.elapsed() >= AUTO_CHECK_MIN_INTERVAL)
    }

    pub async fn check_for_updates(
        &self,
        root: Option<FictilRoot>,
        settings: Settings,
        force: bool,
    ) -> Result<UpdateStateSnapshot, UpdateCoordinatorError> {
        let (expected_gen, channel, current_version, cached_etag) = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(ref r) = root {
                state.reconcile_on_disk(r);
            }
            if state.status == UpdateStateStatus::Downloading {
                return Err(UpdateCoordinatorError::InvalidRequest(
                    "update download is currently in progress; cancel or wait before checking again"
                        .into(),
                ));
            }
            if state.status == UpdateStateStatus::Checking {
                return Ok(state.snapshot());
            }
            let expected_gen = state.generation;
            let channel = state.channel;
            let current_version = state.current_version.clone();
            let cached_etag = if force { None } else { state.etag.clone() };
            state.status = UpdateStateStatus::Checking;
            state.error = None;
            (expected_gen, channel, current_version, cached_etag)
        };

        let result = check_github_releases(
            &current_version,
            channel,
            &settings,
            cached_etag.as_deref(),
            &self.source,
        )
        .await;

        match result {
            Ok(outcome) => {
                if outcome.not_modified {
                    let mut state = self
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if state.generation != expected_gen {
                        return Ok(state.snapshot());
                    }
                    state.last_checked_at = Some(current_utc_rfc3339());
                    state.last_checked_instant = Some(Instant::now());
                    if outcome.etag.is_some() {
                        state.etag = outcome.etag;
                    }
                    if let Some(ref r) = root {
                        state.reconcile_on_disk(r);
                    }
                    let has_valid_download = state.downloaded_update.as_ref().is_some_and(|rec| {
                        state
                            .available_release
                            .as_ref()
                            .is_some_and(|rel| rel.version == rec.version)
                            && Path::new(&rec.file_path).is_file()
                    });
                    state.status = if has_valid_download {
                        UpdateStateStatus::ReadyToInstall
                    } else if state.available_release.is_some() {
                        state.downloaded_update = None;
                        UpdateStateStatus::Available
                    } else {
                        UpdateStateStatus::UpToDate
                    };
                    return Ok(state.snapshot());
                }

                if let Some(candidate) = outcome.candidate {
                    let cached = if let Some(ref r) = root {
                        let root_clone = r.clone();
                        let version_clone = candidate.version.clone();
                        let min_bytes = self.source.min_installer_bytes;
                        tokio::task::spawn_blocking(move || {
                            load_verified_cached_installer(
                                &root_clone,
                                &version_clone,
                                channel,
                                min_bytes,
                            )
                        })
                        .await
                        .ok()
                        .flatten()
                    } else {
                        None
                    };

                    let mut state = self
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if state.generation != expected_gen {
                        return Ok(state.snapshot());
                    }
                    state.last_checked_at = Some(current_utc_rfc3339());
                    state.last_checked_instant = Some(Instant::now());
                    state.etag = outcome.etag;
                    state.no_releases_for_channel = false;
                    state.error = None;
                    state.download_progress = None;
                    state.available_release = Some(candidate);
                    if let Some(rec) = cached {
                        state.downloaded_update = Some(rec);
                        state.status = UpdateStateStatus::ReadyToInstall;
                    } else {
                        state.downloaded_update = None;
                        state.status = UpdateStateStatus::Available;
                    }
                    return Ok(state.snapshot());
                }

                let mut state = self
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.generation != expected_gen {
                    return Ok(state.snapshot());
                }
                state.last_checked_at = Some(current_utc_rfc3339());
                state.last_checked_instant = Some(Instant::now());
                state.etag = outcome.etag;
                state.no_releases_for_channel = outcome.no_releases_for_channel;
                state.available_release = None;
                state.downloaded_update = None;
                state.download_progress = None;
                state.error = None;
                state.status = UpdateStateStatus::UpToDate;
                Ok(state.snapshot())
            }
            Err(err) => {
                let mut state = self
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.generation != expected_gen {
                    return Ok(state.snapshot());
                }
                state.last_checked_at = Some(current_utc_rfc3339());
                state.last_checked_instant = Some(Instant::now());
                state.status = UpdateStateStatus::Error;
                state.error = Some(err.to_string());
                Ok(state.snapshot())
            }
        }
    }

    pub async fn download_update(
        &self,
        root: FictilRoot,
        settings: Settings,
        disk_saver_gate: Arc<tokio::sync::RwLock<()>>,
    ) -> Result<UpdateStateSnapshot, UpdateCoordinatorError> {
        let (expected_gen, channel, release) = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.reconcile_on_disk(&root);
            if state.status == UpdateStateStatus::Downloading {
                return Ok(state.snapshot());
            }
            if state.status == UpdateStateStatus::Checking {
                return Err(UpdateCoordinatorError::InvalidRequest(
                    "update check is currently in progress; wait for it to finish before downloading"
                        .into(),
                ));
            }
            let release = state.available_release.clone().ok_or_else(|| {
                UpdateCoordinatorError::InvalidRequest(
                    "no update release is currently available to download".into(),
                )
            })?;
            if release.installer_asset.is_none() {
                return Err(UpdateCoordinatorError::InvalidRequest(
                    "available release does not include a compatible Windows installer asset"
                        .into(),
                ));
            }
            (state.generation, state.channel, release)
        };

        // Hold an owned read guard across the entire download task so Disk Saver
        // cannot acquire its exclusive write lock and wipe temp/updates mid-download.
        let ds_guard = disk_saver_gate.try_read_owned().map_err(|_| {
            UpdateCoordinatorError::InvalidRequest(
                "Disk Saver cleanup is currently running; retry shortly".into(),
            )
        })?;

        let cached = {
            let root_clone = root.clone();
            let version_clone = release.version.clone();
            let min_bytes = self.source.min_installer_bytes;
            tokio::task::spawn_blocking(move || {
                load_verified_cached_installer(&root_clone, &version_clone, channel, min_bytes)
            })
            .await
            .ok()
            .flatten()
        };

        let (cancel, initial_snapshot) = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.generation != expected_gen || state.channel != channel {
                return Ok(state.snapshot());
            }
            if state.status == UpdateStateStatus::Downloading {
                return Ok(state.snapshot());
            }
            if state.status == UpdateStateStatus::Checking {
                return Err(UpdateCoordinatorError::InvalidRequest(
                    "update check is currently in progress; wait for it to finish before downloading"
                        .into(),
                ));
            }
            let release_still_current = state
                .available_release
                .as_ref()
                .is_some_and(|r| r.version == release.version && r.installer_asset.is_some());
            if !release_still_current {
                return Ok(state.snapshot());
            }
            if let Some(rec) = cached {
                state.downloaded_update = Some(rec);
                state.download_progress = None;
                state.error = None;
                state.status = UpdateStateStatus::ReadyToInstall;
                return Ok(state.snapshot());
            }
            let cancel = CancellationToken::new();
            let total_bytes = release
                .installer_asset
                .as_ref()
                .map(|a| a.size_bytes)
                .filter(|&s| s > 0);
            state.status = UpdateStateStatus::Downloading;
            state.downloaded_update = None;
            state.error = None;
            state.download_progress = Some(UpdateDownloadProgress {
                downloaded_bytes: 0,
                total_bytes,
                percent: Some(0.0),
            });
            state.active_download_cancel = Some(cancel.clone());
            (cancel, state.snapshot())
        };

        let inner = Arc::clone(&self.inner);
        let source = self.source.clone();
        tokio::spawn(async move {
            let _ds_guard = ds_guard;
            let progress_inner = Arc::clone(&inner);
            let on_progress: Arc<dyn Fn(UpdateDownloadProgress) + Send + Sync> =
                Arc::new(move |progress| {
                    let mut state = progress_inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if state.generation == expected_gen
                        && state.status == UpdateStateStatus::Downloading
                    {
                        state.download_progress = Some(progress);
                    }
                });

            let outcome = download_and_verify_installer(
                &root,
                channel,
                &release,
                &settings,
                &source,
                cancel.clone(),
                on_progress,
            )
            .await;

            let mut state = inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.generation != expected_gen {
                return;
            }
            state.active_download_cancel = None;
            state.download_progress = None;
            match outcome {
                Ok(record) => {
                    state.downloaded_update = Some(record);
                    state.status = UpdateStateStatus::ReadyToInstall;
                    state.error = None;
                }
                Err(err) => {
                    if cancel.is_cancelled() {
                        state.status = if state.available_release.is_some() {
                            UpdateStateStatus::Available
                        } else {
                            UpdateStateStatus::Idle
                        };
                        state.error = None;
                    } else {
                        state.status = UpdateStateStatus::Error;
                        state.error = Some(err.to_string());
                    }
                }
            }
        });

        Ok(initial_snapshot)
    }

    pub fn cancel_download(&self) -> UpdateStateSnapshot {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let had_active = state.active_download_cancel.is_some()
            || state.status == UpdateStateStatus::Downloading;
        if let Some(cancel) = state.active_download_cancel.take() {
            cancel.cancel();
        }
        if had_active {
            state.generation = state.generation.saturating_add(1);
            state.download_progress = None;
            if state.status == UpdateStateStatus::Downloading {
                state.status = if state.available_release.is_some() {
                    UpdateStateStatus::Available
                } else {
                    UpdateStateStatus::Idle
                };
                state.error = None;
            }
        }
        state.snapshot()
    }

    pub fn ready_download_record(
        &self,
        root: &FictilRoot,
    ) -> Result<DownloadedUpdateRecord, UpdateCoordinatorError> {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.reconcile_on_disk(root);
        if state.status != UpdateStateStatus::ReadyToInstall {
            return Err(UpdateCoordinatorError::InvalidRequest(
                "no verified update installer is ready to install".into(),
            ));
        }
        state.downloaded_update.clone().ok_or_else(|| {
            UpdateCoordinatorError::InvalidRequest(
                "no verified update installer is ready to install".into(),
            )
        })
    }

    #[cfg(test)]
    pub(crate) fn set_ready_download_for_test(
        &self,
        release: ReleaseCandidate,
        record: DownloadedUpdateRecord,
    ) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.available_release = Some(release);
        state.downloaded_update = Some(record);
        state.download_progress = None;
        state.status = UpdateStateStatus::ReadyToInstall;
        state.error = None;
    }
}

#[cfg(debug_assertions)]
fn normalize_loopback_api_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let prefix_len = if lower.starts_with("http://127.0.0.1:") {
        "http://127.0.0.1:".len()
    } else if lower.starts_with("http://localhost:") {
        "http://localhost:".len()
    } else {
        return None;
    };
    let rest = &trimmed[prefix_len..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let port_str = &rest[..authority_end];
    if port_str.is_empty()
        || !port_str.bytes().all(|b| b.is_ascii_digit())
        || port_str.parse::<u16>().ok().filter(|&p| p > 0).is_none()
    {
        return None;
    }
    let tail = &rest[authority_end..];
    let tail_normalized = if tail.is_empty() || tail == "/" {
        "/repos/plumbauris/Fictil/releases?per_page=20"
    } else {
        tail
    };
    Some(format!("http://127.0.0.1:{port_str}{tail_normalized}"))
}

pub fn resolve_default_source_config() -> UpdateSourceConfig {
    #[cfg(debug_assertions)]
    {
        if let Ok(base) = std::env::var("FICTIL_UPDATE_API_BASE") {
            if let Some(releases_api_url) = normalize_loopback_api_url(&base) {
                return UpdateSourceConfig {
                    releases_api_url,
                    allow_loopback_http: true,
                    min_installer_bytes: 64,
                };
            }
        }
    }
    UpdateSourceConfig::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::{header, HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::Router;
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Notify;

    #[derive(Clone)]
    struct MockServerState {
        base_url: String,
        slow_download_url: String,
        releases_calls: Arc<AtomicUsize>,
        download_calls: Arc<AtomicUsize>,
        slow_download: Arc<AtomicBool>,
        download_started: Arc<Notify>,
        release_download_chunk: Arc<Notify>,
        slow_releases: Arc<AtomicBool>,
        releases_started: Arc<Notify>,
        release_releases_resp: Arc<Notify>,
        installer_bytes: Arc<Vec<u8>>,
        installer_sha256: String,
        include_preview_only: Arc<AtomicBool>,
    }

    fn make_fake_pe(tag: &str, size: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(size.max(64));
        bytes.extend_from_slice(b"MZ");
        bytes.extend_from_slice(tag.as_bytes());
        bytes.resize(size.max(64), b'X');
        bytes
    }

    fn sha256_hex(data: &[u8]) -> String {
        let digest = Sha256::digest(data);
        let mut out = String::with_capacity(digest.len() * 2);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    async fn mock_releases(State(state): State<MockServerState>, headers: HeaderMap) -> Response {
        state.releases_calls.fetch_add(1, Ordering::SeqCst);
        if state.slow_releases.load(Ordering::SeqCst) {
            state.releases_started.notify_one();
            state.release_releases_resp.notified().await;
        }
        let etag = "\"etag-v2\"";
        if headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok())
            == Some(etag)
        {
            return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response();
        }
        let preview_only = state.include_preview_only.load(Ordering::SeqCst);
        let dl_url = state.slow_download_url.clone();
        let body = if preview_only {
            serde_json::json!([
                {
                    "tag_name": "v0.3.0-beta.1",
                    "name": "Fictil v0.3.0-beta.1",
                    "body": "### Preview\n- New stuff",
                    "draft": false,
                    "prerelease": true,
                    "published_at": "2027-01-01T08:00:00Z",
                    "html_url": format!("{}/releases/tag/v0.3.0-beta.1", state.base_url),
                    "assets": [
                        {
                            "name": "Fictil.Studio_0.3.0-beta.1_x64-setup.exe",
                            "browser_download_url": dl_url,
                            "size": state.installer_bytes.len(),
                            "digest": format!("sha256:{}", state.installer_sha256)
                        }
                    ]
                }
            ])
        } else {
            serde_json::json!([
                {
                    "tag_name": "v0.2.0",
                    "name": "Fictil v0.2.0",
                    "body": "### Highlights\n- Faster updates",
                    "draft": false,
                    "prerelease": false,
                    "published_at": "2027-01-01T08:00:00Z",
                    "html_url": format!("{}/releases/tag/v0.2.0", state.base_url),
                    "assets": [
                        {
                            "name": "Fictil.Studio_0.2.0_x64-setup.exe",
                            "browser_download_url": dl_url,
                            "size": state.installer_bytes.len(),
                            "digest": format!("sha256:{}", state.installer_sha256)
                        }
                    ]
                }
            ])
        };
        (
            StatusCode::OK,
            [
                (header::ETAG, etag),
                (header::CONTENT_TYPE, "application/json"),
            ],
            body.to_string(),
        )
            .into_response()
    }

    async fn spawn_slow_download_server(
        installer_bytes: Arc<Vec<u8>>,
        download_calls: Arc<AtomicUsize>,
        slow_download: Arc<AtomicBool>,
        download_started: Arc<Notify>,
        release_download_chunk: Arc<Notify>,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let bytes = Arc::clone(&installer_bytes);
                let calls = Arc::clone(&download_calls);
                let slow = Arc::clone(&slow_download);
                let started = Arc::clone(&download_started);
                let release = Arc::clone(&release_download_chunk);
                tokio::spawn(async move {
                    let mut req_buf = [0u8; 2048];
                    let _ = socket.read(&mut req_buf).await;
                    calls.fetch_add(1, Ordering::SeqCst);
                    let headers = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    if socket.write_all(headers.as_bytes()).await.is_err() {
                        return;
                    }
                    if slow.load(Ordering::SeqCst) {
                        if socket.write_all(&bytes[..32]).await.is_err() {
                            return;
                        }
                        let _ = socket.flush().await;
                        started.notify_one();
                        release.notified().await;
                        let _ = socket.write_all(&bytes[32..]).await;
                    } else {
                        let _ = socket.write_all(&bytes).await;
                    }
                    let _ = socket.flush().await;
                });
            }
        });
        format!("http://127.0.0.1:{}/download/slow.exe", addr.port())
    }

    async fn spawn_mock_server(
        installer_bytes: Vec<u8>,
        preview_only: bool,
    ) -> (MockServerState, UpdateSourceConfig) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://127.0.0.1:{}", addr.port());
        let sha = sha256_hex(&installer_bytes);
        let installer_arc = Arc::new(installer_bytes);
        let download_calls = Arc::new(AtomicUsize::new(0));
        let slow_download = Arc::new(AtomicBool::new(false));
        let download_started = Arc::new(Notify::new());
        let release_download_chunk = Arc::new(Notify::new());
        let slow_download_url = spawn_slow_download_server(
            Arc::clone(&installer_arc),
            Arc::clone(&download_calls),
            Arc::clone(&slow_download),
            Arc::clone(&download_started),
            Arc::clone(&release_download_chunk),
        )
        .await;
        let state = MockServerState {
            base_url: base_url.clone(),
            slow_download_url,
            releases_calls: Arc::new(AtomicUsize::new(0)),
            download_calls,
            slow_download,
            download_started,
            release_download_chunk,
            slow_releases: Arc::new(AtomicBool::new(false)),
            releases_started: Arc::new(Notify::new()),
            release_releases_resp: Arc::new(Notify::new()),
            installer_bytes: installer_arc,
            installer_sha256: sha,
            include_preview_only: Arc::new(AtomicBool::new(preview_only)),
        };
        let app = Router::new()
            .route("/repos/plumbauris/Fictil/releases", get(mock_releases))
            .with_state(state.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let source = UpdateSourceConfig {
            releases_api_url: format!("{base_url}/repos/plumbauris/Fictil/releases?per_page=20"),
            allow_loopback_http: true,
            min_installer_bytes: 64,
        };
        (state, source)
    }

    async fn wait_for_status(
        coord: &UpdateCoordinator,
        root: &FictilRoot,
        expected: UpdateStateStatus,
    ) -> UpdateStateSnapshot {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snap = coord.snapshot(Some(root));
            if snap.status == expected {
                return snap;
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for status {expected:?}, last snapshot: {snap:?}");
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    #[tokio::test]
    async fn update_coordinator_check_download_cancel_and_reuse_cached_installer() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let settings = Settings::default();
        let pe = make_fake_pe("STABLE-0.2.0", 2048);
        let (mock, source) = spawn_mock_server(pe, false).await;
        let coord = UpdateCoordinator::new("0.1.0", &settings, source);
        let ds_gate = Arc::new(tokio::sync::RwLock::new(()));

        // 1. Check transitions Idle -> Available with exact JSON fields.
        let snap = coord
            .check_for_updates(Some(root.clone()), settings.clone(), false)
            .await
            .unwrap();
        assert_eq!(snap.status, UpdateStateStatus::Available);
        let rel = snap.available_release.as_ref().unwrap();
        assert_eq!(rel.version, "0.2.0");
        assert_eq!(rel.tag_name, "v0.2.0");
        assert!(snap.last_checked_at.is_some());
        let json_val = serde_json::to_value(&snap).unwrap();
        assert_eq!(json_val["currentVersion"], "0.1.0");
        assert_eq!(json_val["channel"], "stable");
        assert_eq!(json_val["autoUpdateEnabled"], true);
        assert_eq!(json_val["status"], "available");
        assert_eq!(json_val["noReleasesForChannel"], false);
        assert_eq!(
            json_val["availableRelease"]["installerAsset"]["hasChecksumAnchor"],
            true
        );

        // 2. Non-forced second check hits 304 Not Modified and preserves Available state.
        let snap_304 = coord
            .check_for_updates(Some(root.clone()), settings.clone(), false)
            .await
            .unwrap();
        assert_eq!(snap_304.status, UpdateStateStatus::Available);
        assert_eq!(
            snap_304.available_release.as_ref().unwrap().version,
            "0.2.0"
        );

        // 3. Slow download holds disk_saver_gate read guard; cancel interrupts and cleans .part.
        mock.slow_download.store(true, Ordering::SeqCst);
        let dl_snap = coord
            .download_update(root.clone(), settings.clone(), Arc::clone(&ds_gate))
            .await
            .unwrap();
        assert_eq!(dl_snap.status, UpdateStateStatus::Downloading);
        tokio::time::timeout(Duration::from_secs(3), mock.download_started.notified())
            .await
            .expect("download should have started streaming");
        assert!(
            ds_gate.try_write().is_err(),
            "disk_saver_gate write lock must be blocked while download is active"
        );
        // Check during download must fail.
        assert!(coord
            .check_for_updates(Some(root.clone()), settings.clone(), true)
            .await
            .is_err());

        let cancelled = coord.cancel_download();
        assert_eq!(cancelled.status, UpdateStateStatus::Available);
        assert!(cancelled.download_progress.is_none());
        mock.release_download_chunk.notify_waiters();
        // Wait for background task to unwind and release disk_saver_gate.
        let deadline = Instant::now() + Duration::from_secs(3);
        while ds_gate.try_write().is_err() {
            assert!(
                Instant::now() < deadline,
                "disk_saver_gate read guard was not released after cancel"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let version_dir = fictil_host::updates_root_dir(&root).join("0.2.0");
        assert!(
            !version_dir
                .join("Fictil.Studio_0.2.0_x64-setup.exe")
                .exists(),
            "cancelled download must not produce final .exe"
        );
        assert!(
            !version_dir
                .join("Fictil.Studio_0.2.0_x64-setup.exe.part")
                .exists(),
            "cancelled download must clean up .part file"
        );

        // 4. Fast download completes to ReadyToInstall with verified checksum.
        mock.slow_download.store(false, Ordering::SeqCst);
        let dl_count_before = mock.download_calls.load(Ordering::SeqCst);
        coord
            .download_update(root.clone(), settings.clone(), Arc::clone(&ds_gate))
            .await
            .unwrap();
        let ready = wait_for_status(&coord, &root, UpdateStateStatus::ReadyToInstall).await;
        let rec = ready.downloaded_update.as_ref().unwrap();
        assert_eq!(rec.version, "0.2.0");
        assert_eq!(rec.checksum_status, ChecksumStatus::Verified);
        assert!(Path::new(&rec.file_path).is_file());
        assert_eq!(
            serde_json::to_value(&ready).unwrap()["downloadedUpdate"]["checksumStatus"],
            "verified"
        );
        assert_eq!(mock.download_calls.load(Ordering::SeqCst), dl_count_before + 1);
        assert!(ds_gate.try_write().is_ok());

        // 5. Force check recognizes verified cached installer directly as ReadyToInstall.
        let recheck = coord
            .check_for_updates(Some(root.clone()), settings.clone(), true)
            .await
            .unwrap();
        assert_eq!(recheck.status, UpdateStateStatus::ReadyToInstall);
        assert_eq!(mock.download_calls.load(Ordering::SeqCst), dl_count_before + 1);

        // 6. Fresh coordinator checking & downloading reuses verified cached installer without HTTP download.
        let coord2 = UpdateCoordinator::new("0.1.0", &settings, coord.source_config().clone());
        let snap2 = coord2
            .check_for_updates(Some(root.clone()), settings.clone(), true)
            .await
            .unwrap();
        assert_eq!(snap2.status, UpdateStateStatus::ReadyToInstall);
        let dl2 = coord2
            .download_update(root.clone(), settings.clone(), Arc::clone(&ds_gate))
            .await
            .unwrap();
        assert_eq!(dl2.status, UpdateStateStatus::ReadyToInstall);
        assert_eq!(
            mock.download_calls.load(Ordering::SeqCst),
            dl_count_before + 1,
            "cached verified installer must be reused without re-downloading"
        );
    }

    #[tokio::test]
    async fn channel_switch_cancels_inflight_download_and_clears_stale_release() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let mut settings = Settings::default();
        settings.update_channel = UpdateChannel::Preview;
        let pe = make_fake_pe("PREVIEW-0.3.0", 2048);
        let (mock, source) = spawn_mock_server(pe, true).await;
        let coord = Arc::new(UpdateCoordinator::new("0.1.0", &settings, source));
        let ds_gate = Arc::new(tokio::sync::RwLock::new(()));

        // 1. Discover preview release and start slow download.
        let snap = coord
            .check_for_updates(Some(root.clone()), settings.clone(), true)
            .await
            .unwrap();
        assert_eq!(snap.status, UpdateStateStatus::Available);
        assert_eq!(
            snap.available_release.as_ref().unwrap().version,
            "0.3.0-beta.1"
        );

        mock.slow_download.store(true, Ordering::SeqCst);
        let dl = coord
            .download_update(root.clone(), settings.clone(), Arc::clone(&ds_gate))
            .await
            .unwrap();
        assert_eq!(dl.status, UpdateStateStatus::Downloading);
        tokio::time::timeout(Duration::from_secs(3), mock.download_started.notified())
            .await
            .expect("preview download should start");

        // 2. Switch channel to Stable while preview download is in flight.
        settings.update_channel = UpdateChannel::Stable;
        coord.on_settings_updated(&settings);
        let after_switch = coord.snapshot(Some(&root));
        assert_eq!(after_switch.channel, UpdateChannel::Stable);
        assert_eq!(after_switch.status, UpdateStateStatus::Idle);
        assert!(after_switch.available_release.is_none());
        assert!(after_switch.downloaded_update.is_none());
        assert!(after_switch.download_progress.is_none());
        assert!(after_switch.error.is_none());
        assert!(!after_switch.no_releases_for_channel);

        // Let the old download finish unwinding; generation guard must prevent state overwrite.
        mock.release_download_chunk.notify_waiters();
        let deadline = Instant::now() + Duration::from_secs(3);
        while ds_gate.try_write().is_err() {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let settled = coord.snapshot(Some(&root));
        assert_eq!(settled.channel, UpdateChannel::Stable);
        assert_eq!(settled.status, UpdateStateStatus::Idle);
        assert!(settled.available_release.is_none());
        assert!(settled.downloaded_update.is_none());

        // 3. Also verify stale check_for_updates callback cannot overwrite after channel switch.
        mock.slow_releases.store(true, Ordering::SeqCst);
        let coord_clone = Arc::clone(&coord);
        let root_clone = root.clone();
        let stale_settings = settings.clone();
        let check_task = tokio::spawn(async move {
            coord_clone
                .check_for_updates(Some(root_clone), stale_settings, true)
                .await
        });
        tokio::time::timeout(Duration::from_secs(3), mock.releases_started.notified())
            .await
            .expect("check should hit mock server");
        settings.update_channel = UpdateChannel::Preview;
        coord.on_settings_updated(&settings);
        mock.release_releases_resp.notify_waiters();
        let _ = check_task.await.unwrap();
        let final_snap = coord.snapshot(Some(&root));
        assert_eq!(final_snap.channel, UpdateChannel::Preview);
        assert_eq!(final_snap.status, UpdateStateStatus::Idle);
        assert!(final_snap.available_release.is_none());
    }

    #[tokio::test]
    async fn disk_saver_removal_reconciles_ready_to_install_back_to_available() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let settings = Settings::default();
        let pe = make_fake_pe("STABLE-RECONCILE", 1024);
        let (_mock, source) = spawn_mock_server(pe, false).await;
        let coord = UpdateCoordinator::new("0.1.0", &settings, source);
        let ds_gate = Arc::new(tokio::sync::RwLock::new(()));

        coord
            .check_for_updates(Some(root.clone()), settings.clone(), true)
            .await
            .unwrap();
        coord
            .download_update(root.clone(), settings.clone(), Arc::clone(&ds_gate))
            .await
            .unwrap();
        let ready = wait_for_status(&coord, &root, UpdateStateStatus::ReadyToInstall).await;
        let exe_path = ready.downloaded_update.as_ref().unwrap().file_path.clone();
        assert!(Path::new(&exe_path).is_file());

        // Simulate Disk Saver or user removing the cached installer.
        fs::remove_file(&exe_path).unwrap();
        let reconciled = coord.snapshot(Some(&root));
        assert_eq!(reconciled.status, UpdateStateStatus::Available);
        assert!(reconciled.downloaded_update.is_none());
        assert_eq!(
            reconciled.available_release.as_ref().unwrap().version,
            "0.2.0"
        );

        // Verify download_update fails closed while Disk Saver holds write lock.
        let ds_write = ds_gate.write().await;
        let err = coord
            .download_update(root.clone(), settings.clone(), Arc::clone(&ds_gate))
            .await
            .unwrap_err();
        match err {
            UpdateCoordinatorError::InvalidRequest(msg) => {
                assert!(msg.contains("Disk Saver"), "unexpected error: {msg}");
            }
        }
        drop(ds_write);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn normalize_loopback_api_url_accepts_only_loopback_without_userinfo() {
        assert_eq!(
            normalize_loopback_api_url("http://127.0.0.1:43123"),
            Some("http://127.0.0.1:43123/repos/plumbauris/Fictil/releases?per_page=20".into())
        );
        assert_eq!(
            normalize_loopback_api_url("http://localhost:43123/releases?per_page=5"),
            Some("http://127.0.0.1:43123/releases?per_page=5".into())
        );
        assert_eq!(normalize_loopback_api_url("https://example.com/releases"), None);
        assert_eq!(normalize_loopback_api_url("http://127.0.0.1:0/releases"), None);
        assert_eq!(normalize_loopback_api_url("http://127.0.0.1:80@evil.com/releases"), None);
        assert_eq!(normalize_loopback_api_url("http://127.0.0.1:notaport"), None);
    }

    #[tokio::test]
    async fn root_change_same_channel_resets_state_and_confinement_rejects_foreign_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root_a = FictilRoot::new(tmp.path().join("FictilA")).unwrap();
        let root_b = FictilRoot::new(tmp.path().join("FictilB")).unwrap();
        root_a.ensure_layout().unwrap();
        root_b.ensure_layout().unwrap();
        let settings = Settings::default();
        let pe = make_fake_pe("ROOT-A", 1024);
        let (_mock, source) = spawn_mock_server(pe, false).await;
        let coord = UpdateCoordinator::new("0.1.0", &settings, source);
        let ds_gate = Arc::new(tokio::sync::RwLock::new(()));

        coord
            .check_for_updates(Some(root_a.clone()), settings.clone(), true)
            .await
            .unwrap();
        coord
            .download_update(root_a.clone(), settings.clone(), Arc::clone(&ds_gate))
            .await
            .unwrap();
        let ready = wait_for_status(&coord, &root_a, UpdateStateStatus::ReadyToInstall).await;
        assert!(ready.downloaded_update.is_some());

        // Confinement check: viewing Root A's downloaded record against Root B must invalidate it.
        let foreign_snap = coord.snapshot(Some(&root_b));
        assert_eq!(foreign_snap.status, UpdateStateStatus::Available);
        assert!(foreign_snap.downloaded_update.is_none());

        // Reset on same-channel root switch unconditionally clears release, etag, timestamps, and status.
        coord.reset_for_root_change(&settings);
        let reset_snap = coord.snapshot(Some(&root_b));
        assert_eq!(reset_snap.channel, UpdateChannel::Stable);
        assert_eq!(reset_snap.status, UpdateStateStatus::Idle);
        assert!(reset_snap.available_release.is_none());
        assert!(reset_snap.downloaded_update.is_none());
        assert!(reset_snap.download_progress.is_none());
        assert!(reset_snap.last_checked_at.is_none());
        assert!(reset_snap.error.is_none());
        assert!(!reset_snap.no_releases_for_channel);
    }

    #[tokio::test]
    async fn tampered_installer_on_disk_reverts_ready_to_install_to_available_and_redownloads() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();
        let settings = Settings::default();
        let pe = make_fake_pe("VALID-PE", 1024);
        let (mock, source) = spawn_mock_server(pe, false).await;
        let coord = UpdateCoordinator::new("0.1.0", &settings, source);
        let ds_gate = Arc::new(tokio::sync::RwLock::new(()));

        coord
            .check_for_updates(Some(root.clone()), settings.clone(), true)
            .await
            .unwrap();
        coord
            .download_update(root.clone(), settings.clone(), Arc::clone(&ds_gate))
            .await
            .unwrap();
        let ready = wait_for_status(&coord, &root, UpdateStateStatus::ReadyToInstall).await;
        let exe_path = ready.downloaded_update.as_ref().unwrap().file_path.clone();
        let dl_calls_before = mock.download_calls.load(Ordering::SeqCst);

        // Tamper with the on-disk .exe without deleting it.
        fs::write(&exe_path, b"CORRUPTED_NOT_MZ").unwrap();

        coord.reconcile_verified_on_disk(&root).await;
        let reverted = coord.snapshot(Some(&root));
        assert_eq!(reverted.status, UpdateStateStatus::Available);
        assert!(reverted.downloaded_update.is_none());
        assert_eq!(
            reverted.available_release.as_ref().unwrap().version,
            "0.2.0"
        );

        // User can immediately re-download after corruption is detected.
        coord
            .download_update(root.clone(), settings.clone(), Arc::clone(&ds_gate))
            .await
            .unwrap();
        let redownloaded = wait_for_status(&coord, &root, UpdateStateStatus::ReadyToInstall).await;
        let redownloaded_rec = redownloaded.downloaded_update.as_ref().unwrap();
        assert_eq!(mock.download_calls.load(Ordering::SeqCst), dl_calls_before + 1);

        // A stale generation must not invalidate the current ReadyToInstall record.
        let current_gen = {
            coord
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .generation
        };
        let matching_rec = {
            coord
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .downloaded_update
                .clone()
                .unwrap()
        };
        assert_eq!(matching_rec.file_path, redownloaded_rec.file_path);
        coord.invalidate_downloaded_update_matching(current_gen.wrapping_add(1), &matching_rec);
        let still_ready = coord.snapshot(Some(&root));
        assert_eq!(still_ready.status, UpdateStateStatus::ReadyToInstall);
        assert!(still_ready.downloaded_update.is_some());
    }
}
