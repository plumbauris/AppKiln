use crate::pac::FICTIL_DOMAIN_SUFFIX;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteTarget {
    HttpBackend { port: u16 },
    HttpEndpoint { host: String, port: u16, tls: bool },
    StaticDir { path: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefixRoute {
    pub path_prefix: String,
    pub target: RouteTarget,
    pub strip_prefix: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamTarget {
    HttpBackend { port: u16 },
    HttpEndpoint { host: String, port: u16, tls: bool },
    StaticDir { path: PathBuf },
    MultiRoute { rules: Vec<PrefixRoute> },
}

impl UpstreamTarget {
    /// Resolves the matching `RouteTarget` for `req_path` along with an optional
    /// rewritten path when `strip_prefix` applies.
    ///
    /// Prefix matching enforces path-segment boundaries so `/api` matches `/api`
    /// and `/api/v1` without accidentally matching `/apiv2`. Longer prefixes win
    /// over shorter prefixes, with `/` acting as the lowest-priority fallback.
    pub fn resolve_for_path(&self, req_path: &str) -> Option<(RouteTarget, Option<String>)> {
        match self {
            Self::HttpBackend { port } => Some((RouteTarget::HttpBackend { port: *port }, None)),
            Self::HttpEndpoint { host, port, tls } => Some((
                RouteTarget::HttpEndpoint {
                    host: host.clone(),
                    port: *port,
                    tls: *tls,
                },
                None,
            )),
            Self::StaticDir { path } => Some((RouteTarget::StaticDir { path: path.clone() }, None)),
            Self::MultiRoute { rules } => {
                let mut best: Option<(usize, &PrefixRoute, Option<String>)> = None;
                for rule in rules {
                    let norm_prefix = normalize_route_prefix(&rule.path_prefix)?;
                    if let Some(stripped) = match_segment_prefix(req_path, norm_prefix) {
                        let score = if norm_prefix == "/" {
                            0
                        } else {
                            norm_prefix.len()
                        };
                        let replace = match &best {
                            None => true,
                            Some((best_score, _, _)) => score > *best_score,
                        };
                        if replace {
                            let rewritten = if rule.strip_prefix && norm_prefix != "/" {
                                Some(stripped)
                            } else {
                                None
                            };
                            best = Some((score, rule, rewritten));
                        }
                    }
                }
                best.map(|(_, rule, rewritten)| (rule.target.clone(), rewritten))
            }
        }
    }

    /// Returns the primary plain HTTP `(host, port)` target for `CONNECT` tunnels.
    pub fn primary_connect_endpoint(&self) -> Option<(String, u16)> {
        match self {
            Self::HttpBackend { port } => Some(("127.0.0.1".to_string(), *port)),
            Self::HttpEndpoint {
                host,
                port,
                tls: false,
            } => Some((host.clone(), *port)),
            Self::HttpEndpoint { tls: true, .. } | Self::StaticDir { .. } => None,
            Self::MultiRoute { rules } => rules.iter().find_map(|r| match &r.target {
                RouteTarget::HttpBackend { port } => Some(("127.0.0.1".to_string(), *port)),
                RouteTarget::HttpEndpoint {
                    host,
                    port,
                    tls: false,
                } => Some((host.clone(), *port)),
                RouteTarget::HttpEndpoint { tls: true, .. } | RouteTarget::StaticDir { .. } => None,
            }),
        }
    }
}

fn normalize_route_prefix(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let without_trailing = trimmed.trim_end_matches('/');
    if without_trailing.is_empty() {
        Some("/")
    } else {
        Some(without_trailing)
    }
}

fn match_segment_prefix(req_path: &str, norm_prefix: &str) -> Option<String> {
    if norm_prefix == "/" {
        return Some(if req_path.is_empty() {
            "/".to_string()
        } else {
            req_path.to_string()
        });
    }
    let rest = req_path.strip_prefix(norm_prefix)?;
    if rest.is_empty() {
        Some("/".to_string())
    } else if rest.starts_with('/') {
        Some(rest.to_string())
    } else {
        None
    }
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

    #[test]
    fn multi_route_matches_longest_segment_prefix_without_partial_collision() {
        let target = UpstreamTarget::MultiRoute {
            rules: vec![
                PrefixRoute {
                    path_prefix: "/".into(),
                    target: RouteTarget::StaticDir {
                        path: PathBuf::from("dist"),
                    },
                    strip_prefix: false,
                },
                PrefixRoute {
                    path_prefix: "/api".into(),
                    target: RouteTarget::HttpBackend { port: 8001 },
                    strip_prefix: true,
                },
                PrefixRoute {
                    path_prefix: "/api/admin".into(),
                    target: RouteTarget::HttpBackend { port: 8002 },
                    strip_prefix: true,
                },
            ],
        };

        assert_eq!(
            target.resolve_for_path("/api/admin/users"),
            Some((RouteTarget::HttpBackend { port: 8002 }, Some("/users".into())))
        );
        assert_eq!(
            target.resolve_for_path("/api"),
            Some((RouteTarget::HttpBackend { port: 8001 }, Some("/".into())))
        );
        assert_eq!(
            target.resolve_for_path("/api/items"),
            Some((RouteTarget::HttpBackend { port: 8001 }, Some("/items".into())))
        );
        assert_eq!(
            target.resolve_for_path("/apiv2/items"),
            Some((
                RouteTarget::StaticDir {
                    path: PathBuf::from("dist")
                },
                None
            ))
        );
    }
}
