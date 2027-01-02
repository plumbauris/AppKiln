use crate::error::AgentError;
use crate::policy::{is_reparse_or_symlink, normalize_win_segment};
use crate::recipe_pkg::{extract_fictil_package_to_dir, validate_fictil_package_file};
use crate::recipes::{find_curated_recipe, CuratedRecipeInfo};
use fictil_core::manifest::{MANIFEST_SCHEMA_URL, MANIFEST_SCHEMA_VERSION};
use fictil_core::{
    validate_app_id, AppKind, AppMode, DeclaredPermissions, FictilManifest, FictilRoot,
    ManifestCommand, MirrorConfig, ReadinessSpec, RuntimeSpec, ShutdownSpec, SourceMeta,
    WindowSpec,
};
use fictil_host::{ensure_app_icon, inspect_pe_file, PeMetadata, PeSubsystem};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zip::ZipArchive;

const MAX_IMPORT_ENTRIES: usize = 20_000;
const MAX_IMPORT_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ZIP_SINGLE_FILE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_APP_ID_ALLOC_ATTEMPTS: usize = 32;
const MAX_STDERR_CHARS: usize = 1024;
const GIT_CLONE_TIMEOUT: Duration = Duration::from_secs(180);
const GIT_HTTP_LOW_SPEED_LIMIT_BPS: &str = "1024";
const GIT_HTTP_LOW_SPEED_TIME_SECS: &str = "45";
#[cfg(windows)]
const CREATE_NO_WINDOW_FLAG: u32 = 0x0800_0000;
const UNIX_FILE_TYPE_MASK: u32 = 0o170000;
const UNIX_REGULAR_FILE_TYPE: u32 = 0o100000;
const UNIX_DIR_TYPE: u32 = 0o040000;
const UNIX_SYMLINK_MODE: u32 = 0o120000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ImportSource {
    GitUrl { url: String },
    LocalDir { path: PathBuf },
    ZipFile { path: PathBuf },
    Template { template_id: String },
    Recipe { recipe_id: String },
    PortableExe {
        path: PathBuf,
        #[serde(default)]
        wrap_cli_with_web_shell: bool,
    },
    FictilPackage {
        path: PathBuf,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltinTemplateInfo {
    pub id: String,
    pub name_zh: String,
    pub name_en: String,
    pub description_zh: String,
    pub description_en: String,
    pub kind: AppKind,
    #[serde(default)]
    pub is_widget: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportResult {
    pub app_id: String,
    pub name: String,
    pub sandbox_dir: PathBuf,
    pub workspace_dir: PathBuf,
    pub source_meta: SourceMeta,
}

struct EmbeddedTemplate {
    id: &'static str,
    name_zh: &'static str,
    name_en: &'static str,
    description_zh: &'static str,
    description_en: &'static str,
    kind: AppKind,
    is_widget: bool,
    manifest_json: &'static str,
    files: &'static [(&'static str, &'static str)],
}

const EMBEDDED_TEMPLATES: &[EmbeddedTemplate] = &[
    EmbeddedTemplate {
        id: "blank-web-vite",
        name_zh: "空白 Web 应用 (React + Vite)",
        name_en: "Blank Web App (React + Vite)",
        description_zh: "最小化 React + Vite + TypeScript 本地持久化模板，适合快速捏造 Web 工具。",
        description_en: "Minimal React + Vite + TypeScript starter with local persistence for building web tools.",
        kind: AppKind::Web,
        is_widget: false,
        manifest_json: include_str!("../../../recipes/templates/blank-web-vite/fictil.manifest.json"),
        files: &[
            (
                "package.json",
                include_str!("../../../recipes/templates/blank-web-vite/package.json"),
            ),
            (
                "index.html",
                include_str!("../../../recipes/templates/blank-web-vite/index.html"),
            ),
            (
                "vite.config.ts",
                include_str!("../../../recipes/templates/blank-web-vite/vite.config.ts"),
            ),
            (
                "tsconfig.json",
                include_str!("../../../recipes/templates/blank-web-vite/tsconfig.json"),
            ),
            (
                "src/main.tsx",
                include_str!("../../../recipes/templates/blank-web-vite/src/main.tsx"),
            ),
            (
                "src/App.tsx",
                include_str!("../../../recipes/templates/blank-web-vite/src/App.tsx"),
            ),
        ],
    },
    EmbeddedTemplate {
        id: "blank-widget-notes",
        name_zh: "桌面便签小组件 (透明玻璃)",
        name_en: "Sticky Notes Desktop Widget",
        description_zh: "透明磨砂质感 AI 可塑便签小组件，开箱支持动态壁纸玻璃配色与本地持久化。",
        description_en: "Frosted transparent AI-malleable desktop sticky note widget with local persistence and dynamic glass variables.",
        kind: AppKind::Web,
        is_widget: true,
        manifest_json: include_str!("../../../recipes/templates/blank-widget-notes/fictil.manifest.json"),
        files: &[
            (
                "package.json",
                include_str!("../../../recipes/templates/blank-widget-notes/package.json"),
            ),
            (
                "index.html",
                include_str!("../../../recipes/templates/blank-widget-notes/index.html"),
            ),
            (
                "vite.config.ts",
                include_str!("../../../recipes/templates/blank-widget-notes/vite.config.ts"),
            ),
            (
                "tsconfig.json",
                include_str!("../../../recipes/templates/blank-widget-notes/tsconfig.json"),
            ),
            (
                "src/main.tsx",
                include_str!("../../../recipes/templates/blank-widget-notes/src/main.tsx"),
            ),
            (
                "src/App.tsx",
                include_str!("../../../recipes/templates/blank-widget-notes/src/App.tsx"),
            ),
        ],
    },
    EmbeddedTemplate {
        id: "blank-widget-pomodoro",
        name_zh: "桌面番茄钟小组件 (透明玻璃)",
        name_en: "Pomodoro Timer Desktop Widget",
        description_zh: "极简透明圆环倒计时番茄钟小组件，支持专注/休息切换、提示音与完成次数统计。",
        description_en: "Minimal frosted glass Pomodoro desktop widget with circular progress ring, gentle chime, and session counter.",
        kind: AppKind::Web,
        is_widget: true,
        manifest_json: include_str!("../../../recipes/templates/blank-widget-pomodoro/fictil.manifest.json"),
        files: &[
            (
                "package.json",
                include_str!("../../../recipes/templates/blank-widget-pomodoro/package.json"),
            ),
            (
                "index.html",
                include_str!("../../../recipes/templates/blank-widget-pomodoro/index.html"),
            ),
            (
                "vite.config.ts",
                include_str!("../../../recipes/templates/blank-widget-pomodoro/vite.config.ts"),
            ),
            (
                "tsconfig.json",
                include_str!("../../../recipes/templates/blank-widget-pomodoro/tsconfig.json"),
            ),
            (
                "src/main.tsx",
                include_str!("../../../recipes/templates/blank-widget-pomodoro/src/main.tsx"),
            ),
            (
                "src/App.tsx",
                include_str!("../../../recipes/templates/blank-widget-pomodoro/src/App.tsx"),
            ),
        ],
    },
    EmbeddedTemplate {
        id: "blank-python-gui",
        name_zh: "空白桌面应用 (Python GUI)",
        name_en: "Blank Python GUI App",
        description_zh: "优先使用 CustomTkinter 并自动回退标准库 Tkinter，离线零依赖开箱即用。",
        description_en: "Desktop starter using CustomTkinter when available with automatic stdlib Tkinter fallback.",
        kind: AppKind::NativeGui,
        is_widget: false,
        manifest_json: include_str!("../../../recipes/templates/blank-python-gui/fictil.manifest.json"),
        files: &[
            (
                "pyproject.toml",
                include_str!("../../../recipes/templates/blank-python-gui/pyproject.toml"),
            ),
            (
                "main.py",
                include_str!("../../../recipes/templates/blank-python-gui/main.py"),
            ),
        ],
    },
];

pub fn list_builtin_templates() -> Vec<BuiltinTemplateInfo> {
    EMBEDDED_TEMPLATES
        .iter()
        .map(|tpl| BuiltinTemplateInfo {
            id: tpl.id.to_string(),
            name_zh: tpl.name_zh.to_string(),
            name_en: tpl.name_en.to_string(),
            description_zh: tpl.description_zh.to_string(),
            description_en: tpl.description_en.to_string(),
            kind: tpl.kind,
            is_widget: tpl.is_widget,
        })
        .collect()
}

struct SandboxCleanupGuard {
    dir: PathBuf,
    committed: bool,
}

impl SandboxCleanupGuard {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            committed: false,
        }
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for SandboxCleanupGuard {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

pub async fn import_source(
    root: &FictilRoot,
    source: &ImportSource,
    preferred_name: Option<&str>,
    git_exe: &Path,
    mirror_config: &MirrorConfig,
) -> Result<ImportResult, AgentError> {
    import_source_with_options(root, source, preferred_name, git_exe, mirror_config, true).await
}

pub async fn import_source_with_options(
    root: &FictilRoot,
    source: &ImportSource,
    preferred_name: Option<&str>,
    git_exe: &Path,
    mirror_config: &MirrorConfig,
    inherit_system_proxy: bool,
) -> Result<ImportResult, AgentError> {
    // Validate source inputs before allocating any sandbox directory on disk.
    let (validated_git, template_ref, recipe_ref, portable_pe_meta) = match source {
        ImportSource::GitUrl { url } => {
            if git_exe.as_os_str().is_empty() {
                return Err(AgentError::InvalidConfig(
                    "git executable path must not be empty".into(),
                ));
            }
            let validated = validate_git_url(url)?;
            let clone_url = resolve_git_clone_url(&validated, mirror_config)?;
            (Some((validated, clone_url)), None, None, None)
        }
        ImportSource::LocalDir { path } => {
            validate_local_dir_root(path)?;
            (None, None, None, None)
        }
        ImportSource::ZipFile { path } => {
            validate_zip_file_path(path)?;
            (None, None, None, None)
        }
        ImportSource::Template { template_id } => {
            let tpl = find_template(template_id)?;
            (None, Some(tpl), None, None)
        }
        ImportSource::Recipe { recipe_id } => {
            if git_exe.as_os_str().is_empty() {
                return Err(AgentError::InvalidConfig(
                    "git executable path must not be empty".into(),
                ));
            }
            let (recipe, manifest) = find_curated_recipe(recipe_id)?;
            let validated = validate_git_url(&recipe.repo_url)?;
            let clone_url = resolve_git_clone_url(&validated, mirror_config)?;
            (
                Some((validated, clone_url)),
                None,
                Some((recipe, manifest)),
                None,
            )
        }
        ImportSource::PortableExe { path, .. } => {
            let pe_meta = validate_portable_exe_path(path)?;
            (None, None, None, Some(pe_meta))
        }
        ImportSource::FictilPackage { path } => {
            validate_fictil_package_file(path)?;
            (None, None, None, None)
        }
    };

    root.ensure_layout()
        .map_err(|e| AgentError::ToolExecution(format!("failed to prepare FictilRoot layout: {e}")))?;

    let (app_id, sandbox_dir) = allocate_sandbox_dir(root)?;
    let mut cleanup = SandboxCleanupGuard::new(sandbox_dir.clone());
    let workspace_dir = sandbox_dir.join("workspace");
    fs::create_dir_all(&workspace_dir).map_err(|e| {
        AgentError::ToolExecution(format!("failed to create workspace directory: {e}"))
    })?;

    let imported_at = current_utc_rfc3339();
    let trimmed_preferred = preferred_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let (name, source_meta) = match source {
        ImportSource::GitUrl { .. } => {
            let (canonical_url, clone_url) = validated_git.expect("validated above");
            clone_git_repo(
                git_exe,
                &canonical_url,
                &clone_url,
                &workspace_dir,
                inherit_system_proxy,
            )
            .await?;
            let ws_check = workspace_dir.clone();
            tokio::task::spawn_blocking(move || ensure_no_reparse_or_escape(&ws_check))
                .await
                .map_err(|e| AgentError::ToolExecution(format!("clone audit task failed: {e}")))??;
            let app_name = trimmed_preferred
                .unwrap_or_else(|| derive_name_from_git_url(&canonical_url, &app_id));
            let meta = SourceMeta {
                source_type: "git".into(),
                url: Some(canonical_url),
                imported_at,
            };
            (app_name, meta)
        }
        ImportSource::LocalDir { path } => {
            let src = path.clone();
            let dst = workspace_dir.clone();
            tokio::task::spawn_blocking(move || copy_local_dir_safely(&src, &dst))
                .await
                .map_err(|e| AgentError::ToolExecution(format!("local copy task failed: {e}")))??;
            let app_name =
                trimmed_preferred.unwrap_or_else(|| derive_name_from_path_dir(path, &app_id));
            let canonical_source = fs::canonicalize(path)
                .map(|p| strip_windows_verbatim_prefix(&p))
                .unwrap_or_else(|_| path.to_string_lossy().into_owned());
            let meta = SourceMeta {
                source_type: "local".into(),
                url: Some(canonical_source),
                imported_at,
            };
            (app_name, meta)
        }
        ImportSource::ZipFile { path } => {
            let src = path.clone();
            let dst = workspace_dir.clone();
            tokio::task::spawn_blocking(move || extract_zip_import(&src, &dst))
                .await
                .map_err(|e| AgentError::ToolExecution(format!("zip extract task failed: {e}")))??;
            let app_name =
                trimmed_preferred.unwrap_or_else(|| derive_name_from_zip_path(path, &app_id));
            let meta = SourceMeta {
                source_type: "zip".into(),
                url: None,
                imported_at,
            };
            (app_name, meta)
        }
        ImportSource::Template { .. } => {
            let tpl = template_ref.expect("validated above");
            let meta = SourceMeta {
                source_type: "template".into(),
                url: None,
                imported_at,
            };
            let app_name = materialize_template(
                tpl,
                &app_id,
                trimmed_preferred.as_deref(),
                &meta,
                &workspace_dir,
            )?;
            (app_name, meta)
        }
        ImportSource::Recipe { .. } => {
            let (canonical_url, clone_url) = validated_git.expect("validated above");
            let (recipe, manifest) = recipe_ref.expect("validated above");
            clone_and_seed_recipe(
                git_exe,
                &canonical_url,
                &clone_url,
                &recipe,
                manifest,
                &app_id,
                trimmed_preferred.as_deref(),
                &imported_at,
                &workspace_dir,
                inherit_system_proxy,
            )
            .await?
        }
        ImportSource::PortableExe {
            path,
            wrap_cli_with_web_shell,
        } => {
            let pe_meta = portable_pe_meta.expect("validated above");
            let meta = SourceMeta {
                source_type: "portable_exe".into(),
                url: None,
                imported_at,
            };
            let app_name = materialize_portable_exe(
                path,
                &pe_meta,
                *wrap_cli_with_web_shell,
                &app_id,
                trimmed_preferred.as_deref(),
                &meta,
                &sandbox_dir,
                &workspace_dir,
            )?;
            (app_name, meta)
        }
        ImportSource::FictilPackage { path } => {
            let (pkg_meta, mut manifest) =
                extract_fictil_package_to_dir(path, &sandbox_dir, Some(&app_id))?;
            let app_name = trimmed_preferred.unwrap_or_else(|| {
                if pkg_meta.app_name.trim().is_empty() {
                    derive_name_from_zip_path(path, &app_id)
                } else {
                    pkg_meta.app_name.clone()
                }
            });
            let meta = SourceMeta {
                source_type: "fictil_package".into(),
                url: pkg_meta.upstream_url.clone(),
                imported_at,
            };
            manifest.id = app_id.clone();
            manifest.name = app_name.clone();
            manifest.window.title = app_name.clone();
            manifest.source = meta.clone();
            manifest
                .save(&workspace_dir.join("fictil.manifest.json"))
                .map_err(|e| {
                    AgentError::ToolExecution(format!("failed saving package manifest: {e}"))
                })?;
            (app_name, meta)
        }
    };

    cleanup.commit();
    Ok(ImportResult {
        app_id,
        name,
        sandbox_dir,
        workspace_dir,
        source_meta,
    })
}

/// Clones a curated recipe from `url_override` (e.g. a local `file:///` bare
/// repository in offline tests) while still running full URL validation,
/// symlink/NTFS-reparse auditing, and recipe manifest seeding with the curated
/// recipe's canonical `repo_url` recorded in `SourceMeta`.
pub async fn import_recipe_from_url_override(
    root: &FictilRoot,
    recipe_id: &str,
    url_override: &str,
    preferred_name: Option<&str>,
    git_exe: &Path,
    mirror_config: &MirrorConfig,
) -> Result<ImportResult, AgentError> {
    if git_exe.as_os_str().is_empty() {
        return Err(AgentError::InvalidConfig(
            "git executable path must not be empty".into(),
        ));
    }
    let (recipe, manifest) = find_curated_recipe(recipe_id)?;
    let validated_override = validate_git_url(url_override)?;
    let clone_url = resolve_git_clone_url(&validated_override, mirror_config)?;

    root.ensure_layout()
        .map_err(|e| AgentError::ToolExecution(format!("failed to prepare FictilRoot layout: {e}")))?;

    let (app_id, sandbox_dir) = allocate_sandbox_dir(root)?;
    let mut cleanup = SandboxCleanupGuard::new(sandbox_dir.clone());
    let workspace_dir = sandbox_dir.join("workspace");
    fs::create_dir_all(&workspace_dir).map_err(|e| {
        AgentError::ToolExecution(format!("failed to create workspace directory: {e}"))
    })?;

    let imported_at = current_utc_rfc3339();
    let trimmed_preferred = preferred_name
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (name, source_meta) = clone_and_seed_recipe(
        git_exe,
        &validated_override,
        &clone_url,
        &recipe,
        manifest,
        &app_id,
        trimmed_preferred,
        &imported_at,
        &workspace_dir,
        true,
    )
    .await?;

    cleanup.commit();
    Ok(ImportResult {
        app_id,
        name,
        sandbox_dir,
        workspace_dir,
        source_meta,
    })
}

#[allow(clippy::too_many_arguments)]
async fn clone_and_seed_recipe(
    git_exe: &Path,
    canonical_clone_url: &str,
    clone_url: &str,
    recipe: &CuratedRecipeInfo,
    mut manifest: FictilManifest,
    app_id: &str,
    preferred_name: Option<&str>,
    imported_at: &str,
    workspace_dir: &Path,
    inherit_system_proxy: bool,
) -> Result<(String, SourceMeta), AgentError> {
    clone_git_repo(
        git_exe,
        canonical_clone_url,
        clone_url,
        workspace_dir,
        inherit_system_proxy,
    )
    .await?;
    let ws_check = workspace_dir.to_path_buf();
    tokio::task::spawn_blocking(move || ensure_no_reparse_or_escape(&ws_check))
        .await
        .map_err(|e| AgentError::ToolExecution(format!("clone audit task failed: {e}")))??;

    let source_meta = SourceMeta {
        source_type: "recipe".into(),
        url: Some(recipe.repo_url.clone()),
        imported_at: imported_at.to_string(),
    };
    let manifest_path = workspace_dir.join("fictil.manifest.json");
    let existing_upstream = fs::symlink_metadata(&manifest_path)
        .ok()
        .filter(|meta| !is_reparse_or_symlink(meta) && meta.is_file())
        .and_then(|_| FictilManifest::load(&manifest_path).ok());

    if let Some(upstream) = existing_upstream {
        let app_name = preferred_name
            .map(str::to_string)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let name = upstream.name.trim();
                (!name.is_empty()).then(|| name.to_string())
            })
            .unwrap_or_else(|| recipe.name_en.clone());
        return Ok((app_name, source_meta));
    }

    let app_name = preferred_name
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let name = manifest.name.trim();
            if name.is_empty() {
                recipe.name_en.clone()
            } else {
                name.to_string()
            }
        });
    manifest.id = app_id.to_string();
    manifest.name = app_name.clone();
    manifest.window.title = app_name.clone();
    manifest.source = source_meta.clone();
    manifest
        .save(&manifest_path)
        .map_err(|e| AgentError::ToolExecution(format!("failed to save recipe manifest: {e}")))?;

    Ok((app_name, source_meta))
}

fn find_template(template_id: &str) -> Result<&'static EmbeddedTemplate, AgentError> {
    EMBEDDED_TEMPLATES
        .iter()
        .find(|t| t.id == template_id)
        .ok_or_else(|| AgentError::InvalidConfig(format!("unknown built-in template: {template_id}")))
}

fn allocate_sandbox_dir(root: &FictilRoot) -> Result<(String, PathBuf), AgentError> {
    let sandboxes_dir = root.sandboxes_dir();
    fs::create_dir_all(&sandboxes_dir).map_err(|e| {
        AgentError::ToolExecution(format!("failed to create sandboxes directory: {e}"))
    })?;

    for _ in 0..MAX_APP_ID_ALLOC_ATTEMPTS {
        let hex = Uuid::new_v4().simple().to_string();
        let candidate = hex[..8].to_ascii_lowercase();
        if validate_app_id(&candidate).is_err() {
            continue;
        }
        let sandbox_dir = root
            .try_sandbox_dir(&candidate)
            .map_err(|e| AgentError::ToolExecution(e.to_string()))?;
        match fs::create_dir(&sandbox_dir) {
            Ok(()) => return Ok((candidate, sandbox_dir)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(AgentError::ToolExecution(format!(
                    "failed to allocate sandbox directory: {e}"
                )));
            }
        }
    }

    Err(AgentError::ToolExecution(
        "failed to allocate unique 8-character app_id after multiple attempts".into(),
    ))
}

fn materialize_template(
    tpl: &EmbeddedTemplate,
    app_id: &str,
    preferred_name: Option<&str>,
    source_meta: &SourceMeta,
    workspace_dir: &Path,
) -> Result<String, AgentError> {
    for (rel_path, content) in tpl.files {
        let dest = workspace_dir.join(rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                AgentError::ToolExecution(format!(
                    "failed to create template directory for {rel_path}: {e}"
                ))
            })?;
        }
        fs::write(&dest, content.as_bytes()).map_err(|e| {
            AgentError::ToolExecution(format!("failed to write template file {rel_path}: {e}"))
        })?;
    }

    let mut manifest: FictilManifest = serde_json::from_str(tpl.manifest_json).map_err(|e| {
        AgentError::ToolExecution(format!(
            "embedded manifest for template '{}' is invalid JSON: {e}",
            tpl.id
        ))
    })?;
    manifest.id = app_id.to_string();
    if let Some(name) = preferred_name {
        manifest.name = name.to_string();
        manifest.window.title = name.to_string();
    }
    manifest.source = source_meta.clone();
    manifest
        .save(&workspace_dir.join("fictil.manifest.json"))
        .map_err(|e| {
            AgentError::ToolExecution(format!("failed to save template manifest: {e}"))
        })?;

    Ok(manifest.name)
}

pub fn validate_git_url(raw: &str) -> Result<String, AgentError> {
    if raw.is_empty() {
        return Err(AgentError::InvalidConfig("git URL must not be empty".into()));
    }
    if raw.starts_with('-') {
        return Err(AgentError::PolicyDenied(
            "git URL must not start with '-'".into(),
        ));
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(AgentError::PolicyDenied(
            "git URL must not contain whitespace or control characters".into(),
        ));
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("ext::")
        || lower.contains("--upload-pack")
        || lower.contains("--receive-pack")
        || lower.contains("--exec")
    {
        return Err(AgentError::PolicyDenied(
            "git URL contains forbidden protocol or option injection syntax".into(),
        ));
    }

    if let Some(rest) = raw.strip_prefix("https://") {
        validate_http_authority(rest, false)?;
        return Ok(raw.to_string());
    }
    if let Some(rest) = raw.strip_prefix("http://") {
        validate_http_authority(rest, true)?;
        return Ok(raw.to_string());
    }
    if let Some(rest) = raw.strip_prefix("file://") {
        if rest.contains('\\') {
            return Err(AgentError::PolicyDenied(
                "file:// git URL must not contain backslashes".into(),
            ));
        }
        let local_path = if let Some(p) = rest.strip_prefix('/') {
            p
        } else if rest
            .get(..10)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("localhost/"))
        {
            &rest[10..]
        } else {
            return Err(AgentError::PolicyDenied(
                "file:// git URL must target the local machine (file:///... or file://localhost/...)".into(),
            ));
        };
        if local_path.is_empty() || local_path.starts_with('/') || local_path.starts_with('-') {
            return Err(AgentError::PolicyDenied(
                "file:// git URL must not be empty, UNC/network-rooted, or start with '-'".into(),
            ));
        }
        return Ok(raw.to_string());
    }

    Err(AgentError::PolicyDenied(format!(
        "unsupported git URL scheme (only https://, http://127.0.0.1, or file:// allowed): {raw}"
    )))
}

fn validate_http_authority(after_scheme: &str, require_loopback: bool) -> Result<(), AgentError> {
    if after_scheme.is_empty() {
        return Err(AgentError::InvalidConfig("git URL missing host".into()));
    }
    if after_scheme.contains('\\') {
        return Err(AgentError::PolicyDenied(
            "git URL must not contain backslashes".into(),
        ));
    }
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if authority.is_empty() {
        return Err(AgentError::InvalidConfig("git URL missing host".into()));
    }
    if authority.contains('@') {
        return Err(AgentError::PolicyDenied(
            "embedded credentials in git URL are not allowed".into(),
        ));
    }
    let host = match authority.split_once(':') {
        Some((h, port)) => {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return Err(AgentError::InvalidConfig(
                    "git URL contains invalid port".into(),
                ));
            }
            h
        }
        None => authority,
    };
    if host.is_empty() {
        return Err(AgentError::InvalidConfig("git URL missing host".into()));
    }
    if require_loopback && host != "127.0.0.1" {
        return Err(AgentError::PolicyDenied(
            "plain http:// git URLs are only permitted for 127.0.0.1".into(),
        ));
    }
    Ok(())
}

pub(crate) fn resolve_git_clone_url(url: &str, mirror_config: &MirrorConfig) -> Result<String, AgentError> {
    let Some(raw_prefix) = mirror_config
        .github_proxy_prefix
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(url.to_string());
    };
    if !url.starts_with("https://github.com/") {
        return Ok(url.to_string());
    }
    let validated_prefix = validate_git_url(raw_prefix)?;
    if validated_prefix.starts_with("file://") {
        return Err(AgentError::PolicyDenied(
            "github_proxy_prefix must use https:// or http://127.0.0.1".into(),
        ));
    }
    let normalized = if validated_prefix.ends_with('/') {
        validated_prefix
    } else {
        format!("{validated_prefix}/")
    };
    Ok(format!("{normalized}{url}"))
}

pub(crate) async fn clone_git_repo(
    git_exe: &Path,
    canonical_url: &str,
    clone_url: &str,
    workspace_dir: &Path,
    inherit_system_proxy: bool,
) -> Result<(), AgentError> {
    let is_file_scheme = canonical_url.starts_with("file://");
    let allow_protocols = if is_file_scheme {
        "file"
    } else if clone_url.starts_with("http://") && canonical_url.starts_with("https://") {
        "http:https"
    } else if clone_url.starts_with("http://") {
        "http"
    } else {
        "https"
    };
    let file_allow = if is_file_scheme { "always" } else { "never" };
    #[cfg(windows)]
    let hooks_path = "core.hooksPath=NUL";
    #[cfg(not(windows))]
    let hooks_path = "core.hooksPath=/dev/null";

    let mut cmd = Command::new(git_exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_ALLOW_PROTOCOL", allow_protocols);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW_FLAG);

    if !is_file_scheme {
        let proxy_overrides = fictil_sandbox::resolve_proxy_env_overrides(inherit_system_proxy);
        for (key, value) in proxy_overrides.set {
            cmd.env(key, value);
        }
    }

    cmd.args([
        "-c",
        "core.symlinks=false",
        "-c",
        "core.fsmonitor=false",
        "-c",
        hooks_path,
        "-c",
        "protocol.ext.allow=never",
        "-c",
        &format!("protocol.file.allow={file_allow}"),
    ]);
    if !is_file_scheme {
        cmd.args([
            "-c",
            &format!("http.lowSpeedLimit={GIT_HTTP_LOW_SPEED_LIMIT_BPS}"),
            "-c",
            &format!("http.lowSpeedTime={GIT_HTTP_LOW_SPEED_TIME_SECS}"),
        ]);
    }
    cmd.args([
        "clone",
        "--depth",
        "1",
        "--no-recurse-submodules",
        "--",
        clone_url,
    ])
    .arg(workspace_dir);

    let clone_future = cmd.output();

    let output = timeout(GIT_CLONE_TIMEOUT, clone_future)
        .await
        .map_err(|_| {
            AgentError::ToolExecution(format!(
                "git clone timed out after {} seconds",
                GIT_CLONE_TIMEOUT.as_secs()
            ))
        })?
        .map_err(|e| AgentError::ToolExecution(format!("failed to invoke git clone: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let snippet: String = stderr.trim().chars().take(MAX_STDERR_CHARS).collect();
        return Err(AgentError::ToolExecution(format!(
            "git clone failed (exit {:?}): {snippet}",
            output.status.code()
        )));
    }
    Ok(())
}

pub fn ensure_no_reparse_or_escape(workspace_dir: &Path) -> Result<(), AgentError> {
    let ws_meta = fs::symlink_metadata(workspace_dir)
        .map_err(|e| AgentError::ToolExecution(format!("cannot inspect cloned workspace: {e}")))?;
    if is_reparse_or_symlink(&ws_meta) {
        return Err(AgentError::PolicyDenied(
            "cloned workspace directory is a symlink or NTFS reparse point".into(),
        ));
    }
    let canonical_ws = fs::canonicalize(workspace_dir)
        .map_err(|e| AgentError::ToolExecution(format!("cannot canonicalize workspace: {e}")))?;

    let mut stack = vec![workspace_dir.to_path_buf()];
    let mut seen_entries = 0usize;
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir)
            .map_err(|e| AgentError::ToolExecution(format!("failed to read cloned dir: {e}")))?;
        for entry in entries {
            seen_entries += 1;
            if seen_entries > MAX_IMPORT_ENTRIES * 2 {
                return Err(AgentError::PolicyDenied(
                    "cloned repository exceeds maximum permitted entry count".into(),
                ));
            }
            let entry = entry
                .map_err(|e| AgentError::ToolExecution(format!("failed to inspect entry: {e}")))?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| {
                AgentError::ToolExecution(format!("failed to inspect metadata for {path:?}: {e}"))
            })?;
            if is_reparse_or_symlink(&meta) {
                return Err(AgentError::PolicyDenied(format!(
                    "cloned repository contains symlink or NTFS junction/reparse point: {}",
                    path.display()
                )));
            }
            let canonical = fs::canonicalize(&path).map_err(|e| {
                AgentError::PolicyDenied(format!("failed to canonicalize {}: {e}", path.display()))
            })?;
            if !canonical.starts_with(&canonical_ws) {
                return Err(AgentError::PolicyDenied(format!(
                    "cloned entry escapes workspace boundary: {}",
                    path.display()
                )));
            }
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}

fn strip_windows_verbatim_prefix(path: &Path) -> String {
    let raw = path.to_string_lossy().into_owned();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw
    }
}

pub(crate) fn is_skipped_dir_name(name: &str) -> bool {
    matches!(
        normalize_win_segment(name).as_str(),
        "node_modules" | ".venv" | "venv" | "__pycache__" | ".git" | ".fictil" | "target"
    )
}

fn validate_local_dir_root(path: &Path) -> Result<(), AgentError> {
    let meta = fs::symlink_metadata(path).map_err(|e| {
        AgentError::InvalidConfig(format!(
            "local source directory is not accessible ({}): {e}",
            path.display()
        ))
    })?;
    if is_reparse_or_symlink(&meta) {
        return Err(AgentError::PolicyDenied(format!(
            "local source directory must not be a symlink or NTFS junction/reparse point: {}",
            path.display()
        )));
    }
    if !meta.is_dir() {
        return Err(AgentError::InvalidConfig(format!(
            "local source path is not a directory: {}",
            path.display()
        )));
    }
    Ok(())
}

fn copy_local_dir_safely(src_root: &Path, dst_root: &Path) -> Result<(), AgentError> {
    validate_local_dir_root(src_root)?;
    let canonical_src_root = fs::canonicalize(src_root)
        .map_err(|e| AgentError::ToolExecution(format!("cannot canonicalize source dir: {e}")))?;
    let first_missing = find_first_missing_ancestor(dst_root);
    fs::create_dir_all(dst_root)
        .map_err(|e| AgentError::ToolExecution(format!("failed to create destination dir: {e}")))?;
    let canonical_dst_root = fs::canonicalize(dst_root)
        .map_err(|e| AgentError::ToolExecution(format!("cannot canonicalize destination dir: {e}")))?;
    if canonical_dst_root.starts_with(&canonical_src_root) {
        if let Some(created_dir) = first_missing {
            let _ = fs::remove_dir_all(&created_dir);
        }
        return Err(AgentError::InvalidConfig(format!(
            "destination directory ({}) must not be inside source directory ({})",
            dst_root.display(),
            src_root.display()
        )));
    }
    let mut file_count = 0usize;
    let mut total_bytes = 0u64;
    copy_dir_recursive(
        src_root,
        dst_root,
        &canonical_src_root,
        &mut file_count,
        &mut total_bytes,
    )
}

fn find_first_missing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut missing = None;
    let mut cur = path;
    while !cur.exists() {
        missing = Some(cur.to_path_buf());
        cur = cur.parent()?;
    }
    missing
}

fn copy_dir_recursive(
    src_dir: &Path,
    dst_dir: &Path,
    canonical_src_root: &Path,
    file_count: &mut usize,
    total_bytes: &mut u64,
) -> Result<(), AgentError> {
    fs::create_dir_all(dst_dir)
        .map_err(|e| AgentError::ToolExecution(format!("failed to create directory: {e}")))?;
    let entries = fs::read_dir(src_dir)
        .map_err(|e| AgentError::ToolExecution(format!("failed to read source directory: {e}")))?;

    for entry in entries {
        let entry = entry
            .map_err(|e| AgentError::ToolExecution(format!("failed to read dir entry: {e}")))?;
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        if is_skipped_dir_name(&name_str) {
            continue;
        }
        let src_path = entry.path();
        let meta = fs::symlink_metadata(&src_path).map_err(|e| {
            AgentError::ToolExecution(format!("failed to stat {}: {e}", src_path.display()))
        })?;
        if is_reparse_or_symlink(&meta) {
            return Err(AgentError::PolicyDenied(format!(
                "local directory contains symlink or NTFS junction/reparse point: {}",
                src_path.display()
            )));
        }
        let canonical = fs::canonicalize(&src_path).map_err(|e| {
            AgentError::PolicyDenied(format!(
                "failed to canonicalize {}: {e}",
                src_path.display()
            ))
        })?;
        if !canonical.starts_with(canonical_src_root) {
            return Err(AgentError::PolicyDenied(format!(
                "local directory entry escapes source root: {}",
                src_path.display()
            )));
        }
        let dst_path = dst_dir.join(&file_name);
        if meta.is_dir() {
            copy_dir_recursive(
                &src_path,
                &dst_path,
                canonical_src_root,
                file_count,
                total_bytes,
            )?;
        } else if meta.is_file() {
            *file_count += 1;
            if *file_count > MAX_IMPORT_ENTRIES {
                return Err(AgentError::PolicyDenied(
                    "local directory exceeds maximum permitted file count".into(),
                ));
            }
            let remaining = MAX_IMPORT_BYTES.saturating_sub(*total_bytes);
            let mut reader = File::open(&src_path).map_err(|e| {
                AgentError::ToolExecution(format!("failed to open {}: {e}", src_path.display()))
            })?;
            let mut writer = File::create(&dst_path).map_err(|e| {
                AgentError::ToolExecution(format!("failed to create {}: {e}", dst_path.display()))
            })?;
            let copied = copy_with_limit(&mut reader, &mut writer, remaining)?;
            *total_bytes += copied;
        } else {
            return Err(AgentError::PolicyDenied(format!(
                "unsupported special file in local directory: {}",
                src_path.display()
            )));
        }
    }
    Ok(())
}

fn copy_with_limit<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    max_bytes: u64,
) -> Result<u64, AgentError> {
    let mut limited = reader.take(max_bytes.saturating_add(1));
    let copied = io::copy(&mut limited, writer)
        .map_err(|e| AgentError::ToolExecution(format!("file copy failed: {e}")))?;
    if copied > max_bytes {
        return Err(AgentError::PolicyDenied(
            "import exceeds maximum permitted extracted size".into(),
        ));
    }
    Ok(copied)
}

fn validate_zip_file_path(path: &Path) -> Result<(), AgentError> {
    let meta = fs::symlink_metadata(path).map_err(|e| {
        AgentError::InvalidConfig(format!(
            "zip archive is not accessible ({}): {e}",
            path.display()
        ))
    })?;
    if is_reparse_or_symlink(&meta) {
        return Err(AgentError::PolicyDenied(format!(
            "zip archive must not be a symlink or NTFS reparse point: {}",
            path.display()
        )));
    }
    if !meta.is_file() {
        return Err(AgentError::InvalidConfig(format!(
            "zip path is not a regular file: {}",
            path.display()
        )));
    }
    Ok(())
}

struct ValidatedZipEntry {
    index: usize,
    segments: Vec<String>,
    is_dir: bool,
}

fn parse_safe_zip_segments(raw_name: &str) -> Result<Vec<String>, AgentError> {
    if raw_name.contains('\0') {
        return Err(AgentError::PolicyDenied(
            "zip entry name contains NUL byte".into(),
        ));
    }
    if raw_name.starts_with('/') || raw_name.starts_with('\\') {
        return Err(AgentError::PolicyDenied(format!(
            "zip entry uses absolute or rooted path: {raw_name:?}"
        )));
    }
    let normalized = raw_name.replace('\\', "/");
    let mut segments = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(AgentError::PolicyDenied(format!(
                "zip slip traversal entry rejected: {raw_name:?}"
            )));
        }
        if seg.contains(':') {
            return Err(AgentError::PolicyDenied(format!(
                "zip entry contains Windows drive prefix or NTFS ADS: {raw_name:?}"
            )));
        }
        if seg
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
        {
            return Err(AgentError::PolicyDenied(format!(
                "zip entry contains invalid Windows path characters: {raw_name:?}"
            )));
        }
        if normalize_win_segment(seg).is_empty() {
            return Err(AgentError::PolicyDenied(format!(
                "zip entry contains empty normalized segment: {raw_name:?}"
            )));
        }
        segments.push(seg.to_string());
    }
    Ok(segments)
}

fn extract_zip_import(zip_path: &Path, dst_root: &Path) -> Result<(), AgentError> {
    validate_zip_file_path(zip_path)?;
    let file = File::open(zip_path)
        .map_err(|e| AgentError::ToolExecution(format!("failed to open zip archive: {e}")))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| AgentError::InvalidConfig(format!("invalid zip archive: {e}")))?;

    if archive.len() > MAX_IMPORT_ENTRIES {
        return Err(AgentError::PolicyDenied(
            "zip archive exceeds maximum permitted entry count".into(),
        ));
    }

    let mut entries = Vec::with_capacity(archive.len());
    let mut wrapper_candidate: Option<String> = None;
    let mut can_flatten = true;

    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| AgentError::InvalidConfig(format!("failed to read zip entry {i}: {e}")))?;
        let raw_name = entry.name().to_string();
        let mode = entry.unix_mode().unwrap_or(0);
        let file_type = mode & UNIX_FILE_TYPE_MASK;
        if entry.is_symlink() || file_type == UNIX_SYMLINK_MODE {
            return Err(AgentError::PolicyDenied(format!(
                "zip symlink entry rejected: {raw_name:?}"
            )));
        }
        if file_type != 0 && file_type != UNIX_REGULAR_FILE_TYPE && file_type != UNIX_DIR_TYPE {
            return Err(AgentError::PolicyDenied(format!(
                "zip special file entry rejected (mode {mode:#o}): {raw_name:?}"
            )));
        }
        if entry.enclosed_name().is_none() {
            return Err(AgentError::PolicyDenied(format!(
                "unsafe zip entry rejected: {raw_name:?}"
            )));
        }
        let segments = parse_safe_zip_segments(&raw_name)?;
        if segments.is_empty() {
            continue;
        }
        let first_norm = normalize_win_segment(&segments[0]);
        if matches!(first_norm.as_str(), "__macosx" | ".git" | ".fictil") {
            continue;
        }

        let is_dir = entry.is_dir();
        if segments.len() == 1 && !is_dir {
            can_flatten = false;
        } else {
            match &wrapper_candidate {
                None => wrapper_candidate = Some(first_norm),
                Some(existing) if existing != &first_norm => can_flatten = false,
                Some(_) => {}
            }
        }

        entries.push(ValidatedZipEntry {
            index: i,
            segments,
            is_dir,
        });
    }

    let strip_wrapper = can_flatten && wrapper_candidate.is_some();
    let mut total_written = 0u64;
    let mut seen_files: HashSet<String> = HashSet::new();

    for item in entries {
        let slice = if strip_wrapper {
            &item.segments[1..]
        } else {
            &item.segments[..]
        };
        if slice.is_empty() {
            continue;
        }
        if slice
            .iter()
            .any(|seg| matches!(normalize_win_segment(seg).as_str(), ".git" | ".fictil"))
        {
            continue;
        }
        let mut dest = dst_root.to_path_buf();
        for seg in slice {
            dest.push(seg);
        }

        if item.is_dir {
            fs::create_dir_all(&dest).map_err(|e| {
                AgentError::ToolExecution(format!("failed to create zip dir: {e}"))
            })?;
            continue;
        }

        let key = slice
            .iter()
            .map(|s| normalize_win_segment(s))
            .collect::<Vec<_>>()
            .join("/");
        if !seen_files.insert(key) {
            return Err(AgentError::PolicyDenied(format!(
                "zip archive contains duplicate conflicting path: {}",
                slice.join("/")
            )));
        }

        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                AgentError::ToolExecution(format!("failed to create zip parent dir: {e}"))
            })?;
        }
        let mut entry = archive.by_index(item.index).map_err(|e| {
            AgentError::ToolExecution(format!("failed to reopen zip entry {}: {e}", item.index))
        })?;
        let remaining = MAX_IMPORT_BYTES.saturating_sub(total_written);
        let single_cap = remaining.min(MAX_ZIP_SINGLE_FILE_BYTES);
        let mut out_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|e| {
                AgentError::ToolExecution(format!("failed to create extracted file: {e}"))
            })?;
        let copied = copy_with_limit(&mut entry, &mut out_file, single_cap)?;
        total_written += copied;
    }

    Ok(())
}

fn derive_name_from_git_url(url: &str, fallback: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or_default();
    let base = last.strip_suffix(".git").unwrap_or(last).trim();
    if base.is_empty() {
        fallback.to_string()
    } else {
        base.to_string()
    }
}

fn derive_name_from_path_dir(path: &Path, fallback: &str) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn derive_name_from_zip_path(path: &Path, fallback: &str) -> String {
    path.file_stem()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn validate_portable_exe_path(path: &Path) -> Result<PeMetadata, AgentError> {
    if path.as_os_str().is_empty() {
        return Err(AgentError::InvalidConfig(
            "portable executable path must not be empty".into(),
        ));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if ext.as_deref() != Some("exe") {
        return Err(AgentError::InvalidConfig(format!(
            "portable executable must be a .exe file: {}",
            path.display()
        )));
    }
    let meta = inspect_pe_file(path).map_err(|e| {
        AgentError::InvalidConfig(format!("failed to inspect portable executable: {e}"))
    })?;
    if meta.requires_admin {
        return Err(AgentError::PolicyDenied(format!(
            "executable '{}' declares requireAdministrator / highestAvailable; Fictil zero-privilege sandboxes do not run UAC-elevated installers or admin binaries",
            meta.file_name
        )));
    }
    Ok(meta)
}

fn sanitize_portable_exe_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("app.exe");
    let mut cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if !cleaned.to_ascii_lowercase().ends_with(".exe") {
        cleaned.push_str(".exe");
    }
    if cleaned.len() <= 4 || cleaned.starts_with('.') {
        "app.exe".to_string()
    } else {
        cleaned
    }
}

#[allow(clippy::too_many_arguments)]
fn materialize_portable_exe(
    src_exe_path: &Path,
    pe_meta: &PeMetadata,
    wrap_cli_with_web_shell: bool,
    app_id: &str,
    preferred_name: Option<&str>,
    source_meta: &SourceMeta,
    sandbox_dir: &Path,
    workspace_dir: &Path,
) -> Result<String, AgentError> {
    let exe_name = sanitize_portable_exe_filename(&pe_meta.file_name);
    let dst_exe_path = workspace_dir.join(&exe_name);
    fs::copy(src_exe_path, &dst_exe_path).map_err(|e| {
        AgentError::ToolExecution(format!(
            "failed to copy portable executable into sandbox workspace: {e}"
        ))
    })?;

    let app_name = preferred_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| derive_name_from_zip_path(src_exe_path, app_id));

    // Extract embedded Win32 PE icon immediately if present (falls back cleanly for CLI tools).
    let _ = ensure_app_icon(sandbox_dir, app_id, &app_name, None);

    let use_cli_web_shell = wrap_cli_with_web_shell && pe_meta.subsystem == PeSubsystem::Console;
    let manifest = if use_cli_web_shell {
        let shell_dir = workspace_dir.join("shell");
        fs::create_dir_all(&shell_dir).map_err(|e| {
            AgentError::ToolExecution(format!("failed to create CLI Web shell directory: {e}"))
        })?;
        let server_mjs = build_cli_web_shell_server_mjs(&exe_name, &app_name, &pe_meta.sha256);
        let index_html = build_cli_web_shell_index_html(&exe_name, &app_name, &pe_meta.sha256);
        fs::write(shell_dir.join("server.mjs"), server_mjs.as_bytes()).map_err(|e| {
            AgentError::ToolExecution(format!("failed to write shell/server.mjs: {e}"))
        })?;
        fs::write(shell_dir.join("index.html"), index_html.as_bytes()).map_err(|e| {
            AgentError::ToolExecution(format!("failed to write shell/index.html: {e}"))
        })?;

        FictilManifest {
            schema: MANIFEST_SCHEMA_URL.into(),
            schema_version: MANIFEST_SCHEMA_VERSION,
            id: app_id.to_string(),
            name: app_name.clone(),
            kind: AppKind::Web,
            app_mode: AppMode::Source,
            runtimes: RuntimeSpec {
                node: Some("22".into()),
                python: None,
                toolchains: BTreeMap::new(),
            },
            required_secrets: Vec::new(),
            setup: Vec::new(),
            start: ManifestCommand {
                cmd: "node".into(),
                args: vec!["shell/server.mjs".into()],
                cwd: None,
                env: BTreeMap::new(),
            },
            build: None,
            services: Vec::new(),
            routes: Vec::new(),
            readiness: ReadinessSpec::Http {
                url: "http://127.0.0.1:{{PORT}}/api/info".into(),
                timeout_sec: 20,
            },
            window: WindowSpec {
                width: 980,
                height: 680,
                title: app_name.clone(),
            },
            widget: None,
            declared_permissions: Some(DeclaredPermissions::default()),
            triggers: Vec::new(),
            shutdown: Some(ShutdownSpec {
                graceful_close_timeout_sec: 5,
            }),
            userdata_paths: Vec::new(),
            source: source_meta.clone(),
        }
    } else {
        let kind = match pe_meta.subsystem {
            PeSubsystem::Console => AppKind::Cli,
            PeSubsystem::Gui | PeSubsystem::Unknown => AppKind::NativeGui,
        };
        FictilManifest {
            schema: MANIFEST_SCHEMA_URL.into(),
            schema_version: MANIFEST_SCHEMA_VERSION,
            id: app_id.to_string(),
            name: app_name.clone(),
            kind,
            app_mode: AppMode::PrebuiltExe,
            runtimes: RuntimeSpec::default(),
            required_secrets: Vec::new(),
            setup: Vec::new(),
            start: ManifestCommand {
                cmd: format!("./{exe_name}"),
                args: Vec::new(),
                cwd: None,
                env: BTreeMap::new(),
            },
            build: None,
            services: Vec::new(),
            routes: Vec::new(),
            readiness: ReadinessSpec::Window { timeout_sec: 15 },
            window: WindowSpec {
                width: 1024,
                height: 700,
                title: app_name.clone(),
            },
            widget: None,
            declared_permissions: Some(DeclaredPermissions::default()),
            triggers: Vec::new(),
            shutdown: Some(ShutdownSpec {
                graceful_close_timeout_sec: 5,
            }),
            userdata_paths: Vec::new(),
            source: source_meta.clone(),
        }
    };

    manifest.validate().map_err(|e| {
        AgentError::ToolExecution(format!("generated portable exe manifest is invalid: {e}"))
    })?;
    manifest
        .save(&workspace_dir.join("fictil.manifest.json"))
        .map_err(|e| {
            AgentError::ToolExecution(format!("failed to save workspace manifest: {e}"))
        })?;
    manifest
        .save(&sandbox_dir.join("fictil.manifest.json"))
        .map_err(|e| {
            AgentError::ToolExecution(format!("failed to save sandbox manifest: {e}"))
        })?;

    Ok(app_name)
}

/// Generates a zero-dependency, zero-shell-interpolation Node.js Web GUI server
/// that wraps a Console CLI `.exe` via `spawn(exePath, argsArray, { shell: false })`.
fn build_cli_web_shell_server_mjs(exe_name: &str, app_name: &str, sha256: &str) -> String {
    let exe_json = serde_json::to_string(exe_name).unwrap_or_else(|_| "\"app.exe\"".into());
    let name_json = serde_json::to_string(app_name).unwrap_or_else(|_| "\"CLI Tool\"".into());
    let sha_json = serde_json::to_string(sha256).unwrap_or_else(|_| "\"\"".into());

    format!(
        r#"import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import {{ spawn }} from 'node:child_process';
import {{ fileURLToPath }} from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const WORKSPACE_DIR = path.resolve(__dirname, '..');
const EXE_NAME = {exe_json};
const APP_NAME = {name_json};
const EXE_SHA256 = {sha_json};
const EXE_PATH = path.resolve(WORKSPACE_DIR, EXE_NAME);
const INDEX_HTML_PATH = path.join(__dirname, 'index.html');
const PORT = Number(process.env.PORT || 0);
const MAX_ARGS = 64;
const MAX_ARG_LEN = 4096;
const MAX_OUTPUT_BYTES = 2 * 1024 * 1024;
const EXEC_TIMEOUT_MS = 60_000;

function readJsonBody(req, maxBytes = 256 * 1024) {{
  return new Promise((resolve, reject) => {{
    let size = 0;
    const chunks = [];
    req.on('data', (chunk) => {{
      size += chunk.length;
      if (size > maxBytes) {{
        reject(new Error('request body too large'));
        req.destroy();
        return;
      }}
      chunks.push(chunk);
    }});
    req.on('end', () => {{
      try {{
        const raw = Buffer.concat(chunks).toString('utf8').trim();
        resolve(raw ? JSON.parse(raw) : {{}});
      }} catch (err) {{
        reject(new Error('invalid JSON payload'));
      }}
    }});
    req.on('error', reject);
  }});
}}

function validateArgs(rawArgs) {{
  if (!Array.isArray(rawArgs)) {{
    throw new Error('args must be an array of strings');
  }}
  if (rawArgs.length > MAX_ARGS) {{
    throw new Error(`too many arguments (max ${{MAX_ARGS}})`);
  }}
  return rawArgs.map((item, idx) => {{
    if (typeof item !== 'string') {{
      throw new Error(`argument #${{idx}} must be a string`);
    }}
    if (item.length > MAX_ARG_LEN) {{
      throw new Error(`argument #${{idx}} exceeds ${{MAX_ARG_LEN}} characters`);
    }}
    if (item.includes('\0')) {{
      throw new Error(`argument #${{idx}} contains NUL byte`);
    }}
    return item;
  }});
}}

function runCliBinary(args) {{
  return new Promise((resolve) => {{
    const started = Date.now();
    // Strict zero-shell-interpolation invocation (`shell: false`).
    const child = spawn(EXE_PATH, args, {{
      cwd: WORKSPACE_DIR,
      shell: false,
      windowsHide: true,
      stdio: ['ignore', 'pipe', 'pipe'],
    }});

    const outChunks = [];
    const errChunks = [];
    let outLen = 0;
    let errLen = 0;
    let timedOut = false;

    const timer = setTimeout(() => {{
      timedOut = true;
      try {{
        child.kill();
      }} catch {{}}
    }}, EXEC_TIMEOUT_MS);

    child.stdout.on('data', (chunk) => {{
      if (outLen < MAX_OUTPUT_BYTES) {{
        const slice = chunk.subarray(0, MAX_OUTPUT_BYTES - outLen);
        outChunks.push(slice);
        outLen += slice.length;
      }}
    }});

    child.stderr.on('data', (chunk) => {{
      if (errLen < MAX_OUTPUT_BYTES) {{
        const slice = chunk.subarray(0, MAX_OUTPUT_BYTES - errLen);
        errChunks.push(slice);
        errLen += slice.length;
      }}
    }});

    child.on('error', (err) => {{
      clearTimeout(timer);
      resolve({{
        exitCode: -1,
        stdout: '',
        stderr: String(err?.message || err),
        timedOut,
        durationMs: Date.now() - started,
      }});
    }});

    child.on('close', (code) => {{
      clearTimeout(timer);
      resolve({{
        exitCode: typeof code === 'number' ? code : -1,
        stdout: Buffer.concat(outChunks).toString('utf8'),
        stderr: Buffer.concat(errChunks).toString('utf8'),
        timedOut,
        durationMs: Date.now() - started,
      }});
    }});
  }});
}}

const server = http.createServer(async (req, res) => {{
  const url = new URL(req.url || '/', 'http://127.0.0.1');
  if (req.method === 'GET' && url.pathname === '/api/info') {{
    res.writeHead(200, {{ 'Content-Type': 'application/json; charset=utf-8' }});
    res.end(JSON.stringify({{
      ok: true,
      name: APP_NAME,
      exeName: EXE_NAME,
      sha256: EXE_SHA256,
      presets: [
        {{ label: '--help', args: ['--help'] }},
        {{ label: '--version', args: ['--version'] }},
      ],
    }}));
    return;
  }}

  if (req.method === 'POST' && url.pathname === '/api/run') {{
    try {{
      const body = await readJsonBody(req);
      const args = validateArgs(body.args ?? []);
      const result = await runCliBinary(args);
      res.writeHead(200, {{ 'Content-Type': 'application/json; charset=utf-8' }});
      res.end(JSON.stringify(result));
    }} catch (err) {{
      res.writeHead(400, {{ 'Content-Type': 'application/json; charset=utf-8' }});
      res.end(JSON.stringify({{ error: String(err?.message || err) }}));
    }}
    return;
  }}

  if (req.method === 'GET' && (url.pathname === '/' || url.pathname === '/index.html')) {{
    const html = fs.readFileSync(INDEX_HTML_PATH, 'utf8');
    res.writeHead(200, {{ 'Content-Type': 'text/html; charset=utf-8' }});
    res.end(html);
    return;
  }}

  res.writeHead(404, {{ 'Content-Type': 'application/json; charset=utf-8' }});
  res.end(JSON.stringify({{ error: 'not found' }}));
}});

server.listen(PORT, '127.0.0.1', () => {{
  const addr = server.address();
  const boundPort = typeof addr === 'object' && addr ? addr.port : PORT;
  console.log(`[fictil-cli-shell] listening on http://127.0.0.1:${{boundPort}} wrapping ${{EXE_NAME}}`);
}});
"#
    )
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn build_cli_web_shell_index_html(exe_name: &str, app_name: &str, sha256: &str) -> String {
    let safe_name = escape_html(app_name);
    let safe_exe = escape_html(exe_name);
    let short_sha = escape_html(&sha256[..sha256.len().min(16)]);
    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>{safe_name}</title>
  <style>
    :root {{ color-scheme: light dark; font-family: system-ui, -apple-system, 'Segoe UI', sans-serif; }}
    body {{ margin: 0; padding: 24px; background: #0f1115; color: #eceef2; }}
    .wrap {{ max-width: 900px; margin: 0 auto; display: flex; flex-direction: column; gap: 16px; }}
    header {{ display: flex; justify-content: space-between; align-items: baseline; gap: 12px; border-bottom: 1px solid #262a34; padding-bottom: 12px; }}
    h1 {{ margin: 0; font-size: 20px; }}
    .meta {{ font-size: 12px; color: #9aa3b2; font-family: ui-monospace, Consolas, monospace; }}
    .card {{ background: #171a21; border: 1px solid #262a34; border-radius: 12px; padding: 16px; display: flex; flex-direction: column; gap: 12px; }}
    .row {{ display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }}
    input[type="text"] {{ flex: 1; min-width: 240px; padding: 10px 12px; border-radius: 8px; border: 1px solid #323846; background: #0f1115; color: #eceef2; font-family: ui-monospace, Consolas, monospace; }}
    button {{ padding: 9px 14px; border-radius: 8px; border: 1px solid #323846; background: #222733; color: #eceef2; cursor: pointer; font-weight: 500; }}
    button.primary {{ background: #d97757; border-color: #d97757; color: #fff; }}
    button:disabled {{ opacity: 0.5; cursor: not-allowed; }}
    pre {{ margin: 0; padding: 14px; background: #0b0d11; border: 1px solid #222630; border-radius: 8px; overflow: auto; min-height: 200px; max-height: 460px; white-space: pre-wrap; word-break: break-word; font-family: ui-monospace, Consolas, monospace; font-size: 13px; }}
    .status {{ font-size: 12px; color: #9aa3b2; display: flex; justify-content: space-between; }}
    .ok {{ color: #4ade80; }}
    .err {{ color: #f87171; }}
  </style>
</head>
<body>
  <div class="wrap">
    <header>
      <h1>{safe_name}</h1>
      <span class="meta">{safe_exe} · sha256:{short_sha}…</span>
    </header>
    <div class="card">
      <div class="row">
        <input id="argsInput" type="text" placeholder="输入参数数组（支持引号分组，零 Shell 拼接直传给 {safe_exe}）" />
        <button id="runBtn" class="primary">运行命令</button>
      </div>
      <div class="row">
        <button type="button" data-preset="--help">--help</button>
        <button type="button" data-preset="--version">--version</button>
        <button type="button" id="clearBtn">清空输出</button>
      </div>
    </div>
    <div class="card">
      <div class="status">
        <span id="statusText">就绪（安全直调模式：shell=false）</span>
        <span id="durationText"></span>
      </div>
      <pre id="outputBox"></pre>
    </div>
  </div>
  <script>
    const input = document.getElementById('argsInput');
    const runBtn = document.getElementById('runBtn');
    const clearBtn = document.getElementById('clearBtn');
    const statusText = document.getElementById('statusText');
    const durationText = document.getElementById('durationText');
    const outputBox = document.getElementById('outputBox');

    function tokenizeArgs(line) {{
      const args = [];
      let cur = '';
      let quote = null;
      for (let i = 0; i < line.length; i++) {{
        const ch = line[i];
        if (quote) {{
          if (ch === quote) quote = null;
          else cur += ch;
        }} else if (ch === '"' || ch === "'") {{
          quote = ch;
        }} else if (/\s/.test(ch)) {{
          if (cur.length > 0) {{ args.push(cur); cur = ''; }}
        }} else {{
          cur += ch;
        }}
      }}
      if (cur.length > 0) args.push(cur);
      return args;
    }}

    async function runArgs(args) {{
      runBtn.disabled = true;
      statusText.className = '';
      statusText.textContent = '执行中…';
      durationText.textContent = '';
      try {{
        const res = await fetch('/api/run', {{
          method: 'POST',
          headers: {{ 'Content-Type': 'application/json' }},
          body: JSON.stringify({{ args }}),
        }});
        const data = await res.json();
        if (!res.ok) {{
          statusText.className = 'err';
          statusText.textContent = '参数错误：' + (data.error || res.status);
          return;
        }}
        statusText.className = data.exitCode === 0 ? 'ok' : 'err';
        statusText.textContent = `退出码 ${{data.exitCode}}${{data.timedOut ? '（已超时中止）' : ''}}`;
        durationText.textContent = `${{data.durationMs}} ms`;
        const parts = [];
        if (data.stdout) parts.push(data.stdout);
        if (data.stderr) parts.push('[stderr]\n' + data.stderr);
        outputBox.textContent = parts.join('\n') || '（无输出）';
      }} catch (err) {{
        statusText.className = 'err';
        statusText.textContent = '调用失败：' + String(err);
      }} finally {{
        runBtn.disabled = false;
      }}
    }}

    runBtn.addEventListener('click', () => runArgs(tokenizeArgs(input.value)));
    input.addEventListener('keydown', (e) => {{ if (e.key === 'Enter') runArgs(tokenizeArgs(input.value)); }});
    clearBtn.addEventListener('click', () => {{ outputBox.textContent = ''; }});
    document.querySelectorAll('[data-preset]').forEach((btn) => {{
      btn.addEventListener('click', () => {{
        const val = btn.getAttribute('data-preset') || '';
        input.value = val;
        runArgs(tokenizeArgs(val));
      }});
    }});
  </script>
</body>
</html>
"#
    )
}

/// Formats the current system time as an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`)
/// without requiring an external date crate.
fn current_utc_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format_unix_utc_rfc3339(secs)
}

fn format_unix_utc_rfc3339(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant's civil_from_days algorithm (exact for Gregorian calendar).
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_known_utc_timestamps_accurately() {
        assert_eq!(format_unix_utc_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_unix_utc_rfc3339(1_798_588_800),
            "2026-12-30T00:00:00Z"
        );
    }

    #[test]
    fn rewrites_github_urls_when_proxy_prefix_configured() {
        let cfg = MirrorConfig {
            github_proxy_prefix: Some("https://mirror.example/proxy".into()),
            ..MirrorConfig::default()
        };
        assert_eq!(
            resolve_git_clone_url("https://github.com/org/repo.git", &cfg).unwrap(),
            "https://mirror.example/proxy/https://github.com/org/repo.git"
        );
        assert_eq!(
            resolve_git_clone_url("https://gitlab.com/org/repo.git", &cfg).unwrap(),
            "https://gitlab.com/org/repo.git"
        );
    }

    #[test]
    fn rejects_unsafe_github_proxy_prefix() {
        let cfg = MirrorConfig {
            github_proxy_prefix: Some("--upload-pack=evil".into()),
            ..MirrorConfig::default()
        };
        assert!(resolve_git_clone_url("https://github.com/org/repo.git", &cfg).is_err());
    }
}
