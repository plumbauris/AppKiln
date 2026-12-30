use kiln_core::{KilnRoot, MirrorPreset, Settings};
use std::collections::HashMap;
use std::path::{Component, Path, Prefix};
use windows::core::PWSTR;
use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
use windows::Win32::Networking::WinHttp::{
    WinHttpGetIEProxyConfigForCurrentUser, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG,
};

const REQUIRED_NO_PROXY: &[&str] = &["127.0.0.1", "localhost", ".kiln.local"];

const CHINA_PYPI_INDEX: &str = "https://pypi.tuna.tsinghua.edu.cn/simple";
const CHINA_UV_PYTHON_MIRROR: &str =
    "https://mirror.nju.edu.cn/github-release/astral-sh/python-build-standalone/";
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
];

pub struct EnvBuilder;

impl EnvBuilder {
    /// Builds a redirected environment map isolating the sandboxed process from
    /// host user profiles, caches, and global Python/Node installations.
    ///
    /// Note: `extra_env` is AppKiln's trusted injection channel (secrets and
    /// BYOK proxy coordinates). Callers must filter untrusted manifest `env`
    /// maps with `kiln_core::is_protected_manifest_env_key` before merging.
    pub fn build(
        root: &KilnRoot,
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
        env.insert("APPKILN_DATA_DIR".into(), path_str(&app_data_dir));

        let store = root.store_dir();
        env.insert("UV_CACHE_DIR".into(), path_str(&store.join("uv-cache")));
        env.insert(
            "UV_PYTHON_INSTALL_DIR".into(),
            path_str(&store.join("uv-python")),
        );
        env.insert("PNPM_STORE_DIR".into(), path_str(&store.join("pnpm-store")));
        env.insert("NPM_CONFIG_CACHE".into(), path_str(&store.join("npm-cache")));
        env.insert("PIP_CACHE_DIR".into(), path_str(&store.join("pip-cache")));

        // Build isolated PATH: portable runtimes first, minimal Windows system dirs only.
        let runtimes = root.runtimes_dir();
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let sys_path = Path::new(&system_root);
        let path_entries = [
            runtimes.join("uv"),
            runtimes.join("node"),
            runtimes.join("pnpm"),
            runtimes.join("git").join("cmd"),
            sys_path.join("System32"),
            sys_path.to_path_buf(),
            sys_path.join("System32").join("Wbem"),
            sys_path
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0"),
        ];
        env.insert(
            "PATH".into(),
            path_entries
                .iter()
                .map(|p| path_str(p))
                .collect::<Vec<_>>()
                .join(";"),
        );

        // Prepend AppKiln pure-Python sitecustomize.py shim.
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
            }
        }
        MirrorPreset::Global => {}
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SystemProxyConfig {
    http_proxy: Option<String>,
    https_proxy: Option<String>,
    bypass: Option<String>,
}

fn detect_system_proxy() -> Option<SystemProxyConfig> {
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

fn merge_no_proxy<'a>(extras: impl IntoIterator<Item = &'a str>) -> String {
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
            "127.0.0.1,localhost,.kiln.local,10.0.0.0/8,example.internal"
        );
    }

    #[test]
    fn extra_env_prepends_python_shim_and_preserves_kiln_local_no_proxy() {
        let tmp = tempfile::tempdir().unwrap();
        let root = KilnRoot::new(tmp.path().join("Kiln")).unwrap();
        let sandbox = root.sandbox_dir("app1");
        let mut extra = HashMap::new();
        extra.insert("pythonpath".into(), r"C:\extra\lib".into());
        extra.insert("no_proxy".into(), "internal.corp".into());
        extra.insert("CUSTOM_FLAG".into(), "1".into());

        let env = EnvBuilder::build(&root, &sandbox, &Settings::default(), &extra);
        let shim = root.shims_dir().join("python").to_string_lossy().into_owned();
        assert_eq!(env["PYTHONPATH"], format!(r"{shim};C:\extra\lib"));
        assert!(env["NO_PROXY"].contains(".kiln.local"));
        assert!(env["NO_PROXY"].contains("internal.corp"));
        assert_eq!(env["CUSTOM_FLAG"], "1");
        assert!(!env.contains_key("pythonpath"));
        assert!(!env.contains_key("no_proxy"));
    }
}
