use crate::pac::FICTIL_DOMAIN_SUFFIX;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamTarget {
    HttpBackend { port: u16 },
    StaticDir { path: PathBuf },
}

#[derive(Clone, Default)]
pub struct RouteTable {
    inner: Arc<RwLock<HashMap<String, UpstreamTarget>>>,
}

impl RouteTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, app_id: &str, target: UpstreamTarget) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.insert(normalize_app_id(app_id), target);
    }

    pub fn remove(&self, app_id: &str) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.remove(&normalize_app_id(app_id));
    }

    pub fn get(&self, app_id: &str) -> Option<UpstreamTarget> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        guard.get(&normalize_app_id(app_id)).cloned()
    }
}

pub fn normalize_app_id(app_id: &str) -> String {
    app_id.trim().to_ascii_lowercase()
}

/// Extracts `<app_id>` from a host or authority matching `<app_id>.fictil.local[:<port>]`.
pub fn extract_app_id(host_or_authority: &str) -> Option<String> {
    let trimmed = host_or_authority.trim();
    let host_only = match trimmed.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        Some(_) => return None,
        None => trimmed,
    };

    let lower = host_only.to_ascii_lowercase();
    let without_root_dot = lower.strip_suffix('.').unwrap_or(&lower);
    let app_id = without_root_dot.strip_suffix(FICTIL_DOMAIN_SUFFIX)?;

    if fictil_core::validate_app_id(app_id).is_err() {
        return None;
    }

    Some(app_id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_app_id_enforces_canonical_app_id_rules() {
        assert_eq!(
            extract_app_id("My-App_1.fictil.local:8080"),
            Some("my-app_1".to_string())
        );
        let max_id = "a".repeat(fictil_core::MAX_APP_ID_LEN);
        assert_eq!(
            extract_app_id(&format!("{max_id}.fictil.local")),
            Some(max_id)
        );

        let too_long = "a".repeat(fictil_core::MAX_APP_ID_LEN + 1);
        for bad in [
            ".fictil.local",
            "...fictil.local",
            "a..b.fictil.local",
            "a b.fictil.local",
            "-lead.fictil.local",
            "_lead.fictil.local",
            &format!("{too_long}.fictil.local"),
        ] {
            assert_eq!(extract_app_id(bad), None, "expected {bad:?} to be rejected");
        }
    }
}
