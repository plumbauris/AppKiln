use crate::protocol::IpcError;
use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::io::RawHandle;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, BOOL, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE, HLOCAL,
};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: `self.0` is an owned Win32 kernel handle returned by `OpenProcessToken`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct LocalMemGuard(*mut c_void);

impl Drop for LocalMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by a Win32 API that requires freeing with `LocalFree`.
            unsafe {
                let _ = LocalFree(HLOCAL(self.0));
            }
        }
    }
}

pub(crate) struct UserOnlySecurity {
    sd_guard: LocalMemGuard,
}

// SAFETY: The `PSECURITY_DESCRIPTOR` produced by
// `ConvertStringSecurityDescriptorToSecurityDescriptorW` is never mutated after construction
// and is only freed once in `Drop` via `LocalFree`.
unsafe impl Send for UserOnlySecurity {}
unsafe impl Sync for UserOnlySecurity {}

impl UserOnlySecurity {
    pub(crate) fn for_current_user() -> Result<Self, IpcError> {
        let sid = current_user_sid_string()?;
        let sddl = build_user_only_sddl(&sid);
        Self::from_sddl(&sddl)
    }

    pub(crate) fn from_sddl(sddl: &str) -> Result<Self, IpcError> {
        if sddl.trim().is_empty() {
            return Err(IpcError::Security("SDDL string must not be empty".into()));
        }
        let wide_sddl: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();

        // SAFETY: `wide_sddl` is a valid null-terminated UTF-16 string and `sd` receives a
        // `LocalAlloc`-backed security descriptor freed by `LocalMemGuard`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide_sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .map_err(|e| {
                IpcError::Security(format!(
                    "ConvertStringSecurityDescriptorToSecurityDescriptorW failed: {e}"
                ))
            })?;
        }
        if sd.0.is_null() {
            return Err(IpcError::Security(
                "ConvertStringSecurityDescriptorToSecurityDescriptorW returned null".into(),
            ));
        }

        Ok(Self {
            sd_guard: LocalMemGuard(sd.0),
        })
    }

    pub(crate) fn with_security_attributes<R>(&self, f: impl FnOnce(*mut c_void) -> R) -> R {
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>())
                .expect("SECURITY_ATTRIBUTES size fits in u32"),
            lpSecurityDescriptor: self.sd_guard.0,
            bInheritHandle: BOOL(0),
        };
        f((&mut sa as *mut SECURITY_ATTRIBUTES).cast())
    }
}

pub fn build_user_only_sddl(sid: &str) -> String {
    format!("D:(A;;GA;;;{sid})")
}

pub fn default_pipe_name() -> Result<String, IpcError> {
    let sid = current_user_sid_string()?;
    Ok(format!(r"\\.\pipe\fictild-{sid}"))
}

pub fn current_user_sid_string() -> Result<String, IpcError> {
    let mut token = HANDLE::default();
    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle that does not need closing;
    // the returned `token` handle is wrapped immediately in `HandleGuard`.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
            .map_err(|e| IpcError::Security(format!("OpenProcessToken failed: {e}")))?;
    }
    let token_guard = HandleGuard(token);

    let mut required_len = 0u32;
    // SAFETY: Passing `None` with length 0 queries the required buffer size into `required_len`.
    let probe = unsafe { GetTokenInformation(token_guard.0, TokenUser, None, 0, &mut required_len) };
    if let Err(err) = probe {
        if err.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult() || required_len == 0 {
            return Err(IpcError::Security(format!(
                "GetTokenInformation size probe failed: {err}"
            )));
        }
    }
    if required_len == 0 {
        return Err(IpcError::Security(
            "GetTokenInformation returned zero required buffer length".into(),
        ));
    }

    // Use `u64` backing storage to guarantee pointer alignment for `TOKEN_USER`.
    let words = (required_len as usize).div_ceil(size_of::<u64>());
    let mut buffer = vec![0u64; words];
    // SAFETY: `buffer` provides at least `required_len` properly aligned writable bytes.
    unsafe {
        GetTokenInformation(
            token_guard.0,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            required_len,
            &mut required_len,
        )
        .map_err(|e| IpcError::Security(format!("GetTokenInformation failed: {e}")))?;
    }

    // SAFETY: `GetTokenInformation(TokenUser)` succeeded and initialized a `TOKEN_USER`
    // structure at the start of `buffer`, whose `User.Sid` points inside `buffer`.
    let token_user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    let mut sid_str = PWSTR::null();
    // SAFETY: `token_user.User.Sid` is valid while `buffer` is alive; the allocated string
    // buffer is freed by `LocalMemGuard`.
    unsafe {
        ConvertSidToStringSidW(token_user.User.Sid, &mut sid_str)
            .map_err(|e| IpcError::Security(format!("ConvertSidToStringSidW failed: {e}")))?;
    }
    let _sid_guard = LocalMemGuard(sid_str.0.cast());
    if sid_str.0.is_null() {
        return Err(IpcError::Security(
            "ConvertSidToStringSidW returned null".into(),
        ));
    }
    // SAFETY: `ConvertSidToStringSidW` succeeded and returned a null-terminated UTF-16 string.
    unsafe { sid_str.to_string() }
        .map_err(|e| IpcError::Security(format!("invalid UTF-16 SID string: {e}")))
}

pub(crate) fn query_handle_dacl_sddl(raw_handle: RawHandle) -> Result<String, IpcError> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `raw_handle` is a live kernel object handle borrowed from the caller;
    // `sd` receives a `LocalAlloc`-backed descriptor freed by `LocalMemGuard`.
    let status = unsafe {
        GetSecurityInfo(
            HANDLE(raw_handle),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            Some(&mut sd),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(IpcError::Security(format!(
            "GetSecurityInfo failed with Win32 error {}",
            status.0
        )));
    }
    let _sd_guard = LocalMemGuard(sd.0);
    if sd.0.is_null() {
        return Err(IpcError::Security("GetSecurityInfo returned null".into()));
    }

    let mut sddl_ptr = PWSTR::null();
    // SAFETY: `sd` is a valid security descriptor owned by `_sd_guard`; the returned string
    // is freed by `_sddl_guard`.
    unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut sddl_ptr,
            None,
        )
        .map_err(|e| {
            IpcError::Security(format!(
                "ConvertSecurityDescriptorToStringSecurityDescriptorW failed: {e}"
            ))
        })?;
    }
    let _sddl_guard = LocalMemGuard(sddl_ptr.0.cast());
    if sddl_ptr.0.is_null() {
        return Err(IpcError::Security(
            "ConvertSecurityDescriptorToStringSecurityDescriptorW returned null".into(),
        ));
    }
    // SAFETY: `ConvertSecurityDescriptorToStringSecurityDescriptorW` succeeded and returned
    // a null-terminated UTF-16 string.
    unsafe { sddl_ptr.to_string() }
        .map_err(|e| IpcError::Security(format!("invalid UTF-16 SDDL string: {e}")))
}
