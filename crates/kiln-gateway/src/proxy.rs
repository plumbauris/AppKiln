use crate::pac::generate_pac_script;
use crate::routes::{extract_app_id, RouteTable, UpstreamTarget};
use bytes::Bytes;
use http::header::{
    ALLOW, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST, PROXY_AUTHENTICATE,
    PROXY_AUTHORIZATION, UPGRADE,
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

pub type GatewayBody = BoxBody<Bytes, hyper::Error>;

const MAX_TUNNEL_HEADER_BYTES: usize = 64 * 1024;
const TUNNEL_HEADER_TIMEOUT: Duration = Duration::from_secs(10);
static PROXY_CONNECTION: HeaderName = HeaderName::from_static("proxy-connection");
static KEEP_ALIVE: HeaderName = HeaderName::from_static("keep-alive");

pub async fn handle_request(
    req: Request<Incoming>,
    routes: RouteTable,
    gateway_port: u16,
    shutdown: CancellationToken,
) -> Result<Response<GatewayBody>, hyper::Error> {
    if req.method() == Method::CONNECT {
        return Ok(handle_connect(req, &routes, shutdown).await);
    }

    if let Some(authority) = req.uri().authority() {
        let authority_str = authority.as_str();
        if let Some(app_id) = extract_app_id(authority_str) {
            return Ok(dispatch_app_request(req, &routes, &app_id, shutdown).await);
        }
        if is_local_gateway_authority(authority_str, gateway_port) {
            return Ok(handle_direct_request(req, gateway_port));
        }
        return Ok(text_response(
            StatusCode::FORBIDDEN,
            "Gateway only proxies *.kiln.local origins",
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
                "Gateway only accepts loopback or *.kiln.local Host headers",
            ));
        }
    }

    Ok(handle_direct_request(req, gateway_port))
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

fn handle_direct_request(req: Request<Incoming>, gateway_port: u16) -> Response<GatewayBody> {
    let path = req.uri().path();
    let method = req.method();

    if path == "/pac.js" {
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
        return Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/x-ns-proxy-autoconfig; charset=utf-8")
            .header(CONTENT_LENGTH, len)
            .body(body)
            .expect("valid response");
    }

    if let Some(rest) = path.strip_prefix("/v1/byok/") {
        let app_id = rest.split('/').next().unwrap_or("");
        if app_id.is_empty() {
            return text_response(StatusCode::BAD_REQUEST, "Missing app_id in BYOK path");
        }
        let payload = serde_json::json!({
            "error": "byok_proxy_not_implemented",
            "message": "BYOK proxy is reserved for M1",
            "app_id": app_id,
        })
        .to_string();
        return Response::builder()
            .status(StatusCode::NOT_IMPLEMENTED)
            .header(CONTENT_TYPE, "application/json; charset=utf-8")
            .header(CONTENT_LENGTH, payload.len())
            .body(full_body(payload))
            .expect("valid response");
    }

    text_response(StatusCode::NOT_FOUND, "Not found")
}

async fn handle_connect(
    req: Request<Incoming>,
    routes: &RouteTable,
    shutdown: CancellationToken,
) -> Response<GatewayBody> {
    let authority = req
        .uri()
        .authority()
        .map(|a| a.as_str())
        .or_else(|| req.headers().get(HOST).and_then(|v| v.to_str().ok()));

    let Some(app_id) = authority.and_then(extract_app_id) else {
        return text_response(
            StatusCode::FORBIDDEN,
            "CONNECT is only allowed for *.kiln.local origins",
        );
    };

    let Some(target) = routes.get(&app_id) else {
        return text_response(StatusCode::NOT_FOUND, "Unknown app route");
    };

    let UpstreamTarget::HttpBackend { port } = target else {
        return text_response(
            StatusCode::NOT_IMPLEMENTED,
            "CONNECT is not supported for static directory routes",
        );
    };

    let mut backend = match TcpStream::connect(("127.0.0.1", port)).await {
        Ok(stream) => stream,
        Err(err) => {
            return text_response(
                StatusCode::BAD_GATEWAY,
                format!("Failed to connect to backend 127.0.0.1:{port}: {err}"),
            );
        }
    };

    let target_host = format!("127.0.0.1:{port}");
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
            Ok(Ok(0)) => {
                if !buf.is_empty() {
                    backend.write_all(&buf).await?;
                }
                return Ok(());
            }
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                if !buf.is_empty() {
                    backend.write_all(&buf).await?;
                }
                return Ok(());
            }
        };

        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_end(&buf) {
            break Some(pos);
        }
        if buf.len() >= MAX_TUNNEL_HEADER_BYTES {
            break None;
        }
    };

    if let Some(end) = header_end {
        let rewritten = rewrite_raw_http_host(&buf[..end], target_host);
        backend.write_all(&rewritten).await?;
        if buf.len() > end {
            backend.write_all(&buf[end..]).await?;
        }
    } else {
        backend.write_all(&buf).await?;
    }

    let _ = tokio::io::copy_bidirectional(client, backend).await;
    Ok(())
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|idx| idx + 4)
}

fn rewrite_raw_http_host(header_block: &[u8], target_host: &str) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(header_block) else {
        return header_block.to_vec();
    };
    let Some(trimmed) = text.strip_suffix("\r\n\r\n") else {
        return header_block.to_vec();
    };

    let mut lines = trimmed.split("\r\n");
    let Some(request_line) = lines.next() else {
        return header_block.to_vec();
    };

    let mut out = String::with_capacity(header_block.len() + 32);
    out.push_str(request_line);
    out.push_str("\r\n");

    let mut wrote_host = false;
    for line in lines {
        if let Some((name, _)) = line.split_once(':') {
            let trimmed_name = name.trim();
            if trimmed_name.eq_ignore_ascii_case("host") {
                if !wrote_host {
                    out.push_str("Host: ");
                    out.push_str(target_host);
                    out.push_str("\r\n");
                    wrote_host = true;
                }
                continue;
            }
            if trimmed_name.eq_ignore_ascii_case("proxy-connection")
                || trimmed_name.eq_ignore_ascii_case("proxy-authorization")
            {
                continue;
            }
        }
        out.push_str(line);
        out.push_str("\r\n");
    }

    if !wrote_host {
        out.push_str("Host: ");
        out.push_str(target_host);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out.into_bytes()
}

async fn dispatch_app_request(
    req: Request<Incoming>,
    routes: &RouteTable,
    app_id: &str,
    shutdown: CancellationToken,
) -> Response<GatewayBody> {
    let Some(target) = routes.get(app_id) else {
        return text_response(StatusCode::NOT_FOUND, "Unknown app route");
    };

    match target {
        UpstreamTarget::StaticDir { path } => serve_static(&path, &req).await,
        UpstreamTarget::HttpBackend { port } => proxy_http(req, port, shutdown).await,
    }
}

async fn proxy_http(
    mut req: Request<Incoming>,
    port: u16,
    shutdown: CancellationToken,
) -> Response<GatewayBody> {
    let is_upgrade = is_upgrade_request(req.headers());
    let target_host = format!("127.0.0.1:{port}");
    let host_value = match HeaderValue::from_str(&target_host) {
        Ok(v) => v,
        Err(_) => return text_response(StatusCode::INTERNAL_SERVER_ERROR, "Invalid backend host"),
    };

    let stream = match TcpStream::connect(("127.0.0.1", port)).await {
        Ok(s) => s,
        Err(err) => {
            return text_response(
                StatusCode::BAD_GATEWAY,
                format!("Failed to connect to backend 127.0.0.1:{port}: {err}"),
            );
        }
    };

    let origin_uri = to_origin_form_uri(req.uri());

    if is_upgrade {
        let client_upgrade = hyper::upgrade::on(&mut req);
        let (mut parts, _body) = req.into_parts();
        parts.uri = origin_uri;
        parts.version = http::Version::HTTP_11;
        strip_proxy_headers(&mut parts.headers, true);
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
            strip_proxy_response_headers(upstream_resp.headers_mut());
            return upstream_resp.map(|b| b.boxed());
        }

        let status = upstream_resp.status();
        let version = upstream_resp.version();
        let mut resp_headers = upstream_resp.headers().clone();
        strip_proxy_response_headers(&mut resp_headers);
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
    strip_proxy_headers(&mut parts.headers, false);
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
            strip_proxy_response_headers(resp.headers_mut());
            resp.map(|b| b.boxed())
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

fn strip_proxy_headers(headers: &mut HeaderMap, preserve_connection: bool) {
    headers.remove(&PROXY_CONNECTION);
    headers.remove(PROXY_AUTHORIZATION);
    headers.remove(PROXY_AUTHENTICATE);
    if !preserve_connection {
        headers.remove(&KEEP_ALIVE);
        headers.remove(CONNECTION);
    }
}

fn strip_proxy_response_headers(headers: &mut HeaderMap) {
    headers.remove(&PROXY_CONNECTION);
    headers.remove(PROXY_AUTHENTICATE);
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

fn percent_decode_path(raw: &str) -> Result<String, StatusCode> {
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

fn full_body(data: impl Into<Bytes>) -> GatewayBody {
    Full::new(data.into()).map_err(|never| match never {}).boxed()
}

fn empty_body() -> GatewayBody {
    Empty::new().map_err(|never| match never {}).boxed()
}
