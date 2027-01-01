#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod control_ipc;
mod network_filter;
mod overlay_mode;
mod web_mode;
mod widget_host_mode;

use fictil_window::{
    OverlayRunnerConfig, RunnerNetworkPolicy, WebRunnerConfig, WidgetHostRunnerConfig,
    DEFAULT_BORDER_WIDTH_PX, DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH,
};
use std::path::PathBuf;

enum RunnerConfig {
    Web(WebRunnerConfig),
    Overlay(OverlayRunnerConfig),
    WidgetHost(WidgetHostRunnerConfig),
}

fn next_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_bool(raw: &str, flag: &str) -> Result<bool, String> {
    match raw {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("invalid {flag} value '{raw}'; expected 'true' or 'false'")),
    }
}

fn parse_args() -> Result<Option<RunnerConfig>, String> {
    let mut args = std::env::args().skip(1);
    let mut mode: Option<String> = None;
    let mut app_id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut url: Option<String> = None;
    let mut user_data_dir: Option<PathBuf> = None;
    let mut pac_url: Option<String> = None;
    let mut icon_path: Option<PathBuf> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut smoke_script: Option<String> = None;
    let mut smoke_output: Option<PathBuf> = None;
    let mut target_hwnd: Option<usize> = None;
    let mut daemon_pipe: Option<String> = None;
    let mut control_pipe: Option<String> = None;
    let mut border_width_px = DEFAULT_BORDER_WIDTH_PX;
    let mut border_visible = true;
    let mut download_dir: Option<PathBuf> = None;
    let mut network_policy: Option<RunnerNetworkPolicy> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mode" => mode = Some(next_value(&mut args, "--mode")?),
            "--app-id" => app_id = Some(next_value(&mut args, "--app-id")?),
            "--title" => title = Some(next_value(&mut args, "--title")?),
            "--url" => url = Some(next_value(&mut args, "--url")?),
            "--user-data-dir" => {
                user_data_dir = Some(PathBuf::from(next_value(&mut args, "--user-data-dir")?));
            }
            "--pac-url" => pac_url = Some(next_value(&mut args, "--pac-url")?),
            "--icon" => icon_path = Some(PathBuf::from(next_value(&mut args, "--icon")?)),
            "--width" => {
                let raw = next_value(&mut args, "--width")?;
                width = Some(
                    raw.parse::<u32>()
                        .map_err(|_| format!("invalid --width value: {raw}"))?,
                );
            }
            "--height" => {
                let raw = next_value(&mut args, "--height")?;
                height = Some(
                    raw.parse::<u32>()
                        .map_err(|_| format!("invalid --height value: {raw}"))?,
                );
            }
            "--target-hwnd" => {
                let raw = next_value(&mut args, "--target-hwnd")?;
                target_hwnd = Some(
                    raw.parse::<usize>()
                        .map_err(|_| format!("invalid --target-hwnd value: {raw}"))?,
                );
            }
            "--pipe" => daemon_pipe = Some(next_value(&mut args, "--pipe")?),
            "--control-pipe" => control_pipe = Some(next_value(&mut args, "--control-pipe")?),
            "--border-width" => {
                let raw = next_value(&mut args, "--border-width")?;
                border_width_px = raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --border-width value: {raw}"))?;
            }
            "--border-visible" => {
                let raw = next_value(&mut args, "--border-visible")?;
                border_visible = parse_bool(&raw, "--border-visible")?;
            }
            "--download-dir" => {
                let raw = next_value(&mut args, "--download-dir")?;
                if !raw.trim().is_empty() {
                    download_dir = Some(PathBuf::from(raw));
                }
            }
            "--network-policy-json" => {
                let raw = next_value(&mut args, "--network-policy-json")?;
                let parsed: RunnerNetworkPolicy = serde_json::from_str(&raw)
                    .map_err(|e| format!("invalid --network-policy-json: {e}"))?;
                network_policy = Some(parsed);
            }
            "--smoke-script" => smoke_script = Some(next_value(&mut args, "--smoke-script")?),
            "--smoke-output" => {
                smoke_output = Some(PathBuf::from(next_value(&mut args, "--smoke-output")?));
            }
            "--help" | "-h" => {
                println!(
                    "Usage:\n  fictil-runner --mode web --app-id <id> --title <title> --url <url> --user-data-dir <dir> --pac-url <pac> [--icon <ico>] [--width <px>] [--height <px>] [--pipe <daemon_pipe>] [--border-width <1..8>] [--border-visible <true|false>] [--download-dir <dir>] [--smoke-script <js> --smoke-output <file>]\n  fictil-runner --mode overlay --app-id <id> --target-hwnd <usize> [--pipe <daemon_pipe>] [--border-width <1..8>] [--border-visible <true|false>]\n  fictil-runner --mode widget-host --user-data-dir <dir> --pac-url <pac> --control-pipe <pipe> [--pipe <daemon_pipe>]"
                );
                return Ok(None);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let mode = mode.ok_or_else(|| "missing required argument --mode".to_string())?;
    match mode.as_str() {
        "web" => {
            if target_hwnd.is_some() {
                return Err("--target-hwnd is only supported with --mode overlay".into());
            }
            let config = WebRunnerConfig {
                app_id: app_id.ok_or_else(|| "missing required argument --app-id".to_string())?,
                title: title.ok_or_else(|| "missing required argument --title".to_string())?,
                url: url.ok_or_else(|| "missing required argument --url".to_string())?,
                user_data_dir: user_data_dir
                    .ok_or_else(|| "missing required argument --user-data-dir".to_string())?,
                pac_url: pac_url
                    .ok_or_else(|| "missing required argument --pac-url".to_string())?,
                icon_path,
                width: width.unwrap_or(DEFAULT_WINDOW_WIDTH),
                height: height.unwrap_or(DEFAULT_WINDOW_HEIGHT),
                smoke_script,
                smoke_output,
                daemon_pipe,
                border_width_px,
                border_visible,
                download_dir,
                network_policy,
            };
            config.validate().map_err(|e| e.to_string())?;
            Ok(Some(RunnerConfig::Web(config)))
        }
        "overlay" => {
            if title.is_some()
                || url.is_some()
                || user_data_dir.is_some()
                || pac_url.is_some()
                || icon_path.is_some()
                || width.is_some()
                || height.is_some()
                || download_dir.is_some()
                || smoke_script.is_some()
                || smoke_output.is_some()
            {
                return Err(
                    "web-mode options (--title, --url, --user-data-dir, --pac-url, --icon, --width, --height, --download-dir, --smoke-script, --smoke-output) are not valid with --mode overlay".into(),
                );
            }
            let config = OverlayRunnerConfig {
                app_id: app_id.ok_or_else(|| "missing required argument --app-id".to_string())?,
                target_hwnd: target_hwnd
                    .ok_or_else(|| "missing required argument --target-hwnd".to_string())?,
                daemon_pipe,
                border_width_px,
                border_visible,
            };
            config.validate().map_err(|e| e.to_string())?;
            Ok(Some(RunnerConfig::Overlay(config)))
        }
        "widget-host" => {
            let config = WidgetHostRunnerConfig {
                user_data_dir: user_data_dir
                    .ok_or_else(|| "missing required argument --user-data-dir".to_string())?,
                pac_url: pac_url
                    .ok_or_else(|| "missing required argument --pac-url".to_string())?,
                control_pipe: control_pipe
                    .ok_or_else(|| "missing required argument --control-pipe".to_string())?,
                daemon_pipe,
            };
            config.validate().map_err(|e| e.to_string())?;
            Ok(Some(RunnerConfig::WidgetHost(config)))
        }
        other => Err(format!(
            "unsupported --mode value '{other}'; expected 'web', 'overlay', or 'widget-host'"
        )),
    }
}

fn main() {
    let config = match parse_args() {
        Ok(Some(cfg)) => cfg,
        Ok(None) => return,
        Err(err) => {
            eprintln!("fictil-runner error: {err}");
            std::process::exit(1);
        }
    };

    let result = match config {
        RunnerConfig::Web(cfg) => web_mode::run(cfg),
        RunnerConfig::Overlay(cfg) => overlay_mode::run(cfg),
        RunnerConfig::WidgetHost(cfg) => widget_host_mode::run(cfg),
    };
    if let Err(err) = result {
        eprintln!("fictil-runner error: {err}");
        std::process::exit(1);
    }
}
