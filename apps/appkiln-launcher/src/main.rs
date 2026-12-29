#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use kiln_ipc::{default_pipe_name, IpcClient, IpcError};
use serde_json::json;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY};
use windows::Win32::System::Threading::{
    CreateProcessW, CREATE_NO_WINDOW, DETACHED_PROCESS, PROCESS_INFORMATION, STARTUPINFOW,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

enum LaunchMode {
    PingOnly,
    App(String),
    Studio,
}

struct CliArgs {
    mode: LaunchMode,
    pipe: Option<String>,
    daemon_bin: Option<PathBuf>,
    kiln_root: Option<PathBuf>,
    idle_secs: Option<u64>,
}

fn parse_args() -> Result<Option<CliArgs>, String> {
    let mut args = std::env::args().skip(1);
    let mut mode: Option<LaunchMode> = None;
    let mut pipe = None;
    let mut daemon_bin = None;
    let mut kiln_root = None;
    let mut idle_secs = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--app" => {
                let id = args
                    .next()
                    .ok_or_else(|| "missing value for --app".to_string())?;
                mode = Some(LaunchMode::App(id));
            }
            "--studio" => {
                mode = Some(LaunchMode::Studio);
            }
            "--ping-only" => {
                mode = Some(LaunchMode::PingOnly);
            }
            "--pipe" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --pipe".to_string())?;
                pipe = Some(val);
            }
            "--daemon-bin" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --daemon-bin".to_string())?;
                daemon_bin = Some(PathBuf::from(val));
            }
            "--kiln-root" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --kiln-root".to_string())?;
                kiln_root = Some(PathBuf::from(val));
            }
            "--idle-secs" => {
                let val = args
                    .next()
                    .ok_or_else(|| "missing value for --idle-secs".to_string())?;
                let parsed = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --idle-secs value: {val}"))?;
                idle_secs = Some(parsed);
            }
            "--help" | "-h" => {
                println!(
                    "Usage: appkiln-launcher [--app <id> | --studio | --ping-only] [--pipe <name>] [--daemon-bin <path>] [--kiln-root <dir>] [--idle-secs <n>]"
                );
                return Ok(None);
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }

    Ok(Some(CliArgs {
        mode: mode.unwrap_or(LaunchMode::PingOnly),
        pipe,
        daemon_bin,
        kiln_root,
        idle_secs,
    }))
}

fn resolve_daemon_bin(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        return Ok(path);
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("failed to locate current executable: {e}"))?;
    Ok(exe.with_file_name("appkilnd.exe"))
}

fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(ch);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

fn build_command_line_utf16(program: &Path, args: &[String]) -> Result<Vec<u16>, String> {
    let mut line = quote_windows_arg(&program.to_string_lossy());
    for arg in args {
        line.push(' ');
        line.push_str(&quote_windows_arg(arg));
    }
    if line.contains('\0') {
        return Err("command line must not contain NUL bytes".to_string());
    }
    Ok(line.encode_utf16().chain(std::iter::once(0)).collect())
}

fn os_arg(value: &OsStr) -> String {
    value.to_string_lossy().into_owned()
}

fn spawn_daemon_detached(cli: &CliArgs, pipe_name: &str) -> Result<(), String> {
    let daemon_bin = resolve_daemon_bin(cli.daemon_bin.clone())?;
    let mut args = vec!["--pipe".to_string(), pipe_name.to_string()];
    if let Some(root) = &cli.kiln_root {
        args.push("--kiln-root".to_string());
        args.push(os_arg(root.as_os_str()));
    }
    if let Some(idle_secs) = cli.idle_secs {
        args.push("--idle-secs".to_string());
        args.push(idle_secs.to_string());
    }

    let mut cmd_line = build_command_line_utf16(&daemon_bin, &args)?;
    let mut si = STARTUPINFOW::default();
    si.cb = size_of::<STARTUPINFOW>() as u32;
    let mut pi = PROCESS_INFORMATION::default();

    // Pass `bInheritHandles = false` so callers capturing launcher stdout/stderr
    // pipes (e.g. Command::output() or Tauri shells) never block until daemon exit.
    // SAFETY: `cmd_line` is valid null-terminated UTF-16 living across the call,
    // and `si`/`pi` are properly sized output structures.
    unsafe {
        CreateProcessW(
            PCWSTR::null(),
            PWSTR(cmd_line.as_mut_ptr()),
            None,
            None,
            false,
            CREATE_NO_WINDOW | DETACHED_PROCESS,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
        .map_err(|e| format!("failed to spawn daemon {}: {e}", daemon_bin.display()))?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }

    Ok(())
}

fn is_disconnect_error(err: &IpcError) -> bool {
    match err {
        IpcError::ConnectionClosed => true,
        IpcError::Io(io_err) => {
            matches!(
                io_err.kind(),
                ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
            ) || io_err.raw_os_error() == Some(ERROR_NO_DATA.0 as i32)
        }
        _ => false,
    }
}

async fn run(cli: CliArgs) -> Result<(), String> {
    if let LaunchMode::App(ref app_id) = cli.mode {
        if app_id.trim().is_empty() {
            return Err("--app value must not be empty".to_string());
        }
    }

    let pipe_name = match &cli.pipe {
        Some(name) => name.clone(),
        None => default_pipe_name()
            .map_err(|e| format!("failed to determine default pipe name: {e}"))?,
    };

    // M0 implements liveness verification (`ping`); M1/M3 will dispatch `--app`
    // and `--studio` to launch/focus RPCs once those handlers land in appkilnd.
    let (method, params) = match &cli.mode {
        LaunchMode::PingOnly | LaunchMode::App(_) | LaunchMode::Studio => ("ping", json!({})),
    };

    let should_spawn = match IpcClient::connect_once(&pipe_name).await {
        Ok(mut client) => match client.call(method, params.clone()).await {
            Ok(_) => return Ok(()),
            Err(err) if is_disconnect_error(&err) => true,
            Err(err) => return Err(format!("daemon RPC '{method}' failed: {err}")),
        },
        Err(IpcError::Io(err)) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => true,
        Err(IpcError::Io(err)) if err.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => false,
        Err(err) => return Err(format!("failed to connect to pipe {pipe_name}: {err}")),
    };

    if should_spawn {
        spawn_daemon_detached(&cli, &pipe_name)?;
    }

    let mut client = IpcClient::connect_with_retry(&pipe_name, CONNECT_TIMEOUT)
        .await
        .map_err(|e| format!("timed out waiting for appkilnd on {pipe_name}: {e}"))?;
    client
        .call(method, params)
        .await
        .map_err(|e| format!("daemon RPC '{method}' failed: {e}"))?;

    Ok(())
}

#[tokio::main]
async fn main() {
    let cli = match parse_args() {
        Ok(Some(cli)) => cli,
        Ok(None) => return,
        Err(err) => {
            eprintln!("appkiln-launcher: {err}");
            std::process::exit(2);
        }
    };

    if let Err(err) = run(cli).await {
        eprintln!("appkiln-launcher: {err}");
        std::process::exit(1);
    }
}
