use crate::aumid::validate_app_id;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use thiserror::Error;

pub const DEFAULT_WINDOW_WIDTH: u32 = 1180;
pub const DEFAULT_WINDOW_HEIGHT: u32 = 780;

#[derive(Debug, Error)]
pub enum WindowError {
    #[error("invalid app id: {0}")]
    InvalidAppId(String),

    #[error("failed to set AppUserModelID '{aumid}': {source}")]
    SetAumid {
        aumid: String,
        #[source]
        source: windows::core::Error,
    },

    #[error("failed to query AppUserModelID: {0}")]
    GetAumid(#[source] windows::core::Error),

    #[error("process AppUserModelID is not set")]
    AumidNotSet,

    #[error("AppUserModelID is not valid UTF-16: {0}")]
    InvalidAumidUtf16(#[from] std::string::FromUtf16Error),

    #[error("invalid window runner configuration: {0}")]
    InvalidConfig(String),

    #[error("window bridge error: {0}")]
    Bridge(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowMode {
    Web,
    Overlay,
}

impl WindowMode {
    pub fn as_cli_value(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Overlay => "overlay",
        }
    }
}

/// Launch configuration passed to standalone `appkiln-runner.exe --mode web`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebRunnerConfig {
    pub app_id: String,
    pub title: String,
    pub url: String,
    pub user_data_dir: PathBuf,
    pub pac_url: String,
    pub icon_path: Option<PathBuf>,
    pub width: u32,
    pub height: u32,
    pub smoke_script: Option<String>,
    pub smoke_output: Option<PathBuf>,
}

impl WebRunnerConfig {
    pub fn new(
        app_id: impl Into<String>,
        title: impl Into<String>,
        url: impl Into<String>,
        user_data_dir: PathBuf,
        pac_url: impl Into<String>,
    ) -> Self {
        Self {
            app_id: app_id.into(),
            title: title.into(),
            url: url.into(),
            user_data_dir,
            pac_url: pac_url.into(),
            icon_path: None,
            width: DEFAULT_WINDOW_WIDTH,
            height: DEFAULT_WINDOW_HEIGHT,
            smoke_script: None,
            smoke_output: None,
        }
    }

    pub fn validate(&self) -> Result<(), WindowError> {
        validate_app_id(&self.app_id)?;
        if self.title.trim().is_empty() {
            return Err(WindowError::InvalidConfig("title must not be empty".into()));
        }
        if self.url.trim().is_empty() {
            return Err(WindowError::InvalidConfig("url must not be empty".into()));
        }
        if self.user_data_dir.as_os_str().is_empty() {
            return Err(WindowError::InvalidConfig(
                "user_data_dir must not be empty".into(),
            ));
        }
        if self.pac_url.trim().is_empty() {
            return Err(WindowError::InvalidConfig(
                "pac_url must not be empty".into(),
            ));
        }
        if self.pac_url.contains([' ', '\t', '\r', '\n', '"']) {
            return Err(WindowError::InvalidConfig(
                "pac_url must not contain whitespace or quotes".into(),
            ));
        }
        if self.width == 0 || self.height == 0 {
            return Err(WindowError::InvalidConfig(
                "window width and height must be greater than zero".into(),
            ));
        }
        if self.smoke_script.is_some() != self.smoke_output.is_some() {
            return Err(WindowError::InvalidConfig(
                "--smoke-script and --smoke-output must be specified together".into(),
            ));
        }
        Ok(())
    }

    pub fn to_cli_args(&self) -> Vec<String> {
        let mut args = vec![
            "--mode".into(),
            WindowMode::Web.as_cli_value().into(),
            "--app-id".into(),
            self.app_id.clone(),
            "--title".into(),
            self.title.clone(),
            "--url".into(),
            self.url.clone(),
            "--user-data-dir".into(),
            self.user_data_dir.to_string_lossy().into_owned(),
            "--pac-url".into(),
            self.pac_url.clone(),
        ];
        if let Some(icon) = &self.icon_path {
            args.push("--icon".into());
            args.push(icon.to_string_lossy().into_owned());
        }
        if self.width != DEFAULT_WINDOW_WIDTH {
            args.push("--width".into());
            args.push(self.width.to_string());
        }
        if self.height != DEFAULT_WINDOW_HEIGHT {
            args.push("--height".into());
            args.push(self.height.to_string());
        }
        if let (Some(script), Some(output)) = (&self.smoke_script, &self.smoke_output) {
            args.push("--smoke-script".into());
            args.push(script.clone());
            args.push("--smoke-output".into());
            args.push(output.to_string_lossy().into_owned());
        }
        args
    }
}

/// Unified window control contract for hosted WebView2 apps and native GUI overlay windows.
#[async_trait]
pub trait WindowBridge: Send + Sync {
    fn mode(&self) -> WindowMode;
    async fn focus(&self) -> Result<(), WindowError>;
    async fn capture_png(&self) -> Result<Vec<u8>, WindowError>;
    async fn close(&self) -> Result<(), WindowError>;
}
