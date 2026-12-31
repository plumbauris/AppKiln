#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use kiln_ipc::{
    default_pipe_name, studio_message_window_class, IpcClient, IpcError, STUDIO_WM_QUIT,
};
use serde_json::json;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY, HWND,
};
use windows::Win32::System::Threading::{
    CreateProcessW, CREATE_NO_WINDOW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PING_RPC_TIMEOUT: Duration = Duration::from_secs(5);
const LAUNCH_RPC_TIMEOUT: Duration = Duration::from_secs(60);
const SHUTDOWN_RPC_TIMEOUT: Duration = Duration::from_secs(3);
const SHUTDOWN_POLL_TIMEOUT: Duration = Duration::from_secs(3);
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(50);
const SHUTDOWN_EXIT_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq)]
enum LaunchMode {
    PingOnly,
    App(String),
    Studio,
    ShutdownDaemon,
    ShutdownAll,
}

#[derive(Debug, PartialEq, Eq)]
struct CliArgs {
    mode: LaunchMode,
    pipe: Option<String>,
    daemon_bin: Option<PathBuf>,
    kiln_root: Option<PathBuf>,
    idle_secs: Option<u64>,
    no_ui: bool,
}

fn parse_args() -> Result<Option<CliArgs>, String> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from(raw_args: impl IntoIterator<Item = String>) -> Result<Option<CliArgs>, String> {
    let mut args = raw_args.into_iter();
    let mut mode: Option<LaunchMode> = None;
    let mut pipe = None;
    let mut daemon_bin = None;
    let mut kiln_root = None;
    let mut idle_secs = None;
    let mut no_ui = false;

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
            "--shutdown-daemon" => {
                mode = Some(LaunchMode::ShutdownDaemon);
            }
            "--shutdown-all" => {
                mode = Some(LaunchMode::ShutdownAll);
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
            "--no-ui" => {
                no_ui = true;
            }
            "--help" | "-h" => {
                println!(
                    "Usage: appkiln-launcher [--app <id> | --studio | --ping-only | --shutdown-daemon | --shutdown-all] [--pipe <name>] [--daemon-bin <path>] [--kiln-root <dir>] [--idle-secs <n>] [--no-ui]"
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
        no_ui,
    }))
}

fn normalize_and_validate_app_id(raw: &str) -> Result<String, String> {
    let normalized = raw.trim().to_ascii_lowercase();
    kiln_core::validate_app_id(&normalized).map_err(|e| format!("invalid --app id: {e}"))?;
    Ok(normalized)
}

fn resolve_sibling_bin(file_name: &str) -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("failed to locate current executable: {e}"))?;
    Ok(exe.with_file_name(file_name))
}

fn resolve_daemon_bin(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        return Ok(path);
    }
    resolve_sibling_bin("appkilnd.exe")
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

fn spawn_process_detached(
    program: &Path,
    args: &[String],
    creation_flags: PROCESS_CREATION_FLAGS,
    label: &str,
) -> Result<(), String> {
    let mut cmd_line = build_command_line_utf16(program, args)?;
    let mut si = STARTUPINFOW::default();
    si.cb = size_of::<STARTUPINFOW>() as u32;
    let mut pi = PROCESS_INFORMATION::default();

    // Pass `bInheritHandles = false` so callers capturing launcher stdout/stderr
    // pipes (e.g. Command::output() or Tauri shells) never block until child exit.
    // SAFETY: `cmd_line` is valid null-terminated UTF-16 living across the call,
    // and `si`/`pi` are properly sized output structures.
    unsafe {
        CreateProcessW(
            PCWSTR::null(),
            PWSTR(cmd_line.as_mut_ptr()),
            None,
            None,
            false,
            creation_flags,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
        .map_err(|e| format!("failed to spawn {label} {}: {e}", program.display()))?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }

    Ok(())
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
    spawn_process_detached(&daemon_bin, &args, CREATE_NO_WINDOW, "daemon")
}

fn normalize_exe_path_for_compare(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    stripped.to_lowercase()
}

fn find_visible_studio_window(studio_exe: &Path) -> Option<HWND> {
    use windows::Win32::Foundation::BOOL;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindow, GetWindowThreadProcessId, IsWindowVisible,
        GW_OWNER,
    };

    let canonical_target = std::fs::canonicalize(studio_exe).unwrap_or_else(|_| studio_exe.to_path_buf());
    let target_norm = normalize_exe_path_for_compare(&canonical_target);

    struct SearchState {
        target_norm: String,
        primary: Option<HWND>,
        owned_fallback: Option<HWND>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to the live stack-allocated `SearchState` passed into `EnumWindows`.
        let state = &mut *(lparam.0 as *mut SearchState);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut class_buf = [0u16; 64];
        let class_len = GetClassNameW(hwnd, &mut class_buf);
        if class_len > 0 {
            let class_name = String::from_utf16_lossy(&class_buf[..class_len as usize]);
            if class_name.eq_ignore_ascii_case("ConsoleWindowClass") {
                return BOOL(1);
            }
        }
        let mut pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return BOOL(1);
        }
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return BOOL(1);
        };
        let mut path_buf = vec![0u16; 4096];
        let mut path_len = path_buf.len() as u32;
        let queried = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path_buf.as_mut_ptr()),
            &mut path_len,
        )
        .is_ok();
        let _ = CloseHandle(process);
        if !queried || path_len == 0 {
            return BOOL(1);
        }
        let image_path = PathBuf::from(String::from_utf16_lossy(&path_buf[..path_len as usize]));
        if normalize_exe_path_for_compare(&image_path) != state.target_norm {
            return BOOL(1);
        }
        let has_owner = GetWindow(hwnd, GW_OWNER)
            .map(|owner| !owner.0.is_null())
            .unwrap_or(false);
        if has_owner {
            if state.owned_fallback.is_none() {
                state.owned_fallback = Some(hwnd);
            }
            return BOOL(1);
        }
        state.primary = Some(hwnd);
        BOOL(0)
    }

    let mut state = SearchState {
        target_norm,
        primary: None,
        owned_fallback: None,
    };
    // SAFETY: `state` outlives `EnumWindows`, which invokes `enum_proc` synchronously on this thread.
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM((&mut state as *mut SearchState) as isize),
        );
    }
    state.primary.or(state.owned_fallback)
}

fn focus_hwnd(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, SetForegroundWindow, ShowWindowAsync, SW_RESTORE,
    };
    // SAFETY: Win32 window activation APIs safely tolerate stale HWNDs.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

fn launch_or_focus_studio() -> Result<(), String> {
    let studio_exe = resolve_sibling_bin("appkiln-studio.exe")?;
    if let Some(hwnd) = find_visible_studio_window(&studio_exe) {
        focus_hwnd(hwnd);
        return Ok(());
    }
    if !studio_exe.is_file() {
        return Err(format!(
            "appkiln-studio.exe not found next to launcher ({})",
            studio_exe.display()
        ));
    }
    spawn_process_detached(&studio_exe, &[], PROCESS_CREATION_FLAGS(0), "studio")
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

enum WarmCallOutcome {
    Ok,
    SpawnAndRetry,
    RetryWithoutSpawn,
    Err(String),
}

async fn try_warm_call(
    pipe_name: &str,
    method: &str,
    params: &serde_json::Value,
    rpc_timeout: Duration,
) -> WarmCallOutcome {
    match IpcClient::connect_once(pipe_name).await {
        Ok(mut client) => {
            match tokio::time::timeout(rpc_timeout, client.call(method, params.clone())).await {
                Ok(Ok(_)) => WarmCallOutcome::Ok,
                Ok(Err(err)) if is_disconnect_error(&err) => WarmCallOutcome::SpawnAndRetry,
                Ok(Err(IpcError::Rpc(rpc_err))) => {
                    WarmCallOutcome::Err(format!("daemon RPC '{method}' failed: {rpc_err}"))
                }
                Ok(Err(err)) => {
                    WarmCallOutcome::Err(format!("daemon RPC '{method}' failed: {err}"))
                }
                Err(_) => WarmCallOutcome::Err(format!(
                    "daemon RPC '{method}' timed out after {}s",
                    rpc_timeout.as_secs()
                )),
            }
        }
        Err(IpcError::Io(err)) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => {
            WarmCallOutcome::SpawnAndRetry
        }
        Err(IpcError::Io(err)) if err.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
            WarmCallOutcome::RetryWithoutSpawn
        }
        Err(err) => WarmCallOutcome::Err(format!("failed to connect to pipe {pipe_name}: {err}")),
    }
}

async fn connect_and_call(
    pipe_name: &str,
    method: &str,
    params: serde_json::Value,
    rpc_timeout: Duration,
) -> Result<(), String> {
    let mut client = IpcClient::connect_with_retry(pipe_name, CONNECT_TIMEOUT)
        .await
        .map_err(|e| format!("timed out waiting for appkilnd on {pipe_name}: {e}"))?;
    match tokio::time::timeout(rpc_timeout, client.call(method, params)).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(err)) => Err(format!("daemon RPC '{method}' failed: {err}")),
        Err(_) => Err(format!(
            "daemon RPC '{method}' timed out after {}s",
            rpc_timeout.as_secs()
        )),
    }
}

fn call_daemon_rpc(
    cli: &CliArgs,
    method: &str,
    params: serde_json::Value,
    rpc_timeout: Duration,
) -> Result<(), String> {
    let pipe_name = match &cli.pipe {
        Some(name) => name.clone(),
        None => default_pipe_name()
            .map_err(|e| format!("failed to determine default pipe name: {e}"))?,
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to initialize async runtime: {e}"))?;

    let should_spawn = match rt.block_on(try_warm_call(&pipe_name, method, &params, rpc_timeout)) {
        WarmCallOutcome::Ok => return Ok(()),
        WarmCallOutcome::Err(err) => return Err(err),
        WarmCallOutcome::SpawnAndRetry => true,
        WarmCallOutcome::RetryWithoutSpawn => false,
    };

    // Spawn outside `rt.block_on` so blocking Win32 CreateProcessW never runs on a Tokio thread.
    if should_spawn {
        spawn_daemon_detached(cli, &pipe_name)?;
    }

    rt.block_on(connect_and_call(&pipe_name, method, params, rpc_timeout))
}

fn extract_shutdown_pid(response: &serde_json::Value) -> Option<u32> {
    response
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .filter(|&p| p > 0)
}

fn is_image_filename(path: &Path, expected: &str) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.eq_ignore_ascii_case(expected))
        .unwrap_or(false)
}

fn is_daemon_image_path(path: &Path) -> bool {
    is_image_filename(path, "appkilnd.exe")
}

fn is_studio_image_path(path: &Path) -> bool {
    is_image_filename(path, "appkiln-studio.exe")
}

fn shutdown_studio_on_pipe(pipe_name: &str) -> Result<(), String> {
    use windows::Win32::Foundation::{LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowThreadProcessId, PostMessageW, HWND_MESSAGE,
    };

    let class_w: Vec<u16> = studio_message_window_class(pipe_name)
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `class_w` is valid null-terminated UTF-16 living across `FindWindowExW`.
    let Ok(hwnd) = (unsafe {
        FindWindowExW(
            HWND_MESSAGE,
            HWND::default(),
            PCWSTR(class_w.as_ptr()),
            PCWSTR::null(),
        )
    }) else {
        return Ok(());
    };
    if hwnd.0.is_null() {
        return Ok(());
    }

    let mut pid: u32 = 0;
    // SAFETY: Win32 tolerates stale HWNDs and writes 0 when the window no longer exists.
    let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return Ok(());
    }

    // SAFETY: `OpenProcess` either fails (already exited) or returns an owned handle closed below.
    let Ok(process) = (unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
    }) else {
        return Ok(());
    };

    let mut path_buf = vec![0u16; 4096];
    let mut path_len = path_buf.len() as u32;
    // SAFETY: `process` is a live handle with PROCESS_QUERY_LIMITED_INFORMATION.
    let queried = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path_buf.as_mut_ptr()),
            &mut path_len,
        )
        .is_ok()
    };

    let result = if queried && path_len > 0 {
        let image_path = PathBuf::from(String::from_utf16_lossy(&path_buf[..path_len as usize]));
        if is_studio_image_path(&image_path) {
            // SAFETY: `PostMessageW` is non-blocking; PID image was verified as appkiln-studio.exe.
            let post_res = unsafe { PostMessageW(hwnd, STUDIO_WM_QUIT, WPARAM(0), LPARAM(0)) };
            if let Err(post_err) = post_res {
                // If the window closed because Studio is already exiting, allow brief exit wait.
                let event = unsafe { WaitForSingleObject(process, 1000) };
                if event == WAIT_OBJECT_0 {
                    Ok(())
                } else {
                    Err(format!(
                        "failed to post STUDIO_WM_QUIT to appkiln-studio.exe (pid {pid}): {post_err}"
                    ))
                }
            } else {
                let wait_ms =
                    u32::try_from(SHUTDOWN_EXIT_WAIT_TIMEOUT.as_millis()).unwrap_or(u32::MAX);
                // Wait strictly outside Tokio threads so file locks release before NSIS continues.
                // SAFETY: `process` is a live handle with PROCESS_SYNCHRONIZE.
                let event = unsafe { WaitForSingleObject(process, wait_ms) };
                if event == WAIT_OBJECT_0 {
                    Ok(())
                } else if event == WAIT_TIMEOUT {
                    Err(format!(
                        "timed out waiting {}ms for appkiln-studio.exe (pid {pid}) to exit",
                        SHUTDOWN_EXIT_WAIT_TIMEOUT.as_millis()
                    ))
                } else {
                    Err(format!(
                        "WaitForSingleObject failed for appkiln-studio.exe (pid {pid}): {}",
                        event.0
                    ))
                }
            }
        } else {
            Ok(())
        }
    } else {
        Ok(())
    };

    // SAFETY: `process` is closed exactly once before returning.
    unsafe {
        let _ = CloseHandle(process);
    }

    result
}

fn wait_for_daemon_pid_exit(pid: u32, timeout: Duration) -> Result<(), String> {
    use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, WaitForSingleObject, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };

    if pid == 0 {
        return Ok(());
    }

    // SAFETY: `OpenProcess` either fails (e.g. process already exited) or returns
    // an owned handle that is closed exactly once before returning.
    let Ok(process) = (unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    }) else {
        return Ok(());
    };

    let mut path_buf = vec![0u16; 4096];
    let mut path_len = path_buf.len() as u32;
    // SAFETY: `process` is a live handle with PROCESS_QUERY_LIMITED_INFORMATION
    // and `path_buf` has capacity `path_len`.
    let queried = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path_buf.as_mut_ptr()),
            &mut path_len,
        )
        .is_ok()
    };

    let wait_result = if queried && path_len > 0 {
        let image_path = PathBuf::from(String::from_utf16_lossy(&path_buf[..path_len as usize]));
        if is_daemon_image_path(&image_path) {
            let wait_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
            // SAFETY: `process` is a live handle with PROCESS_SYNCHRONIZE.
            let event = unsafe { WaitForSingleObject(process, wait_ms) };
            if event == WAIT_OBJECT_0 {
                Ok(())
            } else if event == WAIT_TIMEOUT {
                Err(format!(
                    "timed out waiting {}ms for appkilnd.exe (pid {pid}) to exit",
                    timeout.as_millis()
                ))
            } else {
                Err(format!(
                    "WaitForSingleObject failed for appkilnd.exe (pid {pid}): {}",
                    event.0
                ))
            }
        } else {
            // Skip recycled or mock non-daemon PIDs (e.g. test runners).
            Ok(())
        }
    } else {
        Ok(())
    };

    // SAFETY: `process` is closed exactly once before returning.
    unsafe {
        let _ = CloseHandle(process);
    }

    wait_result
}

async fn send_shutdown_and_wait(pipe_name: &str) -> Result<Option<u32>, String> {
    let connect_deadline = tokio::time::Instant::now() + SHUTDOWN_RPC_TIMEOUT;
    let mut client = loop {
        match IpcClient::connect_once(pipe_name).await {
            Ok(client) => break client,
            Err(IpcError::Io(err)) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => {
                return Ok(None);
            }
            Err(IpcError::Io(err)) if err.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                let now = tokio::time::Instant::now();
                if now >= connect_deadline {
                    return Err(format!(
                        "timed out waiting for busy appkilnd pipe {pipe_name} before shutdown"
                    ));
                }
                tokio::time::sleep(SHUTDOWN_POLL_INTERVAL.min(connect_deadline - now)).await;
            }
            Err(err) => {
                return Err(format!("failed to connect to pipe {pipe_name}: {err}"));
            }
        }
    };

    let daemon_pid =
        match tokio::time::timeout(SHUTDOWN_RPC_TIMEOUT, client.call("shutdown", json!({}))).await {
            Ok(Ok(resp)) => extract_shutdown_pid(&resp),
            Ok(Err(err)) if is_disconnect_error(&err) => None,
            Ok(Err(IpcError::Rpc(rpc_err))) => {
                return Err(format!("daemon RPC 'shutdown' failed: {rpc_err}"));
            }
            Ok(Err(err)) => {
                return Err(format!("daemon RPC 'shutdown' failed: {err}"));
            }
            Err(_) => {
                return Err(format!(
                    "daemon RPC 'shutdown' timed out after {}s",
                    SHUTDOWN_RPC_TIMEOUT.as_secs()
                ));
            }
        };
    drop(client);

    let poll_deadline = tokio::time::Instant::now() + SHUTDOWN_POLL_TIMEOUT;
    loop {
        match IpcClient::connect_once(pipe_name).await {
            Err(IpcError::Io(err)) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => {
                return Ok(daemon_pid);
            }
            Ok(probe) => drop(probe),
            Err(IpcError::Io(err)) if err.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {}
            Err(err) if is_disconnect_error(&err) => {}
            Err(err) => {
                return Err(format!(
                    "error while waiting for appkilnd pipe {pipe_name} to close: {err}"
                ));
            }
        }
        let now = tokio::time::Instant::now();
        if now >= poll_deadline {
            return Err(format!(
                "timed out waiting for appkilnd pipe {pipe_name} to disappear after shutdown"
            ));
        }
        tokio::time::sleep(SHUTDOWN_POLL_INTERVAL.min(poll_deadline - now)).await;
    }
}

fn shutdown_daemon_on_pipe(pipe_name: &str) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to initialize async runtime: {e}"))?;

    // Never spawn appkilnd.exe in shutdown mode.
    let daemon_pid = rt.block_on(send_shutdown_and_wait(pipe_name))?;
    drop(rt);

    // Wait for appkilnd.exe process exit strictly outside Tokio threads so file
    // locks are released before NSIS upgrade/uninstall proceeds.
    if let Some(pid) = daemon_pid {
        wait_for_daemon_pid_exit(pid, SHUTDOWN_EXIT_WAIT_TIMEOUT)?;
    }

    Ok(())
}

fn shutdown_daemon(cli: &CliArgs) -> Result<(), String> {
    let pipe_name = match &cli.pipe {
        Some(name) => name.clone(),
        None => default_pipe_name()
            .map_err(|e| format!("failed to determine default pipe name: {e}"))?,
    };
    shutdown_daemon_on_pipe(&pipe_name)
}

fn shutdown_all(cli: &CliArgs) -> Result<(), String> {
    let pipe_name = match &cli.pipe {
        Some(name) => name.clone(),
        None => default_pipe_name()
            .map_err(|e| format!("failed to determine default pipe name: {e}"))?,
    };
    let studio_res = shutdown_studio_on_pipe(&pipe_name);
    let daemon_res = shutdown_daemon_on_pipe(&pipe_name);
    match (studio_res, daemon_res) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(e), Ok(())) | (Ok(()), Err(e)) => Err(e),
        (Err(e1), Err(e2)) => Err(format!("{e1}; {e2}")),
    }
}

fn run(cli: &CliArgs) -> Result<(), String> {
    match &cli.mode {
        LaunchMode::PingOnly => call_daemon_rpc(cli, "ping", json!({}), PING_RPC_TIMEOUT),
        LaunchMode::App(raw_app_id) => {
            let app_id = normalize_and_validate_app_id(raw_app_id)?;
            call_daemon_rpc(
                cli,
                "launch_app",
                json!({
                    "app_id": app_id,
                    "open_window": true,
                }),
                LAUNCH_RPC_TIMEOUT,
            )
        }
        LaunchMode::Studio => launch_or_focus_studio(),
        LaunchMode::ShutdownDaemon => shutdown_daemon(cli),
        LaunchMode::ShutdownAll => shutdown_all(cli),
    }
}

fn show_error_dialog(title: &str, message: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND,
    };
    let title_w: Vec<u16> = title
        .replace('\0', "")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let msg_w: Vec<u16> = message
        .replace('\0', "")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: both buffers are valid null-terminated UTF-16 and live across the call.
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(msg_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

fn main() {
    let cli = match parse_args() {
        Ok(Some(cli)) => cli,
        Ok(None) => return,
        Err(err) => {
            eprintln!("appkiln-launcher: {err}");
            std::process::exit(2);
        }
    };

    if let Err(err) = run(&cli) {
        eprintln!("appkiln-launcher: {err}");
        if !cli.no_ui {
            let dialog_msg = match &cli.mode {
                LaunchMode::App(app_id) => format!("Failed to launch AppKiln app '{app_id}'.\n\n{err}"),
                LaunchMode::Studio => format!("Failed to open AppKiln Studio.\n\n{err}"),
                LaunchMode::PingOnly => err.clone(),
                LaunchMode::ShutdownDaemon => format!("Failed to stop AppKiln daemon.\n\n{err}"),
                LaunchMode::ShutdownAll => format!("Failed to stop AppKiln.\n\n{err}"),
            };
            show_error_dialog("AppKiln", &dialog_msg);
        }
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_supports_modes_and_no_ui() {
        let app_cli = parse_args_from(
            ["--app", "Demo01", "--pipe", r"\\.\pipe\p", "--no-ui"]
                .into_iter()
                .map(String::from),
        )
        .unwrap()
        .unwrap();
        assert_eq!(app_cli.mode, LaunchMode::App("Demo01".into()));
        assert!(app_cli.no_ui);
        assert_eq!(app_cli.pipe.as_deref(), Some(r"\\.\pipe\p"));

        let default_cli = parse_args_from(std::iter::empty()).unwrap().unwrap();
        assert_eq!(default_cli.mode, LaunchMode::PingOnly);
        assert!(!default_cli.no_ui);

        let studio_cli = parse_args_from(["--studio"].into_iter().map(String::from))
            .unwrap()
            .unwrap();
        assert_eq!(studio_cli.mode, LaunchMode::Studio);

        let shutdown_cli = parse_args_from(
            ["--shutdown-daemon", "--no-ui"]
                .into_iter()
                .map(String::from),
        )
        .unwrap()
        .unwrap();
        assert_eq!(shutdown_cli.mode, LaunchMode::ShutdownDaemon);
        assert!(shutdown_cli.no_ui);

        let shutdown_all_cli = parse_args_from(
            ["--shutdown-all", "--pipe", r"\\.\pipe\p", "--no-ui"]
                .into_iter()
                .map(String::from),
        )
        .unwrap()
        .unwrap();
        assert_eq!(shutdown_all_cli.mode, LaunchMode::ShutdownAll);
        assert_eq!(shutdown_all_cli.pipe.as_deref(), Some(r"\\.\pipe\p"));
        assert!(shutdown_all_cli.no_ui);
    }

    #[test]
    fn normalize_and_validate_app_id_lowercases_and_rejects_invalid() {
        assert_eq!(
            normalize_and_validate_app_id(" Demo-App_01 ").unwrap(),
            "demo-app_01"
        );
        for bad in ["", "   ", "../bad", "a/b", "-lead", "foo bar"] {
            assert!(
                normalize_and_validate_app_id(bad).is_err(),
                "expected invalid app_id {bad:?}"
            );
        }
    }

    #[test]
    fn normalize_exe_path_for_compare_strips_verbatim_prefixes() {
        assert_eq!(
            normalize_exe_path_for_compare(Path::new(r"\\?\C:\AppKiln\appkiln-studio.exe")),
            normalize_exe_path_for_compare(Path::new(r"c:\appkiln\AppKiln-Studio.exe"))
        );
        assert_eq!(
            normalize_exe_path_for_compare(Path::new(r"\\?\UNC\server\share\appkiln-studio.exe")),
            normalize_exe_path_for_compare(Path::new(r"\\SERVER\share\appkiln-studio.exe"))
        );
    }

    #[test]
    fn extract_shutdown_pid_and_daemon_image_check() {
        assert_eq!(extract_shutdown_pid(&json!({ "pid": 1234 })), Some(1234));
        assert_eq!(extract_shutdown_pid(&json!({ "pid": 0 })), None);
        assert_eq!(extract_shutdown_pid(&json!({ "pid": -1 })), None);
        assert_eq!(extract_shutdown_pid(&json!({ "shutting_down": true })), None);

        assert!(is_daemon_image_path(Path::new(r"C:\AppKiln\appkilnd.exe")));
        assert!(is_daemon_image_path(Path::new(r"C:\AppKiln\APPKILND.EXE")));
        assert!(!is_daemon_image_path(Path::new(r"C:\AppKiln\appkiln-launcher.exe")));

        assert!(is_studio_image_path(Path::new(r"C:\AppKiln\appkiln-studio.exe")));
        assert!(is_studio_image_path(Path::new(r"C:\AppKiln\APPKILN-STUDIO.EXE")));
        assert!(!is_studio_image_path(Path::new(r"C:\AppKiln\appkilnd.exe")));
    }

    #[test]
    fn wait_for_daemon_pid_exit_skips_non_daemon_pid_immediately() {
        let start = std::time::Instant::now();
        let result = wait_for_daemon_pid_exit(std::process::id(), Duration::from_secs(5));
        assert!(result.is_ok(), "unexpected error: {result:?}");
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "non-appkilnd.exe PID must be skipped immediately, elapsed {:?}",
            start.elapsed()
        );
    }
}
