use crate::aumid::validate_app_id;
use crate::geometry::RectPx;
use async_trait::async_trait;
use fictil_core::NetworkPolicy;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use thiserror::Error;

pub const DEFAULT_WINDOW_WIDTH: u32 = 1180;
pub const DEFAULT_WINDOW_HEIGHT: u32 = 780;
pub const MIN_BORDER_WIDTH_PX: u32 = 1;
pub const DEFAULT_BORDER_WIDTH_PX: u32 = 2;
pub const MAX_BORDER_WIDTH_PX: u32 = 8;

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

    #[error("invalid window handle: {0:#x}")]
    InvalidWindowHandle(usize),

    #[error("Win32 call '{context}' failed: {source}")]
    Win32 {
        context: &'static str,
        #[source]
        source: windows::core::Error,
    },

    #[error("window capture failed: {0}")]
    CaptureFailed(String),

    #[error("window capture PNG size {size_bytes} bytes exceeds limit {limit_bytes} bytes")]
    CaptureTooLarge {
        size_bytes: usize,
        limit_bytes: usize,
    },

    #[error("window tracker error: {0}")]
    Tracker(String),

    #[error("window bridge error: {0}")]
    Bridge(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowMode {
    Web,
    Overlay,
    Widget,
}

impl WindowMode {
    pub fn as_cli_value(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Overlay => "overlay",
            Self::Widget => "widget",
        }
    }
}

/// Visual style for the Fictil micro-border drawn around managed windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorderStyle {
    pub visible: bool,
    pub width_px: u32,
}

impl BorderStyle {
    pub fn new(visible: bool, width_px: u32) -> Self {
        Self {
            visible,
            width_px: width_px.clamp(MIN_BORDER_WIDTH_PX, MAX_BORDER_WIDTH_PX),
        }
    }

    pub fn clamped(self) -> Self {
        Self::new(self.visible, self.width_px)
    }
}

impl Default for BorderStyle {
    fn default() -> Self {
        Self {
            visible: true,
            width_px: DEFAULT_BORDER_WIDTH_PX,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ElementRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PickedElementInfo {
    pub selector: String,
    pub tag_name: String,
    pub text: String,
    pub rect: ElementRect,
    pub computed_style: BTreeMap<String, String>,
    pub framework_hint: Option<String>,
    pub page_url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserErrorKind {
    ConsoleError,
    RuntimeError,
    UnhandledRejection,
    NetworkError,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserErrorEntry {
    pub kind: BrowserErrorKind,
    pub message: String,
    pub source: Option<String>,
    pub status: Option<u16>,
    pub timestamp_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowBoundsSnapshot {
    pub hwnd: usize,
    pub rect: RectPx,
    pub work_area: RectPx,
    pub dpi: u32,
    pub visible: bool,
    pub minimized: bool,
    pub mode: WindowMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureSource {
    #[serde(rename = "webview2")]
    WebView2,
    WindowsGraphicsCapture,
    PrintWindowFallback,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenshotCapture {
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub source: CaptureSource,
}

/// Live per-app WebView2 network filter policy pushed from `fictild` to `fictil-runner`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerNetworkPolicy {
    pub policy: NetworkPolicy,
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    #[serde(default)]
    pub session_allowed_domains: Vec<String>,
    #[serde(default)]
    pub blocked_domains: Vec<String>,
}

impl Default for RunnerNetworkPolicy {
    fn default() -> Self {
        Self {
            policy: NetworkPolicy::Full,
            allowed_domains: Vec::new(),
            session_allowed_domains: Vec::new(),
            blocked_domains: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum RunnerEventPayload {
    EarTabClicked,
    BrowserError { entry: BrowserErrorEntry },
    ElementPicked { element: PickedElementInfo },
    BoundsChanged { bounds: WindowBoundsSnapshot },
    WidgetLayoutChanged {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        monitor_id: Option<String>,
    },
    WidgetLayerToggled,
    WidgetLockToggled,
    WidgetHideRequested,
    NetworkBlocked {
        host: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
        reason: String,
    },
    WindowClosed,
}

fn validate_daemon_pipe(pipe: &Option<String>) -> Result<(), WindowError> {
    if let Some(name) = pipe {
        if name.trim().is_empty() {
            return Err(WindowError::InvalidConfig(
                "daemon_pipe must not be empty".into(),
            ));
        }
        if name.contains(['\r', '\n', '"']) {
            return Err(WindowError::InvalidConfig(
                "daemon_pipe must not contain newlines or quotes".into(),
            ));
        }
    }
    Ok(())
}

fn validate_border_width(width_px: u32) -> Result<(), WindowError> {
    if !(MIN_BORDER_WIDTH_PX..=MAX_BORDER_WIDTH_PX).contains(&width_px) {
        return Err(WindowError::InvalidConfig(format!(
            "border_width_px must be within {MIN_BORDER_WIDTH_PX}..={MAX_BORDER_WIDTH_PX}, got {width_px}"
        )));
    }
    Ok(())
}

/// Launch configuration passed to standalone `fictil-runner.exe --mode overlay`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayRunnerConfig {
    pub app_id: String,
    pub target_hwnd: usize,
    pub daemon_pipe: Option<String>,
    pub border_width_px: u32,
    pub border_visible: bool,
}

impl OverlayRunnerConfig {
    pub fn validate(&self) -> Result<(), WindowError> {
        validate_app_id(&self.app_id)?;
        if self.target_hwnd == 0 {
            return Err(WindowError::InvalidConfig(
                "target_hwnd must not be zero".into(),
            ));
        }
        validate_daemon_pipe(&self.daemon_pipe)?;
        validate_border_width(self.border_width_px)?;
        Ok(())
    }

    pub fn to_cli_args(&self) -> Vec<String> {
        let mut args = vec![
            "--mode".into(),
            WindowMode::Overlay.as_cli_value().into(),
            "--app-id".into(),
            self.app_id.clone(),
            "--target-hwnd".into(),
            self.target_hwnd.to_string(),
        ];
        if let Some(pipe) = &self.daemon_pipe {
            args.push("--pipe".into());
            args.push(pipe.clone());
        }
        if self.border_width_px != DEFAULT_BORDER_WIDTH_PX {
            args.push("--border-width".into());
            args.push(self.border_width_px.to_string());
        }
        if !self.border_visible {
            args.push("--border-visible".into());
            args.push("false".into());
        }
        args
    }
}

/// Launch configuration passed to standalone `fictil-runner.exe --mode web`.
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
    pub daemon_pipe: Option<String>,
    pub border_width_px: u32,
    pub border_visible: bool,
    pub download_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_policy: Option<RunnerNetworkPolicy>,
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
            daemon_pipe: None,
            border_width_px: DEFAULT_BORDER_WIDTH_PX,
            border_visible: true,
            download_dir: None,
            network_policy: None,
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
        validate_daemon_pipe(&self.daemon_pipe)?;
        validate_border_width(self.border_width_px)?;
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
        if let Some(pipe) = &self.daemon_pipe {
            args.push("--pipe".into());
            args.push(pipe.clone());
        }
        if self.border_width_px != DEFAULT_BORDER_WIDTH_PX {
            args.push("--border-width".into());
            args.push(self.border_width_px.to_string());
        }
        if !self.border_visible {
            args.push("--border-visible".into());
            args.push("false".into());
        }
        if let Some(dir) = &self.download_dir {
            if !dir.as_os_str().is_empty() {
                args.push("--download-dir".into());
                args.push(dir.to_string_lossy().into_owned());
            }
        }
        if let Some(policy) = &self.network_policy {
            if let Ok(encoded) = serde_json::to_string(policy) {
                args.push("--network-policy-json".into());
                args.push(encoded);
            }
        }
        args
    }
}

/// Launch configuration passed to shared `fictil-runner.exe --mode widget-host`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetHostRunnerConfig {
    pub user_data_dir: PathBuf,
    pub pac_url: String,
    pub control_pipe: String,
    pub daemon_pipe: Option<String>,
}

impl WidgetHostRunnerConfig {
    pub fn validate(&self) -> Result<(), WindowError> {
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
        if self.control_pipe.trim().is_empty()
            || self.control_pipe.contains(['\r', '\n', '"'])
        {
            return Err(WindowError::InvalidConfig(
                "control_pipe must be a non-empty valid Named Pipe name".into(),
            ));
        }
        validate_daemon_pipe(&self.daemon_pipe)?;
        Ok(())
    }

    pub fn to_cli_args(&self) -> Vec<String> {
        let mut args = vec![
            "--mode".into(),
            "widget-host".into(),
            "--user-data-dir".into(),
            self.user_data_dir.to_string_lossy().into_owned(),
            "--pac-url".into(),
            self.pac_url.clone(),
            "--control-pipe".into(),
            self.control_pipe.clone(),
        ];
        if let Some(pipe) = &self.daemon_pipe {
            args.push("--pipe".into());
            args.push(pipe.clone());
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
