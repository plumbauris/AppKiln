use crate::error::AgentError;
use crate::importer::is_skipped_dir_name;
use crate::policy::{is_reparse_or_symlink, normalize_win_segment};
use fictil_core::{AppKind, FictilManifest, SecretRequirement};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const MAX_SCAN_DEPTH: usize = 3;
const MAX_SCAN_ENTRIES: usize = 2000;
const MAX_JSON_READ_BYTES: u64 = 1024 * 1024;
const MAX_TEXT_READ_BYTES: u64 = 512 * 1024;
const MAX_ENV_READ_BYTES: u64 = 256 * 1024;
const MAX_PY_SCAN_FILES: usize = 25;
const MAX_PY_FILE_BYTES: u64 = 128 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SupportTier {
    #[serde(rename = "tier_1")]
    Tier1,
    #[serde(rename = "tier_1_5")]
    Tier1NativeGui,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CompatibilityVerdict {
    Supported {
        tier: SupportTier,
        detected_stack: Vec<String>,
        suggested_kind: AppKind,
        has_existing_manifest: bool,
    },
    Unsupported {
        reason_zh: String,
        reason_en: String,
        detected_blockers: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanReport {
    pub verdict: CompatibilityVerdict,
    pub detected_secrets: Vec<SecretRequirement>,
    pub key_files: Vec<String>,
}

pub fn scan_workspace(workspace_dir: &Path) -> Result<ScanReport, AgentError> {
    let ws_meta = fs::symlink_metadata(workspace_dir).map_err(|e| {
        AgentError::InvalidConfig(format!(
            "workspace directory is not accessible ({}): {e}",
            workspace_dir.display()
        ))
    })?;
    if is_reparse_or_symlink(&ws_meta) {
        return Err(AgentError::PolicyDenied(
            "workspace directory must not be a symlink or NTFS reparse point".into(),
        ));
    }
    if !ws_meta.is_dir() {
        return Err(AgentError::InvalidConfig(format!(
            "workspace path is not a directory: {}",
            workspace_dir.display()
        )));
    }

    let mut key_files_set = BTreeSet::new();
    let mut py_files = Vec::new();
    let mut root_dotnet_files = Vec::new();
    let mut entries_seen = 0usize;
    collect_files(
        workspace_dir,
        workspace_dir,
        0,
        &mut entries_seen,
        &mut key_files_set,
        &mut py_files,
        &mut root_dotnet_files,
    );

    let key_files: Vec<String> = key_files_set.iter().cloned().collect();
    let mut detected_secrets = detect_secrets_from_env_templates(workspace_dir);

    // Existing valid fictil.manifest.json takes precedence for compatibility classification.
    let manifest_path = workspace_dir.join("fictil.manifest.json");
    let existing_manifest = if is_safe_regular_file(&manifest_path) {
        FictilManifest::load(&manifest_path).ok()
    } else {
        None
    };

    if let Some(manifest) = existing_manifest {
        merge_manifest_secrets(&mut detected_secrets, &manifest.required_secrets);
        let (tier, stack_hint) = match manifest.kind {
            AppKind::Web => (SupportTier::Tier1, "fictil-manifest-web"),
            AppKind::NativeGui => (SupportTier::Tier1NativeGui, "fictil-manifest-native-gui"),
            AppKind::Cli => (SupportTier::Tier1NativeGui, "fictil-manifest-cli"),
            AppKind::Service => (SupportTier::Tier1, "fictil-manifest-service"),
        };
        let mut stack = BTreeSet::new();
        stack.insert(stack_hint.to_string());
        detect_node_stack(workspace_dir, &mut stack);
        detect_python_stack(
            workspace_dir,
            &py_files,
            &mut stack,
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
            &mut BTreeSet::new(),
        );
        return Ok(ScanReport {
            verdict: CompatibilityVerdict::Supported {
                tier,
                detected_stack: stack.into_iter().collect(),
                suggested_kind: manifest.kind,
                has_existing_manifest: true,
            },
            detected_secrets,
            key_files,
        });
    }

    // External backing services required via docker-compose / compose files are hard Tier 2+ blockers
    // even when a supported frontend/backend package file is also present.
    let compose_blockers = detect_docker_compose_blockers(workspace_dir);
    if !compose_blockers.is_empty() {
        let services = compose_blockers.join(", ");
        return Ok(ScanReport {
            verdict: CompatibilityVerdict::Unsupported {
                reason_zh: format!(
                    "该项目依赖需要 Docker 或独立部署的外部服务（{services}），暂不支持在 v0.1 轻量本地沙盒中直接运行。"
                ),
                reason_en: format!(
                    "This project requires external backing services ({services}) via Docker Compose, which are not supported in the v0.1 lightweight local sandbox."
                ),
                detected_blockers: compose_blockers,
            },
            detected_secrets,
            key_files,
        });
    }

    // Native Node C/C++ addon builds (`binding.gyp` / `node-gyp`) are hard Tier 2+ blockers
    // even when `package.json` also lists web dependencies.
    let node_gyp_blockers = detect_node_gyp_blockers(workspace_dir);
    if !node_gyp_blockers.is_empty() {
        let markers = node_gyp_blockers.join(", ");
        return Ok(ScanReport {
            verdict: CompatibilityVerdict::Unsupported {
                reason_zh: format!(
                    "检测到原生 Node 扩展编译依赖（{markers}），需要本地 C/C++ 构建工具链（node-gyp），暂不支持在 v0.1 轻量沙盒中直接运行。"
                ),
                reason_en: format!(
                    "Detected native Node addon build requirements ({markers}), which require a local C/C++ toolchain (node-gyp) and are not supported in the v0.1 lightweight sandbox."
                ),
                detected_blockers: node_gyp_blockers,
            },
            detected_secrets,
            key_files,
        });
    }

    // Native desktop shells (Tauri, Electron, Wails) and root Rust workspaces are hard Tier 2+
    // blockers even when `package.json` also lists React/Svelte/Vite/Express dependencies for UI.
    if let Some(report) = detect_native_desktop_shell_blockers(
        workspace_dir,
        detected_secrets.clone(),
        key_files.clone(),
    ) {
        return Ok(report);
    }

    if is_safe_regular_file(&workspace_dir.join("Cargo.toml")) {
        return Ok(ScanReport {
            verdict: CompatibilityVerdict::Unsupported {
                reason_zh: "检测到 Rust 编译型项目（Cargo.toml）。v0.1 暂不内置 Rust 编译工具链，仅支持 Web 与轻量 Python GUI 应用。".into(),
                reason_en: "Detected a Rust compiled project (Cargo.toml). The v0.1 sandbox does not bundle a Rust compilation toolchain.".into(),
                detected_blockers: vec!["Cargo.toml (Rust toolchain)".into()],
            },
            detected_secrets,
            key_files,
        });
    }

    let mut web_stack = BTreeSet::new();
    let mut gui_stack = BTreeSet::new();
    let mut explicit_web_stack = BTreeSet::new();
    let mut explicit_gui_stack = BTreeSet::new();

    detect_node_stack(workspace_dir, &mut explicit_web_stack);
    detect_python_stack(
        workspace_dir,
        &py_files,
        &mut explicit_web_stack,
        &mut explicit_gui_stack,
        &mut web_stack,
        &mut gui_stack,
    );
    web_stack.extend(explicit_web_stack.iter().cloned());
    gui_stack.extend(explicit_gui_stack.iter().cloned());

    let has_explicit_app_stack = !explicit_web_stack.is_empty() || !explicit_gui_stack.is_empty();

    // Check root compiled / native toolchain blockers before falling back to nested script imports
    // or bare `index.html`, so helper scripts under `scripts/` cannot shadow a Tier 2+ repo.
    if !has_explicit_app_stack {
        if let Some(report) = check_compiled_blockers(
            workspace_dir,
            &root_dotnet_files,
            detected_secrets.clone(),
            key_files.clone(),
        ) {
            return Ok(report);
        }
    }

    if web_stack.is_empty()
        && gui_stack.is_empty()
        && is_safe_regular_file(&workspace_dir.join("index.html"))
    {
        web_stack.insert("html".into());
    }

    if !web_stack.is_empty() {
        web_stack.extend(gui_stack);
        return Ok(ScanReport {
            verdict: CompatibilityVerdict::Supported {
                tier: SupportTier::Tier1,
                detected_stack: web_stack.into_iter().collect(),
                suggested_kind: AppKind::Web,
                has_existing_manifest: false,
            },
            detected_secrets,
            key_files,
        });
    }

    if !gui_stack.is_empty() {
        return Ok(ScanReport {
            verdict: CompatibilityVerdict::Supported {
                tier: SupportTier::Tier1NativeGui,
                detected_stack: gui_stack.into_iter().collect(),
                suggested_kind: AppKind::NativeGui,
                has_existing_manifest: false,
            },
            detected_secrets,
            key_files,
        });
    }

    Ok(ScanReport {
        verdict: CompatibilityVerdict::Unsupported {
            reason_zh: "未检测到受支持的 Tier 1 Web 或 Tier 1.5 Python 桌面 GUI 技术栈（如 Vite/React/Express/Streamlit/Gradio/Tkinter/PySide6）。".into(),
            reason_en: "No supported Tier 1 Web or Tier 1.5 Python desktop GUI stack was detected (e.g., Vite, React, Express, Streamlit, Gradio, Tkinter, PySide6).".into(),
            detected_blockers: vec!["no-supported-stack".into()],
        },
        detected_secrets,
        key_files,
    })
}

fn check_compiled_blockers(
    workspace_dir: &Path,
    root_dotnet_files: &[String],
    detected_secrets: Vec<SecretRequirement>,
    key_files: Vec<String>,
) -> Option<ScanReport> {
    if is_safe_regular_file(&workspace_dir.join("Cargo.toml")) {
        return Some(ScanReport {
            verdict: CompatibilityVerdict::Unsupported {
                reason_zh: "检测到纯 Rust 项目（Cargo.toml）。v0.1 暂不内置 Rust 编译工具链，仅支持 Web 与轻量 Python GUI 应用。".into(),
                reason_en: "Detected a pure Rust project (Cargo.toml). The v0.1 sandbox does not bundle a Rust compilation toolchain.".into(),
                detected_blockers: vec!["Cargo.toml (Rust toolchain)".into()],
            },
            detected_secrets,
            key_files,
        });
    }
    if is_safe_regular_file(&workspace_dir.join("CMakeLists.txt")) {
        return Some(ScanReport {
            verdict: CompatibilityVerdict::Unsupported {
                reason_zh: "检测到 C/C++ 原生构建项目（CMakeLists.txt）。v0.1 暂不支持本地 C/C++ 编译工具链。".into(),
                reason_en: "Detected a C/C++ CMake project (CMakeLists.txt). Native C/C++ build toolchains are not supported in v0.1.".into(),
                detected_blockers: vec!["CMakeLists.txt (C/C++ toolchain)".into()],
            },
            detected_secrets,
            key_files,
        });
    }
    if !root_dotnet_files.is_empty() {
        return Some(ScanReport {
            verdict: CompatibilityVerdict::Unsupported {
                reason_zh: format!(
                    "检测到 C# / .NET 编译项目（{}）。v0.1 暂不支持 .NET 构建工具链。",
                    root_dotnet_files.join(", ")
                ),
                reason_en: format!(
                    "Detected a C# / .NET project ({}). The .NET build toolchain is not supported in v0.1.",
                    root_dotnet_files.join(", ")
                ),
                detected_blockers: root_dotnet_files.to_vec(),
            },
            detected_secrets,
            key_files,
        });
    }
    for (file_name, lang_zh, lang_en) in [
        ("go.mod", "Go 编译型项目", "Go compiled project"),
        ("pom.xml", "Java Maven 项目", "Java Maven project"),
        (
            "build.gradle",
            "Java/Kotlin Gradle 项目",
            "Java/Kotlin Gradle project",
        ),
        (
            "build.gradle.kts",
            "Java/Kotlin Gradle 项目",
            "Java/Kotlin Gradle project",
        ),
    ] {
        if is_safe_regular_file(&workspace_dir.join(file_name)) {
            return Some(ScanReport {
                verdict: CompatibilityVerdict::Unsupported {
                    reason_zh: format!(
                        "检测到 {lang_zh}（{file_name}）。v0.1 暂不内置该编译工具链。"
                    ),
                    reason_en: format!(
                        "Detected a {lang_en} ({file_name}). This build toolchain is not bundled in v0.1."
                    ),
                    detected_blockers: vec![file_name.to_string()],
                },
                detected_secrets,
                key_files,
            });
        }
    }
    None
}

fn collect_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    entries_seen: &mut usize,
    key_files: &mut BTreeSet<String>,
    py_files: &mut Vec<std::path::PathBuf>,
    root_dotnet_files: &mut Vec<String>,
) {
    if depth > MAX_SCAN_DEPTH || *entries_seen >= MAX_SCAN_ENTRIES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *entries_seen >= MAX_SCAN_ENTRIES {
            return;
        }
        *entries_seen += 1;
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if meta.is_dir() {
            if is_skipped_dir_name(&name) {
                continue;
            }
            collect_files(
                root,
                &path,
                depth + 1,
                entries_seen,
                key_files,
                py_files,
                root_dotnet_files,
            );
            continue;
        }
        if !meta.is_file() {
            continue;
        }

        let rel = path
            .strip_prefix(root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| name.clone());
        let lower = normalize_win_segment(&name);

        if is_key_file(&lower) {
            key_files.insert(rel.clone());
        }
        if depth <= 1 && (lower.ends_with(".csproj") || lower.ends_with(".sln")) {
            root_dotnet_files.push(rel);
        }
        if depth <= 2 && lower.ends_with(".py") && py_files.len() < MAX_PY_SCAN_FILES {
            py_files.push(path);
        }
    }
}

fn is_key_file(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "fictil.manifest.json"
            | "package.json"
            | "pnpm-lock.yaml"
            | "package-lock.json"
            | "yarn.lock"
            | "bun.lock"
            | "bun.lockb"
            | "vite.config.ts"
            | "vite.config.js"
            | "vite.config.mjs"
            | "next.config.js"
            | "next.config.mjs"
            | "next.config.ts"
            | "svelte.config.js"
            | "astro.config.mjs"
            | "index.html"
            | "pyproject.toml"
            | "requirements.txt"
            | "uv.lock"
            | "setup.py"
            | "pipfile"
            | "main.py"
            | "app.py"
            | "server.py"
            | "streamlit_app.py"
            | ".env.example"
            | ".env.template"
            | ".env.sample"
            | "cargo.toml"
            | "tauri.conf.json"
            | "wails.json"
            | "cmakelists.txt"
            | "binding.gyp"
            | "go.mod"
            | "pom.xml"
            | "build.gradle"
            | "build.gradle.kts"
            | "docker-compose.yml"
            | "docker-compose.yaml"
            | "compose.yml"
            | "compose.yaml"
            | "dockerfile"
    ) || lower_name.ends_with(".csproj")
        || lower_name.ends_with(".sln")
}

fn is_safe_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !is_reparse_or_symlink(&m) && m.is_file())
        .unwrap_or(false)
}

fn read_text_capped(path: &Path, max_bytes: u64) -> Option<String> {
    if !is_safe_regular_file(path) {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    String::from_utf8(buf)
        .ok()
        .map(|s| s.trim_start_matches('\u{feff}').to_string())
}

fn detect_native_desktop_shell_blockers(
    workspace_dir: &Path,
    detected_secrets: Vec<SecretRequirement>,
    key_files: Vec<String>,
) -> Option<ScanReport> {
    let mut tauri_markers = BTreeSet::new();
    let mut electron_markers = BTreeSet::new();
    let mut wails_markers = BTreeSet::new();

    if is_safe_regular_file(&workspace_dir.join("src-tauri").join("Cargo.toml")) {
        tauri_markers.insert("src-tauri/Cargo.toml".to_string());
    }
    if is_safe_regular_file(&workspace_dir.join("src-tauri").join("tauri.conf.json")) {
        tauri_markers.insert("src-tauri/tauri.conf.json".to_string());
    }
    if is_safe_regular_file(&workspace_dir.join("tauri.conf.json")) {
        tauri_markers.insert("tauri.conf.json".to_string());
    }
    if is_safe_regular_file(&workspace_dir.join("wails.json")) {
        wails_markers.insert("wails.json".to_string());
    }

    if let Some(raw) = read_text_capped(&workspace_dir.join("package.json"), MAX_JSON_READ_BYTES) {
        if let Ok(pkg) = serde_json::from_str::<Value>(&raw) {
            for section in ["dependencies", "devDependencies", "optionalDependencies"] {
                if let Some(obj) = pkg.get(section).and_then(Value::as_object) {
                    for key in obj.keys() {
                        let lower = key.to_ascii_lowercase();
                        if matches!(
                            lower.as_str(),
                            "@tauri-apps/cli" | "@tauri-apps/api" | "tauri"
                        ) {
                            tauri_markers.insert(format!("package.json:{key}"));
                        }
                        if matches!(
                            lower.as_str(),
                            "electron"
                                | "electron-builder"
                                | "@electron-forge/cli"
                                | "electron-vite"
                        ) {
                            electron_markers.insert(format!("package.json:{key}"));
                        }
                    }
                }
            }
            if let Some(scripts) = pkg.get("scripts").and_then(Value::as_object) {
                if scripts.keys().any(|k| k.eq_ignore_ascii_case("tauri")) {
                    tauri_markers.insert("package.json:scripts.tauri".to_string());
                }
            }
        }
    }

    if !tauri_markers.is_empty() {
        if is_safe_regular_file(&workspace_dir.join("Cargo.toml")) {
            tauri_markers.insert("Cargo.toml (Rust toolchain)".to_string());
        }
        let blockers: Vec<String> = tauri_markers.into_iter().collect();
        let summary = blockers.join(", ");
        return Some(ScanReport {
            verdict: CompatibilityVerdict::Unsupported {
                reason_zh: format!(
                    "检测到 Tauri / Rust 原生桌面项目（{summary}），需要本地 Rust 与 MSVC 编译工具链，暂不支持在 v0.1 轻量沙盒中直接运行。"
                ),
                reason_en: format!(
                    "Detected a Tauri / Rust native desktop project ({summary}), which requires a local Rust + MSVC compilation toolchain and is not supported in the v0.1 lightweight sandbox."
                ),
                detected_blockers: blockers,
            },
            detected_secrets,
            key_files,
        });
    }

    if !electron_markers.is_empty() {
        let blockers: Vec<String> = electron_markers.into_iter().collect();
        let summary = blockers.join(", ");
        return Some(ScanReport {
            verdict: CompatibilityVerdict::Unsupported {
                reason_zh: format!(
                    "检测到 Electron 原生桌面项目（{summary}），依赖 Electron 桌面宿主 API，暂不支持在 v0.1 WebView2 / Python 轻量沙盒中直接运行。"
                ),
                reason_en: format!(
                    "Detected an Electron native desktop project ({summary}), which requires Electron host APIs and is not supported in the v0.1 lightweight sandbox."
                ),
                detected_blockers: blockers,
            },
            detected_secrets,
            key_files,
        });
    }

    if !wails_markers.is_empty() {
        let blockers: Vec<String> = wails_markers.into_iter().collect();
        let summary = blockers.join(", ");
        return Some(ScanReport {
            verdict: CompatibilityVerdict::Unsupported {
                reason_zh: format!(
                    "检测到 Wails / Go 原生桌面项目（{summary}），需要本地 Go 编译工具链，暂不支持在 v0.1 轻量沙盒中直接运行。"
                ),
                reason_en: format!(
                    "Detected a Wails / Go native desktop project ({summary}), which requires a local Go compilation toolchain and is not supported in the v0.1 lightweight sandbox."
                ),
                detected_blockers: blockers,
            },
            detected_secrets,
            key_files,
        });
    }

    None
}

fn detect_node_gyp_blockers(workspace_dir: &Path) -> Vec<String> {
    let mut blockers = BTreeSet::new();
    if is_safe_regular_file(&workspace_dir.join("binding.gyp")) {
        blockers.insert("binding.gyp".into());
    }
    if let Some(raw) = read_text_capped(&workspace_dir.join("package.json"), MAX_JSON_READ_BYTES) {
        if let Ok(pkg) = serde_json::from_str::<Value>(&raw) {
            if pkg.get("gypfile").and_then(Value::as_bool) == Some(true) {
                blockers.insert("package.json:gypfile".into());
            }
            for section in ["dependencies", "devDependencies", "optionalDependencies"] {
                if let Some(obj) = pkg.get(section).and_then(Value::as_object) {
                    for dep in ["node-gyp", "node-gyp-build", "node-addon-api", "nan"] {
                        if obj.keys().any(|k| k.eq_ignore_ascii_case(dep)) {
                            blockers.insert(format!("package.json:{dep}"));
                        }
                    }
                }
            }
            if let Some(scripts) = pkg.get("scripts").and_then(Value::as_object) {
                for script in scripts.values().filter_map(Value::as_str) {
                    if script.to_ascii_lowercase().contains("node-gyp") {
                        blockers.insert("package.json:node-gyp-script".into());
                    }
                }
            }
        }
    }
    blockers.into_iter().collect()
}

fn detect_node_stack(workspace_dir: &Path, web_stack: &mut BTreeSet<String>) {
    let Some(raw) = read_text_capped(&workspace_dir.join("package.json"), MAX_JSON_READ_BYTES)
    else {
        return;
    };
    let Ok(pkg): Result<Value, _> = serde_json::from_str(&raw) else {
        return;
    };

    let mut dep_names = HashSet::new();
    for section in ["dependencies", "devDependencies"] {
        if let Some(obj) = pkg.get(section).and_then(Value::as_object) {
            for k in obj.keys() {
                dep_names.insert(k.to_ascii_lowercase());
            }
        }
    }

    for (dep, label) in [
        ("vite", "vite"),
        ("react", "react"),
        ("vue", "vue"),
        ("svelte", "svelte"),
        ("next", "next.js"),
        ("nuxt", "nuxt"),
        ("astro", "astro"),
        ("express", "express"),
        ("hono", "hono"),
        ("fastify", "fastify"),
        ("koa", "koa"),
        ("better-sqlite3", "sqlite"),
        ("sqlite3", "sqlite"),
        ("sql.js", "sqlite"),
        ("tailwindcss", "tailwindcss"),
    ] {
        if dep_names.contains(dep) {
            web_stack.insert(label.to_string());
        }
    }

    if let Some(scripts) = pkg.get("scripts").and_then(Value::as_object) {
        for script in scripts.values().filter_map(Value::as_str) {
            let lower = script.to_ascii_lowercase();
            if lower.contains("vite") {
                web_stack.insert("vite".into());
            }
            if lower.contains("next ") || lower == "next" {
                web_stack.insert("next.js".into());
            }
            if lower.contains("astro ") || lower == "astro" {
                web_stack.insert("astro".into());
            }
            if lower.contains("nuxt ") || lower == "nuxt" {
                web_stack.insert("nuxt".into());
            }
            if lower.contains("svelte-kit") {
                web_stack.insert("svelte".into());
            }
            if lower.contains("webpack serve")
                || lower.contains("http-server")
                || lower.contains("serve ")
            {
                web_stack.insert("web-server".into());
            }
        }
    }
}

fn detect_python_stack(
    workspace_dir: &Path,
    py_files: &[std::path::PathBuf],
    explicit_web_stack: &mut BTreeSet<String>,
    explicit_gui_stack: &mut BTreeSet<String>,
    nested_web_stack: &mut BTreeSet<String>,
    nested_gui_stack: &mut BTreeSet<String>,
) {
    let mut explicit_packages = HashSet::new();
    let mut nested_packages = HashSet::new();

    if let Some(req) = read_text_capped(&workspace_dir.join("requirements.txt"), MAX_TEXT_READ_BYTES)
    {
        for line in req.lines() {
            let stripped = line.split('#').next().unwrap_or_default().trim();
            if stripped.is_empty() || stripped.starts_with('-') {
                continue;
            }
            if let Some(pkg) = extract_python_pkg_token(stripped) {
                explicit_packages.insert(pkg);
            }
        }
    }

    if let Some(pyproject) =
        read_text_capped(&workspace_dir.join("pyproject.toml"), MAX_TEXT_READ_BYTES)
    {
        let mut in_dep_section = false;
        for line in pyproject.lines() {
            let trimmed = line.split('#').next().unwrap_or_default().trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                let lower = trimmed.to_ascii_lowercase();
                in_dep_section = lower.contains("dependencies");
                continue;
            }
            if in_dep_section || trimmed.to_ascii_lowercase().starts_with("dependencies") {
                for token in trimmed.split(['"', '\'', ',', '[', ']']) {
                    if let Some(pkg) = extract_python_pkg_token(token.trim()) {
                        explicit_packages.insert(pkg);
                    }
                }
            } else if trimmed.contains('"') || trimmed.contains('\'') {
                // Capture inline dependency arrays across multi-line `dependencies = [...]`.
                let lower = trimmed.to_ascii_lowercase();
                for pkg in KNOWN_PYTHON_PKGS {
                    if lower.contains(&format!("\"{pkg}")) || lower.contains(&format!("'{pkg}")) {
                        explicit_packages.insert((*pkg).to_string());
                    }
                }
            }
        }
    }

    for py_path in py_files {
        let is_root_py = py_path.parent() == Some(workspace_dir);
        let target_packages = if is_root_py {
            &mut explicit_packages
        } else {
            &mut nested_packages
        };
        if let Some(src) = read_text_capped(py_path, MAX_PY_FILE_BYTES) {
            for line in src.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with('#') {
                    continue;
                }
                if let Some(rest) = trimmed.strip_prefix("import ") {
                    for part in rest.split(',') {
                        let mod_name = part
                            .split_whitespace()
                            .next()
                            .unwrap_or_default()
                            .split('.')
                            .next()
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        if !mod_name.is_empty() {
                            target_packages.insert(mod_name);
                        }
                    }
                } else if let Some(rest) = trimmed.strip_prefix("from ") {
                    let mod_name = rest
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .split('.')
                        .next()
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    if !mod_name.is_empty() {
                        target_packages.insert(mod_name);
                    }
                }
            }
        }
    }

    classify_python_packages(&explicit_packages, explicit_web_stack, explicit_gui_stack);
    classify_python_packages(&nested_packages, nested_web_stack, nested_gui_stack);
}

fn classify_python_packages(
    packages: &HashSet<String>,
    web_stack: &mut BTreeSet<String>,
    gui_stack: &mut BTreeSet<String>,
) {
    for (pkg, label) in [
        ("streamlit", "streamlit"),
        ("gradio", "gradio"),
        ("nicegui", "nicegui"),
        ("fastapi", "fastapi"),
        ("flask", "flask"),
        ("uvicorn", "uvicorn"),
        ("dash", "dash"),
        ("panel", "panel"),
        ("bokeh", "bokeh"),
        ("reflex", "reflex"),
    ] {
        if packages.contains(pkg) {
            web_stack.insert(label.to_string());
        }
    }

    for (pkg, label) in [
        ("customtkinter", "customtkinter"),
        ("tkinter", "tkinter"),
        ("pyside6", "pyside6"),
        ("pyside2", "pyside2"),
        ("pyqt6", "pyqt6"),
        ("pyqt5", "pyqt5"),
        ("flet", "flet"),
        ("wxpython", "wxpython"),
        ("wx", "wxpython"),
        ("kivy", "kivy"),
    ] {
        if packages.contains(pkg) {
            gui_stack.insert(label.to_string());
        }
    }
}

const KNOWN_PYTHON_PKGS: &[&str] = &[
    "streamlit",
    "gradio",
    "nicegui",
    "fastapi",
    "flask",
    "uvicorn",
    "dash",
    "panel",
    "bokeh",
    "reflex",
    "customtkinter",
    "tkinter",
    "pyside6",
    "pyside2",
    "pyqt6",
    "pyqt5",
    "flet",
    "wxpython",
    "kivy",
];

fn extract_python_pkg_token(raw: &str) -> Option<String> {
    let token = raw
        .split(['>', '<', '=', '~', '!', ';', '[', ']', '(', ')', ' ', '\t'])
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .replace('_', "-");
    if token.is_empty()
        || !token
            .bytes()
            .next()
            .map(|b| b.is_ascii_alphabetic())
            .unwrap_or(false)
    {
        return None;
    }
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return None;
    }
    Some(token)
}

fn detect_docker_compose_blockers(workspace_dir: &Path) -> Vec<String> {
    const COMPOSE_FILES: &[&str] = &[
        "docker-compose.yml",
        "docker-compose.yaml",
        "compose.yml",
        "compose.yaml",
    ];
    const SERVICE_MARKERS: &[(&str, &str)] = &[
        ("postgres", "postgres"),
        ("postgresql", "postgres"),
        ("postgis", "postgres"),
        ("timescaledb", "postgres"),
        ("redis", "redis"),
        ("valkey", "redis"),
        ("mysql", "mysql"),
        ("mariadb", "mariadb"),
        ("mongodb", "mongodb"),
        ("mongo", "mongodb"),
        ("elasticsearch", "elasticsearch"),
        ("opensearch", "opensearch"),
        ("rabbitmq", "rabbitmq"),
        ("kafka", "kafka"),
        ("minio", "minio"),
        ("qdrant", "qdrant"),
        ("milvus", "milvus"),
        ("weaviate", "weaviate"),
        ("neo4j", "neo4j"),
    ];

    let mut blockers = BTreeSet::new();
    for file_name in COMPOSE_FILES {
        let Some(raw) = read_text_capped(&workspace_dir.join(file_name), MAX_TEXT_READ_BYTES)
        else {
            continue;
        };
        for line in raw.lines() {
            let trimmed = line.split('#').next().unwrap_or_default().trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            let candidate = if let Some(img) = lower.strip_prefix("image:") {
                img.trim()
            } else {
                continue;
            };
            for (needle, canonical) in SERVICE_MARKERS {
                if image_matches_service(candidate, needle) {
                    blockers.insert(format!("docker-compose:{canonical}"));
                }
            }
        }
    }
    blockers.into_iter().collect()
}

fn image_matches_service(image_spec: &str, needle: &str) -> bool {
    let cleaned = image_spec.trim_matches(|c| c == '"' || c == '\'');
    let without_tag = cleaned.split([':', '@']).next().unwrap_or(cleaned);
    let repo_name = without_tag.rsplit('/').next().unwrap_or(without_tag);
    repo_name == needle || repo_name.starts_with(&format!("{needle}-"))
}

fn detect_secrets_from_env_templates(workspace_dir: &Path) -> Vec<SecretRequirement> {
    const ENV_TEMPLATES: &[&str] = &[".env.example", ".env.template", ".env.sample"];
    let mut secrets = Vec::new();
    let mut seen = HashSet::new();

    for file_name in ENV_TEMPLATES {
        let Some(raw) = read_text_capped(&workspace_dir.join(file_name), MAX_ENV_READ_BYTES) else {
            continue;
        };
        let mut last_comment = String::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                last_comment.clear();
                continue;
            }
            if let Some(comment) = trimmed.strip_prefix('#') {
                last_comment = comment.trim().to_string();
                continue;
            }
            let assignment = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
            let Some((raw_key, _)) = assignment.split_once('=') else {
                last_comment.clear();
                continue;
            };
            let key = raw_key.trim();
            if !is_valid_env_key(key) || !is_secret_env_key(key) {
                last_comment.clear();
                continue;
            }
            if seen.insert(key.to_string()) {
                let comment_lower = last_comment.to_ascii_lowercase();
                let optional = comment_lower.contains("optional") || last_comment.contains("可选");
                secrets.push(SecretRequirement {
                    env: key.to_string(),
                    label: humanize_secret_label(key),
                    optional,
                    supports_byok_proxy: supports_byok_proxy_key(key),
                    byok_base_url_env: None,
                });
            }
            last_comment.clear();
        }
    }

    secrets
}

fn merge_manifest_secrets(target: &mut Vec<SecretRequirement>, manifest_secrets: &[SecretRequirement]) {
    let mut existing: HashSet<String> = manifest_secrets.iter().map(|s| s.env.clone()).collect();
    let mut merged = manifest_secrets.to_vec();
    for item in target.drain(..) {
        if existing.insert(item.env.clone()) {
            merged.push(item);
        }
    }
    *target = merged;
}

fn is_valid_env_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if !(bytes[0].is_ascii_uppercase() || bytes[0] == b'_') {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

fn is_secret_env_key(key: &str) -> bool {
    // Exclude boolean/feature-toggle flags whose names happen to end with `_API_KEY`
    // or `_TOKEN` (for example NextChat's `HIDE_USER_API_KEY`).
    const NON_SECRET_PREFIXES: &[&str] = &[
        "HIDE_", "SHOW_", "ENABLE_", "DISABLE_", "ALLOW_", "REQUIRE_", "USE_", "HAS_", "IS_",
        "NO_",
    ];
    if NON_SECRET_PREFIXES.iter().any(|p| key.starts_with(p)) {
        return false;
    }

    matches!(
        key,
        "API_KEY"
            | "AUTH_TOKEN"
            | "SECRET_KEY"
            | "OPENAI_KEY"
            | "ANTHROPIC_KEY"
            | "GEMINI_KEY"
            | "HF_TOKEN"
            | "REPLICATE_API_TOKEN"
            | "BOT_TOKEN"
            | "DSN"
            | "SENTRY_DSN"
    ) || [
        "_API_KEY",
        "_TOKEN",
        "_SECRET",
        "_SECRET_KEY",
        "_PASSWORD",
        "_PASS",
        "_CLIENT_SECRET",
        "_PRIVATE_KEY",
        "_ACCESS_KEY",
        "_CREDENTIALS",
        "_WEBHOOK_SECRET",
    ]
    .iter()
    .any(|suffix| key.ends_with(suffix))
}

fn supports_byok_proxy_key(key: &str) -> bool {
    matches!(
        key,
        "OPENAI_API_KEY"
            | "OPENAI_KEY"
            | "ANTHROPIC_API_KEY"
            | "GEMINI_API_KEY"
            | "GOOGLE_API_KEY"
            | "DEEPSEEK_API_KEY"
            | "OPENROUTER_API_KEY"
            | "GROQ_API_KEY"
            | "MISTRAL_API_KEY"
            | "TOGETHER_API_KEY"
            | "SILICONFLOW_API_KEY"
            | "DASHSCOPE_API_KEY"
            | "MOONSHOT_API_KEY"
            | "ZHIPU_API_KEY"
    )
}

fn humanize_secret_label(key: &str) -> String {
    match key {
        "OPENAI_API_KEY" | "OPENAI_KEY" => "OpenAI API Key".into(),
        "ANTHROPIC_API_KEY" | "ANTHROPIC_KEY" => "Anthropic API Key".into(),
        "GEMINI_API_KEY" | "GEMINI_KEY" => "Google Gemini API Key".into(),
        "GOOGLE_API_KEY" => "Google API Key".into(),
        "DEEPSEEK_API_KEY" => "DeepSeek API Key".into(),
        "OPENROUTER_API_KEY" => "OpenRouter API Key".into(),
        "GROQ_API_KEY" => "Groq API Key".into(),
        "MISTRAL_API_KEY" => "Mistral API Key".into(),
        "TOGETHER_API_KEY" => "Together AI API Key".into(),
        "SILICONFLOW_API_KEY" => "SiliconFlow API Key".into(),
        "DASHSCOPE_API_KEY" => "DashScope API Key".into(),
        "MOONSHOT_API_KEY" => "Moonshot API Key".into(),
        "ZHIPU_API_KEY" => "Zhipu AI API Key".into(),
        "TAVILY_API_KEY" => "Tavily API Key".into(),
        other => other.to_string(),
    }
}
