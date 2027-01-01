use crate::proxy::{self, empty_body, full_body, GatewayBody};
use crate::routes::normalize_app_id;
use crate::server::GatewayError;
use bytes::Bytes;
use futures_util::StreamExt;
use http::header::{
    ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, HOST,
    TRANSFER_ENCODING,
};
use http::{HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, BodyStream, StreamBody};
use hyper::body::{Body, Frame, Incoming};
use fictil_core::{validate_app_id, AiProviderKind, SecretRedactor, REDACTED_PLACEHOLDER};
use reqwest::redirect::Policy;
use reqwest::Url;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use uuid::Uuid;

const MAX_ERROR_BODY_BYTES: usize = 1024 * 1024;
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const BYOK_TOKEN_PREFIX: &str = "fictil-tok-";

static API_KEY_HEADER: HeaderName = HeaderName::from_static("api-key");
static X_API_KEY_HEADER: HeaderName = HeaderName::from_static("x-api-key");

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ByokProxyConfig {
    /// Inherit ambient process proxy environment variables (`HTTP_PROXY`/`HTTPS_PROXY`).
    #[default]
    KeepEnvDefault,
    /// Disable all proxies and connect directly.
    DirectNoProxy,
    /// Use explicit HTTP/HTTPS proxy URLs with loopback-safe bypass rules.
    Explicit {
        http_proxy: Option<String>,
        https_proxy: Option<String>,
        no_proxy: String,
    },
}

#[derive(Clone)]
pub struct ByokUpstreamConfig {
    pub provider: AiProviderKind,
    pub base_url: String,
    pub api_key: String,
    pub default_model: Option<String>,
}

impl fmt::Debug for ByokUpstreamConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ByokUpstreamConfig")
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("api_key", &"[REDACTED]")
            .field("default_model", &self.default_model)
            .finish()
    }
}

#[derive(Clone)]
pub struct ByokLease {
    pub app_id: String,
    pub token: String,
    pub base_url: String,
}

impl fmt::Debug for ByokLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ByokLease")
            .field("app_id", &self.app_id)
            .field("token", &"[REDACTED]")
            .field("base_url", &self.base_url)
            .finish()
    }
}

#[derive(Clone)]
struct ByokEntry {
    token: String,
    upstream: ByokUpstreamConfig,
    redactor: SecretRedactor,
}

struct ByokRegistryInner {
    leases: RwLock<HashMap<String, ByokEntry>>,
    client: RwLock<reqwest::Client>,
}

#[derive(Clone)]
pub(crate) struct ByokRegistry {
    inner: Arc<ByokRegistryInner>,
}

enum AuthResult {
    Authorized(ByokEntry),
    ForbiddenCrossApp,
    Unauthorized,
}

impl ByokRegistry {
    pub(crate) fn new() -> Result<Self, GatewayError> {
        Self::new_with_proxy(&ByokProxyConfig::KeepEnvDefault)
    }

    pub(crate) fn new_with_proxy(proxy_cfg: &ByokProxyConfig) -> Result<Self, GatewayError> {
        let client = build_byok_http_client(proxy_cfg)?;
        Ok(Self {
            inner: Arc::new(ByokRegistryInner {
                leases: RwLock::new(HashMap::new()),
                client: RwLock::new(client),
            }),
        })
    }

    pub(crate) fn set_proxy_config(&self, proxy_cfg: &ByokProxyConfig) -> Result<(), GatewayError> {
        let client = build_byok_http_client(proxy_cfg)?;
        let mut guard = self.inner.client.write().unwrap_or_else(|e| e.into_inner());
        *guard = client;
        Ok(())
    }

    pub(crate) fn issue(
        &self,
        gateway_port: u16,
        app_id: &str,
        upstream: ByokUpstreamConfig,
    ) -> Result<ByokLease, GatewayError> {
        validate_app_id(app_id).map_err(|err| GatewayError::InvalidAppId(err.to_string()))?;
        if upstream.provider == AiProviderKind::OpenAiCompatible {
            validate_upstream_base_url(&upstream.base_url)?;
        }

        let normalized = normalize_app_id(app_id);
        let token = generate_token();
        let redactor = SecretRedactor::new([upstream.api_key.clone()]);
        let entry = ByokEntry {
            token: token.clone(),
            upstream,
            redactor,
        };

        let mut guard = self.inner.leases.write().unwrap_or_else(|e| e.into_inner());
        guard.insert(normalized.clone(), entry);

        Ok(ByokLease {
            base_url: format!("http://127.0.0.1:{gateway_port}/v1/byok/{normalized}"),
            app_id: normalized,
            token,
        })
    }

    pub(crate) fn revoke(&self, app_id: &str) {
        let mut guard = self.inner.leases.write().unwrap_or_else(|e| e.into_inner());
        guard.remove(&normalize_app_id(app_id));
    }

    pub(crate) fn has_token(&self, app_id: &str) -> bool {
        let guard = self.inner.leases.read().unwrap_or_else(|e| e.into_inner());
        guard.contains_key(&normalize_app_id(app_id))
    }

    pub(crate) fn update_upstream(
        &self,
        app_id: &str,
        upstream: ByokUpstreamConfig,
    ) -> Result<(), GatewayError> {
        if upstream.provider == AiProviderKind::OpenAiCompatible {
            validate_upstream_base_url(&upstream.base_url)?;
        }
        let normalized = normalize_app_id(app_id);
        let redactor = SecretRedactor::new([upstream.api_key.clone()]);
        let mut guard = self.inner.leases.write().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(&normalized) {
            entry.upstream = upstream;
            entry.redactor = redactor;
        }
        Ok(())
    }

    pub(crate) fn update_all_upstreams(
        &self,
        upstream: ByokUpstreamConfig,
    ) -> Result<(), GatewayError> {
        if upstream.provider == AiProviderKind::OpenAiCompatible {
            validate_upstream_base_url(&upstream.base_url)?;
        }
        let mut guard = self.inner.leases.write().unwrap_or_else(|e| e.into_inner());
        for entry in guard.values_mut() {
            entry.upstream = upstream.clone();
            entry.redactor = SecretRedactor::new([upstream.api_key.clone()]);
        }
        Ok(())
    }

    fn verify(&self, app_id: &str, presented_token: &str) -> AuthResult {
        let guard = self.inner.leases.read().unwrap_or_else(|e| e.into_inner());
        let mut matched: Option<(String, ByokEntry)> = None;
        for (entry_app_id, entry) in guard.iter() {
            if constant_time_eq(presented_token.as_bytes(), entry.token.as_bytes()) {
                matched = Some((entry_app_id.clone(), entry.clone()));
            }
        }
        match matched {
            Some((owner, entry)) if owner == app_id => AuthResult::Authorized(entry),
            Some(_) => AuthResult::ForbiddenCrossApp,
            None => AuthResult::Unauthorized,
        }
    }

    pub(crate) async fn handle_request(
        &self,
        req: Request<Incoming>,
        rest: &str,
    ) -> Response<GatewayBody> {
        let (raw_app_id, raw_subpath) = match rest.split_once('/') {
            Some((id, sub)) => (id, sub),
            None => (rest, ""),
        };

        if raw_app_id.is_empty() {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "missing_app_id",
                "Missing app_id in BYOK path",
                "",
            );
        }

        if validate_app_id(raw_app_id).is_err() {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_app_id",
                "Invalid app_id in BYOK path",
                raw_app_id,
            );
        }

        let app_id = normalize_app_id(raw_app_id);

        let Some(presented_token) = extract_bearer_token(req.headers()) else {
            return json_error_response(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "Missing or malformed Authorization Bearer token",
                &app_id,
            );
        };

        let entry = match self.verify(&app_id, presented_token) {
            AuthResult::Authorized(entry) => entry,
            AuthResult::ForbiddenCrossApp => {
                return json_error_response(
                    StatusCode::FORBIDDEN,
                    "forbidden_cross_app_token",
                    "BYOK token is not valid for this app",
                    &app_id,
                );
            }
            AuthResult::Unauthorized => {
                return json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "unauthorized",
                    "Invalid or revoked BYOK token",
                    &app_id,
                );
            }
        };

        if let Err((status, code, msg)) = validate_subpath(raw_subpath) {
            return json_error_response(status, code, msg, &app_id);
        }

        if entry.upstream.provider != AiProviderKind::OpenAiCompatible {
            return json_error_response(
                StatusCode::NOT_IMPLEMENTED,
                "unsupported_byok_provider",
                "OpenAI-compatible BYOK proxy requires an OpenAI-compatible upstream provider or endpoint in M1",
                &app_id,
            );
        }

        let upstream_url = match build_upstream_url(
            &entry.upstream.base_url,
            raw_subpath,
            req.uri().query(),
        ) {
            Ok(url) => url,
            Err(msg) => {
                return json_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_upstream_url",
                    entry.redactor.redact(&msg),
                    &app_id,
                );
            }
        };

        self.forward_request(req, upstream_url, &entry, &app_id).await
    }

    async fn forward_request(
        &self,
        req: Request<Incoming>,
        upstream_url: Url,
        entry: &ByokEntry,
        app_id: &str,
    ) -> Response<GatewayBody> {
        let (parts, body) = req.into_parts();
        let method = parts.method;
        let mut req_headers = parts.headers;

        proxy::strip_hop_by_hop_headers(&mut req_headers, false);
        req_headers.remove(HOST);
        req_headers.remove(AUTHORIZATION);
        req_headers.remove(COOKIE);
        req_headers.remove(CONTENT_LENGTH);
        req_headers.remove(TRANSFER_ENCODING);
        // Disable upstream compression so SSE flushes immediately and error bodies can be redacted.
        req_headers.remove(ACCEPT_ENCODING);
        req_headers.remove(&API_KEY_HEADER);
        req_headers.remove(&X_API_KEY_HEADER);

        if !entry.upstream.api_key.is_empty() {
            let auth_value = format!("Bearer {}", entry.upstream.api_key);
            let Ok(header_value) = HeaderValue::from_str(&auth_value) else {
                return json_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "invalid_upstream_credential",
                    "Configured upstream API key cannot be formatted as an HTTP header",
                    app_id,
                );
            };
            req_headers.insert(AUTHORIZATION, header_value);
        }

        let client = self
            .inner
            .client
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut builder = client
            .request(method.clone(), upstream_url)
            .headers(req_headers);

        let skip_body =
            matches!(method, Method::GET | Method::HEAD) || body.size_hint().exact() == Some(0);
        if !skip_body {
            let req_stream = BodyStream::new(body).filter_map(|frame_res| async move {
                match frame_res {
                    Ok(frame) => frame.into_data().ok().map(Ok::<Bytes, std::io::Error>),
                    Err(err) => Some(Err(std::io::Error::other(err))),
                }
            });
            builder = builder.body(reqwest::Body::wrap_stream(req_stream));
        }

        let upstream_resp = match builder.send().await {
            Ok(resp) => resp,
            Err(err) => {
                let scrubbed = entry.redactor.redact(&err.to_string());
                return json_error_response(
                    StatusCode::BAD_GATEWAY,
                    "upstream_request_failed",
                    scrubbed,
                    app_id,
                );
            }
        };

        let status = upstream_resp.status();
        let mut resp_headers = upstream_resp.headers().clone();
        proxy::strip_hop_by_hop_headers(&mut resp_headers, false);
        resp_headers.remove(TRANSFER_ENCODING);

        if status.is_client_error() || status.is_server_error() {
            return build_redacted_error_response(
                status,
                resp_headers,
                upstream_resp,
                &entry.redactor,
                app_id,
            )
            .await;
        }

        let body_stream = upstream_resp.bytes_stream().map(|item| {
            item.map(Frame::data)
                .map_err(|err| -> Box<dyn std::error::Error + Send + Sync> { Box::new(err) })
        });
        let resp_body = BodyExt::boxed(StreamBody::new(body_stream));

        let mut response_builder = Response::builder().status(status);
        if let Some(headers) = response_builder.headers_mut() {
            *headers = resp_headers;
        }
        response_builder
            .body(resp_body)
            .unwrap_or_else(|_| {
                json_error_response(
                    StatusCode::BAD_GATEWAY,
                    "invalid_upstream_response",
                    "Failed to build gateway response from upstream",
                    app_id,
                )
            })
    }
}

async fn build_redacted_error_response(
    status: StatusCode,
    mut resp_headers: http::HeaderMap,
    upstream_resp: reqwest::Response,
    redactor: &SecretRedactor,
    app_id: &str,
) -> Response<GatewayBody> {
    resp_headers.remove(CONTENT_LENGTH);
    resp_headers.remove(CONTENT_ENCODING);

    let mut buf = Vec::new();
    let mut truncated = false;
    let mut stream = upstream_resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        match chunk_res {
            Ok(chunk) => {
                let remaining = MAX_ERROR_BODY_BYTES.saturating_sub(buf.len());
                if chunk.len() > remaining {
                    buf.extend_from_slice(&chunk[..remaining]);
                    truncated = true;
                    break;
                }
                buf.extend_from_slice(&chunk);
            }
            Err(err) => {
                let scrubbed = redactor.redact(&err.to_string());
                return json_error_response(
                    StatusCode::BAD_GATEWAY,
                    "upstream_stream_error",
                    scrubbed,
                    app_id,
                );
            }
        }
    }

    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        text.push_str("\n...[truncated]");
    }
    let scrubbed_body = Bytes::from(redactor.redact(&text));

    scrub_header_values(&mut resp_headers, redactor);
    resp_headers.insert(CONTENT_LENGTH, HeaderValue::from(scrubbed_body.len()));

    let mut response_builder = Response::builder().status(status);
    if let Some(headers) = response_builder.headers_mut() {
        *headers = resp_headers;
    }
    response_builder.body(full_body(scrubbed_body)).unwrap_or_else(|_| {
        json_error_response(
            StatusCode::BAD_GATEWAY,
            "invalid_upstream_response",
            "Failed to build scrubbed error response",
            app_id,
        )
    })
}

fn scrub_header_values(headers: &mut http::HeaderMap, redactor: &SecretRedactor) {
    let mut dirty_names: Vec<HeaderName> = Vec::new();
    for (name, value) in headers.iter() {
        let lossy = String::from_utf8_lossy(value.as_bytes());
        if redactor.redact(&lossy) != lossy && !dirty_names.contains(name) {
            dirty_names.push(name.clone());
        }
    }

    for name in dirty_names {
        let updated: Vec<HeaderValue> = headers
            .get_all(&name)
            .iter()
            .map(|value| {
                let lossy = String::from_utf8_lossy(value.as_bytes());
                let scrubbed = redactor.redact(&lossy);
                if scrubbed != lossy {
                    HeaderValue::from_bytes(scrubbed.as_bytes())
                        .unwrap_or_else(|_| HeaderValue::from_static(REDACTED_PLACEHOLDER))
                } else {
                    value.clone()
                }
            })
            .collect();
        headers.remove(&name);
        for value in updated {
            headers.append(&name, value);
        }
    }
}

fn build_byok_http_client(proxy_cfg: &ByokProxyConfig) -> Result<reqwest::Client, GatewayError> {
    let mut builder = reqwest::Client::builder()
        .redirect(Policy::none())
        .connect_timeout(UPSTREAM_CONNECT_TIMEOUT);
    builder = match proxy_cfg {
        ByokProxyConfig::KeepEnvDefault => builder,
        ByokProxyConfig::DirectNoProxy => builder.no_proxy(),
        ByokProxyConfig::Explicit {
            http_proxy,
            https_proxy,
            no_proxy,
        } => {
            let mut b = builder.no_proxy();
            let parsed_no_proxy = reqwest::NoProxy::from_string(no_proxy);
            if let Some(url) = http_proxy {
                if let Ok(proxy) = reqwest::Proxy::http(url) {
                    b = b.proxy(proxy.no_proxy(parsed_no_proxy.clone()));
                }
            }
            if let Some(url) = https_proxy {
                if let Ok(proxy) = reqwest::Proxy::https(url) {
                    b = b.proxy(proxy.no_proxy(parsed_no_proxy));
                }
            }
            b
        }
    };
    builder
        .build()
        .map_err(|err| GatewayError::HttpClient(err.to_string()))
}

fn generate_token() -> String {
    format!("{BYOK_TOKEN_PREFIX}{}", Uuid::new_v4().simple())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

fn extract_bearer_token(headers: &http::HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let header = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let raw = header.to_str().ok()?;
    let (scheme, rest) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = rest.trim();
    if token.is_empty() || token.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    Some(token)
}

fn validate_subpath(raw_subpath: &str) -> Result<(), (StatusCode, &'static str, &'static str)> {
    if raw_subpath.contains('\\') || raw_subpath.contains('\0') || raw_subpath.contains(':') {
        return Err((
            StatusCode::FORBIDDEN,
            "forbidden_subpath",
            "Forbidden character in BYOK subpath",
        ));
    }

    let decoded = proxy::percent_decode_path(raw_subpath).map_err(|status| {
        (
            status,
            "invalid_subpath",
            "Invalid percent-encoding in BYOK subpath",
        )
    })?;

    if decoded.contains('\\') || decoded.contains('\0') || decoded.contains(':') {
        return Err((
            StatusCode::FORBIDDEN,
            "forbidden_subpath",
            "Forbidden character in BYOK subpath",
        ));
    }

    if decoded.split('/').any(|seg| seg == "..") {
        return Err((
            StatusCode::FORBIDDEN,
            "path_traversal_forbidden",
            "Path traversal is forbidden in BYOK subpath",
        ));
    }

    Ok(())
}

fn validate_upstream_base_url(base_url: &str) -> Result<Url, GatewayError> {
    let trimmed = base_url.trim();
    let parsed = Url::parse(trimmed)
        .map_err(|err| GatewayError::InvalidUpstreamUrl(err.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(GatewayError::InvalidUpstreamUrl(format!(
            "unsupported scheme {:?}",
            parsed.scheme()
        )));
    }
    if parsed.host_str().is_none() {
        return Err(GatewayError::InvalidUpstreamUrl("missing host".to_string()));
    }
    if parsed.query().is_some() {
        return Err(GatewayError::InvalidUpstreamUrl(
            "upstream base_url must not contain a query string".to_string(),
        ));
    }
    if parsed.fragment().is_some() {
        return Err(GatewayError::InvalidUpstreamUrl(
            "upstream base_url must not contain a fragment".to_string(),
        ));
    }
    Ok(parsed)
}

fn build_upstream_url(
    base_url: &str,
    raw_subpath: &str,
    query: Option<&str>,
) -> Result<Url, String> {
    let base_parsed = validate_upstream_base_url(base_url).map_err(|e| e.to_string())?;
    let base = base_url.trim().trim_end_matches('/');
    let mut sub = raw_subpath.trim_start_matches('/');

    // Avoid duplicating `/v1/v1` when base_url already ends with `/v1` and subpath starts with `v1/`.
    if base.ends_with("/v1") {
        if sub == "v1" {
            sub = "";
        } else if let Some(stripped) = sub.strip_prefix("v1/") {
            sub = stripped;
        }
    }

    let mut joined = if sub.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{sub}")
    };

    if let Some(q) = query {
        if !q.is_empty() {
            joined.push('?');
            joined.push_str(q);
        }
    }

    let final_url = Url::parse(&joined).map_err(|err| err.to_string())?;
    if final_url.scheme() != base_parsed.scheme()
        || final_url.host_str() != base_parsed.host_str()
        || final_url.port_or_known_default() != base_parsed.port_or_known_default()
    {
        return Err("resolved upstream URL origin mismatch".to_string());
    }

    Ok(final_url)
}

fn json_error_response(
    status: StatusCode,
    error: &str,
    message: impl AsRef<str>,
    app_id: &str,
) -> Response<GatewayBody> {
    let payload = serde_json::json!({
        "error": error,
        "message": message.as_ref(),
        "app_id": app_id,
    })
    .to_string();
    let len = payload.len();
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json; charset=utf-8")
        .header(CONTENT_LENGTH, len)
        .body(if len == 0 {
            empty_body()
        } else {
            full_body(payload)
        })
        .expect("valid JSON error response")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_eq_checks_exact_bytes_and_length() {
        assert!(constant_time_eq(b"fictil-tok-abc", b"fictil-tok-abc"));
        assert!(!constant_time_eq(b"fictil-tok-abc", b"fictil-tok-abd"));
        assert!(!constant_time_eq(b"fictil-tok-abc", b"fictil-tok-ab"));
        assert!(!constant_time_eq(b"", b"a"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn build_upstream_url_deduplicates_only_v1_segment() {
        assert_eq!(
            build_upstream_url("http://127.0.0.1:8080/v1", "v1/models", None)
                .unwrap()
                .as_str(),
            "http://127.0.0.1:8080/v1/models"
        );
        assert_eq!(
            build_upstream_url("http://127.0.0.1:8080/v1/", "chat/completions", Some("a=1"))
                .unwrap()
                .as_str(),
            "http://127.0.0.1:8080/v1/chat/completions?a=1"
        );
        assert_eq!(
            build_upstream_url("http://127.0.0.1:8080/v1", "v1beta/models", None)
                .unwrap()
                .as_str(),
            "http://127.0.0.1:8080/v1/v1beta/models"
        );
        assert_eq!(
            build_upstream_url("http://127.0.0.1:8080/apiv1", "v1/models", None)
                .unwrap()
                .as_str(),
            "http://127.0.0.1:8080/apiv1/v1/models"
        );
        assert_eq!(
            build_upstream_url("http://127.0.0.1:8080", "v1/models", None)
                .unwrap()
                .as_str(),
            "http://127.0.0.1:8080/v1/models"
        );
    }

    #[test]
    fn scrub_header_values_handles_multiple_values_for_same_header() {
        let redactor = SecretRedactor::new(["sk-super-secret-value".to_string()]);
        let mut headers = http::HeaderMap::new();
        headers.append(
            HeaderName::from_static("x-err"),
            HeaderValue::from_static("first sk-super-secret-value"),
        );
        headers.append(
            HeaderName::from_static("x-err"),
            HeaderValue::from_static("clean value"),
        );
        scrub_header_values(&mut headers, &redactor);
        let vals: Vec<&str> = headers
            .get_all("x-err")
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(vals, vec!["first [REDACTED_SECRET]", "clean value"]);
    }

    #[test]
    fn scrub_header_values_redacts_non_ascii_utf8_and_obs_text_headers() {
        let secret = "sk-super-secret-value";
        let redactor = SecretRedactor::new([secret.to_string()]);
        let mut headers = http::HeaderMap::new();
        headers.append(
            HeaderName::from_static("x-utf8-err"),
            HeaderValue::from_bytes(format!("无效密钥 {secret} — rejected").as_bytes()).unwrap(),
        );
        headers.append(
            HeaderName::from_static("x-obs-err"),
            HeaderValue::from_bytes(format!("\u{00ff}key={secret}").as_bytes()).unwrap(),
        );
        let raw_invalid = [0xffu8, 0xfe, b' '];
        let mut obs_bytes = raw_invalid.to_vec();
        obs_bytes.extend_from_slice(secret.as_bytes());
        headers.append(
            HeaderName::from_static("x-raw-obs"),
            HeaderValue::from_bytes(&obs_bytes).unwrap(),
        );

        scrub_header_values(&mut headers, &redactor);

        for name in ["x-utf8-err", "x-obs-err", "x-raw-obs"] {
            let val = headers.get(name).expect("header must remain present");
            let text = String::from_utf8_lossy(val.as_bytes());
            assert!(!text.contains(secret), "{name} leaked secret: {text}");
            assert!(text.contains(REDACTED_PLACEHOLDER), "{name} missing placeholder: {text}");
        }
    }
}
