use crate::client::IpcClient;
use crate::protocol::IpcError;
use crate::security::default_pipe_name;
use crate::server::IpcServer;
use async_trait::async_trait;
use std::path::PathBuf;
use std::time::Duration;

/// Platform-neutral IPC endpoint descriptor.
///
/// Windows uses `WindowsNamedPipe`; future macOS/Linux ports plug into
/// `UnixSocket` without changing higher-level RPC contracts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IpcEndpoint {
    WindowsNamedPipe(String),
    UnixSocket(PathBuf),
}

impl IpcEndpoint {
    pub fn as_display_str(&self) -> String {
        match self {
            Self::WindowsNamedPipe(name) => name.clone(),
            Self::UnixSocket(path) => path.to_string_lossy().into_owned(),
        }
    }
}

/// Abstract local RPC transport boundary between daemon and UI/runner clients.
#[async_trait]
pub trait IpcTransport: Send + Sync {
    type Server;
    type Client;

    fn endpoint(&self) -> &IpcEndpoint;
    fn default_endpoint() -> Result<IpcEndpoint, IpcError>
    where
        Self: Sized;
    fn bind_server(&self) -> Result<Self::Server, IpcError>;
    async fn connect_once(&self) -> Result<Self::Client, IpcError>;
    async fn connect_with_retry(&self, timeout: Duration) -> Result<Self::Client, IpcError>;
}

/// Default Windows Named Pipe transport backed by user-SID DACL security.
#[derive(Clone, Debug)]
pub struct NamedPipeTransport {
    endpoint: IpcEndpoint,
}

impl NamedPipeTransport {
    pub fn new(endpoint: IpcEndpoint) -> Self {
        Self { endpoint }
    }

    pub fn from_pipe_name(pipe_name: impl Into<String>) -> Self {
        Self {
            endpoint: IpcEndpoint::WindowsNamedPipe(pipe_name.into()),
        }
    }

    fn pipe_name(&self) -> Result<&str, IpcError> {
        match &self.endpoint {
            IpcEndpoint::WindowsNamedPipe(name) if !name.trim().is_empty() => Ok(name.as_str()),
            IpcEndpoint::WindowsNamedPipe(_) => Err(IpcError::InvalidPipeName(
                "pipe name must not be empty".into(),
            )),
            IpcEndpoint::UnixSocket(_) => Err(IpcError::InvalidPipeName(
                "NamedPipeTransport does not support UnixSocket endpoints".into(),
            )),
        }
    }
}

#[async_trait]
impl IpcTransport for NamedPipeTransport {
    type Server = IpcServer;
    type Client = IpcClient;

    fn endpoint(&self) -> &IpcEndpoint {
        &self.endpoint
    }

    fn default_endpoint() -> Result<IpcEndpoint, IpcError> {
        Ok(IpcEndpoint::WindowsNamedPipe(default_pipe_name()?))
    }

    fn bind_server(&self) -> Result<Self::Server, IpcError> {
        IpcServer::bind(self.pipe_name()?)
    }

    async fn connect_once(&self) -> Result<Self::Client, IpcError> {
        IpcClient::connect_once(self.pipe_name()?).await
    }

    async fn connect_with_retry(&self, timeout: Duration) -> Result<Self::Client, IpcError> {
        IpcClient::connect_with_retry(self.pipe_name()?, timeout).await
    }
}
