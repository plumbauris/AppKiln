use crate::driver::SandboxError;
use std::net::TcpListener;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout, Instant};

const MAX_PORT_ATTEMPTS: usize = 16;
const POLL_INTERVAL: Duration = Duration::from_millis(50);

pub struct PortBroker;

impl PortBroker {
    /// Allocates an available non-privileged TCP port bound to `127.0.0.1`.
    pub fn allocate_loopback_port() -> Result<u16, SandboxError> {
        for _ in 0..MAX_PORT_ATTEMPTS {
            let listener = TcpListener::bind("127.0.0.1:0")
                .map_err(|e| SandboxError::Port(format!("failed to bind loopback port: {e}")))?;
            let port = listener
                .local_addr()
                .map_err(|e| SandboxError::Port(format!("failed to read local_addr: {e}")))?
                .port();
            if port >= 1024 {
                return Ok(port);
            }
        }
        Err(SandboxError::Port(
            "failed to allocate non-privileged loopback port (>= 1024)".into(),
        ))
    }

    /// Polls an `http://` URL until it responds with a 2xx or 3xx status or `timeout_dur` expires.
    pub async fn wait_http_ready(url: &str, timeout_dur: Duration) -> Result<(), SandboxError> {
        let target = parse_http_url(url)?;
        let deadline = Instant::now() + timeout_dur;

        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(SandboxError::Timeout(format!(
                    "HTTP endpoint not ready within {timeout_dur:?}: {url}"
                )));
            }
            let remaining = deadline - now;

            if matches!(timeout(remaining, probe_http_once(&target)).await, Ok(Ok(()))) {
                return Ok(());
            }

            let wait = POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now()));
            if wait.is_zero() {
                return Err(SandboxError::Timeout(format!(
                    "HTTP endpoint not ready within {timeout_dur:?}: {url}"
                )));
            }
            sleep(wait).await;
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct HttpTarget {
    host: String,
    port: u16,
    host_header: String,
    path_and_query: String,
}

fn parse_http_url(url: &str) -> Result<HttpTarget, SandboxError> {
    if url.chars().any(|c| c == '\r' || c == '\n' || c.is_ascii_control()) {
        return Err(SandboxError::InvalidConfig(format!(
            "HTTP URL contains control characters: {url:?}"
        )));
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return Err(SandboxError::InvalidConfig(format!(
            "only http:// URLs are supported for readiness probes: {url}"
        )));
    };
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() || authority.chars().any(char::is_whitespace) {
        return Err(SandboxError::InvalidConfig(format!(
            "invalid authority in HTTP URL: {url}"
        )));
    }
    if path_and_query.chars().any(char::is_whitespace) {
        return Err(SandboxError::InvalidConfig(format!(
            "invalid path in HTTP URL: {url}"
        )));
    }

    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return Err(SandboxError::InvalidConfig(format!(
                "unterminated IPv6 host in HTTP URL: {url}"
            )));
        };
        if ipv6.is_empty() {
            return Err(SandboxError::InvalidConfig(format!(
                "empty IPv6 host in HTTP URL: {url}"
            )));
        }
        let port = if let Some(port_str) = tail.strip_prefix(':') {
            port_str
                .parse::<u16>()
                .map_err(|_| SandboxError::InvalidConfig(format!("invalid port in URL: {url}")))?
        } else if tail.is_empty() {
            80
        } else {
            return Err(SandboxError::InvalidConfig(format!(
                "invalid authority tail in HTTP URL: {url}"
            )));
        };
        (ipv6.to_string(), port)
    } else if let Some((h, port_str)) = authority.rsplit_once(':') {
        if h.is_empty() {
            return Err(SandboxError::InvalidConfig(format!(
                "empty host in HTTP URL: {url}"
            )));
        }
        let port = port_str
            .parse::<u16>()
            .map_err(|_| SandboxError::InvalidConfig(format!("invalid port in URL: {url}")))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), 80)
    };

    Ok(HttpTarget {
        host,
        port,
        host_header: authority.to_string(),
        path_and_query,
    })
}

async fn probe_http_once(target: &HttpTarget) -> Result<(), SandboxError> {
    let mut stream = TcpStream::connect((target.host.as_str(), target.port)).await?;
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        target.path_and_query, target.host_header
    );
    stream.write_all(req.as_bytes()).await?;

    let mut buf = [0u8; 512];
    let n = stream.read(&mut buf).await?;
    if n == 0 {
        return Err(SandboxError::Port("empty HTTP response".into()));
    }
    let status = parse_http_status_code(&buf[..n])
        .ok_or_else(|| SandboxError::Port("malformed HTTP status line".into()))?;
    if (200..400).contains(&status) {
        Ok(())
    } else {
        Err(SandboxError::Port(format!("HTTP status {status} not ready")))
    }
}

fn parse_http_status_code(bytes: &[u8]) -> Option<u16> {
    let line_end = bytes.iter().position(|&b| b == b'\r' || b == b'\n').unwrap_or(bytes.len());
    let line = std::str::from_utf8(&bytes[..line_end]).ok()?;
    let mut parts = line.split_whitespace();
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    parts.next()?.parse::<u16>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_urls_and_rejects_invalid_schemes_or_crlf() {
        assert_eq!(
            parse_http_url("http://127.0.0.1:5173/api/health?x=1").unwrap(),
            HttpTarget {
                host: "127.0.0.1".into(),
                port: 5173,
                host_header: "127.0.0.1:5173".into(),
                path_and_query: "/api/health?x=1".into(),
            }
        );
        assert_eq!(
            parse_http_url("http://[::1]:8080").unwrap(),
            HttpTarget {
                host: "::1".into(),
                port: 8080,
                host_header: "[::1]:8080".into(),
                path_and_query: "/".into(),
            }
        );
        assert!(parse_http_url("https://127.0.0.1:443/").is_err());
        assert!(parse_http_url("http://127.0.0.1:80/\r\nX-Injected: 1").is_err());
    }

    #[test]
    fn parses_http_status_lines() {
        assert_eq!(parse_http_status_code(b"HTTP/1.1 200 OK\r\n"), Some(200));
        assert_eq!(parse_http_status_code(b"HTTP/1.0 302 Found\n"), Some(302));
        assert_eq!(parse_http_status_code(b"INVALID"), None);
    }
}
