use crate::protocol::{IpcError, WireRequestOut, WireResponseIn, JSONRPC_VERSION};
use serde_json::Value;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY};

const RETRY_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug)]
pub struct IpcClient {
    pipe: BufReader<NamedPipeClient>,
    next_id: u64,
}

impl IpcClient {
    /// Opens a single non-retrying connection to the Named Pipe server.
    pub async fn connect_once(pipe_name: &str) -> Result<Self, IpcError> {
        if pipe_name.trim().is_empty() {
            return Err(IpcError::InvalidPipeName(
                "pipe name must not be empty".into(),
            ));
        }
        let client = ClientOptions::new().open(pipe_name)?;
        Ok(Self {
            pipe: BufReader::new(client),
            next_id: 1,
        })
    }

    pub async fn connect_with_retry(pipe_name: &str, timeout: Duration) -> Result<Self, IpcError> {
        if pipe_name.trim().is_empty() {
            return Err(IpcError::InvalidPipeName(
                "pipe name must not be empty".into(),
            ));
        }

        let start = Instant::now();
        loop {
            match Self::connect_once(pipe_name).await {
                Ok(client) => return Ok(client),
                Err(IpcError::Io(err)) if is_retryable_pipe_error(&err) => {
                    let elapsed = start.elapsed();
                    if elapsed >= timeout {
                        return Err(IpcError::ConnectTimeout {
                            pipe_name: pipe_name.to_string(),
                            timeout,
                        });
                    }
                    let wait = RETRY_INTERVAL.min(timeout - elapsed);
                    tokio::time::sleep(wait).await;
                }
                Err(err) => return Err(err),
            }
        }
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, IpcError> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);

        let request = WireRequestOut {
            jsonrpc: JSONRPC_VERSION,
            id,
            method,
            params: &params,
        };
        let mut payload = serde_json::to_vec(&request)?;
        payload.push(b'\n');

        let stream = self.pipe.get_mut();
        stream.write_all(&payload).await?;
        stream.flush().await?;

        let mut line = String::new();
        let bytes_read = self.pipe.read_line(&mut line).await?;
        if bytes_read == 0 {
            return Err(IpcError::ConnectionClosed);
        }

        let response: WireResponseIn = serde_json::from_str(&line)?;
        if response.jsonrpc != JSONRPC_VERSION {
            return Err(IpcError::Protocol(format!(
                "unexpected jsonrpc version \"{}\"",
                response.jsonrpc
            )));
        }
        if response.id != id {
            return Err(IpcError::Protocol(format!(
                "mismatched response id: expected {id}, got {}",
                response.id
            )));
        }
        if let Some(err) = response.error {
            return Err(IpcError::Rpc(err));
        }
        response
            .result
            .ok_or_else(|| IpcError::Protocol("response contained neither result nor error".into()))
    }
}

fn is_retryable_pipe_error(err: &std::io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(code) if code == ERROR_PIPE_BUSY.0 as i32 || code == ERROR_FILE_NOT_FOUND.0 as i32
    )
}
