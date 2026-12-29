use crate::bridge::WindowError;
use windows::core::{HSTRING, PWSTR};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    GetCurrentProcessExplicitAppUserModelID, SetCurrentProcessExplicitAppUserModelID,
};

pub const AUMID_PREFIX: &str = "AppKiln.App.";

/// RAII wrapper ensuring strings allocated by Shell APIs are freed with `CoTaskMemFree`.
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

/// Formats the canonical Windows AppUserModelID for an AppKiln app (`AppKiln.App.<app_id>`).
pub fn app_aumid(app_id: &str) -> String {
    format!("{AUMID_PREFIX}{app_id}")
}

pub(crate) fn validate_app_id(app_id: &str) -> Result<(), WindowError> {
    if app_id.trim().is_empty() {
        return Err(WindowError::InvalidAppId("app_id must not be empty".into()));
    }
    if app_id.contains('\0') {
        return Err(WindowError::InvalidAppId(
            "app_id must not contain NUL bytes".into(),
        ));
    }
    Ok(())
}

/// Sets the current process explicit `AppUserModelID` before any Win32 window or event loop is created.
pub fn set_process_aumid(app_id: &str) -> Result<String, WindowError> {
    validate_app_id(app_id)?;
    let aumid = app_aumid(app_id);
    let wide = HSTRING::from(&aumid);
    unsafe { SetCurrentProcessExplicitAppUserModelID(&wide) }
        .map_err(|source| WindowError::SetAumid {
            aumid: aumid.clone(),
            source,
        })?;
    Ok(aumid)
}

/// Reads the current process explicit `AppUserModelID`, freeing the Shell buffer via `CoTaskMemFree`.
pub fn get_process_aumid() -> Result<String, WindowError> {
    let raw = unsafe { GetCurrentProcessExplicitAppUserModelID() }
        .map_err(WindowError::GetAumid)?;
    let guard = CoTaskMemPwstr(raw);
    if guard.0 .0.is_null() {
        return Err(WindowError::AumidNotSet);
    }
    let value = unsafe { guard.0.to_string() }?;
    Ok(value)
}
