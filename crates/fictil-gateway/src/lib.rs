pub mod byok;
pub mod egress;
pub mod pac;
pub mod proxy;
pub mod routes;
pub mod server;

pub use byok::{ByokLease, ByokProxyConfig, ByokUpstreamConfig};
pub use egress::{
    evaluate_policy, is_private_or_loopback_host, is_private_or_loopback_ip,
    matches_domain_pattern, normalize_host, AppEgressPolicy, EgressDecision, EgressProxyLease,
    EgressRegistry, NetworkAuditSink,
};
pub use pac::{generate_pac_script, FICTIL_DOMAIN_SUFFIX};
pub use routes::{extract_app_id, PrefixRoute, RouteTable, RouteTarget, UpstreamTarget};
pub use server::{GatewayError, GatewayServer};
