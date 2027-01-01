use crate::byok::{ByokLease, ByokProxyConfig, ByokRegistry, ByokUpstreamConfig};
use crate::egress::{AppEgressPolicy, EgressProxyLease, EgressRegistry, NetworkAuditSink};
use crate::proxy;
use crate::routes::{normalize_app_id, RouteTable, UpstreamTarget};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::net::SocketAddr;
use std::time::Duration;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Error)]
pub enum GatewayError {
    #[error("gateway bind failed: {0}")]
    Bind(#[from] std::io::Error),
    #[error("invalid app_id: {0}")]
    InvalidAppId(String),
    #[error("invalid upstream base_url: {0}")]
    InvalidUpstreamUrl(String),
    #[error("failed to initialize BYOK HTTP client: {0}")]
    HttpClient(String),
}

pub struct GatewayServer {
    port: u16,
    routes: RouteTable,
    byok: ByokRegistry,
    egress: EgressRegistry,
    shutdown: CancellationToken,
    task: JoinHandle<()>,
}

impl GatewayServer {
    pub async fn start() -> Result<Self, GatewayError> {
        let byok = ByokRegistry::new()?;
        let egress = EgressRegistry::new();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let routes = RouteTable::new();
        let shutdown = CancellationToken::new();

        let accept_routes = routes.clone();
        let accept_byok = byok.clone();
        let accept_egress = egress.clone();
        let accept_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = accept_shutdown.cancelled() => {
                        break;
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _peer)) = accepted else {
                            continue;
                        };
                        let conn_routes = accept_routes.clone();
                        let conn_byok = accept_byok.clone();
                        let conn_egress = accept_egress.clone();
                        let conn_shutdown = accept_shutdown.clone();
                        connections.spawn(async move {
                            let io = TokioIo::new(stream);
                            let service_routes = conn_routes;
                            let service_byok = conn_byok;
                            let service_egress = conn_egress;
                            let service_shutdown = conn_shutdown.clone();
                            let service = service_fn(move |req| {
                                let routes = service_routes.clone();
                                let byok = service_byok.clone();
                                let egress = service_egress.clone();
                                let shutdown = service_shutdown.clone();
                                async move {
                                    proxy::handle_request(req, routes, byok, egress, port, shutdown).await
                                }
                            });
                            let conn = http1::Builder::new()
                                .serve_connection(io, service)
                                .with_upgrades();
                            tokio::pin!(conn);
                            tokio::select! {
                                _ = conn.as_mut() => {}
                                _ = conn_shutdown.cancelled() => {
                                    conn.as_mut().graceful_shutdown();
                                    let _ = tokio::time::timeout(Duration::from_millis(500), conn).await;
                                }
                            }
                        });
                    }
                }
                while connections.try_join_next().is_some() {}
            }

            let drain = async {
                while connections.join_next().await.is_some() {}
            };
            let _ = tokio::time::timeout(Duration::from_secs(2), drain).await;
        });

        Ok(Self {
            port,
            routes,
            byok,
            egress,
            shutdown,
            task,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn pac_url(&self) -> String {
        format!("http://127.0.0.1:{}/pac.js", self.port)
    }

    pub fn app_pac_url(&self, app_id: &str) -> String {
        format!(
            "http://127.0.0.1:{}/pac/{}.js",
            self.port,
            normalize_app_id(app_id)
        )
    }

    pub fn app_origin(app_id: &str) -> String {
        format!("http://{}.fictil.local/", normalize_app_id(app_id))
    }

    pub fn set_route(&self, app_id: &str, target: UpstreamTarget) {
        self.routes.set(app_id, target);
    }

    pub fn remove_route(&self, app_id: &str) {
        self.routes.remove(app_id);
    }

    pub fn issue_byok_token(
        &self,
        app_id: &str,
        upstream: ByokUpstreamConfig,
    ) -> Result<ByokLease, GatewayError> {
        self.byok.issue(self.port, app_id, upstream)
    }

    pub fn revoke_byok_token(&self, app_id: &str) {
        self.byok.revoke(app_id);
    }

    pub fn has_byok_token(&self, app_id: &str) -> bool {
        self.byok.has_token(app_id)
    }

    pub fn update_byok_upstream(
        &self,
        app_id: &str,
        upstream: ByokUpstreamConfig,
    ) -> Result<(), GatewayError> {
        self.byok.update_upstream(app_id, upstream)
    }

    pub fn update_all_byok_upstreams(
        &self,
        upstream: ByokUpstreamConfig,
    ) -> Result<(), GatewayError> {
        self.byok.update_all_upstreams(upstream)
    }

    pub fn set_byok_proxy_config(&self, proxy_cfg: &ByokProxyConfig) -> Result<(), GatewayError> {
        self.byok.set_proxy_config(proxy_cfg)
    }

    pub fn set_network_audit_sink(&self, sink: Option<NetworkAuditSink>) {
        self.egress.set_audit_sink(sink);
    }

    pub fn issue_or_update_egress_policy(
        &self,
        app_id: &str,
        policy: AppEgressPolicy,
    ) -> EgressProxyLease {
        self.egress
            .issue_or_update_policy(self.port, app_id, policy)
    }

    pub fn update_egress_policy(&self, app_id: &str, policy: AppEgressPolicy) {
        self.egress.update_policy(app_id, policy);
    }

    pub fn get_egress_policy(&self, app_id: &str) -> Option<AppEgressPolicy> {
        self.egress.get_policy(app_id)
    }

    pub fn allow_session_domain(&self, app_id: &str, domain: &str) {
        self.egress.allow_session_domain(app_id, domain);
    }

    pub fn allow_persistent_domain(&self, app_id: &str, domain: &str) {
        self.egress.allow_persistent_domain(app_id, domain);
    }

    pub fn block_domain(&self, app_id: &str, domain: &str) {
        self.egress.block_domain(app_id, domain);
    }

    pub fn revoke_egress_policy(&self, app_id: &str) {
        self.egress.revoke(app_id);
    }

    #[doc(hidden)]
    pub fn set_test_host_override(&self, host: &str, addr: SocketAddr) {
        self.egress.set_test_host_override(host, addr);
    }

    pub async fn shutdown(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
    }
}
