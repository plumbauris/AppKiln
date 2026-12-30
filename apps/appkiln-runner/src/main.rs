#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod control_ipc;
mod web_mode;

use kiln_window::{
    WebRunnerConfig, DEFAULT_BORDER_WIDTH_PX, DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH,
};
use std::path::PathBuf;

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

fn parse_args() -> Result<Option<WebRunnerConfig>, String> {
    let mut args = std::env::args().skip(1);
    let mut mode: Option<String> = None;
    let mut app_id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut url: Option<String> = None;
    let mut user_data_dir: Option<PathBuf> = None;
    let mut pac_url: Option<String> = None;
    let mut icon_path: Option<PathBuf> = None;
    let mut width = DEFAULT_WINDOW_WIDTH;
    let mut height = DEFAULT_WINDOW_HEIGHT;
    let mut smoke_script: Option<String> = None;
    let mut smoke_output: Option<PathBuf> = None;
    let mut daemon_pipe: Option<String> = None;
    let mut border_width_px = DEFAULT_BORDER_WIDTH_PX;
    let mut border_visible = true;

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
                width = raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --width value: {raw}"))?;
            }
            "--height" => {
                let raw = next_value(&mut args, "--height")?;
                height = raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --height value: {raw}"))?;
            }
            "--pipe" => daemon_pipe = Some(next_value(&mut args, "--pipe")?),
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
            "--smoke-script" => smoke_script = Some(next_value(&mut args, "--smoke-script")?),
            "--smoke-output" => {
                smoke_output = Some(PathBuf::from(next_value(&mut args, "--smoke-output")?));
            }
            "--help" | "-h" => {
                println!(
                    "Usage: appkiln-runner --mode web --app-id <id> --title <title> --url <url> --user-data-dir <dir> --pac-url <pac> [--icon <ico>] [--width <px>] [--height <px>] [--pipe <daemon_pipe>] [--border-width <1..4>] [--border-visible <true|false>] [--smoke-script <js> --smoke-output <file>]"
                );
                return Ok(None);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let mode = mode.ok_or_else(|| "missing required argument --mode".to_string())?;
    if mode != "web" {
        return Err(format!("unsupported --mode value '{mode}'; expected 'web'"));
    }

    let config = WebRunnerConfig {
        app_id: app_id.ok_or_else(|| "missing required argument --app-id".to_string())?,
        title: title.ok_or_else(|| "missing required argument --title".to_string())?,
        url: url.ok_or_else(|| "missing required argument --url".to_string())?,
        user_data_dir: user_data_dir
            .ok_or_else(|| "missing required argument --user-data-dir".to_string())?,
        pac_url: pac_url.ok_or_else(|| "missing required argument --pac-url".to_string())?,
        icon_path,
        width,
        height,
        smoke_script,
        smoke_output,
        daemon_pipe,
        border_width_px,
        border_visible,
    };
    config.validate().map_err(|e| e.to_string())?;
    Ok(Some(config))
}

fn main() {
    let config = match parse_args() {
        Ok(Some(cfg)) => cfg,
        Ok(None) => return,
        Err(err) => {
            eprintln!("appkiln-runner error: {err}");
            std::process::exit(1);
        }
    };

    if let Err(err) = web_mode::run(config) {
        eprintln!("appkiln-runner error: {err}");
        std::process::exit(1);
    }
}
