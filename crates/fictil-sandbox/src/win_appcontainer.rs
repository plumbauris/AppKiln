use crate::driver::{
    CommandOutput, CommandSpec, LaunchSpec, OutputLineSink, ProgressSink, RunningSandboxHandle,
    SandboxCapabilities, SandboxContext, SandboxDriver, SandboxError, SandboxHandleId,
};
use crate::env::EnvBuilder;
use crate::job::{
    build_command_line_utf16, build_env_block, inheritable_security_attributes,
    open_inheritable_log_file, open_inheritable_nul_input, post_wm_close_to_pids, to_wide_null,
    JobObjectGuard, OwnedHandle, ProcThreadAttributeListGuard,
};
use crate::port::PortBroker;
use crate::registry::DRIVER_ID_WIN_APPCONTAINER;
use crate::runtime::{RuntimeCatalog, RuntimeKind, RuntimeManager};
use crate::toolchain_manager::resolve_internal_toolchain_program;
use crate::win_userland::{strip_ansi_escapes, WinUserlandSandbox};
use async_trait::async_trait;
use fictil_core::{
    validate_app_id, AppLocalState, FictilRoot, FolderAccessMode, GrantedFolder, NetworkPolicy,
    RuntimeSpec, Settings,
};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::path::{Component, Path, PathBuf};
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use uuid::Uuid;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    LocalFree, SetHandleInformation, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND,
    ERROR_INVALID_PARAMETER, HANDLE, HANDLE_FLAG_INHERIT, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW,
    EXPLICIT_ACCESS_W, GRANT_ACCESS, REVOKE_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID,
    TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows::Win32::Security::{
    CreateWellKnownSid, FreeSid, WinCapabilityInternetClientSid,
    WinCapabilityPrivateNetworkClientServerSid, ACL, DACL_SECURITY_INFORMATION, NO_INHERITANCE,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT, WELL_KNOWN_SID_TYPE,
};
use windows::Win32::Storage::FileSystem::{
    ReadFile, DELETE, FILE_ALL_ACCESS, FILE_DELETE_CHILD, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CreateProcessW, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

pub const APPCONTAINER_PROFILE_PREFIX: &str = "Fictil.App.";
const SE_GROUP_ENABLED: u32 = 0x0000_0004;
const PIPE_READ_CHUNK_BYTES: usize = 4096;
const MAX_CAPTURE_BYTES: usize = 4 * 1024 * 1024;
const READER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppContainerProfileInfo {
    pub profile_name: String,
    pub sid_string: String,
}

/// Owned Windows AppContainer SID allocated by `CreateAppContainerProfile` or
/// `DeriveAppContainerSidFromAppContainerName` and freed via `FreeSid`.
pub(crate) struct OwnedAppContainerSid(PSID);

// SAFETY: A Windows SID buffer is immutable data once allocated; `FreeSid` is thread-safe.
unsafe impl Send for OwnedAppContainerSid {}
unsafe impl Sync for OwnedAppContainerSid {}

impl OwnedAppContainerSid {
    pub(crate) fn as_psid(&self) -> PSID {
        self.0
    }

    pub(crate) fn to_sid_string(&self) -> Result<String, SandboxError> {
        let mut raw_ptr = PWSTR::null();
        // SAFETY: `self.0` is a valid Windows SID; `ConvertSidToStringSidW` allocates via LocalAlloc.
        unsafe {
            ConvertSidToStringSidW(self.0, &mut raw_ptr).map_err(|e| {
                SandboxError::Win32(format!("ConvertSidToStringSidW failed: {e}"))
            })?;
        }
        if raw_ptr.is_null() {
            return Err(SandboxError::Win32(
                "ConvertSidToStringSidW returned null pointer".into(),
            ));
        }
        // SAFETY: `raw_ptr` is null-terminated UTF-16 allocated by Windows and freed immediately below.
        let s = unsafe { raw_ptr.to_string() }
            .map_err(|e| SandboxError::Win32(format!("invalid UTF-16 SID string: {e}")));
        unsafe {
            let _ = LocalFree(HLOCAL(raw_ptr.0.cast::<c_void>()));
        }
        s
    }
}

impl Drop for OwnedAppContainerSid {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: `self.0` was allocated by `CreateAppContainerProfile` or
            // `DeriveAppContainerSidFromAppContainerName`.
            unsafe {
                FreeSid(self.0);
            }
        }
    }
}

/// Heap-backed storage for well-known capability SIDs referenced by `SECURITY_CAPABILITIES`.
struct CapabilitySidPack {
    _sid_buffers: Vec<Vec<u8>>,
    attrs: Vec<SID_AND_ATTRIBUTES>,
}

// SAFETY: `attrs` pointers exclusively reference the owned heap allocations inside
// `_sid_buffers`, which are never mutated or reallocated after construction.
unsafe impl Send for CapabilitySidPack {}

impl CapabilitySidPack {
    fn empty() -> Self {
        Self {
            _sid_buffers: Vec::new(),
            attrs: Vec::new(),
        }
    }

    fn with_well_known(types: &[WELL_KNOWN_SID_TYPE]) -> Result<Self, SandboxError> {
        let mut sid_buffers: Vec<Vec<u8>> = Vec::with_capacity(types.len());
        for &sid_type in types {
            let mut size: u32 = 68;
            let mut buf = vec![0u8; size as usize];
            // SAFETY: `buf` is valid writable storage of `size` bytes.
            let res = unsafe {
                CreateWellKnownSid(
                    sid_type,
                    None,
                    PSID(buf.as_mut_ptr().cast::<c_void>()),
                    &mut size,
                )
            };
            if res.is_err() && size as usize > buf.len() {
                buf.resize(size as usize, 0);
                unsafe {
                    CreateWellKnownSid(
                        sid_type,
                        None,
                        PSID(buf.as_mut_ptr().cast::<c_void>()),
                        &mut size,
                    )
                    .map_err(|e| {
                        SandboxError::Win32(format!("CreateWellKnownSid({sid_type:?}) failed: {e}"))
                    })?;
                }
            } else {
                res.map_err(|e| {
                    SandboxError::Win32(format!("CreateWellKnownSid({sid_type:?}) failed: {e}"))
                })?;
            }
            sid_buffers.push(buf);
        }

        // Now that `sid_buffers` will never reallocate, take stable pointers into each inner Vec.
        let attrs = sid_buffers
            .iter()
            .map(|buf| SID_AND_ATTRIBUTES {
                Sid: PSID(buf.as_ptr().cast_mut().cast::<c_void>()),
                Attributes: SE_GROUP_ENABLED,
            })
            .collect();

        Ok(Self {
            _sid_buffers: sid_buffers,
            attrs,
        })
    }

    fn as_security_capabilities(&mut self, appcontainer_sid: PSID) -> SECURITY_CAPABILITIES {
        SECURITY_CAPABILITIES {
            AppContainerSid: appcontainer_sid,
            Capabilities: if self.attrs.is_empty() {
                null_mut()
            } else {
                self.attrs.as_mut_ptr()
            },
            CapabilityCount: self.attrs.len() as u32,
            Reserved: 0,
        }
    }
}

/// Deterministic Windows AppContainer profile name for a validated Fictil `app_id`.
pub fn appcontainer_profile_name(app_id: &str) -> Result<String, SandboxError> {
    validate_app_id(app_id)
        .map_err(|e| SandboxError::InvalidConfig(format!("invalid app_id for AppContainer: {e}")))?;
    Ok(format!("{APPCONTAINER_PROFILE_PREFIX}{app_id}"))
}

/// Creates (or idempotently derives) the Windows AppContainer profile and SID for `app_id`.
pub(crate) fn ensure_appcontainer_profile(
    app_id: &str,
) -> Result<(AppContainerProfileInfo, OwnedAppContainerSid), SandboxError> {
    let profile_name = appcontainer_profile_name(app_id)?;
    let wide_name = to_wide_null(&profile_name, "appcontainer profile name")?;
    let display = to_wide_null(&format!("Fictil App ({app_id})"), "display name")?;
    let desc = to_wide_null("Fictil L2 AppContainer isolated sandbox", "description")?;

    // SAFETY: All wide strings are null-terminated and live across the Win32 call.
    let sid_res = unsafe {
        CreateAppContainerProfile(
            PCWSTR(wide_name.as_ptr()),
            PCWSTR(display.as_ptr()),
            PCWSTR(desc.as_ptr()),
            None,
        )
    };

    let sid = match sid_res {
        Ok(psid) => OwnedAppContainerSid(psid),
        Err(err) if err.code() == ERROR_ALREADY_EXISTS.to_hresult() => {
            let derived = unsafe { DeriveAppContainerSidFromAppContainerName(PCWSTR(wide_name.as_ptr())) }
                .map_err(|e| {
                    SandboxError::Win32(format!(
                        "DeriveAppContainerSidFromAppContainerName({profile_name}) failed: {e}"
                    ))
                })?;
            OwnedAppContainerSid(derived)
        }
        Err(err) => {
            return Err(SandboxError::Win32(format!(
                "CreateAppContainerProfile({profile_name}) failed: {err}"
            )));
        }
    };

    let sid_string = sid.to_sid_string()?;
    Ok((
        AppContainerProfileInfo {
            profile_name,
            sid_string,
        },
        sid,
    ))
}

/// Derives the deterministic AppContainer SID without creating a new profile.
pub fn derive_appcontainer_sid_string(app_id: &str) -> Result<String, SandboxError> {
    let profile_name = appcontainer_profile_name(app_id)?;
    let wide_name = to_wide_null(&profile_name, "appcontainer profile name")?;
    // SAFETY: `wide_name` is null-terminated UTF-16.
    let psid = unsafe { DeriveAppContainerSidFromAppContainerName(PCWSTR(wide_name.as_ptr())) }
        .map_err(|e| {
            SandboxError::Win32(format!(
                "DeriveAppContainerSidFromAppContainerName({profile_name}) failed: {e}"
            ))
        })?;
    let owned = OwnedAppContainerSid(psid);
    owned.to_sid_string()
}

/// Permanently deletes the AppContainer profile, its virtualized registry hive,
/// and isolated credential store. Idempotent when the profile does not exist.
pub fn delete_appcontainer_profile(app_id: &str) -> Result<(), SandboxError> {
    let profile_name = appcontainer_profile_name(app_id)?;
    let wide_name = to_wide_null(&profile_name, "appcontainer profile name")?;
    // SAFETY: `wide_name` is null-terminated UTF-16.
    match unsafe { DeleteAppContainerProfile(PCWSTR(wide_name.as_ptr())) } {
        Ok(()) => Ok(()),
        Err(err)
            if err.code() == ERROR_FILE_NOT_FOUND.to_hresult()
                || err.code() == ERROR_INVALID_PARAMETER.to_hresult() =>
        {
            Ok(())
        }
        Err(err) => Err(SandboxError::Win32(format!(
            "DeleteAppContainerProfile({profile_name}) failed: {err}"
        ))),
    }
}

/// Validates that `raw_path` is a safe, non-symlink local host directory eligible
/// for user-approved AppContainer folder ACL granting.
pub fn validate_grantable_host_folder(
    root: &FictilRoot,
    raw_path: &str,
) -> Result<PathBuf, SandboxError> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(SandboxError::InvalidConfig(
            "granted folder path must not be empty".into(),
        ));
    }
    if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return Err(SandboxError::InvalidConfig(format!(
            "UNC/network paths cannot be granted to AppContainer: {trimmed:?}"
        )));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(SandboxError::InvalidConfig(format!(
            "granted folder path must be an absolute local directory: {trimmed:?}"
        )));
    }

    let meta = fs::symlink_metadata(path).map_err(|e| {
        SandboxError::InvalidConfig(format!("granted folder is not accessible ({trimmed}): {e}"))
    })?;
    if is_reparse_or_symlink(&meta) {
        return Err(SandboxError::InvalidConfig(format!(
            "granted folder must not be a symlink or NTFS reparse point: {trimmed:?}"
        )));
    }
    if !meta.is_dir() {
        return Err(SandboxError::InvalidConfig(format!(
            "granted folder path must be a directory: {trimmed:?}"
        )));
    }

    // Reject drive roots (e.g. `C:\`, `D:\`) so apps can never be given an entire drive.
    let normal_count = path
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    if normal_count == 0 {
        return Err(SandboxError::InvalidConfig(format!(
            "granting an entire drive root is forbidden: {trimmed:?}"
        )));
    }

    let canon = fs::canonicalize(path).map_err(|e| {
        SandboxError::InvalidConfig(format!("failed to canonicalize granted folder: {e}"))
    })?;
    let canon_key = normalize_win_path_key(&canon);

    // Block sensitive OS roots & critical directories.
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut blocked_prefixes: Vec<String> = vec![normalize_win_path_key(Path::new(&system_root))];
    for env_key in [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        if let Ok(val) = std::env::var(env_key) {
            if !val.trim().is_empty() {
                blocked_prefixes.push(normalize_win_path_key(Path::new(&val)));
            }
        }
    }
    // Block Fictil's own root, config (secrets.dpapi), and sandboxes root.
    if let Ok(canon_root) = fs::canonicalize(root.root()) {
        let root_key = normalize_win_path_key(&canon_root);
        if canon_key == root_key
            || path_is_same_or_under(&canon_key, &format!("{root_key}\\config"))
            || canon_key == format!("{root_key}\\sandboxes")
        {
            return Err(SandboxError::InvalidConfig(format!(
                "granting Fictil internal metadata directory is forbidden: {trimmed:?}"
            )));
        }
    }

    // Block %USERPROFILE% root itself and sensitive credential dot-directories inside it,
    // while still permitting specific user subfolders (e.g. Documents\Notes or temp test folders).
    if let Ok(user_profile) = std::env::var("USERPROFILE") {
        let up_path = Path::new(&user_profile);
        let up_key = normalize_win_path_key(up_path);
        if canon_key == up_key {
            return Err(SandboxError::InvalidConfig(format!(
                "granting the entire user profile root is forbidden; select a specific subfolder: {trimmed:?}"
            )));
        }
        for sensitive in [".ssh", ".aws", ".gnupg", ".kube", ".azure", ".docker", ".gitconfig"] {
            blocked_prefixes.push(format!("{up_key}\\{sensitive}"));
        }
    }

    // Allow %LOCALAPPDATA%\Temp\... (standard temp dir used by tests and user exports),
    // while keeping %APPDATA% / %LOCALAPPDATA% (browser profiles, Fictil bootstrap, credentials) blocked.
    let temp_key = fs::canonicalize(std::env::temp_dir())
        .ok()
        .map(|p| normalize_win_path_key(&p));
    let is_inside_temp = temp_key
        .as_deref()
        .is_some_and(|tk| canon_key != tk && path_is_same_or_under(&canon_key, tk));

    if !is_inside_temp {
        for prefix in &blocked_prefixes {
            if path_is_same_or_under(&canon_key, prefix) {
                return Err(SandboxError::InvalidConfig(format!(
                    "granting protected system or credential directory is forbidden: {trimmed:?}"
                )));
            }
        }
    }

    Ok(strip_verbatim_prefix(&canon))
}

/// Validates that `raw_path` is a safe, non-symlink regular local host file eligible
/// for an ephemeral single-file AppContainer ACL grant (e.g. Pill drag-drop trigger).
/// Blocks UNC paths, symlinks/reparse points, sensitive OS/credential roots, Fictil
/// metadata, and sensitive secret/key filenames (`.env`, `*.dpapi`, `*.pem`, `*.key`).
pub fn validate_grantable_host_file(
    root: &FictilRoot,
    raw_path: &str,
) -> Result<PathBuf, SandboxError> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(SandboxError::InvalidConfig(
            "granted file path must not be empty".into(),
        ));
    }
    if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return Err(SandboxError::InvalidConfig(format!(
            "UNC/network file paths cannot be granted to AppContainer: {trimmed:?}"
        )));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(SandboxError::InvalidConfig(format!(
            "granted file path must be an absolute local file: {trimmed:?}"
        )));
    }

    let meta = fs::symlink_metadata(path).map_err(|e| {
        SandboxError::InvalidConfig(format!("granted file is not accessible ({trimmed}): {e}"))
    })?;
    if is_reparse_or_symlink(&meta) {
        return Err(SandboxError::InvalidConfig(format!(
            "granted file must not be a symlink or NTFS reparse point: {trimmed:?}"
        )));
    }
    if !meta.is_file() {
        return Err(SandboxError::InvalidConfig(format!(
            "granted file path must be a regular file: {trimmed:?}"
        )));
    }

    let parent = path.parent().ok_or_else(|| {
        SandboxError::InvalidConfig(format!("granted file has no parent directory: {trimmed:?}"))
    })?;
    let parent_meta = fs::symlink_metadata(parent).map_err(|e| {
        SandboxError::InvalidConfig(format!("granted file parent is not accessible: {e}"))
    })?;
    if is_reparse_or_symlink(&parent_meta) {
        return Err(SandboxError::InvalidConfig(format!(
            "granted file parent must not be a symlink or reparse point: {trimmed:?}"
        )));
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .trim_end_matches(|c: char| c == ' ' || c == '.')
        .to_ascii_lowercase();
    let is_secret_file = file_name == ".env"
        || (file_name.starts_with(".env.")
            && !matches!(
                file_name.as_str(),
                ".env.example" | ".env.template" | ".env.sample"
            ))
        || file_name == "secrets.dpapi"
        || file_name.ends_with(".dpapi")
        || file_name.ends_with(".pem")
        || file_name.ends_with(".key")
        || file_name.ends_with(".pfx")
        || file_name.ends_with(".p12")
        || matches!(
            file_name.as_str(),
            "id_rsa" | "id_ed25519" | "id_ecdsa" | "cookies" | "login data" | "web data"
        );
    if is_secret_file {
        return Err(SandboxError::InvalidConfig(format!(
            "granting secret, credential, or private key file is forbidden: {trimmed:?}"
        )));
    }

    let canon = fs::canonicalize(path).map_err(|e| {
        SandboxError::InvalidConfig(format!("failed to canonicalize granted file: {e}"))
    })?;
    let canon_key = normalize_win_path_key(&canon);

    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let mut blocked_prefixes: Vec<String> = vec![normalize_win_path_key(Path::new(&system_root))];
    for env_key in [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        if let Ok(val) = std::env::var(env_key) {
            if !val.trim().is_empty() {
                blocked_prefixes.push(normalize_win_path_key(Path::new(&val)));
            }
        }
    }
    if let Ok(canon_root) = fs::canonicalize(root.root()) {
        let root_key = normalize_win_path_key(&canon_root);
        if path_is_same_or_under(&canon_key, &format!("{root_key}\\config"))
            || path_is_same_or_under(&canon_key, &format!("{root_key}\\sandboxes"))
        {
            return Err(SandboxError::InvalidConfig(format!(
                "granting Fictil internal config or sandbox file is forbidden: {trimmed:?}"
            )));
        }
    }
    if let Ok(user_profile) = std::env::var("USERPROFILE") {
        let up_key = normalize_win_path_key(Path::new(&user_profile));
        for sensitive in [".ssh", ".aws", ".gnupg", ".kube", ".azure", ".docker", ".gitconfig"] {
            blocked_prefixes.push(format!("{up_key}\\{sensitive}"));
        }
    }

    let temp_key = fs::canonicalize(std::env::temp_dir())
        .ok()
        .map(|p| normalize_win_path_key(&p));
    let is_inside_temp = temp_key
        .as_deref()
        .is_some_and(|tk| path_is_same_or_under(&canon_key, tk));

    if !is_inside_temp {
        for prefix in &blocked_prefixes {
            if path_is_same_or_under(&canon_key, prefix) {
                return Err(SandboxError::InvalidConfig(format!(
                    "granting file inside protected system or credential directory is forbidden: {trimmed:?}"
                )));
            }
        }
    }

    Ok(strip_verbatim_prefix(&canon))
}

/// Validates `raw_path` and grants an ephemeral single-file NTFS ACE to `app_id`'s
/// AppContainer SID (without exposing sibling files in the parent folder).
pub fn grant_ephemeral_single_file_acl(
    root: &FictilRoot,
    app_id: &str,
    raw_path: &str,
    mode: FolderAccessMode,
) -> Result<PathBuf, SandboxError> {
    let safe_path = validate_grantable_host_file(root, raw_path)?;
    let (_, sid) = ensure_appcontainer_profile(app_id)?;
    let _ = revoke_path_acl(&safe_path, sid.as_psid());
    grant_path_acl(&safe_path, sid.as_psid(), mode, false)?;
    Ok(safe_path)
}

/// Revokes an ephemeral single-file NTFS ACE from `app_id`'s AppContainer SID.
pub fn revoke_ephemeral_single_file_acl(app_id: &str, path: &Path) -> Result<(), SandboxError> {
    let profile_name = appcontainer_profile_name(app_id)?;
    let wide_name = to_wide_null(&profile_name, "appcontainer profile name")?;
    let Ok(psid) = (unsafe { DeriveAppContainerSidFromAppContainerName(PCWSTR(wide_name.as_ptr())) })
    else {
        return Ok(());
    };
    let owned = OwnedAppContainerSid(psid);
    revoke_path_acl(path, owned.as_psid())
}

/// Applies an inheritable NTFS DACL ACE granting `sid` access to `path`.
pub(crate) fn grant_path_acl(
    path: &Path,
    sid: PSID,
    mode: FolderAccessMode,
    full_sandbox: bool,
) -> Result<(), SandboxError> {
    let access_mask = if full_sandbox {
        FILE_ALL_ACCESS.0
    } else {
        match mode {
            FolderAccessMode::ReadOnly => FILE_GENERIC_READ.0 | FILE_GENERIC_EXECUTE.0,
            FolderAccessMode::ReadWrite => {
                FILE_GENERIC_READ.0
                    | FILE_GENERIC_WRITE.0
                    | FILE_GENERIC_EXECUTE.0
                    | DELETE.0
                    | FILE_DELETE_CHILD.0
            }
        }
    };
    modify_path_dacl(path, sid, GRANT_ACCESS, access_mask)
}

/// Removes all NTFS DACL ACEs matching `sid` from `path` without touching other ACEs.
pub(crate) fn revoke_path_acl(path: &Path, sid: PSID) -> Result<(), SandboxError> {
    if !path.exists() {
        return Ok(());
    }
    modify_path_dacl(path, sid, REVOKE_ACCESS, 0)
}

fn modify_path_dacl(
    path: &Path,
    sid: PSID,
    access_mode: windows::Win32::Security::Authorization::ACCESS_MODE,
    access_permissions: u32,
) -> Result<(), SandboxError> {
    let mut wide_path = to_wide_null(&path.to_string_lossy(), "acl path")?;
    let mut old_dacl: *mut ACL = null_mut();
    let mut sec_desc = PSECURITY_DESCRIPTOR::default();

    // SAFETY: `wide_path` is null-terminated UTF-16; `sec_desc` is freed via `LocalFree` below.
    let get_err = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(wide_path.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut old_dacl),
            None,
            &mut sec_desc,
        )
    };
    if get_err.0 != 0 {
        return Err(SandboxError::Win32(format!(
            "GetNamedSecurityInfoW({}) failed: Win32 error {}",
            path.display(),
            get_err.0
        )));
    }

    let inheritance = if path.is_dir() {
        SUB_CONTAINERS_AND_OBJECTS_INHERIT
    } else {
        NO_INHERITANCE
    };
    let ea = EXPLICIT_ACCESS_W {
        grfAccessPermissions: access_permissions,
        grfAccessMode: access_mode,
        grfInheritance: inheritance,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: Default::default(),
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: PWSTR(sid.0.cast::<u16>()),
        },
    };

    let mut new_dacl: *mut ACL = null_mut();
    // SAFETY: `ea` references valid `sid`, `old_dacl` is owned by `sec_desc`.
    let acl_err = unsafe { SetEntriesInAclW(Some(&[ea]), Some(old_dacl), &mut new_dacl) };
    if acl_err.0 != 0 {
        unsafe {
            if !sec_desc.0.is_null() {
                let _ = LocalFree(HLOCAL(sec_desc.0));
            }
        }
        return Err(SandboxError::Win32(format!(
            "SetEntriesInAclW({}) failed: Win32 error {}",
            path.display(),
            acl_err.0
        )));
    }

    // SAFETY: `wide_path` is writable UTF-16 and `new_dacl` was allocated by `SetEntriesInAclW`.
    let set_err = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(wide_path.as_mut_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(new_dacl),
            None,
        )
    };

    unsafe {
        if !new_dacl.is_null() {
            let _ = LocalFree(HLOCAL(new_dacl.cast::<c_void>()));
        }
        if !sec_desc.0.is_null() {
            let _ = LocalFree(HLOCAL(sec_desc.0));
        }
    }

    if set_err.0 != 0 {
        return Err(SandboxError::Win32(format!(
            "SetNamedSecurityInfoW({}) failed: Win32 error {}",
            path.display(),
            set_err.0
        )));
    }

    Ok(())
}

/// Real Windows L2 AppContainer sandbox driver (`id = "win-appcontainer"`).
///
/// Isolates app processes under a per-app low-privilege Windows AppContainer SID
/// with explicit NTFS DACL grants on `<sandbox>/`, read-only grants on managed
/// `<FictilRoot>/{runtimes,store,shims}/`, and user-approved folder grants.
pub struct WinAppContainerSandbox {
    root: FictilRoot,
    settings: Arc<RwLock<Settings>>,
    runtime_manager: RuntimeManager,
    active_jobs: Arc<Mutex<HashMap<SandboxHandleId, JobObjectGuard>>>,
    handle_app_ids: Arc<Mutex<HashMap<SandboxHandleId, String>>>,
    tracked_grants: Arc<Mutex<HashMap<String, Vec<PathBuf>>>>,
    ephemeral_file_grants: Arc<Mutex<HashMap<String, Vec<PathBuf>>>>,
}

impl WinAppContainerSandbox {
    pub fn new(root: FictilRoot, settings: Settings) -> Self {
        Self::with_catalog(root, settings, RuntimeCatalog::default_windows_x64())
    }

    pub fn with_catalog(root: FictilRoot, settings: Settings, catalog: RuntimeCatalog) -> Self {
        let runtime_manager = RuntimeManager::new(root.clone(), catalog);
        Self {
            root,
            settings: Arc::new(RwLock::new(settings)),
            runtime_manager,
            active_jobs: Arc::new(Mutex::new(HashMap::new())),
            handle_app_ids: Arc::new(Mutex::new(HashMap::new())),
            tracked_grants: Arc::new(Mutex::new(HashMap::new())),
            ephemeral_file_grants: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn cleanup_ephemeral_grants_for_app(&self, app_id: &str) {
        let paths = self
            .ephemeral_file_grants
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(app_id)
            .unwrap_or_default();
        for path in paths {
            let _ = revoke_ephemeral_single_file_acl(app_id, &path);
        }
    }

    pub fn current_settings(&self) -> Settings {
        self.settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Ensures the AppContainer profile exists and applies base sandbox & runtime ACLs.
    /// Returns the AppContainer profile info including its canonical SID string.
    pub fn ensure_profile_and_base_acls(
        &self,
        app_id: &str,
        sandbox_dir: &Path,
    ) -> Result<AppContainerProfileInfo, SandboxError> {
        ensure_sandbox_dirs(sandbox_dir)?;
        let (info, sid) = ensure_appcontainer_profile(app_id)?;

        // Sandbox gets full read/write/delete so the app can run freely inside its own clay jar.
        grant_path_acl(sandbox_dir, sid.as_psid(), FolderAccessMode::ReadWrite, true)?;

        // Managed runtimes, package store, and shims get read-only + execute access.
        for ro_dir in [
            self.root.runtimes_dir(),
            self.root.store_dir(),
            self.root.shims_dir(),
        ] {
            if ro_dir.is_dir() {
                grant_path_acl(&ro_dir, sid.as_psid(), FolderAccessMode::ReadOnly, false)?;
            }
        }

        // Persist the derived SID into `<sandbox>/.fictil/local-state.json` if present/writable.
        if let Ok(state_path) = self.root.try_app_local_state_path(app_id) {
            if let Ok(mut local_state) = AppLocalState::load_or_default(&state_path) {
                if local_state.appcontainer_sid.as_deref() != Some(info.sid_string.as_str()) {
                    local_state.appcontainer_sid = Some(info.sid_string.clone());
                    let _ = local_state.save(&state_path);
                }
            }
        }

        Ok(info)
    }

    fn resolve_program(&self, program: &Path, cwd: &Path) -> PathBuf {
        if !program.is_absolute() && program.components().count() > 1 {
            let candidate = cwd.join(program);
            if candidate.is_file() {
                return candidate;
            }
        }
        if program.components().count() == 1 {
            let raw = program.to_string_lossy();
            let stem = raw
                .strip_suffix(".exe")
                .or_else(|| raw.strip_suffix(".EXE"))
                .unwrap_or(&raw)
                .to_ascii_lowercase();
            let kind = match stem.as_str() {
                "uv" => Some(RuntimeKind::Uv),
                "node" => Some(RuntimeKind::Node),
                "pnpm" => Some(RuntimeKind::Pnpm),
                "git" => Some(RuntimeKind::MinGit),
                _ => None,
            };
            if let Some(kind) = kind {
                if let Some(resolved) = self.runtime_manager.resolve_installed(kind) {
                    return resolved;
                }
            }
            if let Some(resolved) = resolve_internal_toolchain_program(&self.root, &stem) {
                return resolved;
            }
            let local_in_cwd = cwd.join(program);
            if local_in_cwd.is_file() {
                return local_in_cwd;
            }
        }
        program.to_path_buf()
    }

    fn effective_network_policy(&self, ctx: &SandboxContext) -> NetworkPolicy {
        if let Ok(state_path) = self.root.try_app_local_state_path(&ctx.app_id) {
            if let Ok(local_state) = AppLocalState::load_or_default(&state_path) {
                if let Some(override_perms) = local_state.permissions_override {
                    return override_perms.network_policy;
                }
            }
        }
        ctx.manifest
            .declared_permissions
            .as_ref()
            .map(|p| p.network_policy)
            .unwrap_or(NetworkPolicy::Offline)
    }

    fn build_capabilities_for_run(
        &self,
        ctx: &SandboxContext,
        needs_loopback: bool,
    ) -> Result<CapabilitySidPack, SandboxError> {
        let policy = self.effective_network_policy(ctx);
        if policy == NetworkPolicy::Offline && !needs_loopback {
            // Zero capabilities: Windows kernel enforces absolute offline isolation
            // with zero administrator privileges needed.
            return Ok(CapabilitySidPack::empty());
        }
        // When networking or loopback-to-gateway is needed, grant internet + private
        // network capabilities so traffic reaches WFP / FictilGuard, which enforces
        // strict loopback-only or gateway-only filtering.
        CapabilitySidPack::with_well_known(&[
            WinCapabilityInternetClientSid,
            WinCapabilityPrivateNetworkClientServerSid,
        ])
    }
}

#[async_trait]
impl SandboxDriver for WinAppContainerSandbox {
    fn id(&self) -> &'static str {
        DRIVER_ID_WIN_APPCONTAINER
    }

    fn capabilities(&self) -> SandboxCapabilities {
        SandboxCapabilities {
            supports_hardlinks: true,
            supports_job_objects: true,
            supports_loopback_isolation: true,
            supports_gui_windows: true,
        }
    }

    async fn ensure_runtimes(
        &self,
        spec: &RuntimeSpec,
        progress: Option<ProgressSink>,
    ) -> Result<(), SandboxError> {
        let helper = WinUserlandSandbox::new(self.root.clone(), self.current_settings());
        helper.ensure_runtimes(spec, progress).await
    }

    async fn prepare_sandbox(&self, ctx: &SandboxContext) -> Result<(), SandboxError> {
        let _ = self.ensure_profile_and_base_acls(&ctx.app_id, &ctx.sandbox_dir)?;
        // Re-apply any previously persisted folder grants in local-state.json.
        if let Ok(state_path) = self.root.try_app_local_state_path(&ctx.app_id) {
            if let Ok(local_state) = AppLocalState::load_or_default(&state_path) {
                if !local_state.granted_folders.is_empty() {
                    self.apply_folder_grants(&ctx.app_id, &local_state.granted_folders)
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn destroy_sandbox(&self, app_id: &str) -> Result<(), SandboxError> {
        let mut to_revoke: Vec<PathBuf> = {
            self.tracked_grants
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(app_id)
                .unwrap_or_default()
        };
        if let Ok(state_path) = self.root.try_app_local_state_path(app_id) {
            if let Ok(local_state) = AppLocalState::load_or_default(&state_path) {
                for grant in local_state.granted_folders {
                    to_revoke.push(PathBuf::from(grant.path));
                }
            }
        }
        if !to_revoke.is_empty() {
            if let Ok(profile_name) = appcontainer_profile_name(app_id) {
                if let Ok(wide_name) = to_wide_null(&profile_name, "appcontainer profile name") {
                    if let Ok(psid) = unsafe {
                        DeriveAppContainerSidFromAppContainerName(PCWSTR(wide_name.as_ptr()))
                    } {
                        let owned = OwnedAppContainerSid(psid);
                        for path in to_revoke {
                            let _ = revoke_path_acl(&path, owned.as_psid());
                        }
                    }
                }
            }
        }
        self.cleanup_ephemeral_grants_for_app(app_id);
        delete_appcontainer_profile(app_id)
    }

    async fn grant_ephemeral_file(
        &self,
        app_id: &str,
        path: &Path,
        mode: FolderAccessMode,
    ) -> Result<PathBuf, SandboxError> {
        let safe_path =
            grant_ephemeral_single_file_acl(&self.root, app_id, &path.to_string_lossy(), mode)?;
        let key = normalize_win_path_key(&safe_path);
        let mut map = self
            .ephemeral_file_grants
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let list = map.entry(app_id.to_string()).or_default();
        if !list.iter().any(|p| normalize_win_path_key(p) == key) {
            list.push(safe_path.clone());
        }
        Ok(safe_path)
    }

    async fn revoke_ephemeral_files(&self, app_id: &str) -> Result<(), SandboxError> {
        self.cleanup_ephemeral_grants_for_app(app_id);
        Ok(())
    }

    async fn apply_folder_grants(
        &self,
        app_id: &str,
        grants: &[GrantedFolder],
    ) -> Result<(), SandboxError> {
        let (_, sid) = ensure_appcontainer_profile(app_id)?;

        let mut validated: Vec<(PathBuf, FolderAccessMode)> = Vec::with_capacity(grants.len());
        let mut next_keys: HashSet<String> = HashSet::with_capacity(grants.len());
        for grant in grants {
            let safe_path = validate_grantable_host_folder(&self.root, &grant.path)?;
            next_keys.insert(normalize_win_path_key(&safe_path));
            validated.push((safe_path, grant.mode));
        }

        // Collect previously granted folders from both memory and persisted local-state.
        let mut previous: Vec<PathBuf> = {
            self.tracked_grants
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(app_id)
                .cloned()
                .unwrap_or_default()
        };
        if let Ok(state_path) = self.root.try_app_local_state_path(app_id) {
            if let Ok(local_state) = AppLocalState::load_or_default(&state_path) {
                for g in local_state.granted_folders {
                    previous.push(PathBuf::from(g.path));
                }
            }
        }

        // Revoke any folder that was previously granted and is no longer in `grants`.
        for old_path in previous {
            let old_key = normalize_win_path_key(&old_path);
            if !next_keys.contains(&old_key) {
                let _ = revoke_path_acl(&old_path, sid.as_psid());
            }
        }

        // Apply current grants (revoking first so downgrading ReadWrite -> ReadOnly removes write bits!).
        for (path, mode) in &validated {
            let _ = revoke_path_acl(path, sid.as_psid());
            grant_path_acl(path, sid.as_psid(), *mode, false)?;
        }

        let tracked_paths: Vec<PathBuf> = validated.into_iter().map(|(p, _)| p).collect();
        self.tracked_grants
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(app_id.to_string(), tracked_paths);

        Ok(())
    }

    async fn exec_command(
        &self,
        ctx: &SandboxContext,
        cmd: CommandSpec,
    ) -> Result<CommandOutput, SandboxError> {
        self.exec_command_streaming(ctx, cmd, None).await
    }

    async fn exec_command_streaming(
        &self,
        ctx: &SandboxContext,
        cmd: CommandSpec,
        on_line: Option<OutputLineSink>,
    ) -> Result<CommandOutput, SandboxError> {
        self.prepare_sandbox(ctx).await?;
        let (_, sid) = ensure_appcontainer_profile(&ctx.app_id)?;
        let mut cap_pack = self.build_capabilities_for_run(ctx, false)?;

        let mut merged_extra = ctx.extra_env.clone();
        merged_extra.extend(cmd.env);
        let env = EnvBuilder::build(&self.root, &ctx.sandbox_dir, &ctx.settings, &merged_extra);
        let program = self.resolve_program(&cmd.program, &cmd.cwd);
        let cwd = cmd.cwd.clone();
        let args = cmd.args.clone();
        let hide_window = cmd.hide_window;
        let cmd_timeout = cmd.timeout;

        tokio::task::spawn_blocking(move || {
            exec_in_appcontainer_blocking(
                sid.as_psid(),
                &mut cap_pack,
                &program,
                &args,
                &cwd,
                &env,
                hide_window,
                cmd_timeout,
                on_line,
            )
        })
        .await
        .map_err(|e| SandboxError::ProcessSpawn(format!("AppContainer exec task failed: {e}")))?
    }

    async fn launch_app(
        &self,
        ctx: &SandboxContext,
        launch_spec: &LaunchSpec,
    ) -> Result<RunningSandboxHandle, SandboxError> {
        self.prepare_sandbox(ctx).await?;
        let (_, sid) = ensure_appcontainer_profile(&ctx.app_id)?;

        let port = if launch_spec.allocate_port {
            Some(PortBroker::allocate_loopback_port()?)
        } else {
            None
        };

        let mut merged_extra = ctx.extra_env.clone();
        merged_extra.extend(launch_spec.env.clone());
        let mut resolved_args = launch_spec.args.clone();

        if let Some(p) = port {
            let port_str = p.to_string();
            for arg in &mut resolved_args {
                if arg.contains("{{PORT}}") {
                    *arg = arg.replace("{{PORT}}", &port_str);
                }
            }
            for val in merged_extra.values_mut() {
                if val.contains("{{PORT}}") {
                    *val = val.replace("{{PORT}}", &port_str);
                }
            }
            if !merged_extra.keys().any(|k| k.eq_ignore_ascii_case("PORT")) {
                merged_extra.insert("PORT".into(), port_str);
            }
        }

        let env = EnvBuilder::build(&self.root, &ctx.sandbox_dir, &ctx.settings, &merged_extra);
        let program = self.resolve_program(&launch_spec.program, &launch_spec.cwd);
        let mut cap_pack = self.build_capabilities_for_run(ctx, port.is_some())?;

        let job = JobObjectGuard::create()?;
        let child = spawn_appcontainer_child(
            &job,
            sid.as_psid(),
            &mut cap_pack,
            &program,
            &resolved_args,
            &launch_spec.cwd,
            &env,
            launch_spec.hide_window,
            launch_spec.log_file.as_deref(),
        )?;

        let handle_id = SandboxHandleId(format!("ac-{}-{}", ctx.app_id, Uuid::new_v4()));
        self.active_jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(handle_id.clone(), job);
        self.handle_app_ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(handle_id.clone(), ctx.app_id.clone());

        Ok(RunningSandboxHandle {
            id: handle_id,
            root_pid: child.pid,
            port,
        })
    }

    async fn list_pids(&self, handle_id: &SandboxHandleId) -> Result<Vec<u32>, SandboxError> {
        let jobs = self
            .active_jobs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let job = jobs
            .get(handle_id)
            .ok_or_else(|| SandboxError::NotFound(handle_id.to_string()))?;
        job.list_pids()
    }

    async fn terminate_tree(&self, handle_id: &SandboxHandleId) -> Result<(), SandboxError> {
        let job = {
            let mut jobs = self
                .active_jobs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            jobs.remove(handle_id)
                .ok_or_else(|| SandboxError::NotFound(handle_id.to_string()))?
        };
        let app_id = self
            .handle_app_ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(handle_id);
        let res = job.terminate_tree();
        if let Some(aid) = app_id {
            let still_active = self
                .handle_app_ids
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .values()
                .any(|v| v == &aid);
            if !still_active {
                self.cleanup_ephemeral_grants_for_app(&aid);
            }
        }
        res
    }

    async fn graceful_stop(
        &self,
        handle_id: &SandboxHandleId,
        timeout_budget: Duration,
    ) -> Result<(), SandboxError> {
        if !timeout_budget.is_zero() {
            let pids = self.list_pids(handle_id).await?;
            if pids.is_empty() {
                let mut jobs = self
                    .active_jobs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                jobs.remove(handle_id);
                if let Some(aid) = self
                    .handle_app_ids
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(handle_id)
                {
                    self.cleanup_ephemeral_grants_for_app(&aid);
                }
                return Ok(());
            }
            let posted = post_wm_close_to_pids(&pids);
            if posted > 0 {
                let deadline = tokio::time::Instant::now() + timeout_budget;
                loop {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    match self.list_pids(handle_id).await {
                        Ok(remaining) if remaining.is_empty() => {
                            let mut jobs = self
                                .active_jobs
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            jobs.remove(handle_id);
                            if let Some(aid) = self
                                .handle_app_ids
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .remove(handle_id)
                            {
                                self.cleanup_ephemeral_grants_for_app(&aid);
                            }
                            return Ok(());
                        }
                        Err(SandboxError::NotFound(_)) => return Ok(()),
                        _ => {}
                    }
                    if tokio::time::Instant::now() >= deadline {
                        break;
                    }
                }
            }
        }
        self.terminate_tree(handle_id).await
    }

    fn update_settings(&self, next: Settings) {
        *self
            .settings
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = next;
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_appcontainer_child(
    job: &JobObjectGuard,
    appcontainer_sid: PSID,
    cap_pack: &mut CapabilitySidPack,
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &HashMap<String, String>,
    hide_window: bool,
    log_file: Option<&Path>,
) -> Result<crate::job::SpawnedChild, SandboxError> {
    let mut cmd_line = build_command_line_utf16(program, args)?;
    let env_block = if env.is_empty() {
        None
    } else {
        Some(build_env_block(env)?)
    };
    let cwd_utf16 = if cwd.as_os_str().is_empty() {
        None
    } else {
        Some(to_wide_null(&cwd.to_string_lossy(), "cwd")?)
    };

    let mut flags = CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT;
    if hide_window {
        flags |= CREATE_NO_WINDOW;
    }
    if env_block.is_some() {
        flags |= CREATE_UNICODE_ENVIRONMENT;
    }

    let env_ptr = env_block
        .as_ref()
        .map(|buf| buf.as_ptr().cast::<c_void>())
        .unwrap_or(null_mut());
    let cwd_ptr = cwd_utf16
        .as_ref()
        .map(|buf| PCWSTR(buf.as_ptr()))
        .unwrap_or(PCWSTR::null());

    let sec_caps = cap_pack.as_security_capabilities(appcontainer_sid);
    let mut pi = PROCESS_INFORMATION::default();

    if let Some(log_path) = log_file {
        if let Some(parent) = log_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let log_handle = open_inheritable_log_file(log_path)?;
        let nul_handle = open_inheritable_nul_input()?;
        let inherit_handles = [nul_handle.0, log_handle.0];
        let mut attr_list = ProcThreadAttributeListGuard::new(2)?;
        attr_list.set_security_capabilities(&sec_caps)?;
        attr_list.set_handle_list(&inherit_handles)?;

        let mut si_ex = STARTUPINFOEXW::default();
        si_ex.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        si_ex.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si_ex.StartupInfo.hStdInput = nul_handle.0;
        si_ex.StartupInfo.hStdOutput = log_handle.0;
        si_ex.StartupInfo.hStdError = log_handle.0;
        si_ex.lpAttributeList = attr_list.list;

        let create_res = unsafe {
            CreateProcessW(
                PCWSTR::null(),
                PWSTR(cmd_line.as_mut_ptr()),
                None,
                None,
                true,
                flags,
                Some(env_ptr),
                cwd_ptr,
                &si_ex.StartupInfo,
                &mut pi,
            )
        };
        drop(attr_list);
        drop(log_handle);
        drop(nul_handle);

        create_res.map_err(|e| {
            SandboxError::ProcessSpawn(format!(
                "CreateProcessW(AppContainer) failed for {}: {e}",
                program.display()
            ))
        })?;
    } else {
        let mut attr_list = ProcThreadAttributeListGuard::new(1)?;
        attr_list.set_security_capabilities(&sec_caps)?;

        let mut si_ex = STARTUPINFOEXW::default();
        si_ex.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        si_ex.lpAttributeList = attr_list.list;

        let create_res = unsafe {
            CreateProcessW(
                PCWSTR::null(),
                PWSTR(cmd_line.as_mut_ptr()),
                None,
                None,
                false,
                flags,
                Some(env_ptr),
                cwd_ptr,
                &si_ex.StartupInfo,
                &mut pi,
            )
        };
        drop(attr_list);

        create_res.map_err(|e| {
            SandboxError::ProcessSpawn(format!(
                "CreateProcessW(AppContainer) failed for {}: {e}",
                program.display()
            ))
        })?;
    }

    job.attach_and_resume(pi)
}

#[allow(clippy::too_many_arguments)]
fn exec_in_appcontainer_blocking(
    appcontainer_sid: PSID,
    cap_pack: &mut CapabilitySidPack,
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &HashMap<String, String>,
    hide_window: bool,
    cmd_timeout: Duration,
    on_line: Option<OutputLineSink>,
) -> Result<CommandOutput, SandboxError> {
    let mut cmd_line = build_command_line_utf16(program, args)?;
    let env_block = if env.is_empty() {
        None
    } else {
        Some(build_env_block(env)?)
    };
    let cwd_utf16 = if cwd.as_os_str().is_empty() {
        None
    } else {
        Some(to_wide_null(&cwd.to_string_lossy(), "cwd")?)
    };

    let (stdout_read, stdout_write) = create_capture_pipe()?;
    let (stderr_read, stderr_write) = create_capture_pipe()?;
    let nul_stdin = open_inheritable_nul_input()?;
    let inherit_handles = [nul_stdin.0, stdout_write.0, stderr_write.0];

    let sec_caps = cap_pack.as_security_capabilities(appcontainer_sid);
    let mut attr_list = ProcThreadAttributeListGuard::new(2)?;
    attr_list.set_security_capabilities(&sec_caps)?;
    attr_list.set_handle_list(&inherit_handles)?;

    let mut flags = CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT;
    if hide_window {
        flags |= CREATE_NO_WINDOW;
    }
    if env_block.is_some() {
        flags |= CREATE_UNICODE_ENVIRONMENT;
    }

    let env_ptr = env_block
        .as_ref()
        .map(|buf| buf.as_ptr().cast::<c_void>())
        .unwrap_or(null_mut());
    let cwd_ptr = cwd_utf16
        .as_ref()
        .map(|buf| PCWSTR(buf.as_ptr()))
        .unwrap_or(PCWSTR::null());

    let mut si_ex = STARTUPINFOEXW::default();
    si_ex.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    si_ex.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si_ex.StartupInfo.hStdInput = nul_stdin.0;
    si_ex.StartupInfo.hStdOutput = stdout_write.0;
    si_ex.StartupInfo.hStdError = stderr_write.0;
    si_ex.lpAttributeList = attr_list.list;

    let mut pi = PROCESS_INFORMATION::default();
    let create_res = unsafe {
        CreateProcessW(
            PCWSTR::null(),
            PWSTR(cmd_line.as_mut_ptr()),
            None,
            None,
            true,
            flags,
            Some(env_ptr),
            cwd_ptr,
            &si_ex.StartupInfo,
            &mut pi,
        )
    };

    // Always close child-inherited write ends in parent immediately so EOF arrives cleanly on exit.
    drop(attr_list);
    drop(nul_stdin);
    drop(stdout_write);
    drop(stderr_write);

    create_res.map_err(|e| {
        SandboxError::ProcessSpawn(format!(
            "CreateProcessW(AppContainer) failed for {}: {e}",
            program.display()
        ))
    })?;

    let job = JobObjectGuard::create()?;
    let child = job.attach_and_resume(pi)?;

    let out_sink = on_line.clone();
    let stdout_thread = std::thread::spawn(move || read_pipe_to_string(stdout_read, out_sink));
    let stderr_thread = std::thread::spawn(move || read_pipe_to_string(stderr_read, on_line));

    let timeout_ms = cmd_timeout
        .as_millis()
        .min(u32::MAX as u128 - 1) as u32;
    let exit_opt = child.wait_for_exit(timeout_ms)?;
    let _ = job.terminate_tree();

    if let Some(code) = exit_opt {
        let stdout = join_pipe_thread(stdout_thread);
        let stderr = join_pipe_thread(stderr_thread);
        Ok(CommandOutput {
            exit_code: code as i32,
            stdout,
            stderr,
        })
    } else {
        let _ = join_pipe_thread(stdout_thread);
        let _ = join_pipe_thread(stderr_thread);
        Err(SandboxError::Timeout(format!(
            "AppContainer command {} timed out after {:?}",
            program.display(),
            cmd_timeout
        )))
    }
}

fn create_capture_pipe() -> Result<(OwnedHandle, OwnedHandle), SandboxError> {
    let sa = inheritable_security_attributes();
    let mut read_h = HANDLE::default();
    let mut write_h = HANDLE::default();
    // SAFETY: `sa` lives across the call and returns two valid handles on Ok.
    unsafe { CreatePipe(&mut read_h, &mut write_h, Some(&sa), 0) }
        .map_err(|e| SandboxError::Win32(format!("CreatePipe failed: {e}")))?;
    let read_owned = OwnedHandle(read_h);
    let write_owned = OwnedHandle(write_h);
    // Prevent child from inheriting the parent read end.
    unsafe {
        SetHandleInformation(read_owned.0, HANDLE_FLAG_INHERIT.0, Default::default())
            .map_err(|e| SandboxError::Win32(format!("SetHandleInformation failed: {e}")))?;
    }
    Ok((read_owned, write_owned))
}

fn read_pipe_to_string(handle: OwnedHandle, on_line: Option<OutputLineSink>) -> String {
    let mut total = Vec::new();
    let mut line_buf = Vec::new();
    let mut chunk = [0u8; PIPE_READ_CHUNK_BYTES];
    loop {
        let mut bytes_read: u32 = 0;
        // SAFETY: `handle.0` is an owned readable pipe handle and `chunk` is valid writable memory.
        let ok = unsafe { ReadFile(handle.0, Some(&mut chunk), Some(&mut bytes_read), None) };
        if ok.is_err() || bytes_read == 0 {
            break;
        }
        let slice = &chunk[..bytes_read as usize];
        if total.len() < MAX_CAPTURE_BYTES {
            let take = slice.len().min(MAX_CAPTURE_BYTES - total.len());
            total.extend_from_slice(&slice[..take]);
        }
        if let Some(ref sink) = on_line {
            for &b in slice {
                if b == b'\n' || b == b'\r' {
                    if !line_buf.is_empty() {
                        let raw = crate::win_userland::decode_console_bytes(&line_buf);
                        let cleaned = strip_ansi_escapes(&raw);
                        let trimmed = cleaned.trim();
                        if !trimmed.is_empty() {
                            sink(trimmed);
                        }
                        line_buf.clear();
                    }
                } else if line_buf.len() < 4096 {
                    line_buf.push(b);
                }
            }
        }
    }
    if let Some(ref sink) = on_line {
        if !line_buf.is_empty() {
            let raw = crate::win_userland::decode_console_bytes(&line_buf);
            let cleaned = strip_ansi_escapes(&raw);
            let trimmed = cleaned.trim();
            if !trimmed.is_empty() {
                sink(trimmed);
            }
        }
    }
    crate::win_userland::decode_console_bytes(&total)
}

fn join_pipe_thread(handle: std::thread::JoinHandle<String>) -> String {
    let deadline = Instant::now() + READER_JOIN_TIMEOUT;
    while !handle.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    if handle.is_finished() {
        handle.join().unwrap_or_default()
    } else {
        String::new()
    }
}

fn ensure_sandbox_dirs(sandbox_dir: &Path) -> Result<(), SandboxError> {
    let userdata = sandbox_dir.join("userdata");
    let home = userdata.join("home");
    for dir in [
        sandbox_dir.to_path_buf(),
        sandbox_dir.join("temp"),
        home.clone(),
        home.join("Desktop"),
        home.join("Documents"),
        home.join("Downloads"),
        home.join("Pictures"),
        home.join("Music"),
        home.join("Videos"),
        userdata.join("appdata").join("roaming"),
        userdata.join("appdata").join("local"),
        userdata.join("xdg").join("config"),
        userdata.join("xdg").join("data"),
        userdata.join("xdg").join("cache"),
        userdata.join("app"),
    ] {
        fs::create_dir_all(dir)?;
    }
    Ok(())
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn normalize_win_path_key(path: &Path) -> String {
    let stripped = strip_verbatim_prefix(path);
    stripped
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn path_is_same_or_under(candidate: &str, prefix: &str) -> bool {
    candidate == prefix
        || candidate
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('\\'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appcontainer_profile_name_uses_canonical_prefix_and_validates_id() {
        assert_eq!(
            appcontainer_profile_name("demo-app_1").unwrap(),
            "Fictil.App.demo-app_1"
        );
        assert!(appcontainer_profile_name("../bad").is_err());
        assert!(appcontainer_profile_name("").is_err());
    }

    #[test]
    fn validate_grantable_host_folder_rejects_system_roots_and_allows_user_subdir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = FictilRoot::new(tmp.path().join("Fictil")).unwrap();
        root.ensure_layout().unwrap();

        let allowed = tmp.path().join("MyNotes");
        fs::create_dir_all(&allowed).unwrap();
        let ok = validate_grantable_host_folder(&root, &allowed.to_string_lossy()).unwrap();
        assert!(ok.is_dir());

        for bad in [
            "",
            "relative/path",
            r"\\server\share\dir",
            r"C:\",
            r"C:\Windows",
            &root.root().to_string_lossy(),
            &root.config_dir().to_string_lossy(),
            &root.sandboxes_dir().to_string_lossy(),
        ] {
            assert!(
                validate_grantable_host_folder(&root, bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
        if let Ok(up) = std::env::var("USERPROFILE") {
            assert!(validate_grantable_host_folder(&root, &up).is_err());
        }
    }
}
