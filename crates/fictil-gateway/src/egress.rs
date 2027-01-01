use fictil_core::{NetworkAuditDecision, NetworkAuditEvent, NetworkPolicy};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub type NetworkAuditSink = Arc<dyn Fn(NetworkAuditEvent) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEgressPolicy {
    pub policy: NetworkPolicy,
    pub allowed_domains: Vec<String>,
    pub session_allowed_domains: Vec<String>,
    pub blocked_domains: Vec<String>,
}

impl Default for AppEgressPolicy {
    fn default() -> Self {
        Self {
            policy: NetworkPolicy::Offline,
            allowed_domains: Vec::new(),
            session_allowed_domains: Vec::new(),
            blocked_domains: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressProxyLease {
    pub app_id: String,
    pub token: String,
    pub proxy_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EgressDecision {
    Allow,
    Deny { reason: String },
}

struct EgressEntry {
    token: String,
    policy: AppEgressPolicy,
}

#[derive(Default)]
struct EgressInner {
    entries: HashMap<String, EgressEntry>,
    audit_sink: Option<NetworkAuditSink>,
    test_host_overrides: HashMap<String, SocketAddr>,
}

#[derive(Clone, Default)]
pub struct EgressRegistry {
    inner: Arc<RwLock<EgressInner>>,
}

impl EgressRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_audit_sink(&self, sink: Option<NetworkAuditSink>) {
        self.inner
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .audit_sink = sink;
    }

    #[doc(hidden)]
    pub fn set_test_host_override(&self, host: &str, addr: SocketAddr) {
        self.inner
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .test_host_overrides
            .insert(normalize_host(host), addr);
    }

    pub(crate) fn test_host_override(&self, host: &str) -> Option<SocketAddr> {
        self.inner
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .test_host_overrides
            .get(&normalize_host(host))
            .copied()
    }

    /// Issues (or reuses an existing) per-app egress proxy credential and sets `policy`.
    /// Reusing the active token lets live running apps pick up policy updates with zero restart.
    pub fn issue_or_update_policy(
        &self,
        gateway_port: u16,
        app_id: &str,
        policy: AppEgressPolicy,
    ) -> EgressProxyLease {
        let key = app_id.trim().to_ascii_lowercase();
        let mut guard = self.inner.write().unwrap_or_else(|p| p.into_inner());
        let token = match guard.entries.get_mut(&key) {
            Some(existing) => {
                existing.policy = normalize_policy(policy);
                existing.token.clone()
            }
            None => {
                let token = format!("fictil-tok-egress-{}", Uuid::new_v4().simple());
                guard.entries.insert(
                    key.clone(),
                    EgressEntry {
                        token: token.clone(),
                        policy: normalize_policy(policy),
                    },
                );
                token
            }
        };
        let proxy_url = format!("http://{key}:{token}@127.0.0.1:{gateway_port}");
        EgressProxyLease {
            app_id: key,
            token,
            proxy_url,
        }
    }

    pub fn update_policy(&self, app_id: &str, policy: AppEgressPolicy) {
        let key = app_id.trim().to_ascii_lowercase();
        let mut guard = self.inner.write().unwrap_or_else(|p| p.into_inner());
        let normalized = normalize_policy(policy);
        if let Some(existing) = guard.entries.get_mut(&key) {
            existing.policy = normalized;
        } else {
            let token = format!("fictil-tok-egress-{}", Uuid::new_v4().simple());
            guard.entries.insert(
                key,
                EgressEntry {
                    token,
                    policy: normalized,
                },
            );
        }
    }

    pub fn get_policy(&self, app_id: &str) -> Option<AppEgressPolicy> {
        let key = app_id.trim().to_ascii_lowercase();
        self.inner
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .entries
            .get(&key)
            .map(|e| e.policy.clone())
    }

    pub fn allow_session_domain(&self, app_id: &str, domain: &str) {
        let key = app_id.trim().to_ascii_lowercase();
        let dom = normalize_host(domain);
        if dom.is_empty() {
            return;
        }
        let mut guard = self.inner.write().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = guard.entries.get_mut(&key) {
            entry.policy.blocked_domains.retain(|d| d != &dom);
            if !entry.policy.session_allowed_domains.contains(&dom) {
                entry.policy.session_allowed_domains.push(dom);
            }
        }
    }

    pub fn allow_persistent_domain(&self, app_id: &str, domain: &str) {
        let key = app_id.trim().to_ascii_lowercase();
        let dom = normalize_host(domain);
        if dom.is_empty() {
            return;
        }
        let mut guard = self.inner.write().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = guard.entries.get_mut(&key) {
            entry.policy.blocked_domains.retain(|d| d != &dom);
            if !entry.policy.allowed_domains.contains(&dom) {
                entry.policy.allowed_domains.push(dom);
            }
        }
    }

    pub fn block_domain(&self, app_id: &str, domain: &str) {
        let key = app_id.trim().to_ascii_lowercase();
        let dom = normalize_host(domain);
        if dom.is_empty() {
            return;
        }
        let mut guard = self.inner.write().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = guard.entries.get_mut(&key) {
            entry.policy.allowed_domains.retain(|d| d != &dom);
            entry.policy.session_allowed_domains.retain(|d| d != &dom);
            if !entry.policy.blocked_domains.contains(&dom) {
                entry.policy.blocked_domains.push(dom);
            }
        }
    }

    pub fn revoke(&self, app_id: &str) {
        let key = app_id.trim().to_ascii_lowercase();
        self.inner
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .entries
            .remove(&key);
    }

    /// Authenticates `Proxy-Authorization: Basic <base64(app_id:token)>` and returns `app_id`.
    pub fn authenticate_proxy_header(&self, header_value: &str) -> Option<String> {
        let trimmed = header_value.trim();
        let (scheme, encoded) = trimmed.split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("basic") {
            return None;
        }
        let decoded = decode_base64_ascii(encoded.trim())?;
        let cred = String::from_utf8(decoded).ok()?;
        let (raw_app_id, provided_token) = cred.split_once(':')?;
        let key = raw_app_id.trim().to_ascii_lowercase();
        let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
        let entry = guard.entries.get(&key)?;
        if constant_time_eq(entry.token.as_bytes(), provided_token.as_bytes()) {
            Some(key)
        } else {
            None
        }
    }

    /// Evaluates whether `app_id` may connect to `host:port` and emits an audit event.
    pub fn evaluate_and_audit(&self, app_id: &str, host: &str, port: u16) -> EgressDecision {
        let key = app_id.trim().to_ascii_lowercase();
        let norm_host = normalize_host(host);
        let (decision, sink) = {
            let guard = self.inner.read().unwrap_or_else(|p| p.into_inner());
            let has_override = guard.test_host_overrides.contains_key(&norm_host);
            let decision = if norm_host.is_empty() {
                EgressDecision::Deny {
                    reason: "invalid_host".into(),
                }
            } else if !has_override && is_private_or_loopback_host(&norm_host) {
                EgressDecision::Deny {
                    reason: "private_or_loopback_blocked".into(),
                }
            } else if let Some(entry) = guard.entries.get(&key) {
                evaluate_policy(&entry.policy, &norm_host)
            } else {
                EgressDecision::Deny {
                    reason: "unknown_app_policy".into(),
                }
            };
            (decision, guard.audit_sink.clone())
        };

        if let Some(sink) = sink {
            let (audit_decision, reason) = match &decision {
                EgressDecision::Allow => (NetworkAuditDecision::Allowed, None),
                EgressDecision::Deny { reason } => {
                    (NetworkAuditDecision::Blocked, Some(reason.clone()))
                }
            };
            sink(NetworkAuditEvent {
                id: 0,
                app_id: key,
                timestamp: current_utc_rfc3339(),
                host: norm_host,
                port: Some(port),
                decision: audit_decision,
                reason,
            });
        }

        decision
    }
}

pub fn evaluate_policy(policy: &AppEgressPolicy, host: &str) -> EgressDecision {
    let norm = normalize_host(host);
    if policy
        .blocked_domains
        .iter()
        .any(|pat| matches_domain_pattern(&norm, pat))
    {
        return EgressDecision::Deny {
            reason: "domain_blocked".into(),
        };
    }

    match policy.policy {
        NetworkPolicy::Offline => EgressDecision::Deny {
            reason: "network_policy_offline".into(),
        },
        NetworkPolicy::Allowlist => {
            let allowed = policy
                .allowed_domains
                .iter()
                .chain(policy.session_allowed_domains.iter())
                .any(|pat| matches_domain_pattern(&norm, pat));
            if allowed {
                EgressDecision::Allow
            } else {
                EgressDecision::Deny {
                    reason: "domain_not_in_allowlist".into(),
                }
            }
        }
        NetworkPolicy::Full => EgressDecision::Allow,
    }
}

/// Matches a normalized hostname against an exact domain (`api.openai.com`) or
/// subdomain wildcard (`*.openai.com`).
pub fn matches_domain_pattern(host: &str, pattern: &str) -> bool {
    let h = normalize_host(host);
    let p = normalize_host(pattern);
    if h.is_empty() || p.is_empty() {
        return false;
    }
    if let Some(suffix) = p.strip_prefix("*.") {
        if suffix.is_empty() {
            return false;
        }
        if let Some(prefix) = h.strip_suffix(suffix) {
            return prefix.ends_with('.') && prefix.len() > 1;
        }
        return false;
    }
    h == p
}

pub fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&trimmed)
        .to_string()
}

pub fn is_private_or_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_unspecified()
                // CGNAT 100.64.0.0/10
                || (o[0] == 100 && (o[1] & 0b1100_0000) == 64)
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_private_or_loopback_ip(IpAddr::V4(mapped));
            }
            let seg = v6.segments();
            v6.is_loopback()
                || v6.is_multicast()
                || v6.is_unspecified()
                // Unique local fc00::/7
                || (seg[0] & 0xfe00) == 0xfc00
                // Link-local fe80::/10
                || (seg[0] & 0xffc0) == 0xfe80
        }
    }
}

pub fn is_private_or_loopback_host(host: &str) -> bool {
    let norm = normalize_host(host);
    if norm == "localhost" || norm.ends_with(".localhost") || norm.ends_with(".local") {
        return true;
    }
    if let Ok(ip) = norm.parse::<IpAddr>() {
        return is_private_or_loopback_ip(ip);
    }
    false
}

fn normalize_policy(mut policy: AppEgressPolicy) -> AppEgressPolicy {
    policy.allowed_domains = policy
        .allowed_domains
        .into_iter()
        .map(|d| normalize_host(&d))
        .filter(|d| !d.is_empty())
        .collect();
    policy.session_allowed_domains = policy
        .session_allowed_domains
        .into_iter()
        .map(|d| normalize_host(&d))
        .filter(|d| !d.is_empty())
        .collect();
    policy.blocked_domains = policy
        .blocked_domains
        .into_iter()
        .map(|d| normalize_host(&d))
        .filter(|d| !d.is_empty())
        .collect();
    policy
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn decode_base64_ascii(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.chunks_exact(4) {
        let mut vals = [0u8; 4];
        let mut pad = 0usize;
        for (idx, &b) in chunk.iter().enumerate() {
            if b == b'=' {
                if idx < 2 {
                    return None;
                }
                pad += 1;
                vals[idx] = 0;
            } else {
                if pad > 0 {
                    return None;
                }
                vals[idx] = match b {
                    b'A'..=b'Z' => b - b'A',
                    b'a'..=b'z' => b - b'a' + 26,
                    b'0'..=b'9' => b - b'0' + 52,
                    b'+' => 62,
                    b'/' => 63,
                    _ => return None,
                };
            }
        }
        let n = ((vals[0] as u32) << 18)
            | ((vals[1] as u32) << 12)
            | ((vals[2] as u32) << 6)
            | (vals[3] as u32);
        out.push(((n >> 16) & 0xff) as u8);
        if pad < 2 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if pad == 0 {
            out.push((n & 0xff) as u8);
        }
    }
    Some(out)
}

fn current_utc_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let secs_of_day = secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_domain_pattern_exact_and_wildcard() {
        assert!(matches_domain_pattern("api.openai.com", "api.openai.com"));
        assert!(matches_domain_pattern("API.OPENAI.COM.", "api.openai.com"));
        assert!(matches_domain_pattern("api.openai.com", "*.openai.com"));
        assert!(matches_domain_pattern("a.b.openai.com", "*.openai.com"));
        assert!(!matches_domain_pattern("openai.com", "*.openai.com"));
        assert!(!matches_domain_pattern("evilopenai.com", "*.openai.com"));
    }

    #[test]
    fn private_and_loopback_hosts_are_detected() {
        for bad in [
            "127.0.0.1",
            "localhost",
            "sub.localhost",
            "10.0.0.1",
            "172.16.5.2",
            "192.168.1.5",
            "169.254.169.254",
            "100.64.0.1",
            "::1",
            "[fe80::1]",
            "demo.fictil.local",
        ] {
            assert!(
                is_private_or_loopback_host(bad),
                "expected {bad:?} to be flagged private/loopback"
            );
        }
        assert!(!is_private_or_loopback_host("api.openai.com"));
        assert!(!is_private_or_loopback_host("1.1.1.1"));
    }

    #[test]
    fn policy_evaluation_enforces_blocked_override_and_hot_updates() {
        let reg = EgressRegistry::new();
        let lease = reg.issue_or_update_policy(
            50000,
            "demo",
            AppEgressPolicy {
                policy: NetworkPolicy::Allowlist,
                allowed_domains: vec!["*.github.com".into()],
                session_allowed_domains: vec![],
                blocked_domains: vec![],
            },
        );
        assert!(lease.token.starts_with("fictil-tok-egress-"));

        assert_eq!(
            reg.evaluate_and_audit("demo", "api.github.com", 443),
            EgressDecision::Allow
        );
        assert!(matches!(
            reg.evaluate_and_audit("demo", "telemetry.evil.com", 443),
            EgressDecision::Deny { .. }
        ));

        // Hot allow for current session without reissuing token.
        reg.allow_session_domain("demo", "telemetry.evil.com");
        assert_eq!(
            reg.evaluate_and_audit("demo", "telemetry.evil.com", 443),
            EgressDecision::Allow
        );

        // Permanent block overrides both session and persistent allowlists.
        reg.block_domain("demo", "api.github.com");
        assert!(matches!(
            reg.evaluate_and_audit("demo", "api.github.com", 443),
            EgressDecision::Deny { .. }
        ));
    }
}
