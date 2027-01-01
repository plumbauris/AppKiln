use crate::error::FictilCoreError;
use crate::root::write_atomic;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

struct LocalBlobGuard(CRYPT_INTEGER_BLOB);

impl Drop for LocalBlobGuard {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            // SAFETY: `pbData` was allocated by `CryptProtectData`/`CryptUnprotectData`
            // and must be released with `LocalFree`.
            unsafe {
                let _ = LocalFree(HLOCAL(self.0.pbData.cast()));
            }
        }
    }
}

/// Platform-abstracted encryption boundary for local secret vaults.
///
/// Windows uses `WinDpapiVault`; future macOS/Linux ports or cross-device E2EE
/// sync envelopes plug in without changing `fictil-core` callers.
pub trait SecretVaultBackend: Send + Sync {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, FictilCoreError>;
    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, FictilCoreError>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WinDpapiVault;

impl SecretVaultBackend for WinDpapiVault {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, FictilCoreError> {
        dpapi_encrypt(plaintext)
    }

    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, FictilCoreError> {
        dpapi_decrypt(ciphertext)
    }
}

pub struct SecretStore;

/// Returns a safe, non-reversible preview of a secret value for UI display.
///
/// Secrets with trimmed length `<= 8` always collapse to `"••••••••"`. Longer
/// secrets preserve at most `min(7, len / 4)` printable ASCII prefix characters
/// followed by 16 bullets, falling back to `"••••••••"` if any prefix char is
/// non-ASCII or control.
pub fn mask_secret_preview(value: &str) -> String {
    const SHORT_MASK: &str = "••••••••";
    const SUFFIX_MASK: &str = "••••••••••••••••";

    let trimmed = value.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return SHORT_MASK.to_string();
    }

    let prefix_len = 7.min(chars.len() / 4);
    if chars[..prefix_len]
        .iter()
        .any(|c| !c.is_ascii() || c.is_ascii_control())
    {
        return SHORT_MASK.to_string();
    }

    let prefix: String = chars[..prefix_len].iter().collect();
    format!("{prefix}{SUFFIX_MASK}")
}

impl SecretStore {
    pub fn set_secret(path: &Path, key: &str, value: &str) -> Result<(), FictilCoreError> {
        if key.trim().is_empty() {
            return Err(FictilCoreError::InvalidSecretKey(
                "secret key must not be empty".into(),
            ));
        }
        let mut map = Self::load_all(path)?;
        map.insert(key.to_string(), value.to_string());
        Self::save_all(path, &map)
    }

    pub fn get_secret(path: &Path, key: &str) -> Result<Option<String>, FictilCoreError> {
        Ok(Self::load_all(path)?.remove(key))
    }

    pub fn delete_secret(path: &Path, key: &str) -> Result<(), FictilCoreError> {
        if !path.exists() {
            return Ok(());
        }
        let mut map = Self::load_all(path)?;
        if map.remove(key).is_some() {
            Self::save_all(path, &map)?;
        }
        Ok(())
    }

    pub fn list_keys(path: &Path) -> Result<Vec<String>, FictilCoreError> {
        Ok(Self::load_all(path)?.into_keys().collect())
    }

    pub fn list_key_hints(path: &Path) -> Result<BTreeMap<String, String>, FictilCoreError> {
        let all = Self::load_all(path)?;
        Ok(all
            .into_iter()
            .map(|(key, value)| (key, mask_secret_preview(&value)))
            .collect())
    }

    pub fn load_all(path: &Path) -> Result<BTreeMap<String, String>, FictilCoreError> {
        Self::load_all_with(path, &WinDpapiVault)
    }

    pub fn load_all_with(
        path: &Path,
        backend: &dyn SecretVaultBackend,
    ) -> Result<BTreeMap<String, String>, FictilCoreError> {
        if !path.exists() {
            return Ok(BTreeMap::new());
        }
        let ciphertext = fs::read(path)?;
        let plaintext = backend.unprotect(&ciphertext)?;
        let map: BTreeMap<String, String> = serde_json::from_slice(&plaintext)?;
        Ok(map)
    }

    fn save_all(path: &Path, map: &BTreeMap<String, String>) -> Result<(), FictilCoreError> {
        Self::save_all_with(path, map, &WinDpapiVault)
    }

    pub fn save_all_with(
        path: &Path,
        map: &BTreeMap<String, String>,
        backend: &dyn SecretVaultBackend,
    ) -> Result<(), FictilCoreError> {
        let plaintext = serde_json::to_vec(map)?;
        let ciphertext = backend.protect(&plaintext)?;
        write_atomic(path, &ciphertext)?;
        Ok(())
    }
}

fn dpapi_encrypt(plaintext: &[u8]) -> Result<Vec<u8>, FictilCoreError> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len())
            .map_err(|_| FictilCoreError::Dpapi("secret payload exceeds u32 length".into()))?,
        pbData: plaintext.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` references valid memory for the duration of the call and `output`
    // is freed by `LocalBlobGuard` upon return.
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| FictilCoreError::Dpapi(format!("CryptProtectData failed: {e}")))?;
    }
    let guard = LocalBlobGuard(output);
    let len = guard.0.cbData as usize;
    if len == 0 || guard.0.pbData.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `CryptProtectData` succeeded and returned a valid buffer of `len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(guard.0.pbData, len) }.to_vec();
    Ok(bytes)
}

fn dpapi_decrypt(ciphertext: &[u8]) -> Result<Vec<u8>, FictilCoreError> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(ciphertext.len())
            .map_err(|_| FictilCoreError::Dpapi("ciphertext payload exceeds u32 length".into()))?,
        pbData: ciphertext.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` references valid memory for the duration of the call and `output`
    // is freed by `LocalBlobGuard` upon return.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| FictilCoreError::Dpapi(format!("CryptUnprotectData failed: {e}")))?;
    }
    let guard = LocalBlobGuard(output);
    let len = guard.0.cbData as usize;
    if len == 0 || guard.0.pbData.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `CryptUnprotectData` succeeded and returned a valid buffer of `len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(guard.0.pbData, len) }.to_vec();
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn mask_secret_preview_never_leaks_short_keys_or_suffixes() {
        assert_eq!(mask_secret_preview(""), "••••••••");
        assert_eq!(mask_secret_preview("   "), "••••••••");
        assert_eq!(mask_secret_preview("short123"), "••••••••");
        assert_eq!(mask_secret_preview("秘钥测试1234567890"), "••••••••");

        let masked_23 = mask_secret_preview("sk-sp-H1234567890abcdef");
        assert_eq!(masked_23, "sk-sp••••••••••••••••");
        assert!(!masked_23.contains("abcdef"));

        let masked_24 = mask_secret_preview("sk-sp-H1234567890abcdefg");
        assert_eq!(masked_24, "sk-sp-••••••••••••••••");
        assert!(!masked_24.contains("abcdefg"));

        let masked_long = mask_secret_preview("sk-proj-abcdefghijklmnopqrstuvwxyz1234567890");
        assert_eq!(masked_long, "sk-proj••••••••••••••••");
        assert!(!masked_long.contains("1234567890"));
    }

    #[test]
    fn list_key_hints_returns_masked_previews_from_dpapi_store() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("secrets.dpapi");
        SecretStore::set_secret(&path, "OPENAI_API_KEY", "sk-proj-secret-tail-12349999").unwrap();
        SecretStore::set_secret(&path, "AI_PROVIDER_KEY_SHORT", "tinykey").unwrap();

        let hints = SecretStore::list_key_hints(&path).unwrap();
        assert_eq!(hints.len(), 2);
        let openai_hint = hints.get("OPENAI_API_KEY").unwrap();
        assert_eq!(openai_hint, "sk-proj••••••••••••••••");
        assert!(!openai_hint.contains("9999"));
        assert_eq!(
            hints.get("AI_PROVIDER_KEY_SHORT").map(String::as_str),
            Some("••••••••")
        );
    }
}
