use crate::byok::ByokRegistry;
use crate::egress::{is_private_or_loopback_ip, EgressDecision, EgressRegistry};
use crate::pac::generate_pac_script;
use crate::routes::{extract_app_id, RouteTable, RouteTarget};
use bytes::Bytes;
use http::header::{
    ALLOW, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST, PROXY_AUTHENTICATE,
    PROXY_AUTHORIZATION, TE, TRAILER, UPGRADE,
};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type GatewayBody = BoxBody<Bytes, BoxError>;

const MAX_TUNNEL_HEADER_BYTES: usize = 64 * 1024;
const TUNNEL_HEADER_TIMEOUT: Duration = Duration::from_secs(10);
static PROXY_CONNECTION: HeaderName = HeaderName::from_static("proxy-connection");
static KEEP_ALIVE: HeaderName = HeaderName::from_static("keep-alive");

pub(crate) async fn handle_request(
    req: Request<Incoming>,
    routes: RouteTable,
    byok: ByokRegistry,
    egress: EgressRegistry,
    gateway_port: u16,
    shutdown: CancellationToken,
) -> Result<Response<GatewayBody>, hyper::Error> {
    if req.method() == Method::CONNECT {
        return Ok(handle_connect(req, &routes, &egress, shutdown).await);
    }

    if let Some(authority) = req.uri().authority() {
        let authority_str = authority.as_str();
        if let Some(app_id) = extract_app_id(authority_str) {
            return Ok(dispatch_app_request(req, &routes, &app_id, shutdown).await);
        }
        if is_local_gateway_authority(authority_str, gateway_port) {
            return Ok(handle_direct_request(req, gateway_port, &byok).await);
        }
        if let Some(egress_app_id) = authenticate_egress_request(&req, &egress) {
            return Ok(handle_egress_http(req, &egress, &egress_app_id, shutdown).await);
        }
        return Ok(text_response(
            StatusCode::FORBIDDEN,
            "Gateway only proxies *.fictil.local origins",
        ));
    }

    if let Some(host_header) = req.headers().get(HOST) {
        let Ok(host) = host_header.to_str() else {
            return Ok(text_response(StatusCode::BAD_REQUEST, "Invalid Host header"));
        };
        if let Some(app_id) = extract_app_id(host) {
            return Ok(dispatch_app_request(req, &routes, &app_id, shutdown).await);
        }
        if !is_local_gateway_authority(host, gateway_port) {
            return Ok(text_response(
                StatusCode::FORBIDDEN,
                "Gateway only accepts loopback or *.fictil.local Host headers",
            ));
        }
    }

    Ok(handle_direct_request(req, gateway_port, &byok).await)
}

fn is_local_gateway_authority(authority: &str, gateway_port: u16) -> bool {
    let trimmed = authority.trim().to_ascii_lowercase();
    let expected_port = gateway_port.to_string();
    let (host, port) = if let Some(rest) = trimmed.strip_prefix('[') {
        match rest.split_once(']') {
            Some((ipv6, suffix)) => {
                if ipv6 != "::1" {
                    return false;
                }
                match suffix.strip_prefix(':') {
                    Some(p) => ("::1", Some(p)),
                    None if suffix.is_empty() => ("::1", None),
                    None => return false,
                }
            }
            None => return false,
        }
    } else if let Some((h, p)) = trimmed.rsplit_once(':') {
        (h, Some(p))
    } else {
        (trimmed.as_str(), None)
    };

    let is_loopback = matches!(host, "127.0.0.1" | "localhost" | "::1");
    is_loopback && port.map(|p| p == expected_port).unwrap_or(true)
}

async fn handle_direct_request(
    req: Request<Incoming>,
    gateway_port: u16,
    byok: &ByokRegistry,
) -> Response<GatewayBody> {
    let path = req.uri().path();
    let method = req.method();

    if path == "/pac.js" {
        return serve_pac_response(method, gateway_port);
    }

    if let Some(rest) = path.strip_prefix("/pac/") {
        if let Some(app_id) = rest.strip_suffix(".js") {
            if fictil_core::validate_app_id(app_id).is_err() {
                return text_response(StatusCode::BAD_REQUEST, "Invalid app_id in PAC path");
            }
            return serve_pac_response(method, gateway_port);
        }
        return text_response(StatusCode::NOT_FOUND, "Not found");
    }

    if let Some(rest) = path.strip_prefix("/v1/byok/") {
        let rest_owned = rest.to_string();
        return byok.handle_request(req, &rest_owned).await;
    }

    text_response(StatusCode::NOT_FOUND, "Not found")
}

fn authenticate_egress_request(req: &Request<Incoming>, egress: &EgressRegistry) -> Option<String> {
    let header_val = req.headers().get(PROXY_AUTHORIZATION)?.to_str().ok()?;
    egress.authenticate_proxy_header(header_val)
}

fn parse_authority_host_port(authority: &str, default_port: u16) -> Option<(String, u16)> {
    let trimmed = authority.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('@') {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (ipv6, suffix) = rest.split_once(']')?;
        let port = if suffix.is_empty() {
            default_port
        } else {
            suffix.strip_prefix(':')?.parse::<u16>().ok()?
        };
        return Some((ipv6.to_string(), port));
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':') {
        let port = port_str.parse::<u16>().ok()?;
        if host.is_empty() || port == 0 {
            return None;
        }
        return Some((host.to_string(), port));
    }
    Some((trimmed.to_string(), default_port))
}

async fn resolve_egress_socket_addr(
    egress: &EgressRegistry,
    host: &str,
    port: u16,
) -> Result<std::net::SocketAddr, String> {
    if let Some(override_addr) = egress.test_host_override(host) {
        return Ok(override_addr);
    }
    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("DNS resolution failed for {host}:{port}: {e}"))?;
    let mut selected = None;
    for addr in addrs {
        if is_private_or_loopback_ip(addr.ip()) {
            return Err(format!(
                "blocked SSRF/DNS-rebinding attempt to private/loopback IP {}",
                addr.ip()
            ));
        }
        if selected.is_none() {
            selected = Some(addr);
        }
    }
    selected.ok_or_else(|| format!("DNS returned no addresses for {host}:{port}"))
}

async fn handle_egress_connect(
    req: Request<Incoming>,
    egress: &EgressRegistry,
    app_id: &str,
    authority: &str,
    shutdown: CancellationToken,
) -> Response<GatewayBody> {
    let Some((host, port)) = parse_authority_host_port(authority, 443) else {
        return text_response(StatusCode::BAD_REQUEST, "Invalid CONNECT authority");
    };

    if let EgressDecision::Deny { reason } = egress.evaluate_and_audit(app_id, &host, port) {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header("x-fictil-guard-blocked", reason.as_str())
            .body(full_body(format!("Blocked by Fictil Guard: {reason}")))
            .expect("valid response");
    }

    let addr = match resolve_egress_socket_addr(egress, &host, port).await {
        Ok(addr) => addr,
        Err(err) => return text_response(StatusCode::FORBIDDEN, err),
    };

    let mut upstream = match TcpStream::connect(addr).await {
        Ok(s) => s,
        Err(err) => {
            return text_response(
                StatusCode::BAD_GATEWAY,
                format!("Failed to connect to {host}:{port}: {err}"),
            );
        }
    };

    let upgrade = hyper::upgrade::on(req);
    tokio::spawn(async move {
        let upgraded = tokio::select! {
            _ = shutdown.cancelled() => return,
            res = upgrade => match res {
                Ok(io) => io,
                Err(_) => return,
            }
        };
        let mut client_io = TokioIo::new(upgraded);
        tokio::select! {
            _ = shutdown.cancelled() => {}
            _ = tokio::io::copy_bidirectional(&mut client_io, &mut upstream) => {}
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .body(empty_body())
        .expect("valid response")
}

async fn handle_egress_http(
    req: Request<Incoming>,
    egress: &EgressRegistry,
    app_id: &str,
    shutdown: CancellationToken,
) -> Response<GatewayBody> {
    let Some(authority) = req.uri().authority().map(|a| a.as_str().to_string()) else {
        return text_response(StatusCode::BAD_REQUEST, "Missing proxy target authority");
    };
    let Some((host, port)) = parse_authority_host_port(&authority, 80) else {
        return text_response(StatusCode::BAD_REQUEST, "Invalid proxy target authority");
    };

    if let EgressDecision::Deny { reason } = egress.evaluate_and_audit(app_id, &host, port) {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header("x-fictil-guard-blocked", reason.as_str())
            .body(full_body(format!("Blocked by Fictil Guard: {reason}")))
            .expect("valid response");
    }

    let addr = match resolve_egress_socket_addr(egress, &host, port).await {
        Ok(addr) => addr,
        Err(err) => return text_response(StatusCode::FORBIDDEN, err),
    };

    let stream = match TcpStream::connect(addr).await {
        Ok(s) => s,
        Err(err) => {
            return text_response(
                StatusCode::BAD_GATEWAY,
                format!("Failed to connect to {host}:{port}: {err}"),
            );
        }
    };

    let origin_uri = to_origin_form_uri(req.uri());
    let host_header = if port == 80 {
        host.clone()
    } else {
        format_host_port(&host, port)
    };
    let Ok(host_val) = HeaderValue::from_str(&host_header) else {
        return text_response(StatusCode::BAD_REQUEST, "Invalid target host header");
    };

    let (mut parts, body) = req.into_parts();
    parts.uri = origin_uri;
    parts.version = http::Version::HTTP_11;
    strip_hop_by_hop_headers(&mut parts.headers, false);
    parts.headers.insert(HOST, host_val);

    let (mut sender, conn) =
        match hyper::client::conn::http1::handshake(TokioIo::new(stream)).await {
            Ok(pair) => pair,
            Err(err) => {
                return text_response(
                    StatusCode::BAD_GATEWAY,
                    format!("Upstream handshake failed: {err}"),
                );
            }
        };
    tokio::spawn(async move {
        tokio::select! {
            _ = conn => {}
            _ = shutdown.cancelled() => {}
        }
    });

    match sender.send_request(Request::from_parts(parts, body)).await {
        Ok(mut resp) => {
            strip_hop_by_hop_headers(resp.headers_mut(), false);
            resp.map(|b| b.map_err(|err| -> BoxError { Box::new(err) }).boxed())
        }
        Err(err) => text_response(
            StatusCode::BAD_GATEWAY,
            format!("Upstream request failed: {err}"),
        ),
    }
}

async fn handle_connect(
    req: Request<Incoming>,
    routes: &RouteTable,
    egress: &EgressRegistry,
    shutdown: CancellationToken,
) -> Response<GatewayBody> {
    let authority = req
        .uri()
        .authority()
        .map(|a| a.as_str().to_string())
        .or_else(|| {
            req.headers()
                .get(HOST)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        });

    let Some(app_id) = authority.as_deref().and_then(extract_app_id) else {
        if let (Some(auth), Some(egress_app_id)) = (
            authority.as_deref(),
            authenticate_egress_request(&req, egress),
        ) {
            return handle_egress_connect(req, egress, &egress_app_id, auth, shutdown).await;
        }
        return text_response(
            StatusCode::FORBIDDEN,
            "CONNECT is only allowed for *.fictil.local origins",
        );
    };

    let Some(target) = routes.get(&app_id) else {
        return text_response(StatusCode::NOT_FOUND, "Unknown app route");
    };

    let Some((target_ip, port)) = target.primary_connect_endpoint() else {
        return text_response(
            StatusCode::NOT_IMPLEMENTED,
            "CONNECT is not supported for static directory or TLS routes",
        );
    };

    let mut backend = match TcpStream::connect((target_ip.as_str(), port)).await {
        Ok(stream) => stream,
        Err(err) => {
            return text_response(
                StatusCode::BAD_GATEWAY,
                format!("Failed to connect to backend {target_ip}:{port}: {err}"),
            );
        }
    };

    let target_host = format_host_port(&target_ip, port);
    let upgrade = hyper::upgrade::on(req);
    tokio::spawn(async move {
        let upgraded = tokio::select! {
            _ = shutdown.cancelled() => return,
            res = upgrade => match res {
                Ok(io) => io,
                Err(_) => return,
            }
        };
        let mut client_io = TokioIo::new(upgraded);
        tokio::select! {
            _ = shutdown.cancelled() => {}
            _ = relay_connect_with_host_rewrite(&mut client_io, &mut backend, &target_host) => {}
        }
    });

    Response::builder()
        .status(StatusCode::OK)
        .body(empty_body())
        .expect("valid response")
}

async fn relay_connect_with_host_rewrite<C, B>(
    client: &mut C,
    backend: &mut B,
    target_host: &str,
) -> std::io::Result<()>
where
    C: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    B: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];

    let header_end = loop {
        let read_res = tokio::time::timeout(TUNNEL_HEADER_TIMEOUT, client.read(&mut chunk)).await;
        let n = match read_res {
            // Fail closed on EOF or timeout before the header terminator arrives.
            Ok(Ok(0)) | Err(_) => return Ok(()),
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return Err(e),
        };

        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_end(&buf) {
            if pos > MAX_TUNNEL_HEADER_BYTES {
                return Ok(());
            }
            break pos;
        }
        if buf.len() >= MAX_TUNNEL_HEADER_BYTES {
            return Ok(());
        }
    };

    let Some(rewritten) = rewrite_raw_http_host(&buf[..header_end], target_host) else {
        return Ok(());
    };
    backend.write_all(&rewritten).await?;
    if buf.len() > header_end {
        backend.write_all(&buf[header_end..]).await?;
    }

    let _ = tokio::io::copy_bidirectional(client, backend).await;
    Ok(())
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|idx| idx + 4)
}

fn split_crlf(mut data: &[u8]) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        parts.push(&data[..pos]);
        data = &data[pos + 2..];
    }
    parts.push(data);
    parts
}

fn trim_ascii_bytes(mut bytes: &[u8]) -> &[u8] {
    while let Some((first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

fn rewrite_raw_http_host(header_block: &[u8], target_host: &str) -> Option<Vec<u8>> {
    let trimmed = header_block.strip_suffix(b"\r\n\r\n")?;
    let mut lines = split_crlf(trimmed).into_iter();
    let request_line = lines.next()?;
    if request_line.is_empty() || request_line.contains(&b'\r') || request_line.contains(&b'\n') {
        return None;
    }

    let mut out = Vec::with_capacity(header_block.len() + 32);
    out.extend_from_slice(request_line);
    out.extend_from_slice(b"\r\n");

    let mut wrote_host = false;
    for line in lines {
        if line.contains(&b'\r') || line.contains(&b'\n') {
            return None;
        }
        if let Some(colon) = line.iter().position(|&b| b == b':') {
            let trimmed_name = trim_ascii_bytes(&line[..colon]);
            if trimmed_name.eq_ignore_ascii_case(b"host") {
                if !wrote_host {
                    out.extend_from_slice(b"Host: ");
                    out.extend_from_slice(target_host.as_bytes());
                    out.extend_from_slice(b"\r\n");
                    wrote_host = true;
                }
                continue;
            }
            if trimmed_name.eq_ignore_ascii_case(b"proxy-connection")
                || trimmed_name.eq_ignore_ascii_case(b"proxy-authorization")
            {
                continue;
            }
        }
        out.extend_from_slice(line);
        out.extend_from_slice(b"\r\n");
    }

    if !wrote_host {
        out.extend_from_slice(b"Host: ");
        out.extend_from_slice(target_host.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    Some(out)
}

fn serve_pac_response(method: &Method, gateway_port: u16) -> Response<GatewayBody> {
    if method != Method::GET && method != Method::HEAD {
        return Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(ALLOW, "GET, HEAD")
            .body(full_body("Method not allowed"))
            .expect("valid response");
    }
    let script = generate_pac_script(gateway_port);
    let len = script.len();
    let body = if method == Method::HEAD {
        empty_body()
    } else {
        full_body(script)
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/x-ns-proxy-autoconfig; charset=utf-8")
        .header(CONTENT_LENGTH, len)
        .body(body)
        .expect("valid response")
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn rewrite_request_path(req: &mut Request<Incoming>, new_path: &str) -> Result<(), String> {
    let path_and_query = match req.uri().query() {
        Some(q) => format!("{new_path}?{q}"),
        None => new_path.to_string(),
    };
    let parsed: Uri = path_and_query
        .parse()
        .map_err(|e| format!("failed to rewrite route path {path_and_query:?}: {e}"))?;
    *req.uri_mut() = parsed;
    Ok(())
}

async fn dispatch_app_request(
    mut req: Request<Incoming>,
    routes: &RouteTable,
    app_id: &str,
    shutdown: CancellationToken,
) -> Response<GatewayBody> {
    let Some(target) = routes.get(app_id) else {
        return text_response(StatusCode::NOT_FOUND, "Unknown app route");
    };

    let Some((resolved, rewritten_path)) = target.resolve_for_path(req.uri().path()) else {
        return text_response(StatusCode::NOT_FOUND, "No matching route for path");
    };

    if let Some(new_path) = rewritten_path {
        if let Err(err) = rewrite_request_path(&mut req, &new_path) {
            return text_response(StatusCode::BAD_REQUEST, err);
        }
    }

    match resolved {
        RouteTarget::StaticDir { path } => serve_static(&path, &req).await,
        RouteTarget::HttpBackend { port } => proxy_http(req, "127.0.0.1", port, shutdown).await,
        RouteTarget::HttpEndpoint {
            host,
            port,
            tls: false,
        } => proxy_http(req, &host, port, shutdown).await,
        RouteTarget::HttpEndpoint { tls: true, .. } => text_response(
            StatusCode::NOT_IMPLEMENTED,
            "TLS upstream endpoints are not yet enabled in this gateway build",
        ),
    }
}

async fn proxy_http(
    mut req: Request<Incoming>,
    host: &str,
    port: u16,
    shutdown: CancellationToken,
) -> Response<GatewayBody> {
    let is_upgrade = is_upgrade_request(req.headers());
    let target_host = format_host_port(host, port);
    let host_value = match HeaderValue::from_str(&target_host) {
        Ok(v) => v,
        Err(_) => return text_response(StatusCode::INTERNAL_SERVER_ERROR, "Invalid backend host"),
    };

    let stream = match TcpStream::connect((host, port)).await {
        Ok(s) => s,
        Err(err) => {
            return text_response(
                StatusCode::BAD_GATEWAY,
                format!("Failed to connect to backend {target_host}: {err}"),
            );
        }
    };

    let origin_uri = to_origin_form_uri(req.uri());

    if is_upgrade {
        let client_upgrade = hyper::upgrade::on(&mut req);
        let (mut parts, _body) = req.into_parts();
        parts.uri = origin_uri;
        parts.version = http::Version::HTTP_11;
        strip_hop_by_hop_headers(&mut parts.headers, true);
        parts.headers.insert(HOST, host_value);

        let (mut sender, conn) = match hyper::client::conn::http1::handshake(TokioIo::new(stream)).await {
            Ok(pair) => pair,
            Err(err) => {
                return text_response(
                    StatusCode::BAD_GATEWAY,
                    format!("Backend handshake failed: {err}"),
                );
            }
        };
        let conn_shutdown = shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = conn.with_upgrades() => {}
                _ = conn_shutdown.cancelled() => {}
            }
        });

        let upstream_req = Request::from_parts(parts, empty_body());
        let mut upstream_resp = match sender.send_request(upstream_req).await {
            Ok(r) => r,
            Err(err) => {
                return text_response(
                    StatusCode::BAD_GATEWAY,
                    format!("Backend upgrade request failed: {err}"),
                );
            }
        };

        if upstream_resp.status() != StatusCode::SWITCHING_PROTOCOLS {
            strip_hop_by_hop_headers(upstream_resp.headers_mut(), false);
            return upstream_resp.map(|b| b.map_err(|err| -> BoxError { Box::new(err) }).boxed());
        }

        let status = upstream_resp.status();
        let version = upstream_resp.version();
        let mut resp_headers = upstream_resp.headers().clone();
        strip_hop_by_hop_headers(&mut resp_headers, true);
        let upstream_upgrade = hyper::upgrade::on(&mut upstream_resp);

        tokio::spawn(async move {
            tokio::select! {
                _ = shutdown.cancelled() => {}
                (client_res, upstream_res) = async { tokio::join!(client_upgrade, upstream_upgrade) } => {
                    if let (Ok(client_io), Ok(upstream_io)) = (client_res, upstream_res) {
                        let mut client_io = TokioIo::new(client_io);
                        let mut upstream_io = TokioIo::new(upstream_io);
                        let _ = tokio::io::copy_bidirectional(&mut client_io, &mut upstream_io).await;
                    }
                }
            }
        });

        let mut builder = Response::builder().status(status).version(version);
        if let Some(headers) = builder.headers_mut() {
            *headers = resp_headers;
        }
        return builder.body(empty_body()).expect("valid response");
    }

    let (mut parts, body) = req.into_parts();
    parts.uri = origin_uri;
    parts.version = http::Version::HTTP_11;
    strip_hop_by_hop_headers(&mut parts.headers, false);
    parts.headers.insert(HOST, host_value);

    let (mut sender, conn) = match hyper::client::conn::http1::handshake(TokioIo::new(stream)).await {
        Ok(pair) => pair,
        Err(err) => {
            return text_response(
                StatusCode::BAD_GATEWAY,
                format!("Backend handshake failed: {err}"),
            );
        }
    };
    tokio::spawn(async move {
        tokio::select! {
            _ = conn => {}
            _ = shutdown.cancelled() => {}
        }
    });

    let upstream_req = Request::from_parts(parts, body);
    match sender.send_request(upstream_req).await {
        Ok(mut resp) => {
            strip_hop_by_hop_headers(resp.headers_mut(), false);
            resp.map(|b| b.map_err(|err| -> BoxError { Box::new(err) }).boxed())
        }
        Err(err) => text_response(
            StatusCode::BAD_GATEWAY,
            format!("Backend request failed: {err}"),
        ),
    }
}

fn to_origin_form_uri(uri: &Uri) -> Uri {
    uri.path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/")
        .parse()
        .unwrap_or_else(|_| Uri::from_static("/"))
}

fn is_upgrade_request(headers: &HeaderMap) -> bool {
    let has_upgrade_header = headers.contains_key(UPGRADE);
    let has_connection_upgrade = headers.get_all(CONNECTION).iter().any(|value| {
        value
            .to_str()
            .ok()
            .map(|s| s.split(',').any(|tok| tok.trim().eq_ignore_ascii_case("upgrade")))
            .unwrap_or(false)
    });
    has_upgrade_header && has_connection_upgrade
}

pub(crate) fn strip_hop_by_hop_headers(headers: &mut HeaderMap, preserve_upgrade: bool) {
    let mut nominated = Vec::new();
    for value in headers.get_all(CONNECTION) {
        for raw_token in value.as_bytes().split(|&b| b == b',') {
            let token = trim_ascii_bytes(raw_token);
            if token.is_empty()
                || token.eq_ignore_ascii_case(b"connection")
                || token.eq_ignore_ascii_case(b"transfer-encoding")
                || (preserve_upgrade && token.eq_ignore_ascii_case(b"upgrade"))
            {
                continue;
            }
            if let Ok(name) = HeaderName::from_bytes(token) {
                nominated.push(name);
            }
        }
    }

    headers.remove(CONNECTION);
    for name in nominated {
        headers.remove(&name);
    }
    headers.remove(&PROXY_CONNECTION);
    headers.remove(PROXY_AUTHORIZATION);
    headers.remove(PROXY_AUTHENTICATE);
    headers.remove(&KEEP_ALIVE);
    headers.remove(TE);
    headers.remove(TRAILER);

    if preserve_upgrade {
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
    }
}

async fn serve_static(base_dir: &Path, req: &Request<Incoming>) -> Response<GatewayBody> {
    let method = req.method();
    if method != Method::GET && method != Method::HEAD {
        return Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(ALLOW, "GET, HEAD")
            .body(full_body("Method not allowed"))
            .expect("valid response");
    }

    let canonical_base = match tokio::fs::canonicalize(base_dir).await {
        Ok(p) => p,
        Err(_) => return text_response(StatusCode::NOT_FOUND, "Static directory not found"),
    };

    let decoded = match percent_decode_path(req.uri().path()) {
        Ok(p) => p,
        Err(status) => return text_response(status, "Invalid request path"),
    };

    if decoded.contains('\0') || decoded.contains('\\') || decoded.contains(':') {
        return text_response(StatusCode::FORBIDDEN, "Forbidden path");
    }

    let mut relative = PathBuf::new();
    let mut last_segment: Option<&str> = None;
    for seg in decoded.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return text_response(StatusCode::FORBIDDEN, "Path traversal forbidden");
        }
        relative.push(seg);
        last_segment = Some(seg);
    }

    let candidate = if relative.as_os_str().is_empty() {
        canonical_base.join("index.html")
    } else {
        canonical_base.join(&relative)
    };

    let resolved = match resolve_safe_file(&canonical_base, candidate, last_segment).await {
        Ok(path) => path,
        Err(status) => {
            let msg = if status == StatusCode::FORBIDDEN {
                "Path traversal forbidden"
            } else {
                "File not found"
            };
            return text_response(status, msg);
        }
    };

    let bytes = match tokio::fs::read(&resolved).await {
        Ok(b) => b,
        Err(_) => return text_response(StatusCode::NOT_FOUND, "File not found"),
    };

    let content_type = guess_content_type(&resolved);
    let len = bytes.len();
    let body = if method == Method::HEAD {
        empty_body()
    } else {
        full_body(bytes)
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, content_type)
        .header(CONTENT_LENGTH, len)
        .body(body)
        .expect("valid response")
}

async fn resolve_safe_file(
    canonical_base: &Path,
    candidate: PathBuf,
    last_segment: Option<&str>,
) -> Result<PathBuf, StatusCode> {
    if let Ok(meta) = tokio::fs::metadata(&candidate).await {
        let target = if meta.is_dir() {
            candidate.join("index.html")
        } else if meta.is_file() {
            candidate
        } else {
            return Err(StatusCode::NOT_FOUND);
        };

        return canonicalize_inside_base(canonical_base, &target).await;
    }

    let looks_like_file = last_segment.map(|s| s.contains('.')).unwrap_or(false);
    if looks_like_file {
        return Err(StatusCode::NOT_FOUND);
    }

    let spa_index = canonical_base.join("index.html");
    canonicalize_inside_base(canonical_base, &spa_index).await
}

async fn canonicalize_inside_base(canonical_base: &Path, target: &Path) -> Result<PathBuf, StatusCode> {
    let canonical_target = tokio::fs::canonicalize(target)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if !canonical_target.starts_with(canonical_base) {
        return Err(StatusCode::FORBIDDEN);
    }
    let meta = tokio::fs::metadata(&canonical_target)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if !meta.is_file() {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(canonical_target)
}

pub(crate) fn percent_decode_path(raw: &str) -> Result<String, StatusCode> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(StatusCode::BAD_REQUEST);
            }
            let hi = hex_val(bytes[i + 1]).ok_or(StatusCode::BAD_REQUEST)?;
            let lo = hex_val(bytes[i + 2]).ok_or(StatusCode::BAD_REQUEST)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| StatusCode::BAD_REQUEST)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn guess_content_type(path: &Path) -> String {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let essence = mime.essence_str();
    if mime.get_param(mime_guess::mime::CHARSET).is_none()
        && (essence.starts_with("text/")
            || matches!(
                essence,
                "application/javascript" | "application/json" | "application/xml"
            ))
    {
        format!("{essence}; charset=utf-8")
    } else {
        mime.to_string()
    }
}

fn text_response(status: StatusCode, body: impl Into<Bytes>) -> Response<GatewayBody> {
    let bytes = body.into();
    let len = bytes.len();
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(CONTENT_LENGTH, len)
        .body(full_body(bytes))
        .expect("valid response")
}

pub(crate) fn full_body(data: impl Into<Bytes>) -> GatewayBody {
    Full::new(data.into()).map_err(|never| match never {}).boxed()
}

pub(crate) fn empty_body() -> GatewayBody {
    Empty::new().map_err(|never| match never {}).boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrite_raw_http_host_handles_non_utf8_headers() {
        let raw = b"GET /ws HTTP/1.1\r\n\
Host: app1.fictil.local\r\n\
X-Binary: \xff\xfevalue\r\n\
Proxy-Authorization: Bearer secret\r\n\
Proxy-Connection: keep-alive\r\n\
Upgrade: websocket\r\n\r\n";

        let rewritten = rewrite_raw_http_host(raw, "127.0.0.1:5173")
            .expect("header block should be rewritten");

        assert!(rewritten.windows(b"Host: 127.0.0.1:5173\r\n".len()).any(|w| w == b"Host: 127.0.0.1:5173\r\n"));
        assert!(!rewritten.windows(b"app1.fictil.local".len()).any(|w| w == b"app1.fictil.local"));
        assert!(!rewritten.windows(b"Proxy-Authorization".len()).any(|w| w == b"Proxy-Authorization"));
        assert!(!rewritten.windows(b"Proxy-Connection".len()).any(|w| w == b"Proxy-Connection"));
        assert!(rewritten.windows(b"X-Binary: \xff\xfevalue\r\n".len()).any(|w| w == b"X-Binary: \xff\xfevalue\r\n"));
        assert!(rewritten.windows(b"Upgrade: websocket\r\n".len()).any(|w| w == b"Upgrade: websocket\r\n"));
    }

    #[tokio::test]
    async fn relay_connect_fails_closed_on_oversized_header() {
        let (mut client_writer, mut client_reader) = tokio::io::duplex(MAX_TUNNEL_HEADER_BYTES + 2048);
        let (mut backend_writer, mut backend_reader) = tokio::io::duplex(1024);

        let oversized = vec![b'A'; MAX_TUNNEL_HEADER_BYTES + 512];
        let writer = tokio::spawn(async move {
            let _ = client_writer.write_all(&oversized).await;
            let _ = client_writer.shutdown().await;
        });

        let relay = tokio::spawn(async move {
            let _ = relay_connect_with_host_rewrite(&mut client_reader, &mut backend_writer, "127.0.0.1:5173").await;
        });

        let mut received = Vec::new();
        backend_reader.read_to_end(&mut received).await.unwrap();
        let _ = writer.await;
        let _ = relay.await;

        assert!(received.is_empty(), "oversized header must not be forwarded to backend");
    }

    #[tokio::test]
    async fn relay_connect_fails_closed_on_incomplete_header_eof() {
        let (mut client_writer, mut client_reader) = tokio::io::duplex(1024);
        let (mut backend_writer, mut backend_reader) = tokio::io::duplex(1024);

        client_writer
            .write_all(b"GET /ws HTTP/1.1\r\nHost: app1.fictil.local\r\n")
            .await
            .unwrap();
        client_writer.shutdown().await.unwrap();

        relay_connect_with_host_rewrite(&mut client_reader, &mut backend_writer, "127.0.0.1:5173")
            .await
            .unwrap();
        drop(backend_writer);

        let mut received = Vec::new();
        backend_reader.read_to_end(&mut received).await.unwrap();
        assert!(received.is_empty(), "incomplete header must not be forwarded to backend");
    }

    #[test]
    fn strip_hop_by_hop_headers_upgrade_keeps_only_upgrade_token() {
        let mut headers = HeaderMap::new();
        headers.insert(CONNECTION, HeaderValue::from_static("keep-alive, upgrade, X-Hop-Secret"));
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
        headers.insert(HeaderName::from_static("x-hop-secret"), HeaderValue::from_static("leaked"));
        headers.insert(HeaderName::from_static("x-keep-me"), HeaderValue::from_static("ok"));
        headers.insert(TE, HeaderValue::from_static("trailers"));
        headers.insert(TRAILER, HeaderValue::from_static("X-Trailer"));
        headers.insert(&KEEP_ALIVE, HeaderValue::from_static("timeout=5"));
        headers.insert(&PROXY_CONNECTION, HeaderValue::from_static("keep-alive"));
        headers.insert(PROXY_AUTHORIZATION, HeaderValue::from_static("Bearer secret"));
        headers.insert(PROXY_AUTHENTICATE, HeaderValue::from_static("Basic"));

        strip_hop_by_hop_headers(&mut headers, true);

        assert_eq!(headers.get(CONNECTION).and_then(|v| v.to_str().ok()), Some("upgrade"));
        assert_eq!(headers.get(UPGRADE).and_then(|v| v.to_str().ok()), Some("websocket"));
        assert_eq!(headers.get("x-keep-me").and_then(|v| v.to_str().ok()), Some("ok"));
        assert!(headers.get("x-hop-secret").is_none());
        assert!(headers.get(TE).is_none());
        assert!(headers.get(TRAILER).is_none());
        assert!(headers.get(&KEEP_ALIVE).is_none());
        assert!(headers.get(&PROXY_CONNECTION).is_none());
        assert!(headers.get(PROXY_AUTHORIZATION).is_none());
        assert!(headers.get(PROXY_AUTHENTICATE).is_none());
    }
}
