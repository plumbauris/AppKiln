use crate::{is_reparse_or_symlink, write_atomic, HostError};
use fictil_core::{FictilRoot, MirrorConfig, MirrorPreset, Settings, UpdateChannel};
use fictil_sandbox::apply_system_proxy_to_reqwest;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE, ETAG, IF_NONE_MATCH, USER_AGENT};
use reqwest::redirect::Policy as RedirectPolicy;
use reqwest::{Client, ClientBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    CreateProcessW, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS, PROCESS_INFORMATION, STARTUPINFOW,
};

pub const DEFAULT_GITHUB_REPO_OWNER: &str = "plumbauris";
pub const DEFAULT_GITHUB_REPO_NAME: &str = "Fictil";
pub const DEFAULT_RELEASES_API_URL: &str =
    "https://api.github.com/repos/plumbauris/Fictil/releases?per_page=20";

const ALLOWED_GITHUB_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "api.github.com",
];

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const METADATA_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(60);
const PROGRESS_THROTTLE: Duration = Duration::from_millis(150);
const DEFAULT_MIN_INSTALLER_BYTES: u64 = 100 * 1024;
const MAX_RELEASES_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_SHA256SUMS_BYTES: usize = 1024 * 1024;
const MAX_INSTALLER_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
const MAX_SEGMENT_LEN: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum PrereleaseId {
    Numeric(String),
    AlphaNum(String),
}

impl Ord for PrereleaseId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.len().cmp(&b.len()).then_with(|| a.cmp(b)),
            (Self::Numeric(_), Self::AlphaNum(_)) => Ordering::Less,
            (Self::AlphaNum(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNum(a), Self::AlphaNum(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PrereleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for PrereleaseId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Numeric(s) | Self::AlphaNum(s) => f.write_str(s),
        }
    }
}

/// SemVer 2.0.0 version supporting optional leading `v`/`V`, prerelease ordering,
/// and build metadata ignored for equality and ordering.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AppSemVer {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Vec<PrereleaseId>,
}

impl AppSemVer {
    pub fn major(&self) -> u64 {
        self.major
    }

    pub fn minor(&self) -> u64 {
        self.minor
    }

    pub fn patch(&self) -> u64 {
        self.patch
    }

    pub fn is_prerelease(&self) -> bool {
        !self.prerelease.is_empty()
    }
}

impl Ord for AppSemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (a, b) in self.prerelease.iter().zip(other.prerelease.iter()) {
                        match a.cmp(b) {
                            Ordering::Equal => continue,
                            non_eq => return non_eq,
                        }
                    }
                    self.prerelease.len().cmp(&other.prerelease.len())
                }
            })
    }
}

impl PartialOrd for AppSemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for AppSemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.prerelease.is_empty() {
            f.write_str("-")?;
            for (idx, id) in self.prerelease.iter().enumerate() {
                if idx > 0 {
                    f.write_str(".")?;
                }
                fmt::Display::fmt(id, f)?;
            }
        }
        Ok(())
    }
}

fn parse_core_number(part: &str, raw: &str) -> Result<u64, HostError> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(HostError::Update(format!("invalid SemVer version '{raw}'")));
    }
    if part.len() > 1 && part.starts_with('0') {
        return Err(HostError::Update(format!(
            "invalid SemVer leading zero in '{raw}'"
        )));
    }
    part.parse::<u64>()
        .map_err(|_| HostError::Update(format!("SemVer number overflow in '{raw}'")))
}

impl FromStr for AppSemVer {
    type Err = HostError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let trimmed = raw.trim();
        let without_v = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);

        let (without_build, build_opt) = match without_v.split_once('+') {
            Some((left, build)) => (left, Some(build)),
            None => (without_v, None),
        };
        if let Some(build) = build_opt {
            if build.is_empty() {
                return Err(HostError::Update(format!(
                    "empty SemVer build metadata in '{raw}'"
                )));
            }
            for id in build.split('.') {
                if id.is_empty()
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return Err(HostError::Update(format!(
                        "invalid SemVer build metadata in '{raw}'"
                    )));
                }
            }
        }

        let (core, pre_opt) = match without_build.split_once('-') {
            Some((left, pre)) => (left, Some(pre)),
            None => (without_build, None),
        };

        let mut core_parts = core.split('.');
        let major_str = core_parts
            .next()
            .ok_or_else(|| HostError::Update(format!("invalid SemVer version '{raw}'")))?;
        let minor_str = core_parts
            .next()
            .ok_or_else(|| HostError::Update(format!("invalid SemVer version '{raw}'")))?;
        let patch_str = core_parts
            .next()
            .ok_or_else(|| HostError::Update(format!("invalid SemVer version '{raw}'")))?;
        if core_parts.next().is_some() {
            return Err(HostError::Update(format!("invalid SemVer version '{raw}'")));
        }

        let major = parse_core_number(major_str, raw)?;
        let minor = parse_core_number(minor_str, raw)?;
        let patch = parse_core_number(patch_str, raw)?;

        let mut prerelease = Vec::new();
        if let Some(pre) = pre_opt {
            if pre.is_empty() {
                return Err(HostError::Update(format!(
                    "empty SemVer prerelease in '{raw}'"
                )));
            }
            for id in pre.split('.') {
                if id.is_empty()
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return Err(HostError::Update(format!(
                        "invalid SemVer prerelease identifier in '{raw}'"
                    )));
                }
                if id.bytes().all(|b| b.is_ascii_digit()) {
                    if id.len() > 1 && id.starts_with('0') {
                        return Err(HostError::Update(format!(
                            "leading zero in numeric SemVer prerelease in '{raw}'"
                        )));
                    }
                    prerelease.push(PrereleaseId::Numeric(id.to_string()));
                } else {
                    prerelease.push(PrereleaseId::AlphaNum(id.to_string()));
                }
            }
        }

        Ok(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecksumStatus {
    Verified,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallerAssetInfo {
    pub name: String,
    pub download_url: String,
    pub size_bytes: u64,
    pub api_sha256: Option<String>,
    pub checksum_asset_url: Option<String>,
    pub has_checksum_anchor: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseCandidate {
    pub version: String,
    pub tag_name: String,
    pub name: String,
    pub notes: String,
    pub published_at: Option<String>,
    pub html_url: String,
    pub is_prerelease: bool,
    pub installer_asset: Option<InstallerAssetInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckOutcome {
    pub candidate: Option<ReleaseCandidate>,
    pub etag: Option<String>,
    pub not_modified: bool,
    pub no_releases_for_channel: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadedUpdateRecord {
    pub version: String,
    pub channel: UpdateChannel,
    pub asset_name: String,
    pub file_path: String,
    pub file_size_bytes: u64,
    pub sha256: String,
    pub checksum_status: ChecksumStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateSourceConfig {
    pub releases_api_url: String,
    pub allow_loopback_http: bool,
    pub min_installer_bytes: u64,
}

impl Default for UpdateSourceConfig {
    fn default() -> Self {
        Self {
            releases_api_url: DEFAULT_RELEASES_API_URL.to_string(),
            allow_loopback_http: false,
            min_installer_bytes: DEFAULT_MIN_INSTALLER_BYTES,
        }
    }
}

#[derive(Deserialize)]
struct GitHubReleaseDto {
    tag_name: String,
    name: Option<String>,
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    published_at: Option<String>,
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAssetDto>,
}

#[derive(Deserialize)]
struct GitHubAssetDto {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    digest: Option<String>,
}

pub fn updates_root_dir(root: &FictilRoot) -> PathBuf {
    root.temp_dir().join("updates")
}

/// Queries GitHub Releases for the latest release strictly newer than `current_version`
/// matching the requested `UpdateChannel`.
pub async fn check_github_releases(
    current_version: &str,
    channel: UpdateChannel,
    settings: &Settings,
    cached_etag: Option<&str>,
    source: &UpdateSourceConfig,
) -> Result<UpdateCheckOutcome, HostError> {
    let current = AppSemVer::from_str(current_version)?;
    let api_url = validate_official_url(&source.releases_api_url, source.allow_loopback_http)?;

    let client = build_http_client(
        settings.inherit_system_proxy,
        Some(METADATA_TIMEOUT),
        source.allow_loopback_http,
        None,
    )?;

    let mut headers = HeaderMap::new();
    let ua_value = format!("Fictil/{}", current_version.trim());
    headers.insert(
        USER_AGENT,
        HeaderValue::from_str(&ua_value)
            .map_err(|e| HostError::Update(format!("invalid User-Agent header: {e}")))?,
    );
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/vnd.github+json"),
    );

    let clean_etag = cached_etag
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(etag) = clean_etag {
        if let Ok(val) = HeaderValue::from_str(etag) {
            headers.insert(IF_NONE_MATCH, val);
        }
    }

    let response = client
        .get(api_url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| HostError::Update(format!("failed to check releases: {e}")))?;

    let resp_etag = response
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let status = response.status();
    if status == StatusCode::NOT_MODIFIED {
        return Ok(UpdateCheckOutcome {
            candidate: None,
            etag: resp_etag.or_else(|| clean_etag.map(str::to_string)),
            not_modified: true,
            no_releases_for_channel: false,
        });
    }
    if status == StatusCode::NOT_FOUND {
        return Ok(UpdateCheckOutcome {
            candidate: None,
            etag: resp_etag,
            not_modified: false,
            no_releases_for_channel: true,
        });
    }
    if !status.is_success() {
        let rate_limited = matches!(status, StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS)
            && response
                .headers()
                .get("x-ratelimit-remaining")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                == Some("0");
        if rate_limited {
            return Err(HostError::Update(format!(
                "GitHub API rate limit exceeded (HTTP {status})"
            )));
        }
        return Err(HostError::Update(format!(
            "GitHub Releases API returned HTTP {status}"
        )));
    }

    let raw_bytes = read_response_bytes_capped(response, MAX_RELEASES_BODY_BYTES).await?;
    let raw_text = std::str::from_utf8(&raw_bytes)
        .map_err(|e| HostError::Update(format!("GitHub Releases response is not valid UTF-8: {e}")))?;
    let releases: Vec<GitHubReleaseDto> =
        serde_json::from_str(raw_text.trim_start_matches('\u{feff}'))
            .map_err(|e| HostError::Update(format!("failed to parse GitHub Releases JSON: {e}")))?;

    let mut any_matching_channel = false;
    let mut best: Option<(AppSemVer, ReleaseCandidate)> = None;

    for release in releases {
        if release.draft {
            continue;
        }
        let Ok(parsed_ver) = AppSemVer::from_str(&release.tag_name) else {
            continue;
        };
        let is_pre = release.prerelease || parsed_ver.is_prerelease();
        if channel == UpdateChannel::Stable && is_pre {
            continue;
        }
        any_matching_channel = true;

        if parsed_ver <= current {
            continue;
        }

        let replace = match &best {
            None => true,
            Some((best_ver, best_cand)) => {
                parsed_ver > *best_ver
                    || (parsed_ver == *best_ver && best_cand.is_prerelease && !is_pre)
            }
        };
        if replace {
            let installer_asset = select_installer_asset(&release.assets);
            let html_url = release
                .html_url
                .as_deref()
                .filter(|u| validate_official_url(u, source.allow_loopback_http).is_ok())
                .map(str::to_string)
                .unwrap_or_default();
            let candidate = ReleaseCandidate {
                version: parsed_ver.to_string(),
                tag_name: release.tag_name,
                name: release.name.unwrap_or_default(),
                notes: release.body.unwrap_or_default(),
                published_at: release.published_at,
                html_url,
                is_prerelease: is_pre,
                installer_asset,
            };
            best = Some((parsed_ver, candidate));
        }
    }

    Ok(UpdateCheckOutcome {
        candidate: best.map(|(_, c)| c),
        etag: resp_etag,
        not_modified: false,
        no_releases_for_channel: !any_matching_channel,
    })
}

fn select_installer_asset(assets: &[GitHubAssetDto]) -> Option<InstallerAssetInfo> {
    let checksum_asset_url = assets
        .iter()
        .find(|a| a.name.trim().eq_ignore_ascii_case("SHA256SUMS.txt"))
        .or_else(|| {
            assets
                .iter()
                .find(|a| a.name.trim().eq_ignore_ascii_case("SHA256SUMS"))
        })
        .map(|a| a.browser_download_url.trim().to_string())
        .filter(|u| !u.is_empty());

    let mut fallback: Option<&GitHubAssetDto> = None;
    let mut preferred: Option<&GitHubAssetDto> = None;

    for asset in assets {
        let lower = asset.name.trim().to_ascii_lowercase();
        if !lower.ends_with("-setup.exe") {
            continue;
        }
        let scrubbed = lower.replace("x86_64", "").replace("x86-64", "");
        if scrubbed.contains("arm64") || scrubbed.contains("aarch64") || scrubbed.contains("x86") {
            continue;
        }
        let is_x64 = lower.contains("x64") || lower.contains("x86_64") || lower.contains("x86-64");
        if is_x64 {
            if preferred.is_none() {
                preferred = Some(asset);
            }
        } else if fallback.is_none() {
            fallback = Some(asset);
        }
    }

    let chosen = preferred.or(fallback)?;
    let api_sha256 = chosen
        .digest
        .as_deref()
        .and_then(parse_api_sha256_digest);
    let has_checksum_anchor = api_sha256.is_some() || checksum_asset_url.is_some();

    Some(InstallerAssetInfo {
        name: chosen.name.trim().to_string(),
        download_url: chosen.browser_download_url.trim().to_string(),
        size_bytes: chosen.size,
        api_sha256,
        checksum_asset_url,
        has_checksum_anchor,
    })
}

fn parse_api_sha256_digest(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let (prefix, hex) = trimmed.split_once(':')?;
    if !prefix.eq_ignore_ascii_case("sha256") {
        return None;
    }
    normalize_sha256_hex(hex)
}

fn normalize_sha256_hex(hex: &str) -> Option<String> {
    let trimmed = hex.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

/// Parses a `SHA256SUMS` / `SHA256SUMS.txt` file for `asset_name`.
///
/// Strips an optional leading UTF-8 BOM. Tries exact case-insensitive filename
/// matching first, failing closed on conflicting hashes. Falls back to GitHub's
/// space-to-dot normalization, failing closed if multiple distinct entries match
/// ambiguously.
pub fn parse_sha256sums_for_asset(
    content: &str,
    asset_name: &str,
) -> Result<Option<String>, HostError> {
    let target = asset_name.trim();
    if target.is_empty() {
        return Err(HostError::Update(
            "asset name for SHA256SUMS lookup must not be empty".into(),
        ));
    }

    let cleaned = content.trim_start_matches('\u{feff}');
    let mut entries: Vec<(String, String)> = Vec::new();

    for line in cleaned.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.len() < 66 {
            continue;
        }
        let Some((hex_part, rest)) = trimmed.get(..64).zip(trimmed.get(64..)) else {
            continue;
        };
        let Some(hash) = normalize_sha256_hex(hex_part) else {
            continue;
        };
        let mut chars = rest.chars();
        if !matches!(chars.next(), Some(' ' | '\t')) {
            continue;
        }
        let rest_trimmed = rest.trim_start_matches([' ', '\t']);
        let name_part = rest_trimmed.strip_prefix('*').unwrap_or(rest_trimmed).trim_end();
        if name_part.is_empty() {
            continue;
        }
        entries.push((name_part.to_string(), hash));
    }

    // Pass 1: exact case-insensitive match.
    let mut exact_hashes = HashSet::new();
    for (entry_name, hash) in &entries {
        if entry_name.eq_ignore_ascii_case(target) {
            exact_hashes.insert(hash.clone());
        }
    }
    if !exact_hashes.is_empty() {
        if exact_hashes.len() > 1 {
            return Err(HostError::Update(format!(
                "conflicting SHA256SUMS entries found for '{target}'"
            )));
        }
        return Ok(exact_hashes.into_iter().next());
    }

    // Pass 2: GitHub space-to-dot normalized fallback (fail closed on any ambiguity).
    let mut fuzzy_names = HashSet::new();
    let mut fuzzy_hashes = HashSet::new();
    for (entry_name, hash) in &entries {
        if entry_name.replace(' ', ".").eq_ignore_ascii_case(target) {
            fuzzy_names.insert(entry_name.to_ascii_lowercase());
            fuzzy_hashes.insert(hash.clone());
        }
    }
    if fuzzy_names.is_empty() {
        return Ok(None);
    }
    if fuzzy_names.len() > 1 || fuzzy_hashes.len() > 1 {
        return Err(HostError::Update(format!(
            "ambiguous SHA256SUMS entries matched normalized asset name '{target}'"
        )));
    }
    Ok(fuzzy_hashes.into_iter().next())
}

fn is_allowed_official_url(url: &Url, allow_loopback_http: bool) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => url
            .host_str()
            .is_some_and(|host| ALLOWED_GITHUB_HOSTS.iter().any(|h| h.eq_ignore_ascii_case(host))),
        "http" if allow_loopback_http => {
            url.host_str() == Some("127.0.0.1") && url.port().is_some()
        }
        _ => false,
    }
}

fn validate_official_url(raw: &str, allow_loopback_http: bool) -> Result<Url, HostError> {
    let url = Url::parse(raw.trim())
        .map_err(|e| HostError::Update(format!("invalid update URL '{raw}': {e}")))?;
    if !is_allowed_official_url(&url, allow_loopback_http) {
        return Err(HostError::Update(format!(
            "update URL host or scheme is not allowed: '{raw}'"
        )));
    }
    Ok(url)
}

fn validate_proxy_prefix(raw: &str, allow_loopback_http: bool) -> Result<Url, HostError> {
    let trimmed = raw.trim();
    let url = Url::parse(trimmed)
        .map_err(|e| HostError::Update(format!("invalid GitHub proxy prefix '{trimmed}': {e}")))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(HostError::Update(
            "GitHub proxy prefix must not contain userinfo credentials".into(),
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(HostError::Update(
            "GitHub proxy prefix must not contain query or fragment components".into(),
        ));
    }
    let allowed = match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" if allow_loopback_http => {
            url.host_str() == Some("127.0.0.1") && url.port().is_some()
        }
        _ => false,
    };
    if !allowed {
        return Err(HostError::Update(format!(
            "GitHub proxy prefix scheme or host is not allowed: '{trimmed}'"
        )));
    }
    Ok(url)
}

type OriginTuple = (String, String, Option<u16>);

fn url_origin(url: &Url) -> Option<OriginTuple> {
    let host = url.host_str()?.to_ascii_lowercase();
    Some((
        url.scheme().to_ascii_lowercase(),
        host,
        url.port_or_known_default(),
    ))
}

/// Builds ordered installer download candidate URLs.
///
/// `github_proxy_prefix` is prepended (with direct official fallback) ONLY when
/// `mirror_preset` is `China` or `Custom` AND `asset.has_checksum_anchor` is `true`.
pub fn build_installer_download_urls(
    asset: &InstallerAssetInfo,
    mirror_preset: MirrorPreset,
    mirror_config: &MirrorConfig,
    allow_loopback_http: bool,
) -> Result<Vec<String>, HostError> {
    let direct_url = validate_official_url(&asset.download_url, allow_loopback_http)?;
    let use_proxy =
        matches!(mirror_preset, MirrorPreset::China | MirrorPreset::Custom)
            && asset.has_checksum_anchor;

    if use_proxy {
        if let Some(prefix_raw) = mirror_config
            .github_proxy_prefix
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let proxy_base = validate_proxy_prefix(prefix_raw, allow_loopback_http)?;
            let proxied_raw = format!("{}/{}", prefix_raw.trim_end_matches('/'), direct_url.as_str());
            let proxied_url = Url::parse(&proxied_raw).map_err(|e| {
                HostError::Update(format!("failed to construct proxied download URL: {e}"))
            })?;
            if !proxied_url.username().is_empty()
                || proxied_url.password().is_some()
                || url_origin(&proxied_url) != url_origin(&proxy_base)
            {
                return Err(HostError::Update(
                    "proxied download URL origin mismatch".into(),
                ));
            }
            return Ok(vec![proxied_url.to_string(), direct_url.to_string()]);
        }
    }

    Ok(vec![direct_url.to_string()])
}

fn build_http_client(
    inherit_system_proxy: bool,
    total_timeout: Option<Duration>,
    allow_loopback_http: bool,
    extra_proxy_origin: Option<OriginTuple>,
) -> Result<Client, HostError> {
    let policy = RedirectPolicy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        let target = attempt.url();
        if is_allowed_official_url(target, allow_loopback_http) {
            return attempt.follow();
        }
        if let Some(ref allowed_proxy) = extra_proxy_origin {
            if target.username().is_empty()
                && target.password().is_none()
                && url_origin(target).as_ref() == Some(allowed_proxy)
            {
                return attempt.follow();
            }
        }
        let rejected_msg = format!("redirect to disallowed host rejected: {target}");
        attempt.error(rejected_msg)
    });

    let mut builder = ClientBuilder::new()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(DOWNLOAD_READ_TIMEOUT)
        .redirect(policy);
    if let Some(timeout) = total_timeout {
        builder = builder.timeout(timeout);
    }
    apply_system_proxy_to_reqwest(builder, inherit_system_proxy)
        .build()
        .map_err(|e| HostError::Update(format!("failed to build HTTP client: {e}")))
}

async fn read_response_bytes_capped(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, HostError> {
    if let Some(len) = response.content_length() {
        if len > max_bytes as u64 {
            return Err(HostError::Update(format!(
                "response body exceeds limit ({len} > {max_bytes} bytes)"
            )));
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| HostError::Update(format!("failed reading HTTP response body: {e}")))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(HostError::Update(format!(
                "response body exceeds limit ({max_bytes} bytes)"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn fetch_and_resolve_expected_sha256(
    asset: &InstallerAssetInfo,
    settings: &Settings,
    source: &UpdateSourceConfig,
    cancel: &CancellationToken,
) -> Result<(Option<String>, ChecksumStatus), HostError> {
    if cancel.is_cancelled() {
        return Err(HostError::Update("update download cancelled".into()));
    }

    let api_sha256 = match asset.api_sha256.as_deref() {
        Some(raw) => Some(normalize_sha256_hex(raw).ok_or_else(|| {
            HostError::Update("installer api_sha256 is not a valid 64-char hex digest".into())
        })?),
        None => None,
    };

    let checksum_file_sha256 = if let Some(cs_url_raw) = asset
        .checksum_asset_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // Security invariant: SHA256SUMS.txt MUST always be fetched directly from its official URL.
        let cs_url = validate_official_url(cs_url_raw, source.allow_loopback_http)?;
        let client = build_http_client(
            settings.inherit_system_proxy,
            Some(METADATA_TIMEOUT),
            source.allow_loopback_http,
            None,
        )?;
        let response = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(HostError::Update("update download cancelled".into()));
            }
            res = client
                .get(cs_url)
                .header(USER_AGENT, "Fictil-Updater")
                .send() => {
                    res.map_err(|e| HostError::Update(format!("failed to download SHA256SUMS: {e}")))?
                }
        };
        if !response.status().is_success() {
            return Err(HostError::Update(format!(
                "failed to download SHA256SUMS: HTTP {}",
                response.status()
            )));
        }
        let body = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(HostError::Update("update download cancelled".into()));
            }
            res = read_response_bytes_capped(response, MAX_SHA256SUMS_BYTES) => res?,
        };
        let text = std::str::from_utf8(&body)
            .map_err(|e| HostError::Update(format!("SHA256SUMS is not valid UTF-8: {e}")))?;
        let parsed = parse_sha256sums_for_asset(text, &asset.name)?;
        Some(parsed.ok_or_else(|| {
            HostError::Update(format!(
                "SHA256SUMS does not contain a checksum entry for '{}'",
                asset.name
            ))
        })?)
    } else {
        None
    };

    if let (Some(api), Some(file)) = (&api_sha256, &checksum_file_sha256) {
        if api != file {
            return Err(HostError::Update(
                "checksum mismatch between GitHub asset digest and SHA256SUMS".into(),
            ));
        }
    }

    let expected = checksum_file_sha256.or(api_sha256);
    if asset.has_checksum_anchor && expected.is_none() {
        return Err(HostError::Update(
            "release claims a checksum anchor but no valid digest was available".into(),
        ));
    }

    let status = if expected.is_some() {
        ChecksumStatus::Verified
    } else {
        ChecksumStatus::Unavailable
    };
    Ok((expected, status))
}

fn sanitize_update_segment(raw: &str, label: &str) -> Result<String, HostError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(HostError::InvalidInput(format!(
            "invalid update {label}: '{raw}'"
        )));
    }
    if trimmed.len() > MAX_SEGMENT_LEN {
        return Err(HostError::InvalidInput(format!(
            "update {label} exceeds {MAX_SEGMENT_LEN} characters"
        )));
    }
    if trimmed.contains("..")
        || trimmed.contains(['/', '\\', ':'])
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err(HostError::PathEscape(PathBuf::from(trimmed)));
    }
    let sanitized: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty()
        || sanitized == "."
        || sanitized == ".."
        || sanitized.bytes().all(|b| b == b'.' || b == b'_')
    {
        return Err(HostError::InvalidInput(format!(
            "invalid sanitized update {label}: '{raw}'"
        )));
    }
    Ok(sanitized)
}

fn ensure_real_dir_no_reparse(path: &Path) -> Result<(), HostError> {
    let meta = fs::symlink_metadata(path)?;
    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
        return Err(HostError::PathEscape(path.to_path_buf()));
    }
    Ok(())
}

fn ensure_not_reparse_file_if_exists(path: &Path) -> Result<bool, HostError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) || !meta.is_file() {
                return Err(HostError::PathEscape(path.to_path_buf()));
            }
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn ensure_confined_version_dir(root: &FictilRoot, safe_version: &str) -> Result<PathBuf, HostError> {
    ensure_real_dir_no_reparse(root.root())?;

    let temp_dir = root.temp_dir();
    let updates_root = updates_root_dir(root);
    let version_dir = updates_root.join(safe_version);

    for dir in [&temp_dir, &updates_root, &version_dir] {
        match fs::symlink_metadata(dir) {
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                    return Err(HostError::PathEscape(dir.clone()));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(dir)?;
                ensure_real_dir_no_reparse(dir)?;
            }
            Err(err) => return Err(err.into()),
        }
    }

    let updates_canon = fs::canonicalize(&updates_root)?;
    let version_canon = fs::canonicalize(&version_dir)?;
    if !version_canon.starts_with(&updates_canon) || version_canon == updates_canon {
        return Err(HostError::PathEscape(version_dir));
    }

    Ok(version_dir)
}

fn remove_part_file_if_exists(path: &Path) -> Result<(), HostError> {
    if ensure_not_reparse_file_if_exists(path)? {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn sha256_to_hex(digest: impl AsRef<[u8]>) -> String {
    let bytes = digest.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn compute_percent(downloaded: u64, total: Option<u64>) -> Option<f32> {
    total
        .filter(|&t| t > 0)
        .map(|t| ((downloaded as f64 / t as f64) * 100.0).clamp(0.0, 100.0) as f32)
}

/// Downloads the installer asset for `release`, enforces PE header and size checks,
/// verifies SHA-256 against available official anchors, and writes `<asset>.meta.json`.
pub async fn download_and_verify_installer(
    root: &FictilRoot,
    channel: UpdateChannel,
    release: &ReleaseCandidate,
    settings: &Settings,
    source: &UpdateSourceConfig,
    cancel: CancellationToken,
    on_progress: Arc<dyn Fn(UpdateDownloadProgress) + Send + Sync>,
) -> Result<DownloadedUpdateRecord, HostError> {
    let asset = release
        .installer_asset
        .as_ref()
        .ok_or_else(|| HostError::Update("release has no compatible Windows installer asset".into()))?;

    let safe_version = sanitize_update_segment(&release.version, "version")?;
    let safe_asset_name = sanitize_update_segment(&asset.name, "asset name")?;
    if !safe_asset_name.to_ascii_lowercase().ends_with(".exe") {
        return Err(HostError::Update(format!(
            "installer asset must be an .exe file: '{}'",
            asset.name
        )));
    }

    let candidate_urls = build_installer_download_urls(
        asset,
        settings.mirror_preset,
        &settings.mirror_config,
        source.allow_loopback_http,
    )?;

    let (expected_sha256, checksum_status) =
        fetch_and_resolve_expected_sha256(asset, settings, source, &cancel).await?;

    let version_dir = ensure_confined_version_dir(root, &safe_version)?;
    let exe_path = version_dir.join(&safe_asset_name);
    let part_path = version_dir.join(format!("{safe_asset_name}.part"));
    let meta_path = version_dir.join(format!("{safe_asset_name}.meta.json"));

    ensure_not_reparse_file_if_exists(&exe_path)?;
    ensure_not_reparse_file_if_exists(&meta_path)?;
    remove_part_file_if_exists(&part_path)?;

    let mut last_error: Option<HostError> = None;

    for candidate_raw in candidate_urls {
        if cancel.is_cancelled() {
            let _ = remove_part_file_if_exists(&part_path);
            return Err(HostError::Update("update download cancelled".into()));
        }

        let candidate_url = match Url::parse(&candidate_raw) {
            Ok(url) => url,
            Err(e) => {
                last_error = Some(HostError::Update(format!(
                    "invalid candidate URL '{candidate_raw}': {e}"
                )));
                continue;
            }
        };
        let extra_proxy_origin = if is_allowed_official_url(&candidate_url, source.allow_loopback_http)
        {
            None
        } else {
            url_origin(&candidate_url)
        };

        let client = build_http_client(
            settings.inherit_system_proxy,
            None,
            source.allow_loopback_http,
            extra_proxy_origin,
        )?;

        let mut response = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = remove_part_file_if_exists(&part_path);
                return Err(HostError::Update("update download cancelled".into()));
            }
            res = client
                .get(candidate_url.clone())
                .header(USER_AGENT, "Fictil-Updater")
                .send() => {
                    match res {
                        Ok(resp) => resp,
                        Err(e) => {
                            last_error = Some(HostError::Update(format!(
                                "download request failed for '{candidate_raw}': {e}"
                            )));
                            continue;
                        }
                    }
                }
        };

        let status = response.status();
        if !status.is_success() {
            last_error = Some(HostError::Update(format!(
                "download returned HTTP {status} for '{candidate_raw}'"
            )));
            continue;
        }

        let is_html = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.trim_start().to_ascii_lowercase().starts_with("text/html"));
        if is_html {
            last_error = Some(HostError::Update(format!(
                "download endpoint returned HTML instead of installer binary: '{candidate_raw}'"
            )));
            continue;
        }

        let total_bytes = response
            .content_length()
            .or_else(|| (asset.size_bytes > 0).then_some(asset.size_bytes));

        remove_part_file_if_exists(&part_path)?;
        let mut part_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part_path)?;

        let mut hasher = Sha256::new();
        let mut downloaded_bytes: u64 = 0;
        let mut header_bytes = [0u8; 2];
        let mut header_len: usize = 0;
        let mut last_emit: Option<Instant> = None;
        let mut attempt_error: Option<HostError> = None;
        let mut cancelled = false;

        loop {
            if cancel.is_cancelled() {
                cancelled = true;
                break;
            }
            let chunk_res = tokio::select! {
                _ = cancel.cancelled() => {
                    cancelled = true;
                    break;
                }
                res = response.chunk() => res,
            };
            let chunk = match chunk_res {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break,
                Err(e) => {
                    attempt_error = Some(HostError::Update(format!(
                        "download stream failed for '{candidate_raw}': {e}"
                    )));
                    break;
                }
            };
            if chunk.is_empty() {
                continue;
            }

            if header_len < 2 {
                let take = (2 - header_len).min(chunk.len());
                header_bytes[header_len..header_len + take].copy_from_slice(&chunk[..take]);
                header_len += take;
                if header_len == 2 && &header_bytes != b"MZ" {
                    attempt_error = Some(HostError::Update(format!(
                        "downloaded content from '{candidate_raw}' does not start with PE MZ header"
                    )));
                    break;
                }
            }

            let next_total = downloaded_bytes.saturating_add(chunk.len() as u64);
            if next_total > MAX_INSTALLER_BYTES {
                attempt_error = Some(HostError::Update(
                    "installer download exceeds maximum allowed size".into(),
                ));
                break;
            }

            if let Err(e) = part_file.write_all(&chunk) {
                attempt_error = Some(HostError::Io(e));
                break;
            }
            hasher.update(&chunk);
            downloaded_bytes = next_total;

            let should_emit = match last_emit {
                None => true,
                Some(prev) => prev.elapsed() >= PROGRESS_THROTTLE,
            };
            if should_emit {
                last_emit = Some(Instant::now());
                on_progress(UpdateDownloadProgress {
                    downloaded_bytes,
                    total_bytes,
                    percent: compute_percent(downloaded_bytes, total_bytes),
                });
            }
        }

        if cancelled {
            drop(part_file);
            let _ = remove_part_file_if_exists(&part_path);
            return Err(HostError::Update("update download cancelled".into()));
        }

        if let Some(err) = attempt_error {
            drop(part_file);
            let _ = remove_part_file_if_exists(&part_path);
            last_error = Some(err);
            continue;
        }

        if let Err(e) = part_file.sync_all() {
            drop(part_file);
            let _ = remove_part_file_if_exists(&part_path);
            return Err(HostError::Io(e));
        }
        drop(part_file);

        if header_len < 2 || &header_bytes != b"MZ" {
            let _ = remove_part_file_if_exists(&part_path);
            last_error = Some(HostError::Update(format!(
                "downloaded content from '{candidate_raw}' is not a valid PE executable"
            )));
            continue;
        }

        if downloaded_bytes < source.min_installer_bytes {
            let _ = remove_part_file_if_exists(&part_path);
            last_error = Some(HostError::Update(format!(
                "downloaded installer is too small ({downloaded_bytes} < {} bytes)",
                source.min_installer_bytes
            )));
            continue;
        }

        let actual_sha256 = sha256_to_hex(hasher.finalize());
        if let Some(ref expected) = expected_sha256 {
            if !actual_sha256.eq_ignore_ascii_case(expected) {
                let _ = remove_part_file_if_exists(&part_path);
                return Err(HostError::Update(format!(
                    "installer SHA-256 verification failed: expected {expected}, got {actual_sha256}"
                )));
            }
        }

        ensure_not_reparse_file_if_exists(&exe_path)?;
        if let Err(e) = fs::rename(&part_path, &exe_path) {
            let _ = remove_part_file_if_exists(&part_path);
            return Err(HostError::Io(e));
        }

        on_progress(UpdateDownloadProgress {
            downloaded_bytes,
            total_bytes: Some(downloaded_bytes),
            percent: Some(100.0),
        });

        let record = DownloadedUpdateRecord {
            version: release.version.trim().to_string(),
            channel,
            asset_name: safe_asset_name,
            file_path: exe_path.to_string_lossy().into_owned(),
            file_size_bytes: downloaded_bytes,
            sha256: actual_sha256,
            checksum_status,
        };

        ensure_not_reparse_file_if_exists(&meta_path)?;
        let meta_bytes = serde_json::to_vec_pretty(&record)?;
        write_atomic(&meta_path, &meta_bytes)?;

        return Ok(record);
    }

    let _ = remove_part_file_if_exists(&part_path);
    Err(last_error.unwrap_or_else(|| {
        HostError::Update("failed to download installer from all candidate URLs".into())
    }))
}

fn normalized_version_key(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed)
        .to_string()
}

/// Loads a cached installer record for `version` and `channel` only if its sidecar
/// metadata and on-disk binary pass full confinement, PE header, size, and SHA-256 verification.
pub fn load_verified_cached_installer(
    root: &FictilRoot,
    version: &str,
    channel: UpdateChannel,
    min_installer_bytes: u64,
) -> Option<DownloadedUpdateRecord> {
    let target_key = normalized_version_key(version);
    let safe_version = sanitize_update_segment(&target_key, "version").ok()?;

    ensure_real_dir_no_reparse(root.root()).ok()?;
    let temp_dir = root.temp_dir();
    let updates_root = updates_root_dir(root);
    let version_dir = updates_root.join(&safe_version);
    ensure_real_dir_no_reparse(&temp_dir).ok()?;
    ensure_real_dir_no_reparse(&updates_root).ok()?;
    ensure_real_dir_no_reparse(&version_dir).ok()?;

    let mut sidecars: Vec<(String, PathBuf)> = fs::read_dir(&version_dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).ok()?;
            if is_reparse_or_symlink(&meta) || !meta.is_file() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            name.ends_with(".meta.json").then_some((name, path))
        })
        .collect();
    sidecars.sort_by(|a, b| a.0.cmp(&b.0));

    for (sidecar_name, sidecar_path) in sidecars {
        let Ok(raw) = fs::read_to_string(&sidecar_path) else {
            continue;
        };
        let Ok(record) =
            serde_json::from_str::<DownloadedUpdateRecord>(raw.trim_start_matches('\u{feff}'))
        else {
            continue;
        };
        if record.channel != channel {
            continue;
        }
        if normalized_version_key(&record.version) != target_key {
            continue;
        }
        let Ok(safe_asset) = sanitize_update_segment(&record.asset_name, "asset name") else {
            continue;
        };
        if sidecar_name != format!("{safe_asset}.meta.json") {
            continue;
        }
        if verify_downloaded_installer_on_disk(root, &record, min_installer_bytes).is_ok() {
            return Some(record);
        }
    }

    None
}

/// Verifies that a downloaded installer record points strictly inside
/// `<FictilRoot>/temp/updates/<sanitized-version>/<sanitized-asset-name>` without
/// symlinks/reparse points, meets size bounds, starts with `MZ`, and matches SHA-256.
pub fn verify_downloaded_installer_on_disk(
    root: &FictilRoot,
    record: &DownloadedUpdateRecord,
    min_installer_bytes: u64,
) -> Result<PathBuf, HostError> {
    let safe_version = sanitize_update_segment(&record.version, "version")?;
    let safe_asset = sanitize_update_segment(&record.asset_name, "asset name")?;
    if !safe_asset.to_ascii_lowercase().ends_with(".exe") {
        return Err(HostError::Update(format!(
            "installer asset must be an .exe file: '{}'",
            record.asset_name
        )));
    }
    let expected_sha256 = normalize_sha256_hex(&record.sha256).ok_or_else(|| {
        HostError::Update("downloaded update record has invalid SHA-256 digest".into())
    })?;

    let candidate_path = Path::new(&record.file_path);
    if record.file_path.trim().is_empty()
        || candidate_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(HostError::PathEscape(candidate_path.to_path_buf()));
    }

    ensure_real_dir_no_reparse(root.root())?;
    let temp_dir = root.temp_dir();
    let updates_root = updates_root_dir(root);
    let version_dir = updates_root.join(&safe_version);
    let expected_path = version_dir.join(&safe_asset);

    ensure_real_dir_no_reparse(&temp_dir)?;
    ensure_real_dir_no_reparse(&updates_root)?;
    ensure_real_dir_no_reparse(&version_dir)?;

    let candidate_meta = fs::symlink_metadata(candidate_path)?;
    if is_reparse_or_symlink(&candidate_meta) || !candidate_meta.is_file() {
        return Err(HostError::PathEscape(candidate_path.to_path_buf()));
    }
    let expected_meta = fs::symlink_metadata(&expected_path)?;
    if is_reparse_or_symlink(&expected_meta) || !expected_meta.is_file() {
        return Err(HostError::PathEscape(expected_path.clone()));
    }

    let updates_canon = fs::canonicalize(&updates_root)?;
    let expected_canon = fs::canonicalize(&expected_path)?;
    let candidate_canon = fs::canonicalize(candidate_path)?;
    if !candidate_canon.starts_with(&updates_canon) || candidate_canon != expected_canon {
        return Err(HostError::PathEscape(candidate_path.to_path_buf()));
    }

    let actual_size = expected_meta.len();
    if actual_size < min_installer_bytes {
        return Err(HostError::Update(format!(
            "installer on disk is too small ({actual_size} < {min_installer_bytes} bytes)"
        )));
    }
    if record.file_size_bytes > 0 && actual_size != record.file_size_bytes {
        return Err(HostError::Update(format!(
            "installer size mismatch on disk: expected {}, got {actual_size}",
            record.file_size_bytes
        )));
    }

    let mut file = File::open(&expected_path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut header = [0u8; 2];
    let mut header_len = 0usize;

    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if header_len < 2 {
            let take = (2 - header_len).min(n);
            header[header_len..header_len + take].copy_from_slice(&buf[..take]);
            header_len += take;
        }
        hasher.update(&buf[..n]);
    }

    if header_len < 2 || &header != b"MZ" {
        return Err(HostError::Update(
            "installer on disk does not start with PE MZ header".into(),
        ));
    }

    let actual_sha256 = sha256_to_hex(hasher.finalize());
    if actual_sha256 != expected_sha256 {
        return Err(HostError::Update(format!(
            "installer SHA-256 mismatch on disk: expected {expected_sha256}, got {actual_sha256}"
        )));
    }

    Ok(expected_path)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Detects the active NSIS installation directory when running from an installed
/// copy (identified by a sibling `uninstall.exe` beside `fictild.exe`). Returns
/// `None` for local dev builds (`target/debug`) so in-app test launches never
/// target the build folder.
fn detect_installed_app_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    if !dir.join("uninstall.exe").is_file() {
        return None;
    }
    let raw = dir.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    if stripped.is_empty()
        || stripped.contains('"')
        || stripped.chars().any(|c| c.is_control())
    {
        return None;
    }
    let clean = PathBuf::from(stripped);
    if clean.is_absolute() {
        Some(clean)
    } else {
        None
    }
}

/// Builds the NSIS command line for seamless passive in-place updates:
/// - `/P`: passive mode (progress bar only, skips Welcome / License / Directory / Finish pages)
/// - `/UPDATE`: update mode (preserves shortcuts and autostart, skips reinstall confirmation)
/// - `/R`: automatically relaunches `fictil-studio.exe` on completion
/// - `/D=<dir>` (optional, must be last and unquoted per NSIS spec): preserves the current
///   installation directory even if registry lookup differs.
pub fn build_installer_command_line(
    exe_path: &Path,
    existing_install_dir: Option<&Path>,
) -> String {
    let exe_str = exe_path.to_string_lossy();
    let mut cmd = format!("\"{exe_str}\" /P /UPDATE /R");
    if let Some(dir) = existing_install_dir {
        let raw = dir.to_string_lossy();
        let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw).trim();
        if !stripped.is_empty()
            && !stripped.contains('"')
            && !stripped.chars().any(|c| c.is_control())
            && Path::new(stripped).is_absolute()
        {
            cmd.push_str(" /D=");
            cmd.push_str(stripped);
        }
    }
    cmd
}

/// Re-verifies the downloaded installer on disk and launches it directly via
/// Win32 `CreateProcessW` with explicit `lpApplicationName` (no shell).
pub fn verify_and_launch_installer(
    root: &FictilRoot,
    record: &DownloadedUpdateRecord,
    min_installer_bytes: u64,
) -> Result<PathBuf, HostError> {
    let exe_path = verify_downloaded_installer_on_disk(root, record, min_installer_bytes)?;
    let exe_str = exe_path.to_string_lossy();
    let app_wide = to_wide_null(&exe_str);
    let install_dir = detect_installed_app_dir();
    let cmd_line = build_installer_command_line(&exe_path, install_dir.as_deref());
    let mut cmd_wide = to_wide_null(&cmd_line);
    let cwd_wide = exe_path
        .parent()
        .map(|p| to_wide_null(&p.to_string_lossy()));

    let mut si = STARTUPINFOW::default();
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi = PROCESS_INFORMATION::default();

    // SAFETY: `app_wide`, `cmd_wide`, and optional `cwd_wide` are null-terminated
    // UTF-16 buffers that remain valid for the duration of `CreateProcessW`;
    // `cmd_wide` is mutable as required by the Win32 API.
    let res = unsafe {
        CreateProcessW(
            PCWSTR(app_wide.as_ptr()),
            PWSTR(cmd_wide.as_mut_ptr()),
            None,
            None,
            false,
            CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS,
            None,
            cwd_wide
                .as_deref()
                .map(|b| PCWSTR(b.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            &si,
            &mut pi,
        )
    };
    if let Err(err) = res {
        return Err(HostError::Update(format!(
            "failed to launch installer via CreateProcessW: {err}"
        )));
    }

    // SAFETY: `CreateProcessW` returned success and populated valid handles.
    unsafe {
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }

    Ok(exe_path)
}
