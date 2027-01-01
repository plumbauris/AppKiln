use crate::{is_reparse_or_symlink, HostError};
use fictil_core::validate_app_id;
use fictil_window::app_aumid;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};
use windows::core::{Interface, HSTRING, PROPVARIANT, PWSTR};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, SHGetKnownFolderPath, ShellLink,
    KF_FLAG_DEFAULT, SLGP_RAWPATH,
};

const MAX_SHORTCUT_STEM_CHARS: usize = 80;
const SHORTCUT_BUFFER_LEN: usize = 1024;
const START_MENU_BRAND_DIR: &str = "Fictil";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutRoots {
    pub desktop_dir: Option<PathBuf>,
    pub start_menu_app_dir: Option<PathBuf>,
}

impl ShortcutRoots {
    /// Resolves the current user's Desktop and `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Fictil`.
    /// Never targets `ProgramData` or all-users folders.
    pub fn system_default() -> Result<Self, HostError> {
        let desktop = get_known_folder_path(&FOLDERID_Desktop)?;
        let programs = get_known_folder_path(&FOLDERID_Programs)?;
        Ok(Self {
            desktop_dir: Some(desktop),
            start_menu_app_dir: Some(programs.join(START_MENU_BRAND_DIR)),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutOptions {
    pub create_desktop: bool,
    pub create_start_menu: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutRequest {
    pub app_id: String,
    pub app_name: String,
    pub launcher_exe: PathBuf,
    pub icon_path: PathBuf,
    pub options: ShortcutOptions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutMetadata {
    pub target_path: PathBuf,
    pub arguments: String,
    pub working_dir: PathBuf,
    pub icon_path: PathBuf,
    pub description: String,
    pub aumid: Option<String>,
}

struct CoTaskMemPwstr(PWSTR);

impl Drop for CoTaskMemPwstr {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                CoTaskMemFree(Some(self.0 .0.cast()));
            }
        }
    }
}

struct ComStaGuard {
    should_uninit: bool,
}

impl ComStaGuard {
    fn init() -> Result<Self, HostError> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(HostError::Com(windows::core::Error::from(hr)))
        }
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn get_known_folder_path(folder_id: &windows::core::GUID) -> Result<PathBuf, HostError> {
    let raw = unsafe { SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None) }?;
    let guard = CoTaskMemPwstr(raw);
    if guard.0 .0.is_null() {
        return Err(HostError::Shortcut("known folder path was null".into()));
    }
    let path_str = unsafe { guard.0.to_string() }
        .map_err(|e| HostError::Shortcut(format!("invalid UTF-16 known folder path: {e}")))?;
    Ok(PathBuf::from(path_str))
}

/// Sanitizes an app display name into a safe Windows `.lnk` filename stem.
/// Strips illegal characters and traversal sequences, collapses dashes, handles
/// blank inputs, and disambiguates Windows reserved device names (`CON`, `NUL`,
/// `COM1`..`COM9`, `LPT1`..`LPT9`).
pub fn sanitize_shortcut_stem(app_name: &str, app_id: &str) -> String {
    let safe_id = clean_raw_stem(app_id);
    let fallback_id = if safe_id.is_empty() {
        "app".to_string()
    } else {
        safe_id
    };

    let mut stem = clean_raw_stem(app_name);
    if stem.is_empty() {
        stem = fallback_id.clone();
    }

    stem = truncate_stem(&stem, MAX_SHORTCUT_STEM_CHARS);
    if stem.is_empty() {
        stem = truncate_stem(&fallback_id, MAX_SHORTCUT_STEM_CHARS);
    }

    if let Some((base, rest)) = split_device_base(&stem) {
        if is_windows_reserved_name(base) {
            stem = format!("{base}-{fallback_id}{rest}");
        }
    }

    stem = stem.trim_end_matches(['.', ' ']).to_string();
    if stem.is_empty() {
        "app".to_string()
    } else {
        stem
    }
}

fn clean_raw_stem(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = false;
    for ch in input.trim().chars() {
        let illegal = matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            || ch.is_control();
        if illegal {
            if !prev_dash && !out.is_empty() {
                out.push('-');
                prev_dash = true;
            }
        } else {
            out.push(ch);
            prev_dash = ch == '-';
        }
    }
    let trimmed = out
        .trim_matches(|c: char| c == '.' || c == '-' || c.is_whitespace())
        .to_string();
    trimmed.replace("..", "-")
}

fn truncate_stem(stem: &str, max_chars: usize) -> String {
    let truncated: String = stem.chars().take(max_chars).collect();
    truncated
        .trim_matches(|c: char| c == '.' || c == '-' || c.is_whitespace())
        .to_string()
}

fn split_device_base(stem: &str) -> Option<(&str, &str)> {
    match stem.find('.') {
        Some(idx) => Some((&stem[..idx], &stem[idx..])),
        None => Some((stem, "")),
    }
}

fn is_windows_reserved_name(name: &str) -> bool {
    let upper = name.trim_end_matches(['.', ' ']).to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Creates per-user Desktop and/or Start Menu `.lnk` shortcuts pointing directly to
/// `fictil-launcher.exe --app <app_id>` with explicit `PKEY_AppUserModel_ID`.
pub fn create_app_shortcuts(
    req: &ShortcutRequest,
    roots: &ShortcutRoots,
) -> Result<Vec<PathBuf>, HostError> {
    validate_app_id(&req.app_id).map_err(|e| HostError::InvalidAppId(e.to_string()))?;

    let args = format!("--app {}", req.app_id);
    let aumid = app_aumid(&req.app_id);
    let stem = sanitize_shortcut_stem(&req.app_name, &req.app_id);
    let description = {
        let trimmed = req.app_name.trim();
        if trimmed.is_empty() {
            req.app_id.clone()
        } else {
            trimmed.to_string()
        }
    };

    let mut targets = Vec::new();
    if req.options.create_desktop {
        let dir = roots
            .desktop_dir
            .as_deref()
            .ok_or_else(|| HostError::Shortcut("desktop shortcut root is not configured".into()))?;
        targets.push(dir.to_path_buf());
    }
    if req.options.create_start_menu {
        let dir = roots.start_menu_app_dir.as_deref().ok_or_else(|| {
            HostError::Shortcut("start menu shortcut root is not configured".into())
        })?;
        targets.push(dir.to_path_buf());
    }

    let mut created = Vec::new();
    let mut newly_created = Vec::new();
    let result: Result<Vec<PathBuf>, HostError> = (|| {
        for dir in targets {
            if let Ok(meta) = fs::symlink_metadata(&dir) {
                if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                    return Err(HostError::PathEscape(dir));
                }
            } else {
                fs::create_dir_all(&dir)?;
            }

            let lnk_path = resolve_shortcut_target_path(&dir, &stem, &req.app_id, &args)?;
            let existed_before = fs::symlink_metadata(&lnk_path).is_ok();
            let working_dir = req
                .launcher_exe
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(&dir);

            write_shortcut_com(
                &lnk_path,
                &req.launcher_exe,
                &args,
                working_dir,
                &req.icon_path,
                &description,
                &aumid,
            )?;
            if !existed_before {
                newly_created.push(lnk_path.clone());
            }
            created.push(lnk_path);
        }
        Ok(created)
    })();

    if result.is_err() && !newly_created.is_empty() {
        let _ = remove_shortcuts(&newly_created, roots);
    }

    result
}

fn resolve_shortcut_target_path(
    dir: &Path,
    stem: &str,
    app_id: &str,
    expected_args: &str,
) -> Result<PathBuf, HostError> {
    let primary = dir.join(format!("{stem}.lnk"));
    if can_reuse_shortcut_path(&primary, expected_args) {
        return Ok(primary);
    }

    let disambiguated = dir.join(format!("{stem} ({app_id}).lnk"));
    if can_reuse_shortcut_path(&disambiguated, expected_args) {
        return Ok(disambiguated);
    }

    Err(HostError::Shortcut(format!(
        "shortcut path collision or unsafe reparse point for app {app_id} in {}",
        dir.display()
    )))
}

fn can_reuse_shortcut_path(path: &Path, expected_args: &str) -> bool {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) || !meta.is_file() {
                return false;
            }
            read_shortcut_info(path)
                .map(|info| info.arguments.trim() == expected_args)
                .unwrap_or(false)
        }
    }
}

fn write_shortcut_com(
    lnk_path: &Path,
    target_exe: &Path,
    arguments: &str,
    working_dir: &Path,
    icon_path: &Path,
    description: &str,
    aumid: &str,
) -> Result<(), HostError> {
    let _com = ComStaGuard::init()?;

    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(target_exe.as_os_str()))?;
        link.SetArguments(&HSTRING::from(arguments))?;
        link.SetWorkingDirectory(&HSTRING::from(working_dir.as_os_str()))?;
        link.SetIconLocation(&HSTRING::from(icon_path.as_os_str()), 0)?;
        link.SetDescription(&HSTRING::from(description))?;

        let prop_store: IPropertyStore = link.cast()?;
        let propvar = PROPVARIANT::from(aumid);
        prop_store.SetValue(&PKEY_AppUserModel_ID, &propvar)?;
        prop_store.Commit()?;

        let persist: IPersistFile = link.cast()?;
        persist.Save(&HSTRING::from(lnk_path.as_os_str()), true)?;
    }

    Ok(())
}

/// Reads metadata and `PKEY_AppUserModel_ID` from an existing `.lnk` file.
pub fn read_shortcut_info(lnk_path: &Path) -> Result<ShortcutMetadata, HostError> {
    let meta = fs::symlink_metadata(lnk_path)?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err(HostError::PathEscape(lnk_path.to_path_buf()));
    }

    let _com = ComStaGuard::init()?;

    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let persist: IPersistFile = link.cast()?;
        persist.Load(&HSTRING::from(lnk_path.as_os_str()), STGM_READ)?;

        let mut path_buf = vec![0u16; SHORTCUT_BUFFER_LEN];
        link.GetPath(&mut path_buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;

        let mut args_buf = vec![0u16; SHORTCUT_BUFFER_LEN];
        link.GetArguments(&mut args_buf)?;

        let mut wd_buf = vec![0u16; SHORTCUT_BUFFER_LEN];
        link.GetWorkingDirectory(&mut wd_buf)?;

        let mut icon_buf = vec![0u16; SHORTCUT_BUFFER_LEN];
        let mut icon_index = 0i32;
        link.GetIconLocation(&mut icon_buf, &mut icon_index)?;

        let mut desc_buf = vec![0u16; SHORTCUT_BUFFER_LEN];
        link.GetDescription(&mut desc_buf)?;

        let prop_store: IPropertyStore = link.cast()?;
        let raw_aumid = prop_store.GetValue(&PKEY_AppUserModel_ID)?;
        let aumid = if raw_aumid.is_empty() {
            None
        } else {
            let aumid_str = raw_aumid.to_string();
            (!aumid_str.trim().is_empty()).then_some(aumid_str)
        };

        Ok(ShortcutMetadata {
            target_path: PathBuf::from(utf16_nul_to_string(&path_buf)),
            arguments: utf16_nul_to_string(&args_buf),
            working_dir: PathBuf::from(utf16_nul_to_string(&wd_buf)),
            icon_path: PathBuf::from(utf16_nul_to_string(&icon_buf)),
            description: utf16_nul_to_string(&desc_buf),
            aumid,
        })
    }
}

fn utf16_nul_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Safely removes only regular `.lnk` files strictly located inside `roots`,
/// ignoring symlinks, NTFS junctions, non-`.lnk` files, and external paths.
/// Prunes `roots.start_menu_app_dir` if it becomes empty.
pub fn remove_shortcuts(
    paths: &[PathBuf],
    roots: &ShortcutRoots,
) -> Result<Vec<PathBuf>, HostError> {
    let mut allowed_roots = Vec::new();
    for maybe_root in [
        roots.desktop_dir.as_deref(),
        roots.start_menu_app_dir.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if let Ok(meta) = fs::symlink_metadata(maybe_root) {
            if !is_reparse_or_symlink(&meta) && meta.is_dir() {
                if let Ok(canon) = fs::canonicalize(maybe_root) {
                    allowed_roots.push(canon);
                }
            }
        }
    }

    let mut removed = Vec::new();
    for path in paths {
        if path
            .components()
            .any(|comp| matches!(comp, Component::ParentDir))
        {
            continue;
        }
        if path.file_name().is_none() {
            continue;
        }
        let is_lnk = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        if !is_lnk {
            continue;
        }

        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if is_reparse_or_symlink(&meta) || !meta.is_file() {
            continue;
        }

        let Some(parent) = path.parent() else {
            continue;
        };
        let Ok(parent_meta) = fs::symlink_metadata(parent) else {
            continue;
        };
        if is_reparse_or_symlink(&parent_meta) || !parent_meta.is_dir() {
            continue;
        }
        let Ok(canon_parent) = fs::canonicalize(parent) else {
            continue;
        };
        if !allowed_roots.iter().any(|root| canon_parent == *root) {
            continue;
        }

        if fs::remove_file(path).is_ok() {
            removed.push(path.clone());
        }
    }

    if let Some(sm_dir) = roots.start_menu_app_dir.as_deref() {
        if let Ok(meta) = fs::symlink_metadata(sm_dir) {
            if !is_reparse_or_symlink(&meta) && meta.is_dir() {
                let is_empty = fs::read_dir(sm_dir)
                    .map(|mut entries| entries.next().is_none())
                    .unwrap_or(false);
                if is_empty {
                    let _ = fs::remove_dir(sm_dir);
                }
            }
        }
    }

    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_app_shortcuts_rolls_back_only_newly_created_on_partial_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let desktop_dir = tmp.path().join("Desktop");
        fs::create_dir_all(&desktop_dir).unwrap();
        // Force Start Menu creation to fail with PathEscape because target is a regular file.
        let bad_start_menu = tmp.path().join("StartMenuNotADir");
        fs::write(&bad_start_menu, b"block-dir").unwrap();

        let launcher_exe = tmp.path().join("fictil-launcher.exe");
        let icon_path = tmp.path().join("icon.ico");
        fs::write(&launcher_exe, b"exe").unwrap();
        fs::write(&icon_path, b"ico").unwrap();

        let roots = ShortcutRoots {
            desktop_dir: Some(desktop_dir.clone()),
            start_menu_app_dir: Some(bad_start_menu.clone()),
        };

        // Case 1: Desktop shortcut is brand new; failure on Start Menu must remove it.
        let req = ShortcutRequest {
            app_id: "partial-app".to_string(),
            app_name: "Partial App".to_string(),
            launcher_exe: launcher_exe.clone(),
            icon_path: icon_path.clone(),
            options: ShortcutOptions {
                create_desktop: true,
                create_start_menu: true,
            },
        };
        let err = create_app_shortcuts(&req, &roots).unwrap_err();
        assert!(matches!(err, HostError::PathEscape(_)), "got {err:?}");
        assert!(
            fs::read_dir(&desktop_dir).unwrap().next().is_none(),
            "orphaned desktop shortcut survived partial failure"
        );

        // Case 2: Desktop shortcut already existed; failure on Start Menu must preserve it.
        let desktop_only_req = ShortcutRequest {
            options: ShortcutOptions {
                create_desktop: true,
                create_start_menu: false,
            },
            ..req.clone()
        };
        let existing = create_app_shortcuts(&desktop_only_req, &roots).unwrap();
        assert_eq!(existing.len(), 1);
        assert!(existing[0].is_file());

        let err2 = create_app_shortcuts(&req, &roots).unwrap_err();
        assert!(matches!(err2, HostError::PathEscape(_)), "got {err2:?}");
        assert!(
            existing[0].is_file(),
            "pre-existing desktop shortcut was wrongly deleted on partial failure"
        );
    }
}
