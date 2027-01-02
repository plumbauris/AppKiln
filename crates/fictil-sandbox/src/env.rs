use crate::toolchain_manager::MsvcEnvManifest;
use fictil_core::{FictilRoot, MirrorPreset, Settings};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf, Prefix};
use windows::core::PWSTR;
use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
use windows::Win32::Networking::WinHttp::{
    WinHttpGetIEProxyConfigForCurrentUser, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG,
};

const REQUIRED_NO_PROXY: &[&str] = &["127.0.0.1", "localhost", ".fictil.local"];

const CHINA_PYPI_INDEX: &str = "https://pypi.tuna.tsinghua.edu.cn/simple";
pub(crate) const CHINA_UV_PYTHON_MIRROR: &str =
    "https://registry.npmmirror.com/-/binary/python-build-standalone/";
const CHINA_NPM_REGISTRY: &str = "https://registry.npmmirror.com";

const HOST_SYSTEM_VARS: &[&str] = &[
    "SystemRoot",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "OS",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "SYSTEMDRIVE",
    "ProgramData",
];

pub struct EnvBuilder;

impl EnvBuilder {
    /// Builds a redirected environment map isolating the sandboxed process from
    /// host user profiles, caches, and global Python/Node installations.
    ///
    /// Note: `extra_env` is Fictil's trusted injection channel (secrets and
    /// BYOK proxy coordinates). Callers must filter untrusted manifest `env`
    /// maps with `fictil_core::is_protected_manifest_env_key` before merging.
    pub fn build(
        root: &FictilRoot,
        sandbox_dir: &Path,
        settings: &Settings,
        extra_env: &HashMap<String, String>,
    ) -> HashMap<String, String> {
        let mut env = HashMap::new();

        // Forward only minimal Windows OS variables required for Win32/runtime startup.
        for key in HOST_SYSTEM_VARS {
            if let Some(val) = std::env::var_os(key) {
                env.insert((*key).to_string(), val.to_string_lossy().into_owned());
            }
        }

        let userdata = sandbox_dir.join("userdata");
        let home = userdata.join("home");
        let appdata_roaming = userdata.join("appdata").join("roaming");
        let appdata_local = userdata.join("appdata").join("local");
        let temp = sandbox_dir.join("temp");
        let xdg_config = userdata.join("xdg").join("config");
        let xdg_data = userdata.join("xdg").join("data");
        let xdg_cache = userdata.join("xdg").join("cache");
        let app_data_dir = userdata.join("app");

        let home_str = path_str(&home);
        env.insert("HOME".into(), home_str.clone());
        env.insert("USERPROFILE".into(), home_str);
        if let Some((drive, rest)) = split_windows_drive(&home) {
            env.insert("HOMEDRIVE".into(), drive);
            env.insert("HOMEPATH".into(), rest);
        }

        env.insert("APPDATA".into(), path_str(&appdata_roaming));
        env.insert("LOCALAPPDATA".into(), path_str(&appdata_local));
        env.insert("TEMP".into(), path_str(&temp));
        env.insert("TMP".into(), path_str(&temp));
        env.insert("XDG_CONFIG_HOME".into(), path_str(&xdg_config));
        env.insert("XDG_DATA_HOME".into(), path_str(&xdg_data));
        env.insert("XDG_CACHE_HOME".into(), path_str(&xdg_cache));
        env.insert("FICTIL_DATA_DIR".into(), path_str(&app_data_dir));

        let store = root.store_dir();
        let pnpm_store = path_str(&store.join("pnpm-store"));
        env.insert("UV_CACHE_DIR".into(), path_str(&store.join("uv-cache")));
        env.insert(
            "UV_PYTHON_INSTALL_DIR".into(),
            path_str(&store.join("uv-python")),
        );
        // Set both legacy `PNPM_STORE_DIR` and pnpm 12's `pnpm_config_store_dir`
        // so Disk Saver deduplication works across all bundled pnpm versions.
        env.insert("PNPM_STORE_DIR".into(), pnpm_store.clone());
        env.insert("pnpm_config_store_dir".into(), pnpm_store);
        // Allow open-source projects whose subdependencies pull official tarball
        // URLs (e.g. SheetJS `xlsx` on cdn.sheetjs.com) under pnpm 12's strict default.
        env.insert("pnpm_config_block_exotic_subdeps".into(), "false".into());
        // Keep pnpm 12's safe default of skipping unapproved dependency lifecycle
        // scripts (preventing native C++ node-gyp crashes like `canvas` and supply-chain
        // script execution), without turning ignored-builds warnings into a fatal error.
        env.insert("pnpm_config_strict_dep_builds".into(), "false".into());
        // Never let pnpm 12 wipe or reinstall node_modules on `pnpm dev` / `pnpm start`
        // app launches due to store path changes or transient registry hiccups.
        env.insert("pnpm_config_verify_deps_before_run".into(), "false".into());
        // Allow bundled pnpm 12 to install open-source repos that pin yarn/npm or a
        // different pnpm version via package.json's `packageManager` field (e.g. NextChat)
        // without failing with `ERR_PNPM_OTHER_PM_EXPECTED`.
        env.insert("pnpm_config_pm_on_fail".into(), "ignore".into());
        env.insert("NPM_CONFIG_CACHE".into(), path_str(&store.join("npm-cache")));
        env.insert("PIP_CACHE_DIR".into(), path_str(&store.join("pip-cache")));

        // Isolate Go, Rust, C/C++, MSVC, sccache, and .NET 100% under `<FictilRoot>`
        // so host profiles (`%USERPROFILE%\.cargo`, `.rustup`, `go`, `C:\Program Files`)
        // remain completely untouched.
        let runtimes = root.runtimes_dir();
        let go_store = store.join("go");
        env.insert("GOROOT".into(), path_str(&runtimes.join("go")));
        env.insert("GOPATH".into(), path_str(&go_store.join("gopath")));
        env.insert("GOMODCACHE".into(), path_str(&go_store.join("pkg").join("mod")));
        env.insert("GOCACHE".into(), path_str(&go_store.join("build-cache")));
        env.insert("GOTOOLCHAIN".into(), "local".into());
        let msvc_env = MsvcEnvManifest::load_if_present(&runtimes.join("msvc"))
            .or_else(MsvcEnvManifest::detect_host_readonly);
        if !runtimes.join("llvm-mingw").join("bin").join("gcc.exe").is_file()
            && !runtimes.join("msvc").join("vc").is_dir()
            && msvc_env.is_none()
        {
            env.insert("CGO_ENABLED".into(), "0".into());
        }

        env.insert("RUSTUP_HOME".into(), path_str(&runtimes.join("rust").join("rustup")));
        env.insert("CARGO_HOME".into(), path_str(&store.join("cargo")));
        env.insert("CARGO_TARGET_DIR".into(), path_str(&temp.join("cargo-target")));
        env.insert("CMAKE_GENERATOR".into(), "Ninja".into());

        let sccache_bin = runtimes.join("sccache").join("sccache.exe");
        if sccache_bin.is_file() {
            env.insert("RUSTC_WRAPPER".into(), path_str(&sccache_bin));
            env.insert("SCCACHE_DIR".into(), path_str(&store.join("sccache")));
        }

        env.insert("DOTNET_ROOT".into(), path_str(&runtimes.join("dotnet")));
        env.insert("DOTNET_CLI_HOME".into(), path_str(&store.join("dotnet-home")));
        env.insert("NUGET_PACKAGES".into(), path_str(&store.join("nuget")));
        env.insert("DOTNET_CLI_TELEMETRY_OPTOUT".into(), "1".into());

        // Build isolated PATH: portable runtimes & internal compiler toolchains first,
        // minimal Windows system dirs only.
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let sys_path = Path::new(&system_root);
        let mut path_entries = vec![
            runtimes.join("uv"),
            runtimes.join("node"),
            runtimes.join("pnpm"),
            runtimes.join("git").join("cmd"),
            runtimes.join("go").join("bin"),
            runtimes.join("cmake").join("bin"),
            runtimes.join("ninja"),
            runtimes.join("llvm-mingw").join("bin"),
            runtimes.join("rust").join("bin"),
            runtimes.join("rust").join("cargo").join("bin"),
            store.join("cargo").join("bin"),
            runtimes.join("sccache"),
            runtimes.join("dotnet"),
        ];

        // Prefer user-accepted portable MSVC + Windows SDK under `<FictilRoot>/runtimes/msvc`;
        // fall back to read-only host Visual Studio Build Tools + Windows SDK probe when absent.
        if let Some(msvc_env) = msvc_env {
            for bin_dir in &msvc_env.bin_dirs {
                path_entries.push(PathBuf::from(bin_dir));
            }
            if !msvc_env.vc_install_dir.is_empty() {
                env.insert("VCINSTALLDIR".into(), msvc_env.vc_install_dir);
            }
            if !msvc_env.windows_sdk_dir.is_empty() {
                env.insert("WindowsSdkDir".into(), msvc_env.windows_sdk_dir);
            }
            if !msvc_env.include_dirs.is_empty() {
                env.insert("INCLUDE".into(), msvc_env.include_dirs.join(";"));
            }
            if !msvc_env.lib_dirs.is_empty() {
                env.insert("LIB".into(), msvc_env.lib_dirs.join(";"));
            }
        }

        path_entries.extend([
            sys_path.join("System32"),
            sys_path.to_path_buf(),
            sys_path.join("System32").join("Wbem"),
            sys_path
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0"),
        ]);
        env.insert(
            "PATH".into(),
            path_entries
                .iter()
                .map(|p| path_str(p))
                .collect::<Vec<_>>()
                .join(";"),
        );

        // Prepend Fictil pure-Python sitecustomize.py shim.
        let python_shim = path_str(&root.shims_dir().join("python"));
        env.insert("PYTHONPATH".into(), python_shim.clone());
        env.insert("PYTHONUTF8".into(), "1".into());
        env.insert("PYTHONIOENCODING".into(), "utf-8".into());

        apply_mirrors(&mut env, settings);

        let mut no_proxy_extra = Vec::new();
        if settings.inherit_system_proxy {
            if let Some(proxy_cfg) = detect_system_proxy() {
                if let Some(http_proxy) = proxy_cfg.http_proxy {
                    env.insert("HTTP_PROXY".into(), http_proxy);
                }
                if let Some(https_proxy) = proxy_cfg.https_proxy {
                    env.insert("HTTPS_PROXY".into(), https_proxy);
                }
                if let Some(bypass) = proxy_cfg.bypass {
                    no_proxy_extra.push(bypass);
                }
            }
        }
        env.insert(
            "NO_PROXY".into(),
            merge_no_proxy(no_proxy_extra.iter().map(String::as_str)),
        );

        for (key, value) in extra_env {
            if key.eq_ignore_ascii_case("PYTHONPATH") {
                remove_key_ci(&mut env, "PYTHONPATH");
                let merged = if value.is_empty() {
                    python_shim.clone()
                } else {
                    format!("{python_shim};{value}")
                };
                env.insert("PYTHONPATH".into(), merged);
            } else if key.eq_ignore_ascii_case("NO_PROXY") {
                let existing = remove_key_ci(&mut env, "NO_PROXY").unwrap_or_default();
                env.insert(
                    "NO_PROXY".into(),
                    merge_no_proxy([existing.as_str(), value.as_str()]),
                );
            } else {
                remove_key_ci(&mut env, key);
                env.insert(key.clone(), value.clone());
            }
        }

        env
    }
}

fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn remove_key_ci(map: &mut HashMap<String, String>, target: &str) -> Option<String> {
    let found = map
        .keys()
        .find(|k| k.eq_ignore_ascii_case(target))
        .cloned()?;
    map.remove(&found)
}

fn split_windows_drive(path: &Path) -> Option<(String, String)> {
    let mut comps = path.components();
    let Some(Component::Prefix(prefix)) = comps.next() else {
        return None;
    };
    let drive = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => format!("{}:", letter as char),
        _ => return None,
    };
    let full = path_str(path);
    let rest = full.strip_prefix(&drive)?.to_string();
    Some((drive, rest))
}

fn non_empty(opt: &Option<String>) -> Option<&str> {
    opt.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn apply_mirrors(env: &mut HashMap<String, String>, settings: &Settings) {
    let cfg = &settings.mirror_config;
    match settings.mirror_preset {
        MirrorPreset::China => {
            let pypi = non_empty(&cfg.pypi_index_url).unwrap_or(CHINA_PYPI_INDEX);
            let uv_python =
                non_empty(&cfg.uv_python_mirror).unwrap_or(CHINA_UV_PYTHON_MIRROR);
            let npm = non_empty(&cfg.npm_registry).unwrap_or(CHINA_NPM_REGISTRY);
            env.insert("UV_INDEX_URL".into(), pypi.into());
            env.insert("PIP_INDEX_URL".into(), pypi.into());
            env.insert("UV_PYTHON_INSTALL_MIRROR".into(), uv_python.into());
            env.insert("NPM_CONFIG_REGISTRY".into(), npm.into());
            env.insert("pnpm_config_registry".into(), npm.into());
            env.insert("GOPROXY".into(), "https://goproxy.cn,direct".into());
            env.insert("RUSTUP_DIST_SERVER".into(), "https://rsproxy.cn".into());
            env.insert("RUSTUP_UPDATE_ROOT".into(), "https://rsproxy.cn/rustup".into());
            env.insert("CARGO_REGISTRIES_CRATES_IO_PROTOCOL".into(), "sparse".into());
            env.insert(
                "CARGO_SOURCE_CRATES_IO_REPLACE_WITH".into(),
                "rsproxy-sparse".into(),
            );
            env.insert(
                "CARGO_REGISTRIES_RSPROXY_SPARSE_INDEX".into(),
                "sparse+https://rsproxy.cn/index/".into(),
            );
        }
        MirrorPreset::Custom => {
            if let Some(pypi) = non_empty(&cfg.pypi_index_url) {
                env.insert("UV_INDEX_URL".into(), pypi.into());
                env.insert("PIP_INDEX_URL".into(), pypi.into());
            }
            if let Some(uv_python) = non_empty(&cfg.uv_python_mirror) {
                env.insert("UV_PYTHON_INSTALL_MIRROR".into(), uv_python.into());
            }
            if let Some(npm) = non_empty(&cfg.npm_registry) {
                env.insert("NPM_CONFIG_REGISTRY".into(), npm.into());
                env.insert("pnpm_config_registry".into(), npm.into());
            }
        }
        MirrorPreset::Global => {}
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemProxyConfig {
    pub http_proxy: Option<String>,
    pub https_proxy: Option<String>,
    pub bypass: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProxyEnvOverrides {
    pub set: Vec<(String, String)>,
}

pub fn detect_system_proxy() -> Option<SystemProxyConfig> {
    let mut cfg = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
    // SAFETY: `cfg` is a valid zero-initialized output struct for WinHTTP.
    let ok = unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut cfg) };
    if ok.is_err() {
        return None;
    }

    let proxy_raw = take_winhttp_string(cfg.lpszProxy);
    let bypass_raw = take_winhttp_string(cfg.lpszProxyBypass);
    let _auto_cfg = take_winhttp_string(cfg.lpszAutoConfigUrl);

    let (http_proxy, https_proxy) = proxy_raw
        .as_deref()
        .map(parse_wininet_proxy_string)
        .unwrap_or((None, None));

    if http_proxy.is_none() && https_proxy.is_none() && bypass_raw.is_none() {
        return None;
    }

    Some(SystemProxyConfig {
        http_proxy,
        https_proxy,
        bypass: bypass_raw,
    })
}

fn take_winhttp_string(ptr: PWSTR) -> Option<String> {
    if ptr.0.is_null() {
        return None;
    }
    // SAFETY: `WinHttpGetIEProxyConfigForCurrentUser` allocates non-null fields
    // as null-terminated UTF-16 buffers via GlobalAlloc; free them with GlobalFree.
    let result = unsafe { ptr.to_string().ok() };
    unsafe {
        let _ = GlobalFree(HGLOBAL(ptr.0.cast()));
    }
    result.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        Some(trimmed.to_string())
    } else {
        Some(format!("http://{trimmed}"))
    }
}

fn parse_wininet_proxy_string(raw: &str) -> (Option<String>, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (None, None);
    }

    if !trimmed.contains('=') {
        let normalized = normalize_proxy_url(trimmed);
        return (normalized.clone(), normalized);
    }

    let mut http_proxy = None;
    let mut https_proxy = None;
    for part in trimmed.split(';') {
        let Some((scheme, addr)) = part.split_once('=') else {
            continue;
        };
        match scheme.trim().to_ascii_lowercase().as_str() {
            "http" => http_proxy = normalize_proxy_url(addr),
            "https" => https_proxy = normalize_proxy_url(addr),
            _ => {}
        }
    }
    if https_proxy.is_none() {
        https_proxy = http_proxy.clone();
    }
    (http_proxy, https_proxy)
}

pub fn merge_no_proxy<'a>(extras: impl IntoIterator<Item = &'a str>) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut push_unique = |entry: &str| {
        let trimmed = entry.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("<local>") {
            return;
        }
        if !out.iter().any(|existing| existing.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_string());
        }
    };

    for required in REQUIRED_NO_PROXY {
        push_unique(required);
    }
    for raw in extras {
        for item in raw.split([',', ';']) {
            push_unique(item);
        }
    }
    out.join(",")
}

fn env_non_empty(lookup: &impl Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    lookup(key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn has_explicit_env_proxy(lookup: &impl Fn(&str) -> Option<String>) -> bool {
    const KEYS: &[&str] = &[
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ];
    KEYS.iter().any(|k| env_non_empty(lookup, k).is_some())
}

fn existing_env_no_proxy(lookup: &impl Fn(&str) -> Option<String>) -> Option<String> {
    env_non_empty(lookup, "NO_PROXY").or_else(|| env_non_empty(lookup, "no_proxy"))
}

fn resolve_proxy_env_overrides_with(
    inherit_system_proxy: bool,
    lookup: impl Fn(&str) -> Option<String>,
    detect: impl FnOnce() -> Option<SystemProxyConfig>,
) -> ProxyEnvOverrides {
    let existing_no = existing_env_no_proxy(&lookup);
    if has_explicit_env_proxy(&lookup) {
        let merged = merge_no_proxy(existing_no.as_deref());
        return ProxyEnvOverrides {
            set: vec![("NO_PROXY".into(), merged)],
        };
    }

    let mut set = Vec::new();
    let mut no_proxy_parts = Vec::new();
    if let Some(existing) = existing_no {
        no_proxy_parts.push(existing);
    }

    if inherit_system_proxy {
        if let Some(cfg) = detect() {
            if let Some(http_proxy) = cfg.http_proxy {
                set.push(("HTTP_PROXY".into(), http_proxy));
            }
            if let Some(https_proxy) = cfg.https_proxy {
                set.push(("HTTPS_PROXY".into(), https_proxy));
            }
            if let Some(bypass) = cfg.bypass {
                no_proxy_parts.push(bypass);
            }
        }
    }

    let merged = merge_no_proxy(no_proxy_parts.iter().map(String::as_str));
    set.push(("NO_PROXY".into(), merged));
    ProxyEnvOverrides { set }
}

/// Computes `HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY` environment overrides for
/// host-side child processes (such as `git clone`) so they inherit Windows
/// WinINET system proxy settings when `inherit_system_proxy` is enabled, while
/// always preserving explicit process-level proxy variables and loopback bypasses.
pub fn resolve_proxy_env_overrides(inherit_system_proxy: bool) -> ProxyEnvOverrides {
    resolve_proxy_env_overrides_with(
        inherit_system_proxy,
        |k| std::env::var(k).ok(),
        detect_system_proxy,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReqwestProxyPlan {
    KeepEnvDefault,
    DirectNoProxy,
    SystemProxy {
        http_proxy: Option<String>,
        https_proxy: Option<String>,
        no_proxy: String,
    },
}

fn plan_reqwest_proxy_with(
    inherit_system_proxy: bool,
    lookup: impl Fn(&str) -> Option<String>,
    detect: impl FnOnce() -> Option<SystemProxyConfig>,
) -> ReqwestProxyPlan {
    if has_explicit_env_proxy(&lookup) {
        return ReqwestProxyPlan::KeepEnvDefault;
    }
    if !inherit_system_proxy {
        return ReqwestProxyPlan::DirectNoProxy;
    }
    let Some(cfg) = detect() else {
        return ReqwestProxyPlan::DirectNoProxy;
    };
    if cfg.http_proxy.is_none() && cfg.https_proxy.is_none() {
        return ReqwestProxyPlan::DirectNoProxy;
    }
    let mut extras = Vec::new();
    if let Some(existing) = existing_env_no_proxy(&lookup) {
        extras.push(existing);
    }
    if let Some(bypass) = cfg.bypass {
        extras.push(bypass);
    }
    let no_proxy = merge_no_proxy(extras.iter().map(String::as_str));
    ReqwestProxyPlan::SystemProxy {
        http_proxy: cfg.http_proxy,
        https_proxy: cfg.https_proxy,
        no_proxy,
    }
}

fn apply_proxy_plan_to_reqwest(
    builder: reqwest::ClientBuilder,
    plan: ReqwestProxyPlan,
) -> reqwest::ClientBuilder {
    match plan {
        ReqwestProxyPlan::KeepEnvDefault => builder,
        ReqwestProxyPlan::DirectNoProxy => builder.no_proxy(),
        ReqwestProxyPlan::SystemProxy {
            http_proxy,
            https_proxy,
            no_proxy,
        } => {
            let mut builder = builder.no_proxy();
            let parsed_no_proxy = reqwest::NoProxy::from_string(&no_proxy);
            if let Some(url) = http_proxy {
                if let Ok(proxy) = reqwest::Proxy::http(&url) {
                    builder = builder.proxy(proxy.no_proxy(parsed_no_proxy.clone()));
                }
            }
            if let Some(url) = https_proxy {
                if let Ok(proxy) = reqwest::Proxy::https(&url) {
                    builder = builder.proxy(proxy.no_proxy(parsed_no_proxy));
                }
            }
            builder
        }
    }
}

/// Configures a `reqwest::ClientBuilder` to inherit Windows WinINET system
/// proxy settings when `inherit_system_proxy` is true and no explicit process
/// `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` environment variable is set.
/// Loopback hosts (`127.0.0.1`, `localhost`, `.fictil.local`) are always bypassed.
pub fn apply_system_proxy_to_reqwest(
    builder: reqwest::ClientBuilder,
    inherit_system_proxy: bool,
) -> reqwest::ClientBuilder {
    let plan = plan_reqwest_proxy_with(
        inherit_system_proxy,
        |k| std::env::var(k).ok(),
        detect_system_proxy,
    );
    apply_proxy_plan_to_reqwest(builder, plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_and_scoped_wininet_proxy_strings() {
        assert_eq!(
            parse_wininet_proxy_string("127.0.0.1:7890"),
            (
                Some("http://127.0.0.1:7890".into()),
                Some("http://127.0.0.1:7890".into())
            )
        );
        assert_eq!(
            parse_wininet_proxy_string("http=127.0.0.1:8080;https=127.0.0.1:8443;socks=127.0.0.1:1080"),
            (
                Some("http://127.0.0.1:8080".into()),
                Some("http://127.0.0.1:8443".into())
            )
        );
        assert_eq!(
            parse_wininet_proxy_string("http=127.0.0.1:8080"),
            (
                Some("http://127.0.0.1:8080".into()),
                Some("http://127.0.0.1:8080".into())
            )
        );
        assert_eq!(parse_wininet_proxy_string("   "), (None, None));
    }

    #[test]
    fn merges_no_proxy_and_preserves_required_entries() {
        let merged = merge_no_proxy(["10.0.0.0/8;<local>;LOCALHOST", "example.internal"]);
        assert_eq!(
            merged,
            "127.0.0.1,localhost,.fictil.local,10.0.0.0/8,example.internal"
        );
    }

    #[test]
    fn extra_env_prepends_python_shim_and_preserves_fictil_local_no_proxy() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        let sandbox = root.sandbox_dir("app1");
        let mut extra = HashMap::new();
        extra.insert("pythonpath".into(), r"C:\extra\lib".into());
        extra.insert("no_proxy".into(), "internal.corp".into());
        extra.insert("CUSTOM_FLAG".into(), "1".into());

        let env = EnvBuilder::build(&root, &sandbox, &Settings::default(), &extra);
        let shim = root.shims_dir().join("python").to_string_lossy().into_owned();
        assert_eq!(env["PYTHONPATH"], format!(r"{shim};C:\extra\lib"));
        assert!(env["NO_PROXY"].contains(".fictil.local"));
        assert!(env["NO_PROXY"].contains("internal.corp"));
        assert_eq!(env["CUSTOM_FLAG"], "1");
        assert!(!env.contains_key("pythonpath"));
        assert!(!env.contains_key("no_proxy"));
    }

    #[test]
    fn env_builder_sets_pnpm_12_config_vars_and_mirrors() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        let sandbox = root.sandbox_dir("app1");
        let mut settings = Settings::default();
        settings.mirror_preset = MirrorPreset::China;

        let env = EnvBuilder::build(&root, &sandbox, &settings, &HashMap::new());
        let expected_store = root.store_dir().join("pnpm-store").to_string_lossy().into_owned();
        assert_eq!(env["PNPM_STORE_DIR"], expected_store);
        assert_eq!(env["pnpm_config_store_dir"], expected_store);
        assert_eq!(env["pnpm_config_block_exotic_subdeps"], "false");
        assert_eq!(env["pnpm_config_strict_dep_builds"], "false");
        assert_eq!(env["pnpm_config_verify_deps_before_run"], "false");
        assert_eq!(env["pnpm_config_pm_on_fail"], "ignore");
        assert_eq!(env["NPM_CONFIG_REGISTRY"], CHINA_NPM_REGISTRY);
        assert_eq!(env["pnpm_config_registry"], CHINA_NPM_REGISTRY);
        if let Ok(program_data) = std::env::var("ProgramData") {
            assert_eq!(env["ProgramData"], program_data);
        }
    }

    #[test]
    fn resolve_proxy_env_overrides_respects_explicit_env_and_system_proxy() {
        let wininet = || {
            Some(SystemProxyConfig {
                http_proxy: Some("http://127.0.0.1:7897".into()),
                https_proxy: Some("http://127.0.0.1:7897".into()),
                bypass: Some("10.*;<local>".into()),
            })
        };

        // 1. No explicit env + inherit_system_proxy=true -> injects WinINET proxy + merged NO_PROXY.
        let overrides = resolve_proxy_env_overrides_with(true, |_| None, wininet);
        assert_eq!(
            overrides.set,
            vec![
                ("HTTP_PROXY".into(), "http://127.0.0.1:7897".into()),
                ("HTTPS_PROXY".into(), "http://127.0.0.1:7897".into()),
                ("NO_PROXY".into(), "127.0.0.1,localhost,.fictil.local,10.*".into()),
            ]
        );

        // 2. Explicit process env proxy -> preserves explicit proxy, never overwrites with WinINET.
        let overrides_explicit = resolve_proxy_env_overrides_with(
            true,
            |k| match k {
                "HTTPS_PROXY" => Some("http://127.0.0.1:1".into()),
                "NO_PROXY" => Some("corp.internal".into()),
                _ => None,
            },
            wininet,
        );
        assert_eq!(
            overrides_explicit.set,
            vec![(
                "NO_PROXY".into(),
                "127.0.0.1,localhost,.fictil.local,corp.internal".into()
            )]
        );

        // 3. inherit_system_proxy=false -> does not inject WinINET proxy.
        let overrides_disabled = resolve_proxy_env_overrides_with(false, |_| None, wininet);
        assert_eq!(
            overrides_disabled.set,
            vec![("NO_PROXY".into(), "127.0.0.1,localhost,.fictil.local".into())]
        );
    }

    #[test]
    fn reqwest_proxy_plan_prioritizes_explicit_env_over_wininet() {
        let wininet = || {
            Some(SystemProxyConfig {
                http_proxy: Some("http://127.0.0.1:7897".into()),
                https_proxy: Some("http://127.0.0.1:7897".into()),
                bypass: Some("*.lan;<local>".into()),
            })
        };

        assert_eq!(
            plan_reqwest_proxy_with(
                true,
                |k| (k == "ALL_PROXY").then(|| "http://127.0.0.1:9".into()),
                wininet
            ),
            ReqwestProxyPlan::KeepEnvDefault
        );
        assert_eq!(
            plan_reqwest_proxy_with(false, |_| None, wininet),
            ReqwestProxyPlan::DirectNoProxy
        );
        assert_eq!(
            plan_reqwest_proxy_with(true, |_| None, wininet),
            ReqwestProxyPlan::SystemProxy {
                http_proxy: Some("http://127.0.0.1:7897".into()),
                https_proxy: Some("http://127.0.0.1:7897".into()),
                no_proxy: "127.0.0.1,localhost,.fictil.local,*.lan".into(),
            }
        );
    }

    #[tokio::test]
    async fn reqwest_system_proxy_routes_external_through_proxy_and_bypasses_loopback() {
        use axum::{routing::get, Router};

        // 1. Live direct loopback origin.
        let direct_app = Router::new().route("/ping", get(|| async { "direct-ok" }));
        let direct_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let direct_addr = direct_listener.local_addr().unwrap();
        let direct_server = tokio::spawn(async move {
            let _ = axum::serve(direct_listener, direct_app).await;
        });

        // 2. Live mock HTTP proxy server that answers any proxied request.
        let proxy_app = Router::new().fallback(|| async { "proxy-ok" });
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let proxy_server = tokio::spawn(async move {
            let _ = axum::serve(proxy_listener, proxy_app).await;
        });

        let plan = ReqwestProxyPlan::SystemProxy {
            http_proxy: Some(format!("http://{proxy_addr}")),
            https_proxy: Some(format!("http://{proxy_addr}")),
            no_proxy: merge_no_proxy(["127.*;<local>"]),
        };
        let client = apply_proxy_plan_to_reqwest(reqwest::Client::builder(), plan)
            .build()
            .unwrap();

        // Loopback target must bypass proxy and reach direct origin.
        let direct_body = client
            .get(format!("http://{direct_addr}/ping"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(direct_body, "direct-ok");

        // Non-loopback HTTP target must be forwarded to the configured WinINET proxy.
        let proxied_body = client
            .get("http://example.invalid/check")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(proxied_body, "proxy-ok");

        direct_server.abort();
        proxy_server.abort();
    }
}
