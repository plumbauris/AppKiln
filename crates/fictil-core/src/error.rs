use thiserror::Error;

#[derive(Debug, Error)]
pub enum FictilCoreError {
    #[error("invalid FictilRoot path: {0}")]
    InvalidRootPath(String),

    #[error("invalid setting: {0}")]
    InvalidSetting(String),

    #[error("invalid app id: {0}")]
    InvalidAppId(String),

    #[error("invalid manifest: {0}")]
    InvalidManifest(String),

    #[error("invalid secret key: {0}")]
    InvalidSecretKey(String),

    #[error("DPAPI error: {0}")]
    Dpapi(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}
