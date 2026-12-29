use crate::pac::KILN_DOMAIN_SUFFIX;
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

/// Extracts `<app_id>` from a host or authority matching `<app_id>.kiln.local[:<port>]`.
pub fn extract_app_id(host_or_authority: &str) -> Option<String> {
    let trimmed = host_or_authority.trim();
    let host_only = match trimmed.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        Some(_) => return None,
        None => trimmed,
    };

    let lower = host_only.to_ascii_lowercase();
    let without_root_dot = lower.strip_suffix('.').unwrap_or(&lower);
    let app_id = without_root_dot.strip_suffix(KILN_DOMAIN_SUFFIX)?;

    if app_id.is_empty()
        || app_id.contains('.')
        || !app_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }

    Some(app_id.to_string())
}
