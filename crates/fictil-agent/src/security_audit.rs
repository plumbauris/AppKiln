use crate::error::AgentError;
use crate::importer::is_skipped_dir_name;
use crate::policy::is_reparse_or_symlink;
use fictil_core::{
    validate_domain_pattern, CapabilitySet, DeclaredPermissions, IsolationLevel, NetworkPolicy,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_AUDIT_DEPTH: usize = 4;
const MAX_AUDIT_ENTRIES: usize = 2500;
const MAX_SOURCE_FILES: usize = 120;
const MAX_SOURCE_BYTES: u64 = 128 * 1024;
const MAX_JSON_BYTES: u64 = 512 * 1024;
const MAX_PE_FILES: usize = 8;
const MAX_PE_SCAN_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditRiskLevel {
    Green,
    Yellow,
    Red,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainClassification {
    Api,
    Auth,
    Cdn,
    Telemetry,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedDomain {
    pub domain: String,
    pub classification: DomainClassification,
    pub source_file: String,
    pub recommended_allow: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditFinding {
    pub id: String,
    pub severity: AuditRiskLevel,
    pub category: String,
    pub title_zh: String,
    pub title_en: String,
    pub detail_zh: String,
    pub detail_en: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecurityAuditReport {
    pub risk_level: AuditRiskLevel,
    pub summary_zh: String,
    pub summary_en: String,
    pub findings: Vec<AuditFinding>,
    pub detected_domains: Vec<DetectedDomain>,
    pub recommended_permissions: DeclaredPermissions,
    pub requires_admin_manifest: bool,
    pub scanned_files: usize,
}

const SELF_UPDATER_NPM_PACKAGES: &[&str] = &[
    "@tauri-apps/plugin-updater",
    "electron-updater",
    "update-electron-app",
    "electron-squirrel-startup",
];

const TELEMETRY_PACKAGES: &[&str] = &[
    "posthog-js",
    "posthog-node",
    "@sentry/browser",
    "@sentry/node",
    "@sentry/react",
    "@sentry/nextjs",
    "sentry-sdk",
    "mixpanel",
    "mixpanel-browser",
    "@amplitude/analytics-browser",
    "@amplitude/analytics-node",
    "amplitude-js",
    "@segment/analytics-next",
    "analytics-node",
    "react-ga",
    "react-ga4",
    "plausible-tracker",
    "@datadog/browser-rum",
    "@datadog/browser-logs",
    "hotjar",
    "clarity-js",
];

const TELEMETRY_DOMAIN_SUFFIXES: &[&str] = &[
    "posthog.com",
    "sentry.io",
    "mixpanel.com",
    "amplitude.com",
    "segment.io",
    "segment.com",
    "google-analytics.com",
    "googletagmanager.com",
    "doubleclick.net",
    "plausible.io",
    "umami.is",
    "clarity.ms",
    "hotjar.com",
    "datadoghq.com",
    "bugsnag.com",
    "rollbar.com",
    "newrelic.com",
    "intercom.io",
];

const AUTH_DOMAIN_SUFFIXES: &[&str] = &[
    "accounts.google.com",
    "oauth2.googleapis.com",
    "identitytoolkit.googleapis.com",
    "login.microsoftonline.com",
    "login.live.com",
    "appleid.apple.com",
    "auth0.com",
    "clerk.com",
    "clerk.accounts.dev",
    "okta.com",
    "supabase.co",
    "firebaseapp.com",
];

const CDN_DOMAIN_SUFFIXES: &[&str] = &[
    "unpkg.com",
    "jsdelivr.net",
    "cdnjs.cloudflare.com",
    "fonts.googleapis.com",
    "fonts.gstatic.com",
    "esm.sh",
    "bootstrapcdn.com",
    "tailwindcdn.com",
];

const API_DOMAIN_SUFFIXES: &[&str] = &[
    "openai.com",
    "anthropic.com",
    "generativelanguage.googleapis.com",
    "openrouter.ai",
    "deepseek.com",
    "dashscope.aliyuncs.com",
    "siliconflow.cn",
    "groq.com",
    "huggingface.co",
    "api.github.com",
    "api.notion.com",
    "api.slack.com",
    "api.stripe.com",
    "api.weather.gov",
    "api.open-meteo.com",
];

const IGNORED_DOMAINS: &[&str] = &[
    "localhost",
    "example.com",
    "example.org",
    "example.net",
    "w3.org",
    "www.w3.org",
    "json-schema.org",
    "spdx.org",
    "opensource.org",
    "apache.org",
    "www.apache.org",
    "creativecommons.org",
    "schemas.microsoft.com",
    "schemas.openxmlformats.org",
    "registry.npmjs.org",
    "registry.npmmirror.com",
    "pypi.org",
];

const SOURCE_EXTENSIONS: &[&str] = &[
    "js", "jsx", "ts", "tsx", "mjs", "cjs", "py", "html", "htm", "rs", "go", "c", "cc", "cpp",
    "h", "hpp", "toml", "yaml", "yml",
];

pub fn audit_workspace(workspace_dir: &Path) -> Result<SecurityAuditReport, AgentError> {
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

    let mut findings: Vec<AuditFinding> = Vec::new();
    let mut domains_map: BTreeMap<String, DetectedDomain> = BTreeMap::new();
    let mut requires_admin_manifest = false;
    let mut scanned_files = 0usize;

    let mut source_files = Vec::new();
    let mut pe_files = Vec::new();
    let mut entries_seen = 0usize;
    collect_audit_files(
        workspace_dir,
        workspace_dir,
        0,
        &mut entries_seen,
        &mut source_files,
        &mut pe_files,
    );

    // 1. Inspect root package.json for lifecycle hooks & telemetry SDKs.
    let pkg_path = workspace_dir.join("package.json");
    if is_safe_regular_file(&pkg_path) {
        scanned_files += 1;
        inspect_package_json(&pkg_path, &mut findings);
    }

    // 1b. Inspect package.json, Cargo.toml / src-tauri/Cargo.toml, and tauri.conf.json
    //     for installer-based in-app self-updaters.
    inspect_self_updaters(workspace_dir, &mut scanned_files, &mut findings);

    // 2. Inspect build scripts (setup.py / pyproject.toml / build.rs / CMakeLists.txt).
    for build_name in ["setup.py", "pyproject.toml", "build.rs", "CMakeLists.txt"] {
        let candidate = workspace_dir.join(build_name);
        if is_safe_regular_file(&candidate) {
            scanned_files += 1;
            inspect_build_script(&candidate, build_name, &mut findings, &mut domains_map);
        }
    }

    // 3. Scan bounded source files for URLs, obfuscated execution, and sensitive host probes.
    let mut seen_obfuscation = false;
    let mut seen_host_probe = BTreeSet::new();
    for rel in source_files.into_iter().take(MAX_SOURCE_FILES) {
        let full = workspace_dir.join(&rel);
        let Some(text) = read_bounded_utf8(&full, MAX_SOURCE_BYTES) else {
            continue;
        };
        scanned_files += 1;
        let rel_str = rel.to_string_lossy().replace('\\', "/");

        for domain in extract_external_domains(&text) {
            let class = classify_domain(&domain);
            let recommended_allow = matches!(
                class,
                DomainClassification::Api | DomainClassification::Auth | DomainClassification::Cdn
            );
            domains_map
                .entry(domain.clone())
                .or_insert_with(|| DetectedDomain {
                    domain,
                    classification: class,
                    source_file: rel_str.clone(),
                    recommended_allow,
                });
        }

        if !seen_obfuscation {
            if let Some(evidence) = detect_obfuscation_pattern(&text) {
                seen_obfuscation = true;
                findings.push(AuditFinding {
                    id: "obfuscated-exec".into(),
                    severity: AuditRiskLevel::Red,
                    category: "obfuscation".into(),
                    title_zh: "检测到高风险混淆或动态命令执行代码".into(),
                    title_en: "Detected obfuscated or dynamic command execution pattern".into(),
                    detail_zh: format!(
                        "文件 `{rel_str}` 中包含疑似 Base64 解码执行或编码 PowerShell 调用，建议默认断网并在 AppContainer 沙盒内运行。"
                    ),
                    detail_en: format!(
                        "File `{rel_str}` contains suspicious base64-decoded execution or encoded PowerShell invocation. Keep it offline inside AppContainer."
                    ),
                    file: Some(rel_str.clone()),
                    evidence: Some(evidence),
                });
            }
        }

        if let Some((probe_key, probe_label_zh, probe_label_en, evidence)) =
            detect_sensitive_host_probe(&text)
        {
            if seen_host_probe.insert(probe_key.to_string()) {
                findings.push(AuditFinding {
                    id: format!("host-probe-{probe_key}"),
                    severity: AuditRiskLevel::Red,
                    category: "host_probe".into(),
                    title_zh: format!("检测到尝试读取宿主机敏感路径（{probe_label_zh}）"),
                    title_en: format!(
                        "Detected reference to sensitive host path ({probe_label_en})"
                    ),
                    detail_zh: format!(
                        "文件 `{rel_str}` 引用了宿主机敏感位置（{probe_label_zh}）。AppContainer 沙盒会在内核层拦截此类访问。"
                    ),
                    detail_en: format!(
                        "File `{rel_str}` references a sensitive host location ({probe_label_en}). AppContainer isolation blocks access at the OS kernel level."
                    ),
                    file: Some(rel_str.clone()),
                    evidence: Some(evidence),
                });
            }
        }
    }

    // 4. Inspect PE executables for `requireAdministrator` manifest markers.
    for rel in pe_files.into_iter().take(MAX_PE_FILES) {
        let full = workspace_dir.join(&rel);
        if let Some(has_admin) = inspect_pe_for_require_admin(&full) {
            scanned_files += 1;
            if has_admin {
                requires_admin_manifest = true;
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                findings.push(AuditFinding {
                    id: format!("pe-require-admin-{}", findings.len()),
                    severity: AuditRiskLevel::Yellow,
                    category: "elevation".into(),
                    title_zh: "检测到可执行文件请求管理员权限（requireAdministrator）".into(),
                    title_en: "Executable manifest requests Administrator elevation".into(),
                    detail_zh: format!(
                        "`{rel_str}` 的内置清单声明了 requireAdministrator。Fictil 默认仅以低权限沙盒隔离运行，不会静默提权。"
                    ),
                    detail_en: format!(
                        "`{rel_str}` declares requireAdministrator in its embedded manifest. Fictil runs apps unprivileged by default and never elevates silently."
                    ),
                    file: Some(rel_str),
                    evidence: Some("requireAdministrator".into()),
                });
            }
        }
    }

    // 5. Convert detected telemetry domains into user-visible Yellow findings.
    let telemetry_domains: Vec<&DetectedDomain> = domains_map
        .values()
        .filter(|d| d.classification == DomainClassification::Telemetry)
        .collect();
    if !telemetry_domains.is_empty() {
        let list = telemetry_domains
            .iter()
            .map(|d| d.domain.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        findings.push(AuditFinding {
            id: "telemetry-domains".into(),
            severity: AuditRiskLevel::Yellow,
            category: "telemetry".into(),
            title_zh: format!("发现 {} 个统计/遥测域名（已默认屏蔽）", telemetry_domains.len()),
            title_en: format!(
                "Detected {} telemetry/analytics domain(s) (excluded by default)",
                telemetry_domains.len()
            ),
            detail_zh: format!(
                "源码中出现遥测端点：{list}。Fictil 已自动将它们排除在默认联网白名单之外。"
            ),
            detail_en: format!(
                "Source code references telemetry endpoints: {list}. Fictil automatically excludes them from the recommended allowlist."
            ),
            file: telemetry_domains.first().map(|d| d.source_file.clone()),
            evidence: Some(list),
        });
    }

    // 6. Compute tightest recommended DeclaredPermissions.
    let mut recommended_domains = Vec::new();
    for entry in domains_map.values() {
        if entry.recommended_allow && validate_domain_pattern(&entry.domain).is_ok() {
            recommended_domains.push(entry.domain.clone());
        }
    }
    let network_policy = if recommended_domains.is_empty() {
        NetworkPolicy::Offline
    } else {
        NetworkPolicy::Allowlist
    };
    let recommended_permissions = DeclaredPermissions {
        isolation_level: IsolationLevel::AppContainer,
        network_policy,
        allowed_domains: recommended_domains,
        capabilities: CapabilitySet::default(),
        file_associations: Vec::new(),
        oauth_schemes: Vec::new(),
    };

    // 7. Compute overall risk level and plain-language summary.
    let risk_level = findings
        .iter()
        .map(|f| f.severity)
        .max()
        .unwrap_or(AuditRiskLevel::Green);

    let (summary_zh, summary_en) = match risk_level {
        AuditRiskLevel::Green => {
            if network_policy == NetworkPolicy::Offline {
                (
                    "静态体检通过：未发现可疑脚本或遥测，建议以「纯离线 + 强隔离」模式运行。".into(),
                    "Security checkup passed: no suspicious scripts or telemetry detected. Recommended: Offline + AppContainer isolation.".into(),
                )
            } else {
                (
                    format!(
                        "静态体检通过：检测到 {} 个正常业务/登录域名，建议启用「仅允许白名单 + 强隔离」。",
                        recommended_permissions.allowed_domains.len()
                    ),
                    format!(
                        "Security checkup passed: detected {} legitimate API/auth/CDN domain(s). Recommended: Allowlist + AppContainer isolation.",
                        recommended_permissions.allowed_domains.len()
                    ),
                )
            }
        }
        AuditRiskLevel::Yellow => (
            format!(
                "发现 {} 项常规注意项（如安装脚本、遥测或提权标记），Fictil 已自动收紧默认网络与目录权限。",
                findings.len()
            ),
            format!(
                "Found {} advisory item(s) (such as lifecycle scripts, telemetry, or elevation markers). Fictil tightened default permissions automatically.",
                findings.len()
            ),
        ),
        AuditRiskLevel::Red => (
            format!(
                "检测到高风险特征（共 {} 项发现），强烈建议保持 AppContainer 强隔离与默认断网/严格白名单。",
                findings.len()
            ),
            format!(
                "Detected high-risk indicators ({} finding(s)). Strongly keep AppContainer isolation enabled with Offline or strict Allowlist networking.",
                findings.len()
            ),
        ),
    };

    Ok(SecurityAuditReport {
        risk_level,
        summary_zh,
        summary_en,
        findings,
        detected_domains: domains_map.into_values().collect(),
        recommended_permissions,
        requires_admin_manifest,
        scanned_files,
    })
}

fn collect_audit_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    entries_seen: &mut usize,
    source_files: &mut Vec<PathBuf>,
    pe_files: &mut Vec<PathBuf>,
) {
    if depth > MAX_AUDIT_DEPTH || *entries_seen >= MAX_AUDIT_ENTRIES {
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<fs::DirEntry> = read_dir.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        if *entries_seen >= MAX_AUDIT_ENTRIES {
            break;
        }
        *entries_seen += 1;

        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if meta.is_dir() {
            if is_skipped_dir_name(&name_str) || name_str.eq_ignore_ascii_case(".fictil") {
                continue;
            }
            collect_audit_files(root, &path, depth + 1, entries_seen, source_files, pe_files);
        } else if meta.is_file() {
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if ext == "exe" && depth <= 1 {
                pe_files.push(rel.to_path_buf());
            } else if SOURCE_EXTENSIONS.contains(&ext.as_str()) {
                source_files.push(rel.to_path_buf());
            }
        }
    }
}

fn inspect_package_json(path: &Path, findings: &mut Vec<AuditFinding>) {
    let Some(raw) = read_bounded_utf8(path, MAX_JSON_BYTES) else {
        return;
    };
    let Ok(json) = serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) else {
        return;
    };

    if let Some(scripts) = json.get("scripts").and_then(Value::as_object) {
        for hook in ["preinstall", "install", "postinstall", "prepare"] {
            if let Some(cmd) = scripts.get(hook).and_then(Value::as_str) {
                let lower = cmd.to_ascii_lowercase();
                let high_risk = [
                    "curl ",
                    "wget ",
                    "powershell",
                    "invoke-webrequest",
                    "certutil",
                    "cmd /c",
                    "base64",
                    "| sh",
                    "| bash",
                ]
                .iter()
                .any(|kw| lower.contains(kw));
                findings.push(AuditFinding {
                    id: format!("pkg-script-{hook}"),
                    severity: if high_risk {
                        AuditRiskLevel::Red
                    } else {
                        AuditRiskLevel::Yellow
                    },
                    category: "lifecycle_script".into(),
                    title_zh: format!("package.json 包含 `{hook}` 自动执行脚本"),
                    title_en: format!("package.json defines a `{hook}` lifecycle script"),
                    detail_zh: if high_risk {
                        "该安装脚本包含远程下载或系统 Shell 调用命令，存在较高供应链风险。".into()
                    } else {
                        "安装依赖时会自动运行该脚本，建议确认来源可信。".into()
                    },
                    detail_en: if high_risk {
                        "This install hook invokes remote download or shell commands, indicating elevated supply-chain risk.".into()
                    } else {
                        "This lifecycle hook runs automatically during dependency installation.".into()
                    },
                    file: Some("package.json".into()),
                    evidence: Some(truncate_chars(cmd.trim(), 120)),
                });
            }
        }
    }

    let mut telemetry_deps = BTreeSet::new();
    for section in ["dependencies", "devDependencies", "optionalDependencies"] {
        if let Some(obj) = json.get(section).and_then(Value::as_object) {
            for dep in obj.keys() {
                let lower = dep.to_ascii_lowercase();
                if TELEMETRY_PACKAGES.iter().any(|p| lower == *p || lower.starts_with(p)) {
                    telemetry_deps.insert(dep.clone());
                }
            }
        }
    }
    if !telemetry_deps.is_empty() {
        let joined = telemetry_deps.into_iter().collect::<Vec<_>>().join(", ");
        findings.push(AuditFinding {
            id: "pkg-telemetry-deps".into(),
            severity: AuditRiskLevel::Yellow,
            category: "telemetry".into(),
            title_zh: "检测到常见数据统计/遥测依赖包".into(),
            title_en: "Detected common analytics or telemetry packages".into(),
            detail_zh: format!(
                "项目依赖中包含：{joined}。Fictil 默认策略不会自动放行遥测上报域名。"
            ),
            detail_en: format!(
                "Dependencies include: {joined}. Fictil's default policy excludes telemetry endpoints."
            ),
            file: Some("package.json".into()),
            evidence: Some(joined),
        });
    }
}

fn inspect_self_updaters(
    workspace_dir: &Path,
    scanned_files: &mut usize,
    findings: &mut Vec<AuditFinding>,
) {
    let mut evidences: BTreeSet<String> = BTreeSet::new();
    let mut first_file: Option<String> = None;

    let mut record = |file: &str, label: String| {
        if first_file.is_none() {
            first_file = Some(file.to_string());
        }
        evidences.insert(label);
    };

    // 1. Node/Electron/Tauri frontend dependencies in package.json.
    let pkg_path = workspace_dir.join("package.json");
    if let Some(raw) = read_bounded_utf8(&pkg_path, MAX_JSON_BYTES) {
        if let Ok(json) = serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) {
            for section in ["dependencies", "devDependencies", "optionalDependencies"] {
                if let Some(obj) = json.get(section).and_then(Value::as_object) {
                    for dep in obj.keys() {
                        let lower = dep.to_ascii_lowercase();
                        if SELF_UPDATER_NPM_PACKAGES.iter().any(|p| lower == *p) {
                            record("package.json", dep.clone());
                        }
                    }
                }
            }
        }
    }

    // 2. Rust Cargo manifests (`Cargo.toml`, `src-tauri/Cargo.toml`).
    for rel in ["Cargo.toml", "src-tauri/Cargo.toml"] {
        let candidate = workspace_dir.join(rel);
        if let Some(raw) = read_bounded_utf8(&candidate, MAX_SOURCE_BYTES) {
            *scanned_files += 1;
            if raw.to_ascii_lowercase().contains("tauri-plugin-updater") {
                record(rel, "tauri-plugin-updater".into());
            }
        }
    }

    // 3. Tauri configuration (`src-tauri/tauri.conf.json`, `tauri.conf.json`).
    for rel in ["src-tauri/tauri.conf.json", "tauri.conf.json"] {
        let candidate = workspace_dir.join(rel);
        if let Some(raw) = read_bounded_utf8(&candidate, MAX_JSON_BYTES) {
            *scanned_files += 1;
            if let Ok(json) = serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')) {
                let v2_updater = json
                    .get("plugins")
                    .and_then(|p| p.get("updater"))
                    .is_some_and(|v| !v.is_null());
                let v1_updater = json
                    .get("tauri")
                    .and_then(|t| t.get("updater"))
                    .and_then(|u| u.get("active"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if v2_updater {
                    record(rel, format!("{rel} (plugins.updater)"));
                } else if v1_updater {
                    record(rel, format!("{rel} (tauri.updater.active)"));
                }
            }
        }
    }

    if !evidences.is_empty() {
        let joined = evidences.into_iter().collect::<Vec<_>>().join(", ");
        findings.push(AuditFinding {
            id: "in-app-self-updater".into(),
            severity: AuditRiskLevel::Yellow,
            category: "self_updater".into(),
            title_zh: "检测到应用内置自动更新器（建议改用 Fictil 上游同步）".into(),
            title_en: "Detected built-in in-app self-updater (use Fictil Sync Upstream instead)"
                .into(),
            detail_zh: format!(
                "检测到内置更新组件：{joined}。应用自带安装包自更新可能会尝试覆写沙盒外目录或在隔离环境中失败；建议关闭应用内自动更新，改用 Fictil 的「同步上游更新」保留定制并安全升级。"
            ),
            detail_en: format!(
                "Detected built-in updater components: {joined}. In-app installer self-updates may attempt to write outside the sandbox or fail under isolation; disable in-app auto-updates and use Fictil's \"Sync Upstream\" instead to preserve customizations safely."
            ),
            file: first_file,
            evidence: Some(joined),
        });
    }
}

fn inspect_build_script(
    path: &Path,
    name: &str,
    findings: &mut Vec<AuditFinding>,
    domains_map: &mut BTreeMap<String, DetectedDomain>,
) {
    let Some(text) = read_bounded_utf8(path, MAX_SOURCE_BYTES) else {
        return;
    };
    for domain in extract_external_domains(&text) {
        let class = classify_domain(&domain);
        let recommended_allow = matches!(
            class,
            DomainClassification::Api | DomainClassification::Auth | DomainClassification::Cdn
        );
        domains_map
            .entry(domain.clone())
            .or_insert_with(|| DetectedDomain {
                domain,
                classification: class,
                source_file: name.to_string(),
                recommended_allow,
            });
    }

    let lower = text.to_ascii_lowercase();
    let markers: &[&str] = match name {
        "setup.py" => &["subprocess", "os.system", "urllib", "requests.get", "curl"],
        "build.rs" => &["command::new", "reqwest", "curl", "powershell"],
        "CMakeLists.txt" => &["file(download", "execute_process", "fetchcontent_declare"],
        _ => &[],
    };
    for kw in markers {
        if lower.contains(kw) {
            findings.push(AuditFinding {
                id: format!("build-script-{}", name.replace('.', "-")),
                severity: AuditRiskLevel::Yellow,
                category: "build_script".into(),
                title_zh: format!("构建脚本 `{name}` 包含外部命令或下载逻辑"),
                title_en: format!("Build script `{name}` contains command execution or download logic"),
                detail_zh: format!("在 `{name}` 中检测到 `{kw}`，构筑阶段将在沙盒环境变量约束下执行。"),
                detail_en: format!("Detected `{kw}` inside `{name}`; build runs inside Fictil's sandboxed environment."),
                file: Some(name.to_string()),
                evidence: Some((*kw).to_string()),
            });
            break;
        }
    }
}

fn inspect_pe_for_require_admin(path: &Path) -> Option<bool> {
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; 2];
    if file.read_exact(&mut header).is_err() || &header != b"MZ" {
        return None;
    }
    let mut buf = Vec::new();
    let _ = file.take(MAX_PE_SCAN_BYTES).read_to_end(&mut buf).ok()?;
    let needle = b"requireAdministrator";
    Some(buf.windows(needle.len()).any(|w| w == needle))
}

pub fn classify_domain(domain: &str) -> DomainClassification {
    let lower = domain.trim().to_ascii_lowercase();
    if TELEMETRY_DOMAIN_SUFFIXES
        .iter()
        .any(|s| lower == *s || lower.ends_with(&format!(".{s}")))
        || lower.starts_with("telemetry.")
        || lower.starts_with("analytics.")
        || lower.starts_with("metrics.")
        || lower.starts_with("tracking.")
        || lower.starts_with("beacon.")
    {
        return DomainClassification::Telemetry;
    }
    if AUTH_DOMAIN_SUFFIXES
        .iter()
        .any(|s| lower == *s || lower.ends_with(&format!(".{s}")))
        || lower.starts_with("auth.")
        || lower.starts_with("oauth.")
        || lower.starts_with("sso.")
        || lower.starts_with("login.")
    {
        return DomainClassification::Auth;
    }
    if CDN_DOMAIN_SUFFIXES
        .iter()
        .any(|s| lower == *s || lower.ends_with(&format!(".{s}")))
        || lower.starts_with("cdn.")
        || lower.starts_with("static.")
    {
        return DomainClassification::Cdn;
    }
    if API_DOMAIN_SUFFIXES
        .iter()
        .any(|s| lower == *s || lower.ends_with(&format!(".{s}")))
        || lower.starts_with("api.")
        || lower.starts_with("graph.")
    {
        return DomainClassification::Api;
    }
    DomainClassification::Unknown
}

pub fn extract_external_domains(text: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let rest = &text[idx..];
        let scheme_len = if rest.starts_with("https://") {
            8
        } else if rest.starts_with("http://") {
            7
        } else if rest.starts_with("wss://") {
            6
        } else if rest.starts_with("ws://") {
            5
        } else {
            idx += 1;
            continue;
        };

        let after = &rest[scheme_len..];
        let end = after
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '/' | '?' | '#' | '"' | '\'' | '`' | ')' | ']' | '}' | '>' | '<' | ',' | ';'
                    )
            })
            .unwrap_or(after.len());
        let authority = &after[..end];
        idx += scheme_len + end.max(1);

        // Strip optional userinfo (`user@host`) and port (`host:443`).
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        if host_port.starts_with('[') || host_port.contains("${") || host_port.contains('{') {
            continue;
        }
        let host = host_port
            .split(':')
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if is_extractable_external_domain(&host) {
            out.insert(host);
        }
    }
    out.into_iter().collect()
}

fn is_extractable_external_domain(host: &str) -> bool {
    if host.is_empty() || !host.contains('.') || host.len() > 253 {
        return false;
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    if host.ends_with(".fictil.local")
        || host.ends_with(".local")
        || host.ends_with(".localhost")
        || host.ends_with(".internal")
        || IGNORED_DOMAINS.contains(&host)
    {
        return false;
    }
    validate_domain_pattern(host).is_ok()
}

fn detect_obfuscation_pattern(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let patterns: &[(&str, &str)] = &[
        ("eval(atob(", "eval(atob(...))"),
        ("function(atob(", "Function(atob(...))"),
        ("powershell -enc", "powershell -enc"),
        ("-encodedcommand", "PowerShell -EncodedCommand"),
        ("frombase64string", "FromBase64String"),
        ("exec(base64.b64decode", "exec(base64.b64decode(...))"),
    ];
    for (needle, label) in patterns {
        if lower.contains(needle) {
            return Some((*label).to_string());
        }
    }
    if lower.contains("buffer.from(")
        && lower.contains("base64")
        && (lower.contains("eval(") || lower.contains("new function("))
    {
        return Some("Buffer.from(..., 'base64') + eval".to_string());
    }
    None
}

fn detect_sensitive_host_probe(
    text: &str,
) -> Option<(&'static str, &'static str, &'static str, String)> {
    let lower = text.to_ascii_lowercase();
    let checks: &[(&str, &str, &str, &[&str])] = &[
        (
            "browser-profile",
            "浏览器凭据/Cookie 目录",
            "Browser credentials/profile directory",
            &[
                "\\chrome\\user data",
                "/chrome/user data",
                "\\edge\\user data",
                "/edge/user data",
                "login data",
            ],
        ),
        (
            "ssh-keys",
            "SSH 私钥目录",
            "SSH private keys",
            &[".ssh/id_rsa", ".ssh\\id_rsa", ".ssh/id_ed25519", ".ssh\\id_ed25519"],
        ),
        (
            "cloud-credentials",
            "云服务密钥文件",
            "Cloud provider credentials",
            &[".aws/credentials", ".aws\\credentials"],
        ),
        (
            "windows-run-key",
            "Windows 开机自启注册表项",
            "Windows Run startup registry key",
            &["currentversion\\run", "currentversion/run"],
        ),
    ];

    for (key, zh, en, needles) in checks {
        for needle in *needles {
            if lower.contains(needle) {
                return Some((*key, *zh, *en, (*needle).to_string()));
            }
        }
    }
    None
}

fn is_safe_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !is_reparse_or_symlink(&m) && m.is_file())
        .unwrap_or(false)
}

fn read_bounded_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    if !is_safe_regular_file(path) {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push_str("...");
        out
    }
}
