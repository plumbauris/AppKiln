use crate::HostError;
use std::path::Path;
use windows::core::HSTRING;
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_EXPAND_SZ,
    REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};

pub const AUTOSTART_RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const AUTOSTART_VALUE_NAME: &str = "AppKiln";

const MAX_REGISTRY_VALUE_BYTES: u32 = 64 * 1024;
const MAX_QUERY_RETRIES: usize = 3;

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn validate_registry_arg(label: &str, value: &str) -> Result<(), HostError> {
    if value.trim().is_empty() {
        return Err(HostError::InvalidInput(format!(
            "{label} must not be empty"
        )));
    }
    if value.contains(['\0', '\r', '\n']) {
        return Err(HostError::InvalidInput(format!(
            "{label} must not contain NUL or newline characters"
        )));
    }
    Ok(())
}

fn registry_error(op: &str, err: WIN32_ERROR) -> HostError {
    HostError::Registry(format!("{op} failed with Win32 error {}", err.0))
}

/// Formats the quoted command line written to `HKCU\...\Run\AppKiln`.
/// Rejects empty/whitespace paths and characters that could corrupt command-line parsing.
pub fn format_autostart_command(studio_exe: &Path) -> Result<String, HostError> {
    let raw = studio_exe.to_string_lossy();
    if raw.trim().is_empty() {
        return Err(HostError::InvalidInput(
            "studio executable path must not be empty".into(),
        ));
    }
    if raw.contains(['\0', '\r', '\n', '"']) {
        return Err(HostError::InvalidInput(
            "studio executable path contains illegal characters".into(),
        ));
    }
    Ok(format!("\"{raw}\" --minimized-to-pill"))
}

fn write_reg_sz_value(subkey: &str, value_name: &str, value: &str) -> Result<(), HostError> {
    let subkey_w = HSTRING::from(subkey);
    let value_name_w = HSTRING::from(value_name);
    let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide
        .len()
        .checked_mul(std::mem::size_of::<u16>())
        .ok_or_else(|| HostError::InvalidInput("autostart command is too long".into()))?;
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), byte_len) };

    let mut hkey = HKEY::default();
    let open_status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &subkey_w,
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if open_status != ERROR_SUCCESS {
        return Err(registry_error("RegCreateKeyExW(HKCU)", open_status));
    }
    let _key_guard = RegKeyGuard(hkey);

    let set_status = unsafe { RegSetValueExW(hkey, &value_name_w, 0, REG_SZ, Some(bytes)) };
    if set_status != ERROR_SUCCESS {
        return Err(registry_error("RegSetValueExW(HKCU)", set_status));
    }
    Ok(())
}

fn delete_reg_value(subkey: &str, value_name: &str) -> Result<(), HostError> {
    let subkey_w = HSTRING::from(subkey);
    let value_name_w = HSTRING::from(value_name);
    let mut hkey = HKEY::default();
    let open_status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey_w, 0, KEY_SET_VALUE, &mut hkey) };
    if open_status == ERROR_FILE_NOT_FOUND || open_status == ERROR_PATH_NOT_FOUND {
        return Ok(());
    }
    if open_status != ERROR_SUCCESS {
        return Err(registry_error("RegOpenKeyExW(HKCU)", open_status));
    }
    let _key_guard = RegKeyGuard(hkey);

    let delete_status = unsafe { RegDeleteValueW(hkey, &value_name_w) };
    if delete_status == ERROR_FILE_NOT_FOUND || delete_status == ERROR_SUCCESS {
        return Ok(());
    }
    Err(registry_error("RegDeleteValueW(HKCU)", delete_status))
}

/// Writes or removes an autostart command value strictly under `HKEY_CURRENT_USER\<subkey>`.
/// Returns the resulting enabled state (`true` when enabled, `false` when disabled/absent).
pub fn set_autostart_in_subkey(
    subkey: &str,
    value_name: &str,
    enabled: bool,
    studio_exe: Option<&Path>,
) -> Result<bool, HostError> {
    validate_registry_arg("registry subkey", subkey)?;
    validate_registry_arg("registry value name", value_name)?;
    if subkey.starts_with('\\') || subkey.ends_with('\\') {
        return Err(HostError::InvalidInput(
            "registry subkey must not start or end with a backslash".into(),
        ));
    }

    if enabled {
        let exe = studio_exe.ok_or_else(|| {
            HostError::InvalidInput("studio_exe is required when enabling autostart".into())
        })?;
        let command = format_autostart_command(exe)?;
        write_reg_sz_value(subkey, value_name, &command)?;
        Ok(true)
    } else {
        delete_reg_value(subkey, value_name)?;
        Ok(false)
    }
}

/// Restores a previously captured autostart command string (or removes the value when `None`)
/// strictly under `HKEY_CURRENT_USER\<subkey>`.
pub fn restore_autostart_command_in_subkey(
    subkey: &str,
    value_name: &str,
    command: Option<&str>,
) -> Result<(), HostError> {
    validate_registry_arg("registry subkey", subkey)?;
    validate_registry_arg("registry value name", value_name)?;
    if subkey.starts_with('\\') || subkey.ends_with('\\') {
        return Err(HostError::InvalidInput(
            "registry subkey must not start or end with a backslash".into(),
        ));
    }

    match command {
        Some(cmd) if !cmd.trim().is_empty() => {
            if cmd.contains('\0') {
                return Err(HostError::InvalidInput(
                    "autostart command must not contain NUL characters".into(),
                ));
            }
            write_reg_sz_value(subkey, value_name, cmd)
        }
        _ => delete_reg_value(subkey, value_name),
    }
}

/// Reads the current non-empty string autostart command under `HKEY_CURRENT_USER\<subkey>`.
pub fn get_autostart_command_in_subkey(
    subkey: &str,
    value_name: &str,
) -> Result<Option<String>, HostError> {
    validate_registry_arg("registry subkey", subkey)?;
    validate_registry_arg("registry value name", value_name)?;
    if subkey.starts_with('\\') || subkey.ends_with('\\') {
        return Err(HostError::InvalidInput(
            "registry subkey must not start or end with a backslash".into(),
        ));
    }

    let subkey_w = HSTRING::from(subkey);
    let value_name_w = HSTRING::from(value_name);

    let mut hkey = HKEY::default();
    let open_status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey_w, 0, KEY_QUERY_VALUE, &mut hkey) };
    if open_status == ERROR_FILE_NOT_FOUND || open_status == ERROR_PATH_NOT_FOUND {
        return Ok(None);
    }
    if open_status != ERROR_SUCCESS {
        return Err(registry_error("RegOpenKeyExW(HKCU)", open_status));
    }
    let _key_guard = RegKeyGuard(hkey);

    for _ in 0..MAX_QUERY_RETRIES {
        let mut val_type = REG_VALUE_TYPE::default();
        let mut data_len = 0u32;
        let probe_status = unsafe {
            RegQueryValueExW(
                hkey,
                &value_name_w,
                None,
                Some(&mut val_type),
                None,
                Some(&mut data_len),
            )
        };
        if probe_status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if probe_status != ERROR_SUCCESS {
            return Err(registry_error("RegQueryValueExW(HKCU probe)", probe_status));
        }
        if val_type != REG_SZ && val_type != REG_EXPAND_SZ {
            return Ok(None);
        }
        if data_len == 0 {
            return Ok(None);
        }
        if data_len > MAX_REGISTRY_VALUE_BYTES {
            return Err(HostError::Registry(format!(
                "autostart registry value exceeds {MAX_REGISTRY_VALUE_BYTES} bytes"
            )));
        }

        let mut buf = vec![0u8; data_len as usize];
        let mut actual_len = data_len;
        let read_status = unsafe {
            RegQueryValueExW(
                hkey,
                &value_name_w,
                None,
                Some(&mut val_type),
                Some(buf.as_mut_ptr()),
                Some(&mut actual_len),
            )
        };
        if read_status == ERROR_MORE_DATA {
            continue;
        }
        if read_status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if read_status != ERROR_SUCCESS {
            return Err(registry_error("RegQueryValueExW(HKCU read)", read_status));
        }
        if val_type != REG_SZ && val_type != REG_EXPAND_SZ {
            return Ok(None);
        }

        let valid_bytes = actual_len.min(buf.len() as u32) as usize;
        let mut wide = Vec::with_capacity(valid_bytes / 2);
        for chunk in buf[..valid_bytes].chunks_exact(2) {
            let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
            if unit == 0 {
                break;
            }
            wide.push(unit);
        }
        let decoded = String::from_utf16_lossy(&wide);
        return Ok((!decoded.trim().is_empty()).then_some(decoded));
    }

    Err(HostError::Registry(
        "RegQueryValueExW(HKCU) exceeded retry limit due to concurrent modification".into(),
    ))
}

/// Checks whether a non-empty string autostart entry exists under `HKEY_CURRENT_USER\<subkey>`.
pub fn get_autostart_in_subkey(subkey: &str, value_name: &str) -> Result<bool, HostError> {
    Ok(get_autostart_command_in_subkey(subkey, value_name)?.is_some())
}

/// Enables or disables AppKiln launch-at-sign-in under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\AppKiln`.
pub fn set_user_autostart(enabled: bool, studio_exe: &Path) -> Result<bool, HostError> {
    let exe = if enabled { Some(studio_exe) } else { None };
    set_autostart_in_subkey(AUTOSTART_RUN_SUBKEY, AUTOSTART_VALUE_NAME, enabled, exe)
}

/// Returns whether AppKiln launch-at-sign-in is currently enabled under `HKCU`.
pub fn is_user_autostart_enabled() -> Result<bool, HostError> {
    get_autostart_in_subkey(AUTOSTART_RUN_SUBKEY, AUTOSTART_VALUE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use uuid::Uuid;
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{RegDeleteKeyW, RegDeleteTreeW, HKEY_CURRENT_USER};

    struct TestSubkeyGuard {
        subkey: String,
    }

    impl Drop for TestSubkeyGuard {
        fn drop(&mut self) {
            let wide = HSTRING::from(self.subkey.as_str());
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &wide);
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &wide);
                let parent = HSTRING::from(r"Software\AppKilnTest");
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &parent);
            }
        }
    }

    fn read_raw_string(subkey: &str, value_name: &str) -> Option<String> {
        let subkey_w = HSTRING::from(subkey);
        let value_name_w = HSTRING::from(value_name);
        let mut hkey = HKEY::default();
        let status =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey_w, 0, KEY_QUERY_VALUE, &mut hkey) };
        if status != ERROR_SUCCESS {
            return None;
        }
        let _guard = RegKeyGuard(hkey);
        let mut len = 0u32;
        let mut ty = REG_VALUE_TYPE::default();
        if unsafe {
            RegQueryValueExW(hkey, &value_name_w, None, Some(&mut ty), None, Some(&mut len))
        } != ERROR_SUCCESS
        {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if unsafe {
            RegQueryValueExW(
                hkey,
                &value_name_w,
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
        } != ERROR_SUCCESS
        {
            return None;
        }
        let wide: Vec<u16> = buf[..len as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&u| u != 0)
            .collect();
        Some(String::from_utf16_lossy(&wide))
    }

    #[test]
    fn format_autostart_command_quotes_spaces_and_appends_minimized_flag() {
        let exe = Path::new(r"C:\Program Files\AppKiln Studio\appkiln-studio.exe");
        let cmd = format_autostart_command(exe).expect("valid exe path should format");
        assert_eq!(
            cmd,
            r#""C:\Program Files\AppKiln Studio\appkiln-studio.exe" --minimized-to-pill"#
        );

        for bad in [
            "",
            "   ",
            "C:\\bad\"quote\\appkiln-studio.exe",
            "C:\\bad\0nul\\appkiln-studio.exe",
            "C:\\bad\rcr\\appkiln-studio.exe",
            "C:\\bad\nlf\\appkiln-studio.exe",
        ] {
            assert!(
                format_autostart_command(Path::new(bad)).is_err(),
                "expected invalid path {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn hkcu_autostart_roundtrip_on_isolated_test_subkey() {
        let subkey = format!(r"Software\AppKilnTest\Autostart_{}", Uuid::new_v4());
        let _guard = TestSubkeyGuard {
            subkey: subkey.clone(),
        };
        let exe = Path::new(r"C:\Program Files\AppKiln\appkiln-studio.exe");

        assert!(!get_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME).unwrap());

        assert!(set_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME, true, Some(exe)).unwrap());
        assert!(get_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME).unwrap());
        assert_eq!(
            read_raw_string(&subkey, AUTOSTART_VALUE_NAME).as_deref(),
            Some(r#""C:\Program Files\AppKiln\appkiln-studio.exe" --minimized-to-pill"#)
        );

        // Enabling without studio_exe fails cleanly.
        assert!(set_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME, true, None).is_err());

        // Disabling removes the value and is idempotent.
        assert!(!set_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME, false, None).unwrap());
        assert!(!get_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME).unwrap());
        assert_eq!(read_raw_string(&subkey, AUTOSTART_VALUE_NAME), None);
        assert!(!set_autostart_in_subkey(&subkey, AUTOSTART_VALUE_NAME, false, None).unwrap());
    }
}
