use crate::protocol::{
    IpcError, RpcError, RpcHandler, RpcResponse, WireRequestIn, WireResponseOut, JSONRPC_VERSION,
};
use crate::security::{query_handle_dacl_sddl, UserOnlySecurity};
use std::io::ErrorKind;
use std::os::windows::io::AsRawHandle;
use std::sync::Arc;
use tokio::io::{split, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use windows::Win32::Foundation::ERROR_NO_DATA;

pub struct IpcServer {
    pipe_name: String,
    security: UserOnlySecurity,
    first_listener: NamedPipeServer,
}

impl IpcServer {
    pub fn bind(pipe_name: &str) -> Result<Self, IpcError> {
        let security = UserOnlySecurity::for_current_user()?;
        let first_listener = bind_pipe_instance(pipe_name, &security, true)?;
        Ok(Self {
            pipe_name: pipe_name.to_string(),
            security,
            first_listener,
        })
    }

    /// Binds a Named Pipe server with an explicit SDDL security descriptor.
    ///
    /// Used by privileged services (such as `FictilGuard`) that must allow
    /// connections from the interactive desktop user while still rejecting
    /// AppContainer (`AC`), `Everyone` (`WD`), and remote SMB clients.
    pub fn bind_with_sddl(pipe_name: &str, sddl: &str) -> Result<Self, IpcError> {
        let security = UserOnlySecurity::from_sddl(sddl)?;
        let first_listener = bind_pipe_instance(pipe_name, &security, true)?;
        Ok(Self {
            pipe_name: pipe_name.to_string(),
            security,
            first_listener,
        })
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    pub fn query_dacl_sddl(&self) -> Result<String, IpcError> {
        query_handle_dacl_sddl(self.first_listener.as_raw_handle())
    }

    pub async fn serve<H: RpcHandler + 'static>(
        self,
        handler: Arc<H>,
        shutdown: CancellationToken,
    ) -> Result<(), IpcError> {
        let mut current = self.first_listener;
        let mut connections = JoinSet::new();

        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {
                    break;
                }
                res = current.connect() => {
                    if let Err(e) = &res {
                        if !is_disconnect(e) {
                            return Err(IpcError::Io(res.unwrap_err()));
                        }
                    }

                    let connected = current;
                    // Bind the next pipe instance with the exact same user-SID DACL and
                    // `reject_remote_clients(true)` before reaping finished tasks or spawning
                    // the handler to minimize the zero-listener window.
                    current = bind_pipe_instance(&self.pipe_name, &self.security, false)?;
                    while connections.try_join_next().is_some() {}

                    if res.is_ok() {
                        let handler = Arc::clone(&handler);
                        let conn_shutdown = shutdown.clone();
                        connections.spawn(async move {
                            let _ = handle_connection(connected, handler, conn_shutdown).await;
                        });
                    } else {
                        drop(connected);
                    }
                }
            }
        }

        drop(current);
        while connections.join_next().await.is_some() {}
        Ok(())
    }
}

fn bind_pipe_instance(
    pipe_name: &str,
    security: &UserOnlySecurity,
    first_instance: bool,
) -> Result<NamedPipeServer, IpcError> {
    if pipe_name.trim().is_empty() {
        return Err(IpcError::InvalidPipeName(
            "pipe name must not be empty".into(),
        ));
    }
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first_instance)
        .reject_remote_clients(true);

    // SAFETY: `sa_ptr` points to a stack `SECURITY_ATTRIBUTES` whose `lpSecurityDescriptor`
    // stays valid for the duration of `create_with_security_attributes_raw`.
    security
        .with_security_attributes(|sa_ptr| unsafe {
            opts.create_with_security_attributes_raw(pipe_name, sa_ptr)
        })
        .map_err(IpcError::Io)
}

async fn handle_connection<H: RpcHandler + 'static>(
    pipe: NamedPipeServer,
    handler: Arc<H>,
    shutdown: CancellationToken,
) -> Result<(), IpcError> {
    let (read_half, mut write_half) = split(pipe);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    loop {
        line.clear();
        let bytes_read = tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            res = reader.read_line(&mut line) => match res {
                Ok(n) => n,
                Err(e) if is_disconnect(&e) => break,
                Err(e) => return Err(IpcError::Io(e)),
            },
        };
        if bytes_read == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }

        let response = match serde_json::from_str::<WireRequestIn>(&line) {
            Ok(req) if req.jsonrpc != JSONRPC_VERSION => RpcResponse::err(
                req.id,
                RpcError::invalid_request(format!(
                    "expected jsonrpc \"{JSONRPC_VERSION}\", got \"{}\"",
                    req.jsonrpc
                )),
            ),
            Ok(req) => match handler.handle(&req.method, req.params).await {
                Ok(result) => RpcResponse::ok(req.id, result),
                Err(err) => RpcResponse::err(req.id, err),
            },
            Err(e) => RpcResponse::err(0, RpcError::parse_error(e.to_string())),
        };

        let mut payload = serde_json::to_vec(&WireResponseOut::from_response(&response))?;
        payload.push(b'\n');
        let write_res = tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            res = async {
                write_half.write_all(&payload).await?;
                write_half.flush().await
            } => res,
        };
        match write_res {
            Ok(()) => {}
            Err(e) if is_disconnect(&e) => break,
            Err(e) => return Err(IpcError::Io(e)),
        }
    }

    Ok(())
}

fn is_disconnect(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::BrokenPipe
            | ErrorKind::UnexpectedEof
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
    ) || err.raw_os_error() == Some(ERROR_NO_DATA.0 as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::current_user_sid_string;

    #[tokio::test]
    async fn subsequent_pipe_instances_keep_user_only_dacl() {
        let sid = current_user_sid_string().unwrap();
        let security = UserOnlySecurity::for_current_user().unwrap();
        let pipe_name = format!(r"\\.\pipe\fictild-unit-{}", uuid::Uuid::new_v4());

        let first = bind_pipe_instance(&pipe_name, &security, true).unwrap();
        let second = bind_pipe_instance(&pipe_name, &security, false).unwrap();

        let first_sddl = query_handle_dacl_sddl(first.as_raw_handle()).unwrap();
        let second_sddl = query_handle_dacl_sddl(second.as_raw_handle()).unwrap();

        assert_eq!(first_sddl, second_sddl);
        assert!(second_sddl.contains(&sid));
        assert!(!second_sddl.contains("WD"));
        assert!(!second_sddl.contains("AU"));
    }

    #[test]
    fn is_disconnect_recognizes_transient_connect_errors() {
        assert!(is_disconnect(&std::io::Error::from(ErrorKind::BrokenPipe)));
        assert!(is_disconnect(&std::io::Error::from(
            ErrorKind::ConnectionReset
        )));
        assert!(is_disconnect(&std::io::Error::from(
            ErrorKind::ConnectionAborted
        )));
        assert!(is_disconnect(&std::io::Error::from(
            ErrorKind::UnexpectedEof
        )));
        assert!(is_disconnect(&std::io::Error::from_raw_os_error(
            ERROR_NO_DATA.0 as i32
        )));
        assert!(!is_disconnect(&std::io::Error::from(
            ErrorKind::PermissionDenied
        )));
    }
}
