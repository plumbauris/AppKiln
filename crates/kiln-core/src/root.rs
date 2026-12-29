use crate::error::KilnCoreError;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::GetDriveTypeW;

const MAX_ROOT_PATH_LEN: usize = 120;
const DRIVE_FIXED: u32 = 3;

#[derive(Serialize, Deserialize)]
struct BootstrapFile {
    root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KilnRoot {
    root: PathBuf,
}

impl KilnRoot {
    /// Validates that a `KilnRoot` path is non-empty, pure ASCII, contains no
    /// whitespace, and stays within the 120-character cap to preserve MAX_PATH headroom.
    pub fn validate_path(path: &Path) -> Result<(), KilnCoreError> {
        let raw = path
            .to_str()
            .ok_or_else(|| KilnCoreError::InvalidRootPath("path must be valid UTF-8".into()))?;
        if raw.is_empty() {
            return Err(KilnCoreError::InvalidRootPath(
                "path must not be empty".into(),
            ));
        }
        if !raw.is_ascii() {
            return Err(KilnCoreError::InvalidRootPath(format!(
                "path must contain only ASCII characters: {raw}"
            )));
        }
        if raw.chars().any(char::is_whitespace) {
            return Err(KilnCoreError::InvalidRootPath(format!(
                "path must not contain whitespace: {raw}"
            )));
        }
        if raw.len() > MAX_ROOT_PATH_LEN {
            return Err(KilnCoreError::InvalidRootPath(format!(
                "path exceeds {MAX_ROOT_PATH_LEN} characters (got {}): {raw}",
                raw.len()
            )));
        }
        Ok(())
    }

    /// Probes fixed local drives `D:`..`Z:` then `C:` for a writable `<Drive>:\AppKiln`
    /// directory, falling back to `%LOCALAPPDATA%\AppKiln`.
    pub fn suggest_default() -> PathBuf {
        for letter in ('D'..='Z').chain(std::iter::once('C')) {
            let drive_root = format!("{letter}:\\");
            if is_fixed_drive(&drive_root) {
                let candidate = PathBuf::from(format!("{letter}:\\AppKiln"));
                if Self::validate_path(&candidate).is_ok() && is_writable_candidate(&candidate) {
                    return candidate;
                }
            }
        }
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local_app_data).join("AppKiln");
        }
        PathBuf::from(r"C:\AppKiln")
    }

    pub fn new(root: PathBuf) -> Result<Self, KilnCoreError> {
        Self::validate_path(&root)?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config_dir(&self) -> PathBuf {
        self.root.join("config")
    }

    pub fn secrets_path(&self) -> PathBuf {
        self.config_dir().join("secrets.dpapi")
    }

    pub fn registry_path(&self) -> PathBuf {
        self.root.join("registry.db")
    }

    pub fn runtimes_dir(&self) -> PathBuf {
        self.root.join("runtimes")
    }

    pub fn store_dir(&self) -> PathBuf {
        self.root.join("store")
    }

    pub fn shims_dir(&self) -> PathBuf {
        self.root.join("shims")
    }

    pub fn sandboxes_dir(&self) -> PathBuf {
        self.root.join("sandboxes")
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.root.join("temp")
    }

    pub fn sandbox_dir(&self, app_id: &str) -> PathBuf {
        self.sandboxes_dir().join(app_id)
    }

    pub fn ensure_layout(&self) -> Result<(), KilnCoreError> {
        for dir in [
            self.root.clone(),
            self.config_dir(),
            self.runtimes_dir(),
            self.store_dir(),
            self.shims_dir(),
            self.sandboxes_dir(),
            self.temp_dir(),
        ] {
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    pub fn load_bootstrap(path: &Path) -> Result<Option<PathBuf>, KilnCoreError> {
        if !path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(path)?;
        let cfg: BootstrapFile = serde_json::from_str(&raw)?;
        Self::validate_path(&cfg.root)?;
        Ok(Some(cfg.root))
    }

    pub fn save_bootstrap(path: &Path, root: &Path) -> Result<(), KilnCoreError> {
        Self::validate_path(root)?;
        let cfg = BootstrapFile {
            root: root.to_path_buf(),
        };
        let bytes = serde_json::to_vec_pretty(&cfg)?;
        write_atomic(path, &bytes)?;
        Ok(())
    }
}

pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("kiln-file");
    let tmp_path = path.with_file_name(format!("{file_name}.tmp.{}.{stamp}", std::process::id()));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(())
}

fn is_fixed_drive(drive_root: &str) -> bool {
    let wide: Vec<u16> = drive_root.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is null-terminated UTF-16 and lives for the duration of the call.
    unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) == DRIVE_FIXED }
}

fn is_writable_candidate(candidate: &Path) -> bool {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let probe_name = format!(".appkiln-probe-{}-{stamp}", std::process::id());

    if candidate.exists() {
        if !candidate.is_dir() {
            return false;
        }
        return probe_file_in_dir(candidate, &probe_name);
    }

    let Some(parent) = candidate.parent() else {
        return false;
    };
    let probe_dir = parent.join(&probe_name);
    if fs::create_dir(&probe_dir).is_err() {
        return false;
    }
    let writable = probe_file_in_dir(&probe_dir, "probe");
    let _ = fs::remove_dir(&probe_dir);
    writable
}

fn probe_file_in_dir(dir: &Path, file_name: &str) -> bool {
    let probe_file = dir.join(file_name);
    let ok = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_file)
        .is_ok();
    let _ = fs::remove_file(&probe_file);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writable_candidate_probes_subdir_for_nonexistent_path_and_cleans_up() {
        let tmp = tempfile::tempdir().unwrap();
        let candidate = tmp.path().join("AppKiln");
        assert!(!candidate.exists());
        assert!(is_writable_candidate(&candidate));
        assert!(!candidate.exists());
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn writable_candidate_rejects_existing_file_and_cleans_existing_dir_probe() {
        let tmp = tempfile::tempdir().unwrap();
        let file_path = tmp.path().join("not-a-dir");
        fs::write(&file_path, b"x").unwrap();
        assert!(!is_writable_candidate(&file_path));

        let dir_path = tmp.path().join("AppKiln");
        fs::create_dir(&dir_path).unwrap();
        assert!(is_writable_candidate(&dir_path));
        assert_eq!(fs::read_dir(&dir_path).unwrap().count(), 0);
    }
}
