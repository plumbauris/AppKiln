use crate::error::KilnCoreError;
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

pub struct SecretStore;

impl SecretStore {
    pub fn set_secret(path: &Path, key: &str, value: &str) -> Result<(), KilnCoreError> {
        if key.trim().is_empty() {
            return Err(KilnCoreError::InvalidSecretKey(
                "secret key must not be empty".into(),
            ));
        }
        let mut map = Self::load_all(path)?;
        map.insert(key.to_string(), value.to_string());
        Self::save_all(path, &map)
    }

    pub fn get_secret(path: &Path, key: &str) -> Result<Option<String>, KilnCoreError> {
        Ok(Self::load_all(path)?.remove(key))
    }

    pub fn delete_secret(path: &Path, key: &str) -> Result<(), KilnCoreError> {
        if !path.exists() {
            return Ok(());
        }
        let mut map = Self::load_all(path)?;
        if map.remove(key).is_some() {
            Self::save_all(path, &map)?;
        }
        Ok(())
    }

    pub fn list_keys(path: &Path) -> Result<Vec<String>, KilnCoreError> {
        Ok(Self::load_all(path)?.into_keys().collect())
    }

    pub fn load_all(path: &Path) -> Result<BTreeMap<String, String>, KilnCoreError> {
        if !path.exists() {
            return Ok(BTreeMap::new());
        }
        let ciphertext = fs::read(path)?;
        let plaintext = dpapi_decrypt(&ciphertext)?;
        let map: BTreeMap<String, String> = serde_json::from_slice(&plaintext)?;
        Ok(map)
    }

    fn save_all(path: &Path, map: &BTreeMap<String, String>) -> Result<(), KilnCoreError> {
        let plaintext = serde_json::to_vec(map)?;
        let ciphertext = dpapi_encrypt(&plaintext)?;
        write_atomic(path, &ciphertext)?;
        Ok(())
    }
}

fn dpapi_encrypt(plaintext: &[u8]) -> Result<Vec<u8>, KilnCoreError> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len())
            .map_err(|_| KilnCoreError::Dpapi("secret payload exceeds u32 length".into()))?,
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
        .map_err(|e| KilnCoreError::Dpapi(format!("CryptProtectData failed: {e}")))?;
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

fn dpapi_decrypt(ciphertext: &[u8]) -> Result<Vec<u8>, KilnCoreError> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(ciphertext.len())
            .map_err(|_| KilnCoreError::Dpapi("ciphertext payload exceeds u32 length".into()))?,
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
        .map_err(|e| KilnCoreError::Dpapi(format!("CryptUnprotectData failed: {e}")))?;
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
