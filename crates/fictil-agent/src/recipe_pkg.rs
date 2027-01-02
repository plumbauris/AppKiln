use crate::error::AgentError;
use crate::policy::{is_blocked_secret_filename, is_reparse_or_symlink, normalize_win_segment};
use crate::security_audit::{audit_workspace, SecurityAuditReport};
use fictil_core::{AppKind, FictilManifest};
use fictil_snapshot::SnapshotEngine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const FICTIL_PACKAGE_FORMAT_VERSION: u32 = 1;
const MAX_PACKAGE_FILES: usize = 5_000;
const MAX_PACKAGE_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PACKAGE_SINGLE_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ICON_BYTES: u64 = 256 * 1024;
const UNIX_FILE_TYPE_MASK: u32 = 0o170000;
const UNIX_SYMLINK_MODE: u32 = 0o120000;

const EXPORT_SKIP_DIRS: &[&str] = &[
    "node_modules",
    ".venv",
    "venv",
    "env",
    "__pycache__",
    ".pytest_cache",
    "target",
    "dist",
    "out",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".git",
    ".fictil",
    "userdata",
    "webview2",
    "temp",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FictilPackageMeta {
    pub format_version: u32,
    pub exported_at: String,
    pub app_name: String,
    pub kind: AppKind,
    pub is_widget: bool,
    pub source_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_rev: Option<String>,
    pub has_upstream_patch: bool,
    pub file_count: usize,
    pub manifest_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FictilPackageExportReport {
    pub output_path: String,
    pub total_bytes: u64,
    pub meta: FictilPackageMeta,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FictilPackageInspectReport {
    pub meta: FictilPackageMeta,
    pub manifest: FictilManifest,
    pub security_audit: SecurityAuditReport,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptSurfaceHint {
    #[default]
    Auto,
    WebWindow,
    DesktopWidget,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptStarterPlan {
    pub template_id: String,
    pub suggested_name: String,
    pub is_widget: bool,
    pub kind: AppKind,
}

/// Deterministic zero-latency starter selector for the B-side "One-Sentence App/Widget Creator".
pub fn select_starter_for_prompt(
    prompt: &str,
    surface_hint: PromptSurfaceHint,
    preferred_name: Option<&str>,
) -> Result<PromptStarterPlan, AgentError> {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return Err(AgentError::InvalidConfig(
            "prompt must not be empty".into(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();

    let wants_timer_widget = [
        "番茄",
        "倒计时",
        "计时器",
        "专注时钟",
        "时钟小组件",
        "pomodoro",
        "countdown",
        "timer widget",
        "clock widget",
    ]
    .iter()
    .any(|kw| trimmed.contains(kw) || lower.contains(kw));

    let wants_widget = surface_hint == PromptSurfaceHint::DesktopWidget
        || (surface_hint == PromptSurfaceHint::Auto
            && (wants_timer_widget
                || [
                    "小组件",
                    "桌面组件",
                    "便签",
                    "便利贴",
                    "桌宠",
                    "桌面卡片",
                    "桌面挂件",
                    "widget",
                    "sticky note",
                    "desktop card",
                ]
                .iter()
                .any(|kw| trimmed.contains(kw) || lower.contains(kw))));

    let wants_python_gui = surface_hint == PromptSurfaceHint::Auto
        && !wants_widget
        && ["python gui", "tkinter", "pyside", "pyqt", "python 桌面"]
            .iter()
            .any(|kw| trimmed.contains(kw) || lower.contains(kw));

    let (template_id, is_widget, kind) = if wants_widget {
        if wants_timer_widget {
            ("blank-widget-pomodoro", true, AppKind::Web)
        } else {
            ("blank-widget-notes", true, AppKind::Web)
        }
    } else if wants_python_gui {
        ("blank-python-gui", false, AppKind::NativeGui)
    } else {
        ("blank-web-vite", false, AppKind::Web)
    };

    let suggested_name = preferred_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| derive_app_name_from_prompt(trimmed, is_widget));

    Ok(PromptStarterPlan {
        template_id: template_id.to_string(),
        suggested_name,
        is_widget,
        kind,
    })
}

fn derive_app_name_from_prompt(prompt: &str, is_widget: bool) -> String {
    let mut cleaned = prompt.trim();
    for prefix in [
        "请帮我做一个",
        "请帮我做个",
        "帮我做一个",
        "帮我做个",
        "帮我捏一个",
        "帮我捏个",
        "给我做一个",
        "给我做个",
        "做一个",
        "做个",
        "捏一个",
        "捏个",
        "新建一个",
        "创建一个",
        "build me a ",
        "build a ",
        "create a ",
        "make me a ",
        "make a ",
    ] {
        if let Some(rest) = cleaned.strip_prefix(prefix) {
            cleaned = rest.trim();
            break;
        }
        let lower = cleaned.to_ascii_lowercase();
        if lower.starts_with(prefix) && cleaned.is_char_boundary(prefix.len()) {
            cleaned = cleaned[prefix.len()..].trim();
            break;
        }
    }
    let first_clause = cleaned
        .split(['，', ',', '。', '.', '；', ';', '\n', '\r'])
        .next()
        .unwrap_or(cleaned)
        .trim();
    let truncated: String = first_clause.chars().take(24).collect();
    let trimmed = truncated.trim();
    if trimmed.is_empty() {
        if is_widget {
            "我的桌面小组件".to_string()
        } else {
            "我的新工具".to_string()
        }
    } else {
        trimmed.to_string()
    }
}

/// Exports an app sandbox into a portable, privacy-clean `.fictil` recipe package ZIP.
///
/// Strictly excludes secrets (`.env*`, `*.dpapi`, `*.pem`, `*.key`), user runtime data
/// (`userdata/`, `webview2/`, `*.sqlite*`, `*.db`, `manifest.userdata_paths`), machine-local
/// state (`.fictil/local-state.json`, `.fictil/history.git`), and dependency caches
/// (`node_modules/`, `.venv/`, `target/`, `dist/`).
pub fn export_fictil_package(
    sandbox_dir: &Path,
    git_exe: &Path,
    out_path: &Path,
) -> Result<FictilPackageExportReport, AgentError> {
    if out_path.as_os_str().is_empty() {
        return Err(AgentError::InvalidConfig(
            "export output path must not be empty".into(),
        ));
    }
    let workspace_dir = sandbox_dir.join("workspace");
    if !workspace_dir.is_dir() {
        return Err(AgentError::InvalidConfig(format!(
            "sandbox workspace not found: {}",
            workspace_dir.display()
        )));
    }

    let manifest_path = if sandbox_dir.join("fictil.manifest.json").is_file() {
        sandbox_dir.join("fictil.manifest.json")
    } else {
        workspace_dir.join("fictil.manifest.json")
    };
    let mut manifest = FictilManifest::load(&manifest_path).map_err(|e| {
        AgentError::InvalidConfig(format!("cannot load manifest for export: {e}"))
    })?;
    manifest
        .validate()
        .map_err(|e| AgentError::InvalidConfig(format!("manifest validation failed: {e}")))?;

    // Normalize manifest ID to portable placeholder slug so machine-specific sandbox IDs don't leak.
    manifest.id = "fictil-recipe".to_string();
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| AgentError::ToolExecution(format!("serialize manifest failed: {e}")))?;
    let manifest_sha256 = sha256_hex(&manifest_bytes);

    // Optional upstream baseline info & customization patch from Shadow Git.
    let engine = SnapshotEngine::new(sandbox_dir.to_path_buf(), git_exe.to_path_buf());
    let upstream_rev = engine.upstream_rev();
    let upstream_patch = engine.export_upstream_patch().ok().flatten();

    // Collect clean, privacy-filtered workspace source files.
    let mut source_files: Vec<(String, PathBuf, u64)> = Vec::new();
    let mut total_source_bytes = 0u64;
    collect_exportable_files(
        &workspace_dir,
        &workspace_dir,
        &manifest,
        &mut source_files,
        &mut total_source_bytes,
    )?;
    source_files.sort_by(|a, b| a.0.cmp(&b.0));

    let meta = FictilPackageMeta {
        format_version: FICTIL_PACKAGE_FORMAT_VERSION,
        exported_at: current_utc_rfc3339(),
        app_name: manifest.name.clone(),
        kind: manifest.kind,
        is_widget: manifest.widget.is_some(),
        source_type: manifest.source.source_type.clone(),
        upstream_url: manifest.source.url.clone(),
        upstream_rev,
        has_upstream_patch: upstream_patch.is_some(),
        file_count: source_files.len(),
        manifest_sha256,
    };
    let meta_bytes = serde_json::to_vec_pretty(&meta)
        .map_err(|e| AgentError::ToolExecution(format!("serialize package meta failed: {e}")))?;

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                AgentError::ToolExecution(format!("create export parent dir failed: {e}"))
            })?;
        }
    }

    let tmp_out = out_path.with_extension("fictil.tmp");
    let write_res = (|| -> Result<(), AgentError> {
        let file = File::create(&tmp_out).map_err(|e| {
            AgentError::ToolExecution(format!("create export archive failed: {e}"))
        })?;
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        zip.start_file("fictil.package.json", opts)
            .map_err(|e| AgentError::ToolExecution(format!("zip write meta failed: {e}")))?;
        zip.write_all(&meta_bytes)
            .map_err(|e| AgentError::ToolExecution(format!("zip write meta body failed: {e}")))?;

        zip.start_file("fictil.manifest.json", opts)
            .map_err(|e| AgentError::ToolExecution(format!("zip write manifest failed: {e}")))?;
        zip.write_all(&manifest_bytes)
            .map_err(|e| AgentError::ToolExecution(format!("zip write manifest body failed: {e}")))?;

        if let Some(ref patch) = upstream_patch {
            zip.start_file("upstream.patch", opts)
                .map_err(|e| AgentError::ToolExecution(format!("zip write patch failed: {e}")))?;
            zip.write_all(patch.as_bytes()).map_err(|e| {
                AgentError::ToolExecution(format!("zip write patch body failed: {e}"))
            })?;
        }

        let icon_path = sandbox_dir.join(".fictil").join("icon.ico");
        if let Ok(icon_meta) = fs::symlink_metadata(&icon_path) {
            if !is_reparse_or_symlink(&icon_meta)
                && icon_meta.is_file()
                && icon_meta.len() > 0
                && icon_meta.len() <= MAX_ICON_BYTES
            {
                if let Ok(icon_bytes) = fs::read(&icon_path) {
                    zip.start_file("icon.ico", opts).map_err(|e| {
                        AgentError::ToolExecution(format!("zip write icon failed: {e}"))
                    })?;
                    zip.write_all(&icon_bytes).map_err(|e| {
                        AgentError::ToolExecution(format!("zip write icon body failed: {e}"))
                    })?;
                }
            }
        }

        for (rel, abs, _) in &source_files {
            let entry_name = format!("workspace/{rel}");
            zip.start_file(&entry_name, opts).map_err(|e| {
                AgentError::ToolExecution(format!("zip start '{entry_name}' failed: {e}"))
            })?;
            let bytes = fs::read(abs).map_err(|e| {
                AgentError::ToolExecution(format!("read '{rel}' for export failed: {e}"))
            })?;
            zip.write_all(&bytes).map_err(|e| {
                AgentError::ToolExecution(format!("zip write '{entry_name}' failed: {e}"))
            })?;
        }

        zip.finish()
            .map_err(|e| AgentError::ToolExecution(format!("finalize zip failed: {e}")))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_out);
        return Err(err);
    }

    fs::rename(&tmp_out, out_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_out);
        AgentError::ToolExecution(format!("rename export archive failed: {e}"))
    })?;
    let total_bytes = fs::metadata(out_path).map(|m| m.len()).unwrap_or(0);

    Ok(FictilPackageExportReport {
        output_path: out_path.to_string_lossy().into_owned(),
        total_bytes,
        meta,
    })
}

/// Validates and inspects a `.fictil` package archive and runs static security audit
/// on its workspace files in a temporary scratch directory before any import occurs.
pub fn inspect_fictil_package(pkg_path: &Path) -> Result<FictilPackageInspectReport, AgentError> {
    validate_fictil_package_file(pkg_path)?;

    let scratch = std::env::temp_dir().join(format!(
        "fictil-pkg-inspect-{}",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&scratch).map_err(|e| {
        AgentError::ToolExecution(format!("create inspect scratch dir failed: {e}"))
    })?;
    struct ScratchGuard(PathBuf);
    impl Drop for ScratchGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _guard = ScratchGuard(scratch.clone());

    let (meta, manifest) = extract_fictil_package_to_dir(pkg_path, &scratch, None)?;
    let security_audit = audit_workspace(&scratch.join("workspace"))?;

    Ok(FictilPackageInspectReport {
        meta,
        manifest,
        security_audit,
    })
}

pub(crate) fn validate_fictil_package_file(pkg_path: &Path) -> Result<(), AgentError> {
    if pkg_path.as_os_str().is_empty() {
        return Err(AgentError::InvalidConfig(
            "fictil package path must not be empty".into(),
        ));
    }
    let meta = fs::symlink_metadata(pkg_path).map_err(|e| {
        AgentError::InvalidConfig(format!(
            "cannot access .fictil package {}: {e}",
            pkg_path.display()
        ))
    })?;
    if is_reparse_or_symlink(&meta) {
        return Err(AgentError::PolicyDenied(
            "fictil package must not be a symlink or NTFS reparse point".into(),
        ));
    }
    if !meta.is_file() {
        return Err(AgentError::InvalidConfig(format!(
            "fictil package path is not a regular file: {}",
            pkg_path.display()
        )));
    }
    if meta.len() > MAX_PACKAGE_TOTAL_BYTES {
        return Err(AgentError::InvalidConfig(format!(
            "fictil package exceeds maximum allowed size ({MAX_PACKAGE_TOTAL_BYTES} bytes)"
        )));
    }
    let ext = pkg_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if !matches!(ext.as_deref(), Some("fictil" | "zip")) {
        return Err(AgentError::InvalidConfig(format!(
            "expected a .fictil package file: {}",
            pkg_path.display()
        )));
    }
    Ok(())
}

/// Safely extracts a validated `.fictil` package into `sandbox_dir` (`workspace/` + optional `.fictil/icon.ico`).
pub(crate) fn extract_fictil_package_to_dir(
    pkg_path: &Path,
    sandbox_dir: &Path,
    override_app_id: Option<&str>,
) -> Result<(FictilPackageMeta, FictilManifest), AgentError> {
    let file = File::open(pkg_path).map_err(|e| {
        AgentError::InvalidConfig(format!("failed to open .fictil package: {e}"))
    })?;
    let mut archive = ZipArchive::new(file).map_err(|e| {
        AgentError::InvalidConfig(format!("invalid .fictil archive: {e}"))
    })?;
    if archive.len() > MAX_PACKAGE_FILES + 8 {
        return Err(AgentError::PolicyDenied(format!(
            "fictil package contains too many entries ({})",
            archive.len()
        )));
    }

    let workspace_dir = sandbox_dir.join("workspace");
    fs::create_dir_all(&workspace_dir).map_err(|e| {
        AgentError::ToolExecution(format!("failed to create workspace dir: {e}"))
    })?;

    let mut meta_opt: Option<FictilPackageMeta> = None;
    let mut manifest_opt: Option<FictilManifest> = None;
    let mut total_written = 0u64;

    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx).map_err(|e| {
            AgentError::InvalidConfig(format!("failed to read archive entry #{idx}: {e}"))
        })?;
        if let Some(mode) = entry.unix_mode() {
            if (mode & UNIX_FILE_TYPE_MASK) == UNIX_SYMLINK_MODE {
                return Err(AgentError::PolicyDenied(format!(
                    "fictil package contains forbidden symlink entry: {:?}",
                    entry.name()
                )));
            }
        }
        let raw_name = entry.name().replace('\\', "/");
        if raw_name.ends_with('/') {
            continue;
        }
        let safe_rel = validate_safe_archive_rel(&raw_name)?;
        let declared_size = entry.size();
        if declared_size > MAX_PACKAGE_SINGLE_FILE_BYTES {
            return Err(AgentError::PolicyDenied(format!(
                "archive entry '{raw_name}' exceeds single-file cap"
            )));
        }

        let mut buf = Vec::new();
        let cap = (MAX_PACKAGE_TOTAL_BYTES.saturating_sub(total_written))
            .min(MAX_PACKAGE_SINGLE_FILE_BYTES);
        entry
            .by_ref()
            .take(cap + 1)
            .read_to_end(&mut buf)
            .map_err(|e| AgentError::InvalidConfig(format!("failed reading '{raw_name}': {e}")))?;
        if buf.len() as u64 > cap {
            return Err(AgentError::PolicyDenied(
                "fictil package uncompressed payload exceeds size limit".into(),
            ));
        }
        total_written = total_written.saturating_add(buf.len() as u64);

        if safe_rel == "fictil.package.json" {
            let text = String::from_utf8(buf).map_err(|_| {
                AgentError::InvalidConfig("fictil.package.json is not valid UTF-8".into())
            })?;
            let parsed: FictilPackageMeta =
                serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| {
                    AgentError::InvalidConfig(format!("invalid fictil.package.json: {e}"))
                })?;
            if parsed.format_version != FICTIL_PACKAGE_FORMAT_VERSION {
                return Err(AgentError::InvalidConfig(format!(
                    "unsupported .fictil package formatVersion {}",
                    parsed.format_version
                )));
            }
            meta_opt = Some(parsed);
        } else if safe_rel == "fictil.manifest.json" {
            let text = String::from_utf8(buf).map_err(|_| {
                AgentError::InvalidConfig("fictil.manifest.json is not valid UTF-8".into())
            })?;
            let mut parsed: FictilManifest =
                serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| {
                    AgentError::InvalidConfig(format!("invalid fictil.manifest.json: {e}"))
                })?;
            if let Some(aid) = override_app_id {
                parsed.id = aid.to_string();
            }
            parsed.validate().map_err(|e| {
                AgentError::InvalidConfig(format!("package manifest validation failed: {e}"))
            })?;
            manifest_opt = Some(parsed);
        } else if safe_rel == "icon.ico" {
            if buf.len() as u64 <= MAX_ICON_BYTES {
                let icon_dir = sandbox_dir.join(".fictil");
                fs::create_dir_all(&icon_dir).map_err(|e| {
                    AgentError::ToolExecution(format!("create .fictil icon dir failed: {e}"))
                })?;
                let _ = fs::write(icon_dir.join("icon.ico"), &buf);
            }
        } else if let Some(ws_rel) = safe_rel.strip_prefix("workspace/") {
            if ws_rel.is_empty() {
                continue;
            }
            let file_name = ws_rel.rsplit('/').next().unwrap_or("");
            if is_blocked_secret_filename(file_name) {
                return Err(AgentError::PolicyDenied(format!(
                    "fictil package must not contain secret file '{ws_rel}'"
                )));
            }
            let dest = workspace_dir.join(ws_rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    AgentError::ToolExecution(format!("create workspace subdir failed: {e}"))
                })?;
            }
            fs::write(&dest, &buf).map_err(|e| {
                AgentError::ToolExecution(format!("extract '{ws_rel}' failed: {e}"))
            })?;
        }
    }

    let meta = meta_opt.ok_or_else(|| {
        AgentError::InvalidConfig("archive is missing fictil.package.json".into())
    })?;
    let manifest = manifest_opt.ok_or_else(|| {
        AgentError::InvalidConfig("archive is missing fictil.manifest.json".into())
    })?;

    Ok((meta, manifest))
}

fn validate_safe_archive_rel(raw: &str) -> Result<String, AgentError> {
    if raw.is_empty() || raw.contains('\0') || raw.starts_with('/') || raw.contains(':') {
        return Err(AgentError::PolicyDenied(format!(
            "unsafe archive path: {raw:?}"
        )));
    }
    let mut parts = Vec::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                let norm = normalize_win_segment(&s);
                if norm.is_empty() || norm == ".git" || norm == ".fictil" {
                    return Err(AgentError::PolicyDenied(format!(
                        "forbidden archive path segment: {raw:?}"
                    )));
                }
                parts.push(s.into_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AgentError::PolicyDenied(format!(
                    "archive path escapes sandbox: {raw:?}"
                )));
            }
        }
    }
    if parts.is_empty() {
        return Err(AgentError::PolicyDenied(format!(
            "empty archive path: {raw:?}"
        )));
    }
    Ok(parts.join("/"))
}

fn collect_exportable_files(
    workspace_root: &Path,
    dir: &Path,
    manifest: &FictilManifest,
    out: &mut Vec<(String, PathBuf, u64)>,
    total_bytes: &mut u64,
) -> Result<(), AgentError> {
    for entry in fs::read_dir(dir).map_err(|e| {
        AgentError::ToolExecution(format!("failed reading workspace dir {}: {e}", dir.display()))
    })? {
        let entry = entry.map_err(|e| {
            AgentError::ToolExecution(format!("failed iterating workspace entry: {e}"))
        })?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| {
            AgentError::ToolExecution(format!("failed stating {}: {e}", path.display()))
        })?;
        // Never export symlinks or NTFS reparse points.
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let name_lc = normalize_win_segment(&name);

        if meta.is_dir() {
            if EXPORT_SKIP_DIRS.contains(&name_lc.as_str()) {
                continue;
            }
            collect_exportable_files(workspace_root, &path, manifest, out, total_bytes)?;
            continue;
        }

        if !meta.is_file() {
            continue;
        }

        // Hard privacy / secret / user-database filter.
        if is_blocked_secret_filename(&name)
            || is_private_runtime_file(&name_lc)
            || name_lc == "fictil.manifest.json"
        {
            continue;
        }

        let rel = path
            .strip_prefix(workspace_root)
            .map_err(|_| AgentError::PolicyDenied("file escaped workspace during export".into()))?
            .to_string_lossy()
            .replace('\\', "/");

        if matches_any_userdata_path(&rel, &manifest.userdata_paths) {
            continue;
        }

        let size = meta.len();
        if size > MAX_PACKAGE_SINGLE_FILE_BYTES {
            continue;
        }
        if out.len() >= MAX_PACKAGE_FILES {
            return Err(AgentError::InvalidConfig(format!(
                "workspace exceeds maximum exportable file count ({MAX_PACKAGE_FILES})"
            )));
        }
        if total_bytes.saturating_add(size) > MAX_PACKAGE_TOTAL_BYTES {
            return Err(AgentError::InvalidConfig(format!(
                "workspace source exceeds maximum .fictil package size ({MAX_PACKAGE_TOTAL_BYTES} bytes)"
            )));
        }
        *total_bytes = total_bytes.saturating_add(size);
        out.push((rel, path, size));
    }
    Ok(())
}

fn is_private_runtime_file(name_lc: &str) -> bool {
    name_lc.ends_with(".pem")
        || name_lc.ends_with(".key")
        || name_lc.ends_with(".pfx")
        || name_lc.ends_with(".p12")
        || name_lc.ends_with(".sqlite")
        || name_lc.ends_with(".sqlite3")
        || name_lc.ends_with(".db")
        || name_lc.ends_with(".db3")
        || name_lc.ends_with(".db-wal")
        || name_lc.ends_with(".db-shm")
        || name_lc.ends_with(".sqlite-wal")
        || name_lc.ends_with(".sqlite-shm")
        || name_lc.starts_with("cookies")
        || name_lc == "login data"
        || name_lc == "id_rsa"
        || name_lc == "id_ed25519"
}

fn matches_any_userdata_path(rel: &str, patterns: &[String]) -> bool {
    let rel_lc = rel.to_ascii_lowercase();
    for pat in patterns {
        let norm = pat
            .trim()
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        if norm.is_empty() {
            continue;
        }
        if rel_lc == norm || rel_lc.starts_with(&format!("{norm}/")) {
            return true;
        }
    }
    false
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn current_utc_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let secs_of_day = secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}
