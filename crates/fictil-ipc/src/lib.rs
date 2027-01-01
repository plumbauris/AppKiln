pub mod client;
pub mod protocol;
pub mod security;
pub mod server;
pub mod studio;
pub mod transport;

pub use client::IpcClient;
pub use protocol::{
    DaemonStatus, IpcError, RpcError, RpcHandler, RpcRequest, RpcResponse, JSONRPC_VERSION,
};
pub use security::{build_user_only_sddl, current_user_sid_string, default_pipe_name};
pub use server::IpcServer;
pub use studio::{studio_message_window_class, STUDIO_WM_QUIT, STUDIO_WM_SHOW_MAIN};
pub use transport::{IpcEndpoint, IpcTransport, NamedPipeTransport};
