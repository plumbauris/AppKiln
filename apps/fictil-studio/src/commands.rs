use crate::companion::{CompanionWindowController, CompanionWindowState};
use crate::pill::{
    refresh_all_window_backdrops, PillStateSnapshot, PillWindowController, EVENT_THEME_UPDATED,
};
use crate::tray::{
    refresh_tray_menu, show_or_create_studio_window, ClosePolicyInputs, EVENT_SETTINGS_UPDATED,
};
use fictil_core::{AiProviderKind, FictilRoot, Settings, UiLanguage};
use fictil_ipc::{DaemonStatus, IpcClient, IpcError};
use fictil_sandbox::RuntimeStatus;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::mem::size_of;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY, HGLOBAL,
    HWND,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Threading::{
    CreateProcessW, OpenProcess, TerminateProcess, CREATE_NO_WINDOW, DETACHED_PROCESS,
    PROCESS_INFORMATION, PROCESS_TERMINATE, STARTUPINFOW,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    DragQueryFileW, FileOpenDialog, FileSaveDialog, HDROP, IFileOpenDialog, IFileSaveDialog,
    IShellItem, SHCreateItemFromParsingName, ShellExecuteW, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM,
    FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const UNREGISTER_TIMEOUT: Duration = Duration::from_millis(500);
const M0_DEMO_APP_ID: &str = "m0demo";
const M0_DEMO_TITLE: &str = "Fictil M0 Demo";
const STUDIO_ICON_ICO: &[u8] = include_bytes!("../icons/icon.ico");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MainWindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

pub struct StudioState {
    pub pipe_name: String,
    pub client_id: String,
    pub unregistered: AtomicBool,
    explicit_quit: AtomicBool,
    fictil_root_configured: AtomicBool,
    pill_enabled: AtomicBool,
    tray_keep_alive: AtomicBool,
    auto_tile_companion: AtomicBool,
    language: StdMutex<UiLanguage>,
    pending_studio_action: StdMutex<Option<String>>,
    last_main_bounds: StdMutex<Option<MainWindowBounds>>,
    main_close_gen: AtomicU64,
}

impl StudioState {
    pub fn new(pipe_name: String, client_id: String) -> Self {
        let defaults = Settings::default();
        Self {
            pipe_name,
            client_id,
            unregistered: AtomicBool::new(false),
            explicit_quit: AtomicBool::new(false),
            fictil_root_configured: AtomicBool::new(false),
            pill_enabled: AtomicBool::new(defaults.pill_enabled),
            tray_keep_alive: AtomicBool::new(defaults.tray_keep_alive),
            auto_tile_companion: AtomicBool::new(defaults.auto_tile_companion),
            language: StdMutex::new(defaults.language),
            pending_studio_action: StdMutex::new(None),
            last_main_bounds: StdMutex::new(None),
            main_close_gen: AtomicU64::new(0),
        }
    }

    pub fn bump_main_close_gen(&self) -> u64 {
        self.main_close_gen
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1)
    }

    pub fn main_close_gen(&self) -> u64 {
        self.main_close_gen.load(Ordering::SeqCst)
    }

    pub fn lifecycle_inputs(&self) -> ClosePolicyInputs {
        ClosePolicyInputs {
            explicit_quit: self.explicit_quit.load(Ordering::SeqCst),
            fictil_root_configured: self.fictil_root_configured.load(Ordering::SeqCst),
            pill_enabled: self.pill_enabled.load(Ordering::SeqCst),
            tray_keep_alive: self.tray_keep_alive.load(Ordering::SeqCst),
        }
    }

    pub fn set_explicit_quit(&self, quit: bool) {
        self.explicit_quit.store(quit, Ordering::SeqCst);
    }

    pub fn set_fictil_root_configured(&self, configured: bool) {
        self.fictil_root_configured.store(configured, Ordering::SeqCst);
    }

    pub fn sync_from_settings(&self, settings: &Settings) {
        self.pill_enabled.store(settings.pill_enabled, Ordering::SeqCst);
        self.tray_keep_alive
            .store(settings.tray_keep_alive, Ordering::SeqCst);
        self.auto_tile_companion
            .store(settings.auto_tile_companion, Ordering::SeqCst);
        *self.language.lock().unwrap_or_else(|p| p.into_inner()) = settings.language;
    }

    pub fn auto_tile_companion(&self) -> bool {
        self.auto_tile_companion.load(Ordering::SeqCst)
    }

    pub fn language(&self) -> UiLanguage {
        *self.language.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn set_pending_studio_action(&self, action: Option<String>) {
        *self
            .pending_studio_action
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = action;
    }

    pub fn take_pending_studio_action(&self) -> Option<String> {
        self.pending_studio_action
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    pub fn record_main_bounds(&self, bounds: MainWindowBounds) {
        *self
            .last_main_bounds
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(bounds);
    }

    pub fn record_main_maximized(&self, maximized: bool) {
        let mut guard = self
            .last_main_bounds
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = guard.as_mut() {
            existing.maximized = maximized;
        }
    }

    pub fn last_main_bounds(&self) -> Option<MainWindowBounds> {
        *self
            .last_main_bounds
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FictilRootValidationResult {
    pub valid: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LaunchDemoResult {
    pub app_id: String,
    pub origin: String,
    pub pac_url: String,
    pub runner_pid: u32,
    pub index_path: String,
}

fn resolve_sibling_exe(file_name: &str) -> Result<PathBuf, String> {
    let current = std::env::current_exe()
        .map_err(|e| format!("failed to locate studio executable: {e}"))?;
    Ok(current.with_file_name(file_name))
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

fn spawn_detached(program: &Path, args: &[String], creation_flags: u32) -> Result<u32, String> {
    let mut cmd_line = build_command_line_utf16(program, args)?;
    let mut si = STARTUPINFOW::default();
    si.cb = size_of::<STARTUPINFOW>() as u32;
    let mut pi = PROCESS_INFORMATION::default();

    // `bInheritHandles = false` avoids holding any inherited pipes/handles open.
    // SAFETY: `cmd_line` is valid null-terminated UTF-16 living across the call,
    // and `si`/`pi` are properly sized output structures.
    let pid = unsafe {
        CreateProcessW(
            PCWSTR::null(),
            PWSTR(cmd_line.as_mut_ptr()),
            None,
            None,
            false,
            windows::Win32::System::Threading::PROCESS_CREATION_FLAGS(creation_flags),
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
        .map_err(|e| format!("failed to spawn {}: {e}", program.display()))?;
        let pid = pi.dwProcessId;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
        pid
    };

    Ok(pid)
}

fn terminate_pid_best_effort(pid: u32) {
    // SAFETY: `OpenProcess` with `PROCESS_TERMINATE` returns a valid handle on success,
    // which is closed immediately after `TerminateProcess`.
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(handle, 1);
            let _ = CloseHandle(handle);
        }
    }
}

fn spawn_daemon_detached(pipe_name: &str) -> Result<u32, String> {
    let daemon_bin = resolve_sibling_exe("fictild.exe")?;
    let args = vec!["--pipe".to_string(), pipe_name.to_string()];
    spawn_detached(&daemon_bin, &args, CREATE_NO_WINDOW.0)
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

pub async fn ensure_daemon_running(pipe_name: &str, client_id: &str) -> Result<(), String> {
    let should_spawn = match IpcClient::connect_once(pipe_name).await {
        Ok(mut client) => match client.call("ping", json!({})).await {
            Ok(_) => {
                client
                    .call(
                        "register_client",
                        json!({
                            "client_id": client_id,
                            "pid": std::process::id(),
                        }),
                    )
                    .await
                    .map_err(|e| format!("failed to register studio client: {e}"))?;
                return Ok(());
            }
            Err(err) if is_disconnect_error(&err) => true,
            Err(err) => return Err(format!("fictild ping failed: {err}")),
        },
        Err(IpcError::Io(err)) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => true,
        Err(IpcError::Io(err)) if err.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => false,
        Err(err) => return Err(format!("failed to connect to pipe {pipe_name}: {err}")),
    };

    if should_spawn {
        spawn_daemon_detached(pipe_name)?;
    }

    let mut client = IpcClient::connect_with_retry(pipe_name, CONNECT_TIMEOUT)
        .await
        .map_err(|e| format!("timed out waiting for fictild on {pipe_name}: {e}"))?;
    client
        .call(
            "register_client",
            json!({
                "client_id": client_id,
                "pid": std::process::id(),
            }),
        )
        .await
        .map_err(|e| format!("failed to register studio client: {e}"))?;
    Ok(())
}

pub async fn unregister_client_best_effort(state: &StudioState) {
    if state.unregistered.swap(true, Ordering::SeqCst) {
        return;
    }
    let pipe_name = state.pipe_name.clone();
    let client_id = state.client_id.clone();
    let _ = tokio::time::timeout(UNREGISTER_TIMEOUT, async move {
        if let Ok(mut client) = IpcClient::connect_once(&pipe_name).await {
            let _ = client
                .call("unregister_client", json!({ "client_id": client_id }))
                .await;
        }
    })
    .await;
}

pub(crate) async fn rpc_call_no_spawn(
    state: &StudioState,
    method: &str,
    params: Value,
) -> Result<Value, IpcError> {
    let mut client = IpcClient::connect_once(&state.pipe_name).await?;
    client.call(method, params).await
}

pub(crate) async fn rpc_call(
    state: &StudioState,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let mut client = match IpcClient::connect_once(&state.pipe_name).await {
        Ok(client) => client,
        Err(IpcError::Io(err))
            if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32)
                || err.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) =>
        {
            ensure_daemon_running(&state.pipe_name, &state.client_id).await?;
            IpcClient::connect_with_retry(&state.pipe_name, CONNECT_TIMEOUT)
                .await
                .map_err(|e| format!("failed to reconnect to fictild: {e}"))?
        }
        Err(err) => return Err(format!("failed to connect to fictild: {err}")),
    };

    client
        .call(method, params)
        .await
        .map_err(|e| format!("RPC '{method}' failed: {e}"))
}

fn render_m0_demo_html() -> String {
    r#"<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>Fictil · 软陶 — M0 Verification</title>
  <style>
    :root {
      color-scheme: light dark;
      --bg: #fbf7f2;
      --card: #ffffff;
      --muted-bg: #f3ece3;
      --border: #dfd3c6;
      --ink: #241c17;
      --muted: #5f5249;
      --accent: #b84a27;
      --accent-ink: #ffffff;
      --sage: #276347;
      --sage-bg: #e6f3ec;
    }
    @media (prefers-color-scheme: dark) {
      :root {
        --bg: #181411;
        --card: #231d19;
        --muted-bg: #2d2520;
        --border: #4a3f36;
        --ink: #f5eee6;
        --muted: #c7b9ab;
        --accent: #e07a56;
        --accent-ink: #1b120d;
        --sage: #73c89e;
        --sage-bg: #1b3126;
      }
    }
    * { box-sizing: border-box; }
    body {
      margin: 0;
      min-height: 100vh;
      display: grid;
      place-items: center;
      padding: 24px;
      background: var(--bg);
      color: var(--ink);
      font-family: "Segoe UI Variable Text", "Segoe UI", "PingFang SC", "Microsoft YaHei UI", system-ui, sans-serif;
    }
    main {
      width: min(560px, 100%);
      background: var(--card);
      border: 1px solid var(--border);
      border-radius: 20px;
      padding: 28px;
      box-shadow: 0 12px 32px -20px rgb(36 28 23 / 0.25);
    }
    .badge {
      display: inline-block;
      padding: 4px 10px;
      border-radius: 999px;
      font-size: 12px;
      font-weight: 600;
      background: var(--sage-bg);
      color: var(--sage);
    }
    h1 { margin: 12px 0 6px; font-size: 24px; line-height: 1.25; }
    p { margin: 0 0 16px; color: var(--muted); font-size: 14px; line-height: 1.55; }
    .meta {
      background: var(--muted-bg);
      border-radius: 12px;
      padding: 12px 14px;
      margin-bottom: 18px;
      font-size: 13px;
    }
    .meta strong { display: block; color: var(--muted); font-size: 11px; margin-bottom: 4px; text-transform: uppercase; letter-spacing: 0.04em; }
    code { font-family: "Cascadia Code", Consolas, ui-monospace, monospace; font-size: 13px; word-break: break-all; }
    .counter-box {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 16px;
      border: 1px solid var(--border);
      border-radius: 14px;
      padding: 16px;
    }
    .count {
      font-family: "Cascadia Code", Consolas, ui-monospace, monospace;
      font-size: 32px;
      font-weight: 700;
      font-variant-numeric: tabular-nums;
      color: var(--accent);
    }
    .actions { display: flex; gap: 8px; flex-wrap: wrap; }
    button {
      border: 1px solid transparent;
      border-radius: 10px;
      padding: 10px 14px;
      font: inherit;
      font-size: 13px;
      font-weight: 600;
      cursor: pointer;
    }
    #inc { background: var(--accent); color: var(--accent-ink); }
    #reset { background: var(--muted-bg); color: var(--ink); border-color: var(--border); }
    .note { margin: 14px 0 0; font-size: 12px; color: var(--muted); }
  </style>
</head>
<body>
  <main>
    <span class="badge">M0 End-to-End · 端到端验证通过</span>
    <h1>Fictil · 软陶</h1>
    <p>欢迎来到独立 WebView2 沙盒验证窗口。Welcome to the isolated WebView2 verification window served through fictil-gateway.</p>

    <div class="meta">
      <strong>location.origin (Virtual Origin / 虚拟域名)</strong>
      <code id="origin-value">—</code>
    </div>

    <div class="counter-box">
      <div>
        <div style="font-size:12px;color:var(--muted);">localStorage Counter / 持久化计数</div>
        <div class="count" id="counter-value">0</div>
      </div>
      <div class="actions">
        <button id="inc" type="button">+1 递增 / Increment</button>
        <button id="reset" type="button">重置 / Reset</button>
      </div>
    </div>

    <p class="note" id="updated-at"></p>
  </main>
  <script>
    const KEY = "fictil.m0demo.counter";
    const TS_KEY = "fictil.m0demo.updatedAt";
    const originEl = document.getElementById("origin-value");
    const countEl = document.getElementById("counter-value");
    const updatedEl = document.getElementById("updated-at");

    originEl.textContent = location.origin;

    function render() {
      const raw = Number.parseInt(localStorage.getItem(KEY) || "0", 10);
      const count = Number.isFinite(raw) ? raw : 0;
      const ts = localStorage.getItem(TS_KEY);
      countEl.textContent = String(count);
      updatedEl.textContent = ts
        ? "Last saved / 上次保存: " + ts + " — close and relaunch this window to verify persistence."
        : "Click +1, then close and relaunch this window to verify cross-restart persistence.";
    }

    document.getElementById("inc").addEventListener("click", () => {
      const current = Number.parseInt(localStorage.getItem(KEY) || "0", 10) || 0;
      localStorage.setItem(KEY, String(current + 1));
      localStorage.setItem(TS_KEY, new Date().toLocaleString());
      render();
    });

    document.getElementById("reset").addEventListener("click", () => {
      localStorage.setItem(KEY, "0");
      localStorage.setItem(TS_KEY, new Date().toLocaleString());
      render();
    });

    render();
  </script>
</body>
</html>
"#.to_string()
}

#[tauri::command]
pub async fn get_daemon_status(state: State<'_, StudioState>) -> Result<DaemonStatus, String> {
    let val = rpc_call(&state, "get_status", json!({})).await?;
    let status: DaemonStatus =
        serde_json::from_value(val).map_err(|e| format!("invalid daemon status payload: {e}"))?;
    state.set_fictil_root_configured(status.fictil_root.is_some());
    Ok(status)
}

#[tauri::command]
pub fn suggest_fictil_root() -> Option<String> {
    FictilRoot::suggest_default().map(|p| p.to_string_lossy().into_owned())
}

#[tauri::command]
pub fn validate_fictil_root(path: String) -> FictilRootValidationResult {
    match FictilRoot::validate_path(Path::new(&path)) {
        Ok(()) => FictilRootValidationResult {
            valid: true,
            error: None,
        },
        Err(err) => FictilRootValidationResult {
            valid: false,
            error: Some(err.to_string()),
        },
    }
}

#[tauri::command]
pub async fn configure_fictil_root(
    app_handle: AppHandle,
    state: State<'_, StudioState>,
    pill: State<'_, Arc<PillWindowController>>,
    path: String,
) -> Result<DaemonStatus, String> {
    FictilRoot::validate_path(Path::new(&path)).map_err(|e| e.to_string())?;
    let val = rpc_call(&state, "set_fictil_root", json!({ "root": path })).await?;
    let status: DaemonStatus =
        serde_json::from_value(val).map_err(|e| format!("invalid daemon status payload: {e}"))?;
    let configured = status.fictil_root.is_some();
    state.set_fictil_root_configured(configured);

    if let Ok(settings_val) = rpc_call_no_spawn(&state, "get_settings", json!({})).await {
        if let Ok(settings) = serde_json::from_value::<Settings>(settings_val) {
            state.sync_from_settings(&settings);
            pill.inner().apply_settings(&app_handle, configured, &settings);
            refresh_tray_menu(&app_handle);
            let _ = app_handle.emit(EVENT_SETTINGS_UPDATED, settings);
        }
    }

    if let Ok(theme_payload) = rpc_call_no_spawn(&state, "get_theme_tokens", json!({})).await {
        let _ = app_handle.emit(EVENT_THEME_UPDATED, theme_payload);
    }
    let handle_for_backdrop = app_handle.clone();
    let _ = app_handle.run_on_main_thread(move || {
        refresh_all_window_backdrops(&handle_for_backdrop);
    });

    Ok(status)
}

#[tauri::command]
pub async fn get_settings(state: State<'_, StudioState>) -> Result<Settings, String> {
    let val = rpc_call(&state, "get_settings", json!({})).await?;
    let settings: Settings =
        serde_json::from_value(val).map_err(|e| format!("invalid settings payload: {e}"))?;
    state.sync_from_settings(&settings);
    Ok(settings)
}

#[tauri::command]
pub async fn save_settings(
    app_handle: AppHandle,
    state: State<'_, StudioState>,
    pill: State<'_, Arc<PillWindowController>>,
    settings: Value,
) -> Result<Settings, String> {
    if let Some(raw_hotkey) = settings.get("pillHotkey").and_then(Value::as_str) {
        crate::pill::parse_hotkey(raw_hotkey)?;
    }
    let val = rpc_call(&state, "update_settings", settings).await?;
    let next: Settings =
        serde_json::from_value(val).map_err(|e| format!("invalid settings payload: {e}"))?;
    state.sync_from_settings(&next);
    let configured = state.lifecycle_inputs().fictil_root_configured;
    pill.inner().apply_settings(&app_handle, configured, &next);
    refresh_tray_menu(&app_handle);
    let _ = app_handle.emit(EVENT_SETTINGS_UPDATED, next.clone());

    if let Ok(theme_payload) = rpc_call_no_spawn(&state, "get_theme_tokens", json!({})).await {
        let _ = app_handle.emit(EVENT_THEME_UPDATED, theme_payload);
    }
    let handle_for_backdrop = app_handle.clone();
    let _ = app_handle.run_on_main_thread(move || {
        refresh_all_window_backdrops(&handle_for_backdrop);
    });

    Ok(next)
}

#[tauri::command]
pub async fn save_byok_secret(
    state: State<'_, StudioState>,
    key: String,
    value: String,
) -> Result<Value, String> {
    if key.trim().is_empty() {
        return Err("secret key must not be empty".to_string());
    }
    if value.trim().is_empty() {
        return Err("secret value must not be empty".to_string());
    }
    // Never log secret values.
    rpc_call(&state, "set_secret", json!({ "key": key, "value": value })).await
}

#[tauri::command]
pub async fn list_runtime_status(
    state: State<'_, StudioState>,
) -> Result<Vec<RuntimeStatus>, String> {
    let val = rpc_call(&state, "runtime_status", json!({})).await?;
    let list = val
        .get("runtimes")
        .cloned()
        .ok_or_else(|| "missing 'runtimes' field in runtime_status response".to_string())?;
    serde_json::from_value(list).map_err(|e| format!("invalid runtime_status payload: {e}"))
}

#[tauri::command]
pub async fn launch_m0_demo_window(
    state: State<'_, StudioState>,
) -> Result<LaunchDemoResult, String> {
    let status_val = rpc_call(&state, "get_status", json!({})).await?;
    let status: DaemonStatus = serde_json::from_value(status_val)
        .map_err(|e| format!("invalid daemon status payload: {e}"))?;
    let root_str = status
        .fictil_root
        .ok_or_else(|| "fictil_root must be configured before launching demo window".to_string())?;
    let fictil_root = FictilRoot::new(PathBuf::from(root_str)).map_err(|e| e.to_string())?;

    let sandbox_dir = fictil_root
        .try_sandbox_dir(M0_DEMO_APP_ID)
        .map_err(|e| e.to_string())?;
    let workspace_dir = sandbox_dir.join("workspace");
    let webview_dir = sandbox_dir.join("webview2");
    let fictil_meta_dir = sandbox_dir.join(".fictil");
    fs::create_dir_all(&workspace_dir)
        .map_err(|e| format!("failed to create {}: {e}", workspace_dir.display()))?;
    fs::create_dir_all(&webview_dir)
        .map_err(|e| format!("failed to create {}: {e}", webview_dir.display()))?;
    fs::create_dir_all(&fictil_meta_dir)
        .map_err(|e| format!("failed to create {}: {e}", fictil_meta_dir.display()))?;

    let index_path = workspace_dir.join("index.html");
    fs::write(&index_path, render_m0_demo_html())
        .map_err(|e| format!("failed to write {}: {e}", index_path.display()))?;
    let icon_path = fictil_meta_dir.join("icon.ico");
    fs::write(&icon_path, STUDIO_ICON_ICO)
        .map_err(|e| format!("failed to write {}: {e}", icon_path.display()))?;

    let route_res = rpc_call(
        &state,
        "register_route",
        json!({
            "app_id": M0_DEMO_APP_ID,
            "static_dir": workspace_dir.to_string_lossy().into_owned(),
        }),
    )
    .await?;

    let raw_origin = route_res
        .get("origin")
        .and_then(Value::as_str)
        .unwrap_or("http://m0demo.fictil.local/");
    let origin = if raw_origin.ends_with('/') {
        raw_origin.to_string()
    } else {
        format!("{raw_origin}/")
    };
    let pac_url = route_res
        .get("pac_url")
        .and_then(Value::as_str)
        .unwrap_or(&status.pac_url)
        .to_string();

    let runner_bin = resolve_sibling_exe("fictil-runner.exe")?;
    let args = vec![
        "--mode".to_string(),
        "web".to_string(),
        "--app-id".to_string(),
        M0_DEMO_APP_ID.to_string(),
        "--title".to_string(),
        M0_DEMO_TITLE.to_string(),
        "--url".to_string(),
        origin.clone(),
        "--user-data-dir".to_string(),
        webview_dir.to_string_lossy().into_owned(),
        "--pac-url".to_string(),
        pac_url.clone(),
        "--icon".to_string(),
        icon_path.to_string_lossy().into_owned(),
    ];
    let runner_pid = spawn_detached(&runner_bin, &args, DETACHED_PROCESS.0)?;

    if let Err(err) = rpc_call(
        &state,
        "register_running_app",
        json!({
            "app_id": M0_DEMO_APP_ID,
            "pid": runner_pid,
        }),
    )
    .await
    {
        terminate_pid_best_effort(runner_pid);
        return Err(err);
    }

    Ok(LaunchDemoResult {
        app_id: M0_DEMO_APP_ID.to_string(),
        origin,
        pac_url,
        runner_pid,
        index_path: index_path.to_string_lossy().into_owned(),
    })
}

fn build_import_params(
    source_type: &str,
    url: Option<&str>,
    path: Option<&str>,
    template_id: Option<&str>,
    recipe_id: Option<&str>,
    name: Option<&str>,
    wrap_cli_with_web_shell: Option<bool>,
) -> Result<Value, String> {
    let mut map = serde_json::Map::new();
    let kind = source_type.trim();
    match kind {
        "git" => {
            let trimmed = url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "url is required for git import".to_string())?;
            map.insert("source_type".into(), json!("git"));
            map.insert("url".into(), json!(trimmed));
        }
        "local_dir" => {
            let trimmed = path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "path is required for local_dir import".to_string())?;
            map.insert("source_type".into(), json!("local_dir"));
            map.insert("path".into(), json!(trimmed));
        }
        "zip" => {
            let trimmed = path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "path is required for zip import".to_string())?;
            map.insert("source_type".into(), json!("zip"));
            map.insert("path".into(), json!(trimmed));
        }
        "template" => {
            let trimmed = template_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "template_id is required for template import".to_string())?;
            map.insert("source_type".into(), json!("template"));
            map.insert("template_id".into(), json!(trimmed));
        }
        "recipe" => {
            let trimmed = recipe_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "recipe_id is required for recipe import".to_string())?;
            map.insert("source_type".into(), json!("recipe"));
            map.insert("recipe_id".into(), json!(trimmed));
        }
        "portable_exe" => {
            let trimmed = path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "path is required for portable_exe import".to_string())?;
            map.insert("source_type".into(), json!("portable_exe"));
            map.insert("path".into(), json!(trimmed));
            if let Some(wrap) = wrap_cli_with_web_shell {
                map.insert("wrap_cli_with_web_shell".into(), json!(wrap));
            }
        }
        "fictil_package" => {
            let trimmed = path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "path is required for fictil_package import".to_string())?;
            map.insert("source_type".into(), json!("fictil_package"));
            map.insert("path".into(), json!(trimmed));
        }
        other => {
            return Err(format!(
                "unsupported source_type '{other}'; expected 'git', 'local_dir', 'zip', 'template', 'recipe', 'portable_exe', or 'fictil_package'"
            ));
        }
    }
    if let Some(trimmed_name) = name.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("name".into(), json!(trimmed_name));
    }
    Ok(Value::Object(map))
}

fn validate_approval_decision(decision: &str) -> Result<&str, String> {
    let trimmed = decision.trim();
    match trimmed {
        "allow_once" | "trust_session" | "deny" => Ok(trimmed),
        other => Err(format!(
            "invalid approval decision '{other}'; expected 'allow_once', 'trust_session', or 'deny'"
        )),
    }
}

fn validate_onboarding_approval_decision(decision: &str) -> Result<&str, String> {
    let trimmed = decision.trim();
    match trimmed {
        "allow_once" | "trust_session" | "upgrade_to_trusted" | "deny" => Ok(trimmed),
        other => Err(format!(
            "invalid onboarding approval decision '{other}'; expected 'allow_once', 'trust_session', 'upgrade_to_trusted', or 'deny'"
        )),
    }
}

fn validate_trust_mode(mode: &str) -> Result<&str, String> {
    let trimmed = mode.trim();
    match trimmed {
        "strict" | "standard" | "trusted" => Ok(trimmed),
        other => Err(format!(
            "invalid trust mode '{other}'; expected 'strict', 'standard', or 'trusted'"
        )),
    }
}

fn append_install_plan_options(
    params: &mut Value,
    await_install_plan: Option<bool>,
    trust_mode: Option<&str>,
) -> Result<(), String> {
    let Some(map) = params.as_object_mut() else {
        return Ok(());
    };
    if let Some(await_plan) = await_install_plan {
        map.insert("await_install_plan".into(), json!(await_plan));
    }
    if let Some(raw_mode) = trust_mode.map(str::trim).filter(|s| !s.is_empty()) {
        let valid = validate_trust_mode(raw_mode)?;
        map.insert("trust_mode".into(), json!(valid));
    }
    Ok(())
}

fn require_non_empty<'a>(val: &'a str, field: &str) -> Result<&'a str, String> {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    Ok(trimmed)
}

pub(crate) fn require_valid_app_id(app_id: &str) -> Result<String, String> {
    let trimmed = require_non_empty(app_id, "app_id")?;
    fictil_core::validate_app_id(trimmed).map_err(|e| e.to_string())?;
    Ok(trimmed.to_ascii_lowercase())
}

fn build_companion_message_params(
    app_id: &str,
    prompt: &str,
    screenshot_png_base64: Option<&str>,
    picked_element: Option<Value>,
    include_logs: Option<bool>,
) -> Result<Value, String> {
    let aid = require_valid_app_id(app_id)?;
    let text = require_non_empty(prompt, "prompt")?;
    let mut map = serde_json::Map::new();
    map.insert("app_id".into(), json!(aid));
    map.insert("prompt".into(), json!(text));
    if let Some(shot) = screenshot_png_base64
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("screenshot_png_base64".into(), json!(shot));
    }
    if let Some(elem) = picked_element.filter(|v| !v.is_null()) {
        map.insert("picked_element".into(), elem);
    }
    if let Some(flag) = include_logs {
        map.insert("include_logs".into(), json!(flag));
    }
    Ok(Value::Object(map))
}

fn build_rollback_params(
    app_id: &str,
    target_rev: &str,
    restore_data: bool,
) -> Result<Value, String> {
    let aid = require_valid_app_id(app_id)?;
    let rev = require_non_empty(target_rev, "target_rev")?;
    Ok(json!({
        "app_id": aid,
        "target_rev": rev,
        "restore_data": restore_data,
    }))
}

fn build_shortcut_params(
    app_id: &str,
    create_desktop_shortcut: bool,
    create_start_menu_shortcut: bool,
) -> Result<Value, String> {
    let aid = require_valid_app_id(app_id)?;
    Ok(json!({
        "app_id": aid,
        "create_desktop_shortcut": create_desktop_shortcut,
        "create_start_menu_shortcut": create_start_menu_shortcut,
    }))
}

fn build_install_app_params(
    app_id: &str,
    create_desktop_shortcut: Option<bool>,
    create_start_menu_shortcut: Option<bool>,
) -> Result<Value, String> {
    build_shortcut_params(
        app_id,
        create_desktop_shortcut.unwrap_or(true),
        create_start_menu_shortcut.unwrap_or(true),
    )
}

fn build_update_shortcuts_params(
    app_id: &str,
    create_desktop_shortcut: bool,
    create_start_menu_shortcut: bool,
) -> Result<Value, String> {
    build_shortcut_params(app_id, create_desktop_shortcut, create_start_menu_shortcut)
}

#[tauri::command]
pub async fn list_templates(state: State<'_, StudioState>) -> Result<Value, String> {
    let val = rpc_call(&state, "list_templates", json!({})).await?;
    val.get("templates")
        .cloned()
        .ok_or_else(|| "missing 'templates' field in list_templates response".to_string())
}

#[tauri::command]
pub async fn list_recipes(state: State<'_, StudioState>) -> Result<Value, String> {
    let val = rpc_call(&state, "list_recipes", json!({})).await?;
    val.get("recipes")
        .cloned()
        .ok_or_else(|| "missing 'recipes' field in list_recipes response".to_string())
}

#[tauri::command]
pub async fn import_source(
    state: State<'_, StudioState>,
    source_type: String,
    url: Option<String>,
    path: Option<String>,
    template_id: Option<String>,
    recipe_id: Option<String>,
    name: Option<String>,
    wrap_cli_with_web_shell: Option<bool>,
    await_install_plan: Option<bool>,
    trust_mode: Option<String>,
) -> Result<Value, String> {
    let mut params = build_import_params(
        &source_type,
        url.as_deref(),
        path.as_deref(),
        template_id.as_deref(),
        recipe_id.as_deref(),
        name.as_deref(),
        wrap_cli_with_web_shell,
    )?;
    append_install_plan_options(&mut params, await_install_plan, trust_mode.as_deref())?;
    rpc_call(&state, "import_source", params).await
}

#[tauri::command]
pub async fn get_onboarding_job(
    state: State<'_, StudioState>,
    job_id: String,
) -> Result<Value, String> {
    let id = require_non_empty(&job_id, "job_id")?;
    rpc_call(&state, "get_onboarding_job", json!({ "job_id": id })).await
}

#[tauri::command]
pub async fn respond_approval(
    state: State<'_, StudioState>,
    job_id: String,
    approval_id: String,
    decision: String,
) -> Result<Value, String> {
    let jid = require_non_empty(&job_id, "job_id")?;
    let aid = require_non_empty(&approval_id, "approval_id")?;
    let valid_decision = validate_onboarding_approval_decision(&decision)?;
    rpc_call(
        &state,
        "respond_approval",
        json!({
            "job_id": jid,
            "approval_id": aid,
            "decision": valid_decision,
        }),
    )
    .await
}

#[tauri::command]
pub async fn submit_install_plan(
    state: State<'_, StudioState>,
    job_id: String,
    mode: String,
) -> Result<Value, String> {
    let jid = require_non_empty(&job_id, "job_id")?;
    let valid_mode = validate_trust_mode(&mode)?;
    rpc_call(
        &state,
        "submit_install_plan",
        json!({
            "job_id": jid,
            "mode": valid_mode,
        }),
    )
    .await
}

#[tauri::command]
pub async fn submit_app_secrets(
    state: State<'_, StudioState>,
    app_id: String,
    job_id: Option<String>,
    secrets: HashMap<String, String>,
    enable_byok_proxy: bool,
) -> Result<Value, String> {
    let aid = require_non_empty(&app_id, "app_id")?;
    let mut params = serde_json::Map::new();
    params.insert("app_id".into(), json!(aid));
    if let Some(jid) = job_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.insert("job_id".into(), json!(jid));
    }
    // Never log secret values.
    params.insert("secrets".into(), json!(secrets));
    params.insert("enable_byok_proxy".into(), json!(enable_byok_proxy));
    rpc_call(&state, "submit_app_secrets", Value::Object(params)).await
}

#[tauri::command]
pub async fn cancel_onboarding(
    state: State<'_, StudioState>,
    job_id: String,
) -> Result<Value, String> {
    let id = require_non_empty(&job_id, "job_id")?;
    rpc_call(&state, "cancel_onboarding", json!({ "job_id": id })).await
}

#[tauri::command]
pub async fn retry_onboarding(
    state: State<'_, StudioState>,
    app_id: String,
    await_install_plan: Option<bool>,
    trust_mode: Option<String>,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    let mut params = json!({ "app_id": id });
    append_install_plan_options(&mut params, await_install_plan, trust_mode.as_deref())?;
    rpc_call(&state, "retry_onboarding", params).await
}

#[tauri::command]
pub async fn list_apps(state: State<'_, StudioState>) -> Result<Value, String> {
    let val = rpc_call(&state, "list_apps", json!({})).await?;
    val.get("apps")
        .cloned()
        .ok_or_else(|| "missing 'apps' field in list_apps response".to_string())
}

#[tauri::command]
pub async fn launch_app(
    state: State<'_, StudioState>,
    app_id: String,
    open_window: Option<bool>,
    switch_to_window: Option<bool>,
) -> Result<Value, String> {
    let id = require_non_empty(&app_id, "app_id")?;
    let mut params = serde_json::Map::new();
    params.insert("app_id".into(), json!(id));
    params.insert("open_window".into(), json!(open_window.unwrap_or(true)));
    if let Some(switch) = switch_to_window {
        params.insert("switch_to_window".into(), json!(switch));
    }
    rpc_call(&state, "launch_app", Value::Object(params)).await
}

#[tauri::command]
pub async fn stop_app(state: State<'_, StudioState>, app_id: String) -> Result<Value, String> {
    let id = require_non_empty(&app_id, "app_id")?;
    rpc_call(&state, "stop_app", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn get_app_logs(
    state: State<'_, StudioState>,
    app_id: String,
    tail: Option<usize>,
) -> Result<Value, String> {
    let id = require_non_empty(&app_id, "app_id")?;
    let mut params = serde_json::Map::new();
    params.insert("app_id".into(), json!(id));
    if let Some(count) = tail {
        params.insert("tail".into(), json!(count));
    }
    let val = rpc_call(&state, "get_app_logs", Value::Object(params)).await?;
    val.get("lines")
        .cloned()
        .ok_or_else(|| "missing 'lines' field in get_app_logs response".to_string())
}

#[tauri::command]
pub async fn get_app_secret_status(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let id = require_non_empty(&app_id, "app_id")?;
    rpc_call(&state, "get_app_secret_status", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn revoke_byok_proxy(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let id = require_non_empty(&app_id, "app_id")?;
    rpc_call(&state, "revoke_byok_proxy", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn delete_app(state: State<'_, StudioState>, app_id: String) -> Result<Value, String> {
    let id = require_non_empty(&app_id, "app_id")?;
    rpc_call(&state, "delete_app", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn ensure_runtime(state: State<'_, StudioState>, kind: String) -> Result<Value, String> {
    let trimmed = require_non_empty(&kind, "kind")?;
    rpc_call(&state, "ensure_runtime", json!({ "kind": trimmed })).await
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchedModelInfo {
    pub id: String,
    pub display_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalCliStatus {
    pub protocol: AiProviderKind,
    pub command: String,
    pub display_name: String,
    pub installed: bool,
    pub executable_path: Option<String>,
    pub version: Option<String>,
    pub auth_status: String,
    pub auth_detail: Option<String>,
    pub login_command: String,
    pub suggested_models: Vec<FetchedModelInfo>,
}

#[tauri::command]
pub async fn list_secret_keys(state: State<'_, StudioState>) -> Result<Value, String> {
    let val = rpc_call(&state, "list_secret_keys", json!({})).await?;
    val.get("keys")
        .cloned()
        .ok_or_else(|| "missing 'keys' field in list_secret_keys response".to_string())
}

#[tauri::command]
pub async fn list_secret_hints(
    state: State<'_, StudioState>,
) -> Result<BTreeMap<String, String>, String> {
    let val = rpc_call(&state, "list_secret_hints", json!({})).await?;
    let hints = val
        .get("hints")
        .cloned()
        .ok_or_else(|| "missing 'hints' field in list_secret_hints response".to_string())?;
    serde_json::from_value(hints)
        .map_err(|e| format!("invalid list_secret_hints payload: {e}"))
}

#[tauri::command]
pub async fn delete_secret(state: State<'_, StudioState>, key: String) -> Result<Value, String> {
    let trimmed = require_non_empty(&key, "key")?;
    rpc_call(&state, "delete_secret", json!({ "key": trimmed })).await
}

#[tauri::command]
pub async fn fetch_provider_models(
    state: State<'_, StudioState>,
    protocol: AiProviderKind,
    base_url: Option<String>,
    cli_path: Option<String>,
    secret_key_name: Option<String>,
    api_key_override: Option<String>,
) -> Result<Vec<FetchedModelInfo>, String> {
    let mut params = serde_json::Map::new();
    params.insert(
        "protocol".into(),
        serde_json::to_value(protocol).map_err(|e| format!("invalid protocol value: {e}"))?,
    );
    if let Some(url) = base_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.insert("base_url".into(), json!(url));
    }
    if let Some(path) = cli_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.insert("cli_path".into(), json!(path));
    }
    if let Some(key_name) = secret_key_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        params.insert("secret_key_name".into(), json!(key_name));
    }
    // Never log api_key_override.
    if let Some(override_key) = api_key_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        params.insert("api_key_override".into(), json!(override_key));
    }
    let val = rpc_call(&state, "fetch_provider_models", Value::Object(params)).await?;
    let models = val
        .get("models")
        .cloned()
        .ok_or_else(|| "missing 'models' field in fetch_provider_models response".to_string())?;
    serde_json::from_value(models)
        .map_err(|e| format!("invalid fetch_provider_models payload: {e}"))
}

#[tauri::command]
pub async fn detect_local_clis(
    state: State<'_, StudioState>,
    custom_paths: Option<HashMap<AiProviderKind, String>>,
) -> Result<Vec<LocalCliStatus>, String> {
    let mut params = serde_json::Map::new();
    if let Some(paths) = custom_paths {
        let mut map = serde_json::Map::new();
        for (protocol, raw_path) in paths {
            let key = serde_json::to_value(protocol)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .ok_or_else(|| format!("invalid protocol key: {protocol:?}"))?;
            map.insert(key, json!(raw_path));
        }
        params.insert("custom_paths".into(), Value::Object(map));
    }
    let val = rpc_call(&state, "detect_local_clis", Value::Object(params)).await?;
    let clis = val
        .get("clis")
        .cloned()
        .ok_or_else(|| "missing 'clis' field in detect_local_clis response".to_string())?;
    serde_json::from_value(clis)
        .map_err(|e| format!("invalid detect_local_clis payload: {e}"))
}

// --- M2 Companion Window & Live Editing Commands ---

#[tauri::command]
pub async fn open_companion_window(
    app_handle: AppHandle,
    studio_state: State<'_, StudioState>,
    companion: State<'_, Arc<CompanionWindowController>>,
    app_id: String,
) -> Result<CompanionWindowState, String> {
    companion
        .open_for_app(&app_handle, &studio_state, &app_id)
        .await
}

#[tauri::command]
pub async fn close_companion_window(
    app_handle: AppHandle,
    studio_state: State<'_, StudioState>,
    companion: State<'_, Arc<CompanionWindowController>>,
) -> Result<Value, String> {
    companion.close_window(&app_handle, &studio_state).await
}

#[tauri::command]
pub async fn set_companion_pinned(
    app_handle: AppHandle,
    studio_state: State<'_, StudioState>,
    companion: State<'_, Arc<CompanionWindowController>>,
    pinned: bool,
) -> Result<CompanionWindowState, String> {
    companion
        .set_pinned(&app_handle, &studio_state, pinned)
        .await
}

#[tauri::command]
pub fn get_companion_window_state(
    companion: State<'_, Arc<CompanionWindowController>>,
) -> CompanionWindowState {
    companion.state_snapshot()
}

#[tauri::command]
pub async fn capture_app_screenshot(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    rpc_call(&state, "capture_app_screenshot", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn set_element_pick_mode(
    state: State<'_, StudioState>,
    app_id: String,
    enabled: bool,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    rpc_call(
        &state,
        "set_element_pick_mode",
        json!({ "app_id": id, "enabled": enabled }),
    )
    .await
}

#[tauri::command]
pub async fn get_app_browser_errors(
    state: State<'_, StudioState>,
    app_id: String,
    clear: Option<bool>,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    rpc_call(
        &state,
        "get_app_browser_errors",
        json!({ "app_id": id, "clear": clear.unwrap_or(false) }),
    )
    .await
}

#[tauri::command]
pub async fn get_companion_session(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    rpc_call(&state, "get_companion_session", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn send_companion_message(
    state: State<'_, StudioState>,
    app_id: String,
    prompt: String,
    screenshot_png_base64: Option<String>,
    picked_element: Option<Value>,
    include_logs: Option<bool>,
) -> Result<Value, String> {
    // Never log prompts or screenshot payloads.
    let params = build_companion_message_params(
        &app_id,
        &prompt,
        screenshot_png_base64.as_deref(),
        picked_element,
        include_logs,
    )?;
    rpc_call(&state, "send_companion_message", params).await
}

#[tauri::command]
pub async fn respond_companion_approval(
    state: State<'_, StudioState>,
    app_id: String,
    approval_id: String,
    decision: String,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    let aid = require_non_empty(&approval_id, "approval_id")?;
    let valid_decision = validate_approval_decision(&decision)?;
    rpc_call(
        &state,
        "respond_companion_approval",
        json!({
            "app_id": id,
            "approval_id": aid,
            "decision": valid_decision,
        }),
    )
    .await
}

#[tauri::command]
pub async fn cancel_companion_turn(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    rpc_call(&state, "cancel_companion_turn", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn trigger_app_rebuild(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    rpc_call(&state, "trigger_app_rebuild", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn list_app_snapshots(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    rpc_call(&state, "list_app_snapshots", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn rollback_app_snapshot(
    state: State<'_, StudioState>,
    app_id: String,
    target_rev: String,
    restore_data: bool,
) -> Result<Value, String> {
    let params = build_rollback_params(&app_id, &target_rev, restore_data)?;
    rpc_call(&state, "rollback_app_snapshot", params).await
}

// --- M3 Host Install, Shortcuts, Uninstall & Disk Saver Commands ---

#[tauri::command]
pub async fn install_app(
    state: State<'_, StudioState>,
    app_id: String,
    create_desktop_shortcut: Option<bool>,
    create_start_menu_shortcut: Option<bool>,
) -> Result<Value, String> {
    let params = build_install_app_params(
        &app_id,
        create_desktop_shortcut,
        create_start_menu_shortcut,
    )?;
    rpc_call(&state, "install_app", params).await
}

#[tauri::command]
pub async fn update_app_shortcuts(
    state: State<'_, StudioState>,
    app_id: String,
    create_desktop_shortcut: bool,
    create_start_menu_shortcut: bool,
) -> Result<Value, String> {
    let params = build_update_shortcuts_params(
        &app_id,
        create_desktop_shortcut,
        create_start_menu_shortcut,
    )?;
    rpc_call(&state, "update_app_shortcuts", params).await
}

#[tauri::command]
pub async fn uninstall_app(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    rpc_call(&state, "uninstall_app", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn get_storage_usage(state: State<'_, StudioState>) -> Result<Value, String> {
    rpc_call(&state, "get_storage_usage", json!({})).await
}

#[tauri::command]
pub async fn run_disk_saver(state: State<'_, StudioState>) -> Result<Value, String> {
    rpc_call(&state, "run_disk_saver", json!({})).await
}

#[tauri::command]
pub async fn pick_folder(
    app_handle: AppHandle,
    initial_dir: Option<String>,
) -> Result<Option<String>, String> {
    let owner_hwnd: isize = app_handle
        .get_webview_window("main")
        .and_then(|win| win.hwnd().ok())
        .map(|h| h.0 as isize)
        .unwrap_or(0);

    tokio::task::spawn_blocking(move || pick_folder_win32(owner_hwnd, initial_dir.as_deref()))
        .await
        .map_err(|e| format!("folder picker task failed: {e}"))?
}

fn pick_folder_win32(owner_hwnd: isize, initial_dir: Option<&str>) -> Result<Option<String>, String> {
    use std::os::windows::ffi::OsStrExt;

    let com_hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let should_uninit = com_hr.is_ok();

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _com = ComGuard(should_uninit);

    let dialog: IFileOpenDialog = unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| format!("failed to create Windows folder picker: {e}"))?;

    unsafe {
        let mut opts = dialog
            .GetOptions()
            .map_err(|e| format!("failed to query folder picker options: {e}"))?;
        opts |= FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
        dialog
            .SetOptions(opts)
            .map_err(|e| format!("failed to configure folder picker options: {e}"))?;

        if let Some(dir) = initial_dir.map(str::trim).filter(|s| !s.is_empty()) {
            let path = Path::new(dir);
            if path.is_dir() {
                let wide: Vec<u16> = path
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                if let Ok(folder_item) =
                    SHCreateItemFromParsingName::<PCWSTR, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&folder_item);
                }
            }
        }

        let owner = HWND(owner_hwnd as *mut core::ffi::c_void);
        if let Err(err) = dialog.Show(owner) {
            if err.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(format!("folder picker dialog failed: {err}"));
        }

        let item = dialog
            .GetResult()
            .map_err(|e| format!("failed to read selected folder: {e}"))?;
        let raw_path = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|e| format!("failed to read selected folder path: {e}"))?;
        let path_str = raw_path
            .to_string()
            .map_err(|e| format!("selected folder path is not valid UTF-16: {e}"))?;
        CoTaskMemFree(Some(raw_path.0.cast()));
        Ok(Some(path_str))
    }
}

#[tauri::command]
pub async fn pick_exe_file(
    app_handle: AppHandle,
    initial_dir: Option<String>,
) -> Result<Option<String>, String> {
    let owner_hwnd: isize = app_handle
        .get_webview_window("main")
        .and_then(|win| win.hwnd().ok())
        .map(|h| h.0 as isize)
        .unwrap_or(0);

    tokio::task::spawn_blocking(move || pick_exe_file_win32(owner_hwnd, initial_dir.as_deref()))
        .await
        .map_err(|e| format!("exe picker task failed: {e}"))?
}

fn pick_exe_file_win32(
    owner_hwnd: isize,
    initial_dir: Option<&str>,
) -> Result<Option<String>, String> {
    use std::os::windows::ffi::OsStrExt;

    let com_hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let should_uninit = com_hr.is_ok();

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _com = ComGuard(should_uninit);

    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("failed to create Windows file picker: {e}"))?;

    unsafe {
        let mut opts = dialog
            .GetOptions()
            .map_err(|e| format!("failed to query file picker options: {e}"))?;
        opts |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST;
        dialog
            .SetOptions(opts)
            .map_err(|e| format!("failed to configure file picker options: {e}"))?;

        let filter = [COMDLG_FILTERSPEC {
            pszName: w!("Windows Executables (*.exe)"),
            pszSpec: w!("*.exe"),
        }];
        let _ = dialog.SetFileTypes(&filter);

        if let Some(dir) = initial_dir.map(str::trim).filter(|s| !s.is_empty()) {
            let path = Path::new(dir);
            if path.is_dir() {
                let wide: Vec<u16> = path
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                if let Ok(folder_item) =
                    SHCreateItemFromParsingName::<PCWSTR, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&folder_item);
                }
            }
        }

        let owner = HWND(owner_hwnd as *mut core::ffi::c_void);
        if let Err(err) = dialog.Show(owner) {
            if err.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(format!("file picker dialog failed: {err}"));
        }

        let item = dialog
            .GetResult()
            .map_err(|e| format!("failed to read selected file: {e}"))?;
        let raw_path = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|e| format!("failed to read selected file path: {e}"))?;
        let path_str = raw_path
            .to_string()
            .map_err(|e| format!("selected file path is not valid UTF-16: {e}"))?;
        CoTaskMemFree(Some(raw_path.0.cast()));
        Ok(Some(path_str))
    }
}

const CF_BITMAP_FMT: u32 = 2;
const CF_DIB_FMT: u32 = 8;
const CF_UNICODETEXT_FMT: u32 = 13;
const CF_HDROP_FMT: u32 = 15;
const MAX_CLIPBOARD_UTF16_UNITS: usize = 16 * 1024;
const MAX_CLIPBOARD_TEXT_BYTES: usize = 16 * 1024;
const MAX_CLIPBOARD_FILES: usize = 32;

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardContextSnapshot {
    pub text: Option<String>,
    pub file_paths: Vec<String>,
    pub has_image: bool,
}

#[tauri::command]
pub async fn read_clipboard_context() -> Result<ClipboardContextSnapshot, String> {
    tokio::task::spawn_blocking(read_clipboard_context_win32)
        .await
        .map_err(|e| format!("clipboard read task failed: {e}"))?
}

fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn read_clipboard_context_win32() -> Result<ClipboardContextSnapshot, String> {
    // OpenClipboard can transiently fail if another app is mid-copy; retry briefly.
    let mut opened = false;
    for attempt in 0..3 {
        if unsafe { OpenClipboard(HWND::default()) }.is_ok() {
            opened = true;
            break;
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    if !opened {
        return Ok(ClipboardContextSnapshot::default());
    }

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }
    let _guard = ClipboardGuard;

    let mut snap = ClipboardContextSnapshot::default();
    snap.has_image = unsafe {
        IsClipboardFormatAvailable(CF_DIB_FMT).is_ok()
            || IsClipboardFormatAvailable(CF_BITMAP_FMT).is_ok()
    };

    if unsafe { IsClipboardFormatAvailable(CF_HDROP_FMT) }.is_ok() {
        if let Ok(handle) = unsafe { GetClipboardData(CF_HDROP_FMT) } {
            let hdrop = HDROP(handle.0);
            let total = unsafe { DragQueryFileW(hdrop, u32::MAX, None) } as usize;
            let count = total.min(MAX_CLIPBOARD_FILES);
            for i in 0..count {
                let len = unsafe { DragQueryFileW(hdrop, i as u32, None) } as usize;
                if len == 0 || len > 4096 {
                    continue;
                }
                let mut buf = vec![0u16; len + 1];
                let written = unsafe { DragQueryFileW(hdrop, i as u32, Some(&mut buf)) } as usize;
                if written > 0 {
                    let path = String::from_utf16_lossy(&buf[..written]);
                    let trimmed = path.trim();
                    if !trimmed.is_empty() {
                        snap.file_paths.push(trimmed.to_string());
                    }
                }
            }
        }
    }

    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT_FMT) }.is_ok() {
        if let Ok(handle) = unsafe { GetClipboardData(CF_UNICODETEXT_FMT) } {
            let hglobal = HGLOBAL(handle.0);
            let ptr = unsafe { GlobalLock(hglobal) } as *const u16;
            if !ptr.is_null() {
                let mut units = Vec::new();
                for offset in 0..MAX_CLIPBOARD_UTF16_UNITS {
                    let ch = unsafe { *ptr.add(offset) };
                    if ch == 0 {
                        break;
                    }
                    units.push(ch);
                }
                unsafe {
                    let _ = GlobalUnlock(hglobal);
                }
                let text = String::from_utf16_lossy(&units);
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    snap.text = Some(truncate_utf8_prefix(trimmed, MAX_CLIPBOARD_TEXT_BYTES));
                }
            }
        }
    }

    Ok(snap)
}

pub(crate) fn sanitize_fictil_filename(raw: &str) -> String {
    let base = raw.trim().strip_suffix(".fictil").unwrap_or(raw.trim());
    let mut cleaned: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '-',
            c if c.is_control() => '-',
            _ => c,
        })
        .collect();
    cleaned = cleaned.trim().trim_matches('.').to_string();
    if cleaned.is_empty() {
        cleaned = "app".to_string();
    }
    if cleaned.len() > 80 {
        cleaned = truncate_utf8_prefix(&cleaned, 80);
    }
    format!("{cleaned}.fictil")
}

#[tauri::command]
pub async fn pick_fictil_package_file(
    app_handle: AppHandle,
    initial_dir: Option<String>,
) -> Result<Option<String>, String> {
    let owner_hwnd: isize = app_handle
        .get_webview_window("main")
        .and_then(|win| win.hwnd().ok())
        .map(|h| h.0 as isize)
        .unwrap_or(0);

    tokio::task::spawn_blocking(move || {
        pick_fictil_package_file_win32(owner_hwnd, initial_dir.as_deref())
    })
    .await
    .map_err(|e| format!("fictil package picker task failed: {e}"))?
}

fn pick_fictil_package_file_win32(
    owner_hwnd: isize,
    initial_dir: Option<&str>,
) -> Result<Option<String>, String> {
    use std::os::windows::ffi::OsStrExt;

    let com_hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let should_uninit = com_hr.is_ok();
    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _com = ComGuard(should_uninit);

    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("failed to create Windows file picker: {e}"))?;

    unsafe {
        let mut opts = dialog
            .GetOptions()
            .map_err(|e| format!("failed to query file picker options: {e}"))?;
        opts |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST;
        dialog
            .SetOptions(opts)
            .map_err(|e| format!("failed to configure file picker options: {e}"))?;

        let filter = [COMDLG_FILTERSPEC {
            pszName: w!("Fictil Recipe Packages (*.fictil)"),
            pszSpec: w!("*.fictil"),
        }];
        let _ = dialog.SetFileTypes(&filter);

        if let Some(dir) = initial_dir.map(str::trim).filter(|s| !s.is_empty()) {
            let path = Path::new(dir);
            if path.is_dir() {
                let wide: Vec<u16> = path
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                if let Ok(folder_item) =
                    SHCreateItemFromParsingName::<PCWSTR, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&folder_item);
                }
            }
        }

        let owner = HWND(owner_hwnd as *mut core::ffi::c_void);
        if let Err(err) = dialog.Show(owner) {
            if err.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(format!("file picker dialog failed: {err}"));
        }

        let item = dialog
            .GetResult()
            .map_err(|e| format!("failed to read selected file: {e}"))?;
        let raw_path = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|e| format!("failed to read selected file path: {e}"))?;
        let path_str = raw_path
            .to_string()
            .map_err(|e| format!("selected file path is not valid UTF-16: {e}"))?;
        CoTaskMemFree(Some(raw_path.0.cast()));
        Ok(Some(path_str))
    }
}

#[tauri::command]
pub async fn save_fictil_package_file(
    app_handle: AppHandle,
    default_name: Option<String>,
    initial_dir: Option<String>,
) -> Result<Option<String>, String> {
    let owner_hwnd: isize = app_handle
        .get_webview_window("main")
        .and_then(|win| win.hwnd().ok())
        .map(|h| h.0 as isize)
        .unwrap_or(0);
    let suggested = sanitize_fictil_filename(default_name.as_deref().unwrap_or("app"));

    tokio::task::spawn_blocking(move || {
        save_fictil_package_file_win32(owner_hwnd, &suggested, initial_dir.as_deref())
    })
    .await
    .map_err(|e| format!("fictil package save dialog task failed: {e}"))?
}

fn save_fictil_package_file_win32(
    owner_hwnd: isize,
    suggested_filename: &str,
    initial_dir: Option<&str>,
) -> Result<Option<String>, String> {
    use std::os::windows::ffi::OsStrExt;

    let com_hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let should_uninit = com_hr.is_ok();
    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _com = ComGuard(should_uninit);

    let dialog: IFileSaveDialog =
        unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("failed to create Windows save dialog: {e}"))?;

    unsafe {
        let mut opts = dialog
            .GetOptions()
            .map_err(|e| format!("failed to query save dialog options: {e}"))?;
        opts |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_OVERWRITEPROMPT;
        dialog
            .SetOptions(opts)
            .map_err(|e| format!("failed to configure save dialog options: {e}"))?;

        let filter = [COMDLG_FILTERSPEC {
            pszName: w!("Fictil Recipe Packages (*.fictil)"),
            pszSpec: w!("*.fictil"),
        }];
        let _ = dialog.SetFileTypes(&filter);
        let _ = dialog.SetDefaultExtension(w!("fictil"));

        let wide_name: Vec<u16> = suggested_filename
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let _ = dialog.SetFileName(PCWSTR(wide_name.as_ptr()));

        if let Some(dir) = initial_dir.map(str::trim).filter(|s| !s.is_empty()) {
            let path = Path::new(dir);
            if path.is_dir() {
                let wide: Vec<u16> = path
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                if let Ok(folder_item) =
                    SHCreateItemFromParsingName::<PCWSTR, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&folder_item);
                }
            }
        }

        let owner = HWND(owner_hwnd as *mut core::ffi::c_void);
        if let Err(err) = dialog.Show(owner) {
            if err.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(format!("save dialog failed: {err}"));
        }

        let item = dialog
            .GetResult()
            .map_err(|e| format!("failed to read save path: {e}"))?;
        let raw_path = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|e| format!("failed to read save file path: {e}"))?;
        let path_str = raw_path
            .to_string()
            .map_err(|e| format!("save file path is not valid UTF-16: {e}"))?;
        CoTaskMemFree(Some(raw_path.0.cast()));
        Ok(Some(path_str))
    }
}

// --- M5 Theme, Fictil Pill, Autostart & Lifecycle Commands ---

/// Calls daemon `refresh_wallpaper_theme` to update cached wallpaper tokens and, when
/// `theme_mode == "warm_clay"`, fetches `get_theme_tokens` so broadcast tokens always
/// stay consistent with the active `ThemeMode`.
pub(crate) async fn refresh_effective_theme_tokens(
    state: &StudioState,
    no_spawn: bool,
) -> Result<Value, String> {
    let refreshed = if no_spawn {
        rpc_call_no_spawn(state, "refresh_wallpaper_theme", json!({}))
            .await
            .map_err(|e| format!("RPC 'refresh_wallpaper_theme' failed: {e}"))?
    } else {
        rpc_call(state, "refresh_wallpaper_theme", json!({})).await?
    };

    if refreshed.get("mode").and_then(Value::as_str) == Some("warm_clay") {
        let effective = if no_spawn {
            rpc_call_no_spawn(state, "get_theme_tokens", json!({}))
                .await
                .map_err(|e| format!("RPC 'get_theme_tokens' failed: {e}"))?
        } else {
            rpc_call(state, "get_theme_tokens", json!({})).await?
        };
        return Ok(effective);
    }

    Ok(refreshed)
}

#[tauri::command]
pub async fn list_widgets(state: State<'_, StudioState>) -> Result<Value, String> {
    let val = rpc_call(&state, "list_widgets", json!({})).await?;
    val.get("widgets")
        .cloned()
        .ok_or_else(|| "missing 'widgets' field in list_widgets response".to_string())
}

#[tauri::command]
pub async fn enable_widget(state: State<'_, StudioState>, app_id: String) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    rpc_call(&state, "enable_widget", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn disable_widget(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    rpc_call(&state, "disable_widget", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn update_widget_layout(
    state: State<'_, StudioState>,
    app_id: String,
    x: Option<i32>,
    y: Option<i32>,
    width: Option<u32>,
    height: Option<u32>,
    monitor_id: Option<String>,
    opacity: Option<f64>,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    let mut params = serde_json::Map::new();
    params.insert("app_id".into(), json!(id));
    if let Some(v) = x {
        params.insert("x".into(), json!(v));
    }
    if let Some(v) = y {
        params.insert("y".into(), json!(v));
    }
    if let Some(v) = width {
        params.insert("width".into(), json!(v));
    }
    if let Some(v) = height {
        params.insert("height".into(), json!(v));
    }
    if let Some(v) = monitor_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.insert("monitor_id".into(), json!(v));
    }
    if let Some(v) = opacity {
        params.insert("opacity".into(), json!(v));
    }
    rpc_call(&state, "update_widget_layout", Value::Object(params)).await
}

#[tauri::command]
pub async fn set_widget_layer(
    state: State<'_, StudioState>,
    app_id: String,
    layer: String,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    let trimmed = require_non_empty(&layer, "layer")?;
    rpc_call(
        &state,
        "set_widget_layer",
        json!({ "app_id": id, "layer": trimmed }),
    )
    .await
}

#[tauri::command]
pub async fn set_widget_locked(
    state: State<'_, StudioState>,
    app_id: String,
    locked: bool,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    rpc_call(
        &state,
        "set_widget_locked",
        json!({ "app_id": id, "locked": locked }),
    )
    .await
}

#[tauri::command]
pub async fn open_widget_companion(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let id = require_valid_app_id(&app_id)?;
    rpc_call(&state, "open_widget_companion", json!({ "app_id": id })).await
}

#[tauri::command]
pub async fn get_theme_tokens(state: State<'_, StudioState>) -> Result<Value, String> {
    rpc_call(&state, "get_theme_tokens", json!({})).await
}

#[tauri::command]
pub async fn refresh_wallpaper_theme(
    app_handle: AppHandle,
    state: State<'_, StudioState>,
) -> Result<Value, String> {
    let payload = refresh_effective_theme_tokens(&state, false).await?;
    let _ = app_handle.emit(EVENT_THEME_UPDATED, payload.clone());
    let handle_for_backdrop = app_handle.clone();
    let _ = app_handle.run_on_main_thread(move || {
        refresh_all_window_backdrops(&handle_for_backdrop);
    });
    Ok(payload)
}

#[tauri::command]
pub async fn get_pill_summary(
    app_handle: AppHandle,
    state: State<'_, StudioState>,
    pill: State<'_, Arc<PillWindowController>>,
    allow_spawn: Option<bool>,
) -> Result<Value, String> {
    let summary = if allow_spawn == Some(false) {
        rpc_call_no_spawn(&state, "get_pill_summary", json!({}))
            .await
            .map_err(|e| format!("RPC 'get_pill_summary' failed: {e}"))?
    } else {
        rpc_call(&state, "get_pill_summary", json!({})).await?
    };

    let dock_count = summary
        .get("apps")
        .and_then(Value::as_array)
        .map(|apps| {
            apps.iter()
                .filter(|app| {
                    let st = app.get("state").and_then(Value::as_str).unwrap_or("");
                    st == "draft" || st == "installed"
                })
                .count()
        })
        .unwrap_or(0);
    pill.inner().set_dock_item_count(&app_handle, dock_count);

    Ok(summary)
}

#[tauri::command]
pub fn get_pill_state(pill: State<'_, Arc<PillWindowController>>) -> PillStateSnapshot {
    pill.inner().snapshot()
}

#[tauri::command]
pub async fn set_pill_expanded(
    app_handle: AppHandle,
    pill: State<'_, Arc<PillWindowController>>,
    expanded: bool,
) -> Result<PillStateSnapshot, String> {
    Ok(pill.inner().set_expanded(&app_handle, expanded))
}

#[tauri::command]
pub async fn set_pill_hover_reveal(
    app_handle: AppHandle,
    pill: State<'_, Arc<PillWindowController>>,
    revealed: bool,
) -> Result<PillStateSnapshot, String> {
    Ok(pill.inner().set_hover_reveal(&app_handle, revealed))
}

#[tauri::command]
pub async fn show_studio_window(
    app_handle: AppHandle,
    action: Option<String>,
) -> Result<(), String> {
    show_or_create_studio_window(&app_handle, action);
    Ok(())
}

#[tauri::command]
pub fn take_pending_studio_action(state: State<'_, StudioState>) -> Option<String> {
    state.take_pending_studio_action()
}

#[tauri::command]
pub async fn hide_pill_window(
    app_handle: AppHandle,
    state: State<'_, StudioState>,
    pill: State<'_, Arc<PillWindowController>>,
) -> Result<PillStateSnapshot, String> {
    let val = rpc_call(&state, "update_settings", json!({ "pillEnabled": false })).await?;
    let settings: Settings =
        serde_json::from_value(val).map_err(|e| format!("invalid settings payload: {e}"))?;
    state.sync_from_settings(&settings);
    let configured = state.lifecycle_inputs().fictil_root_configured;
    let snapshot = pill.inner().apply_settings(&app_handle, configured, &settings);
    refresh_tray_menu(&app_handle);
    let _ = app_handle.emit(EVENT_SETTINGS_UPDATED, settings);
    Ok(snapshot)
}

#[tauri::command]
pub async fn set_autostart(
    app_handle: AppHandle,
    state: State<'_, StudioState>,
    enabled: bool,
) -> Result<Settings, String> {
    let studio_exe = std::env::current_exe()
        .map_err(|e| format!("failed to locate studio executable: {e}"))?;
    let val = rpc_call(
        &state,
        "set_autostart",
        json!({
            "enabled": enabled,
            "studio_exe": studio_exe.to_string_lossy().into_owned(),
        }),
    )
    .await?;
    let settings: Settings =
        serde_json::from_value(val).map_err(|e| format!("invalid settings payload: {e}"))?;
    state.sync_from_settings(&settings);
    let _ = app_handle.emit(EVENT_SETTINGS_UPDATED, settings.clone());
    Ok(settings)
}

fn build_send_studio_assistant_message_params(
    prompt: &str,
    focused_app_id: Option<&str>,
    attach_diagnostics: Option<bool>,
    ui_language: Option<&str>,
) -> Result<Value, String> {
    let text = require_non_empty(prompt, "prompt")?;
    let mut map = serde_json::Map::new();
    map.insert("prompt".into(), json!(text));
    if let Some(raw_app_id) = focused_app_id.map(str::trim).filter(|s| !s.is_empty()) {
        let aid = require_valid_app_id(raw_app_id)?;
        map.insert("focused_app_id".into(), json!(aid));
    }
    if let Some(flag) = attach_diagnostics {
        map.insert("attach_diagnostics".into(), json!(flag));
    }
    if let Some(lang) = ui_language.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("ui_language".into(), json!(lang));
    }
    Ok(Value::Object(map))
}

fn build_respond_studio_assistant_approval_params(
    approval_id: &str,
    decision: &str,
) -> Result<Value, String> {
    let aid = require_non_empty(approval_id, "approval_id")?;
    let valid_decision = validate_approval_decision(decision)?;
    Ok(json!({
        "approval_id": aid,
        "decision": valid_decision,
    }))
}

fn build_reset_studio_assistant_session_params(
    focused_app_id: Option<&str>,
) -> Result<Value, String> {
    let mut map = serde_json::Map::new();
    if let Some(raw_app_id) = focused_app_id.map(str::trim).filter(|s| !s.is_empty()) {
        let aid = require_valid_app_id(raw_app_id)?;
        map.insert("focused_app_id".into(), json!(aid));
    }
    Ok(Value::Object(map))
}

#[tauri::command]
pub async fn get_studio_assistant_session(state: State<'_, StudioState>) -> Result<Value, String> {
    rpc_call(&state, "get_studio_assistant_session", json!({})).await
}

#[tauri::command]
pub async fn send_studio_assistant_message(
    state: State<'_, StudioState>,
    prompt: String,
    focused_app_id: Option<String>,
    attach_diagnostics: Option<bool>,
    ui_language: Option<String>,
) -> Result<Value, String> {
    // Never log prompt payloads.
    let params = build_send_studio_assistant_message_params(
        &prompt,
        focused_app_id.as_deref(),
        attach_diagnostics,
        ui_language.as_deref(),
    )?;
    rpc_call(&state, "send_studio_assistant_message", params).await
}

#[tauri::command]
pub async fn respond_studio_assistant_approval(
    state: State<'_, StudioState>,
    approval_id: String,
    decision: String,
) -> Result<Value, String> {
    let params = build_respond_studio_assistant_approval_params(&approval_id, &decision)?;
    rpc_call(&state, "respond_studio_assistant_approval", params).await
}

#[tauri::command]
pub async fn cancel_studio_assistant_turn(state: State<'_, StudioState>) -> Result<Value, String> {
    rpc_call(&state, "cancel_studio_assistant_turn", json!({})).await
}

#[tauri::command]
pub async fn reset_studio_assistant_session(
    state: State<'_, StudioState>,
    focused_app_id: Option<String>,
) -> Result<Value, String> {
    let params = build_reset_studio_assistant_session_params(focused_app_id.as_deref())?;
    rpc_call(&state, "reset_studio_assistant_session", params).await
}

const APP_NAME: &str = "Fictil";
const APP_LICENSE: &str = "Apache-2.0";
const APP_REPO_URL: &str = "https://github.com/plumbauris/Fictil";
const APP_RELEASES_URL: &str = "https://github.com/plumbauris/Fictil/releases";
const APP_ISSUES_URL: &str = "https://github.com/plumbauris/Fictil/issues";
const APP_LICENSE_URL: &str = "https://github.com/plumbauris/Fictil/blob/main/LICENSE";
const ALLOWED_GITHUB_REPO_PATH: &str = "/plumbauris/Fictil";
const ALLOWED_GITHUB_REPO_PREFIX: &str = "/plumbauris/Fictil/";
const INSTALL_EXIT_DELAY: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppMeta {
    pub app_name: String,
    pub version: String,
    pub build_arch: String,
    pub os_platform: String,
    pub license: String,
    pub repo_url: String,
    pub releases_url: String,
    pub issues_url: String,
    pub license_url: String,
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn strip_verbatim_drive_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let bytes = raw.as_bytes();
    if bytes.len() >= 7
        && raw.starts_with(r"\\?\")
        && bytes[4].is_ascii_alphabetic()
        && bytes[5] == b':'
        && (bytes[6] == b'\\' || bytes[6] == b'/')
    {
        return PathBuf::from(&raw[4..]);
    }
    path.to_path_buf()
}

fn validate_allowed_external_url(raw: &str) -> Result<String, String> {
    if raw.chars().any(|c| c.is_control()) {
        return Err("external URL must not contain control characters".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("external URL must not be empty".to_string());
    }
    if trimmed.chars().any(|c| c.is_whitespace()) {
        return Err("external URL must not contain whitespace".to_string());
    }
    if trimmed.contains('\\') || trimmed.contains('@') || trimmed.contains('"') {
        return Err("external URL contains forbidden characters".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("%5c") || lower.contains("%00") {
        return Err("external URL contains forbidden escape sequence".to_string());
    }
    let after_scheme = trimmed
        .strip_prefix("https://")
        .ok_or_else(|| "external URL must use https:// scheme".to_string())?;
    let slash_idx = after_scheme
        .find('/')
        .ok_or_else(|| "external URL must target the Fictil GitHub repository".to_string())?;
    let host = &after_scheme[..slash_idx];
    let rest = &after_scheme[slash_idx..];
    if !host.eq_ignore_ascii_case("github.com") {
        return Err("external URL host must be github.com".to_string());
    }
    if rest != ALLOWED_GITHUB_REPO_PATH && !rest.starts_with(ALLOWED_GITHUB_REPO_PREFIX) {
        return Err("external URL must stay within https://github.com/plumbauris/Fictil".to_string());
    }
    let path_only = rest.split(['?', '#']).next().unwrap_or(rest);
    if path_only.to_ascii_lowercase().contains("%2f") {
        return Err("external URL path must not contain encoded slashes".to_string());
    }
    for seg in path_only.split('/') {
        let decoded = seg.to_ascii_lowercase().replace("%2e", ".");
        if decoded == ".." {
            return Err("external URL path must not contain traversal segments".to_string());
        }
    }
    Ok(format!("https://github.com{rest}"))
}

fn verify_dir_not_reparse(dir: &Path, label: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(dir)
        .map_err(|e| format!("failed to inspect {label} ({}): {e}", dir.display()))?;
    if is_reparse_or_symlink(&meta) {
        return Err(format!(
            "{label} must not be a symlink or reparse point: {}",
            dir.display()
        ));
    }
    if !meta.is_dir() {
        return Err(format!("{label} is not a directory: {}", dir.display()));
    }
    Ok(())
}

fn verify_no_reparse_in_relative_path(base_dir: &Path, rel: &Path) -> Result<(), String> {
    let mut cursor = base_dir.to_path_buf();
    for component in rel.components() {
        match component {
            Component::Normal(part) => {
                cursor.push(part);
                let meta = fs::symlink_metadata(&cursor)
                    .map_err(|e| format!("failed to inspect {}: {e}", cursor.display()))?;
                if is_reparse_or_symlink(&meta) {
                    return Err(format!(
                        "path component must not be a symlink or reparse point: {}",
                        cursor.display()
                    ));
                }
            }
            Component::CurDir => continue,
            _ => {
                return Err(format!(
                    "unsupported path component in installer path: {}",
                    rel.display()
                ));
            }
        }
    }
    Ok(())
}

fn validate_fictil_root_dir_for_open(raw_root: &str) -> Result<PathBuf, String> {
    if raw_root.chars().any(|c| c.is_control()) {
        return Err("fictil_root must not contain control characters".to_string());
    }
    let trimmed = raw_root.trim();
    let root_path = Path::new(trimmed);
    FictilRoot::validate_path(root_path).map_err(|e| e.to_string())?;
    verify_dir_not_reparse(root_path, "fictil_root")?;
    Ok(root_path.to_path_buf())
}

fn validate_update_installer_reveal_path(
    fictil_root: &Path,
    raw_path: &str,
) -> Result<PathBuf, String> {
    if raw_path.chars().any(|c| c.is_control()) {
        return Err("installer path must not contain control characters".to_string());
    }
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("installer path must not be empty".to_string());
    }
    if trimmed.contains('"') {
        return Err("installer path must not contain quotes".to_string());
    }
    let target = Path::new(trimmed);
    if !target.is_absolute() {
        return Err("installer path must be absolute".to_string());
    }
    if target
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("installer path must not contain '..' segments".to_string());
    }
    let is_exe = target
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !is_exe {
        return Err("installer path must refer to a .exe file".to_string());
    }

    verify_dir_not_reparse(fictil_root, "fictil_root")?;
    let temp_dir = fictil_root.join("temp");
    verify_dir_not_reparse(&temp_dir, "fictil temp directory")?;
    let updates_dir = temp_dir.join("updates");
    verify_dir_not_reparse(&updates_dir, "updates directory")?;

    let target_meta = fs::symlink_metadata(target)
        .map_err(|e| format!("failed to inspect installer {}: {e}", target.display()))?;
    if is_reparse_or_symlink(&target_meta) {
        return Err("installer file must not be a symlink or reparse point".to_string());
    }
    if !target_meta.is_file() {
        return Err("installer path must refer to a regular file".to_string());
    }

    let canon_updates_dir = fs::canonicalize(&updates_dir)
        .map_err(|e| format!("failed to resolve updates directory: {e}"))?;
    let norm_target = strip_verbatim_drive_prefix(target);
    let norm_updates = strip_verbatim_drive_prefix(&updates_dir);
    let norm_canon_updates = strip_verbatim_drive_prefix(&canon_updates_dir);

    if let Ok(rel) = norm_target.strip_prefix(&norm_updates) {
        verify_no_reparse_in_relative_path(&updates_dir, rel)?;
    } else if let Ok(rel) = norm_target.strip_prefix(&norm_canon_updates) {
        verify_no_reparse_in_relative_path(&canon_updates_dir, rel)?;
    } else {
        return Err("installer path is outside fictil_root/temp/updates".to_string());
    }

    let canon_target = fs::canonicalize(target)
        .map_err(|e| format!("failed to resolve installer path: {e}"))?;
    if !canon_target.starts_with(&canon_updates_dir) || canon_target == canon_updates_dir {
        return Err("installer path escapes fictil_root/temp/updates".to_string());
    }
    if !canon_target.is_file()
        || !canon_target
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        return Err("resolved installer path must be a regular .exe file".to_string());
    }

    let display_path = strip_verbatim_drive_prefix(&canon_target);
    let display_str = display_path.to_string_lossy();
    if display_str.contains('"') || display_str.chars().any(|c| c.is_control()) {
        return Err("resolved installer path contains forbidden characters".to_string());
    }
    Ok(display_path)
}

fn resolve_explorer_exe() -> String {
    if let Some(sys_root) = std::env::var_os("SystemRoot") {
        let candidate = Path::new(&sys_root).join("explorer.exe");
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "explorer.exe".to_string()
}

fn shell_execute_open_sta(target: &str, params: Option<&str>) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    let com_hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let should_uninit = com_hr.is_ok();
    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _com = ComGuard(should_uninit);

    let target_wide: Vec<u16> = std::ffi::OsStr::new(target)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let params_wide: Option<Vec<u16>> = params.map(|p| {
        std::ffi::OsStr::new(p)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    });
    let params_ptr = params_wide
        .as_ref()
        .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));

    // SAFETY: `target_wide` and optional `params_wide` are valid null-terminated UTF-16 buffers
    // kept alive across the `ShellExecuteW` call.
    let result = unsafe {
        ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(target_wide.as_ptr()),
            params_ptr,
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result.0 as isize;
    if code <= 32 {
        return Err(format!("ShellExecuteW failed with code {code}"));
    }
    Ok(())
}

async fn get_configured_fictil_root_str(state: &StudioState) -> Result<String, String> {
    let status_val = rpc_call(state, "get_status", json!({})).await?;
    let status: DaemonStatus = serde_json::from_value(status_val)
        .map_err(|e| format!("invalid daemon status payload: {e}"))?;
    state.set_fictil_root_configured(status.fictil_root.is_some());
    status
        .fictil_root
        .ok_or_else(|| "fictil_root is not configured".to_string())
}

#[tauri::command]
pub fn get_app_meta() -> AppMeta {
    AppMeta {
        app_name: APP_NAME.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        build_arch: std::env::consts::ARCH.to_string(),
        os_platform: std::env::consts::OS.to_string(),
        license: APP_LICENSE.to_string(),
        repo_url: APP_REPO_URL.to_string(),
        releases_url: APP_RELEASES_URL.to_string(),
        issues_url: APP_ISSUES_URL.to_string(),
        license_url: APP_LICENSE_URL.to_string(),
    }
}

#[tauri::command]
pub async fn get_update_state(state: State<'_, StudioState>) -> Result<Value, String> {
    rpc_call(&state, "get_update_state", json!({})).await
}

#[tauri::command]
pub async fn check_for_updates(
    state: State<'_, StudioState>,
    force: Option<bool>,
) -> Result<Value, String> {
    rpc_call(
        &state,
        "check_for_updates",
        json!({ "force": force.unwrap_or(false) }),
    )
    .await
}

#[tauri::command]
pub async fn download_update(state: State<'_, StudioState>) -> Result<Value, String> {
    rpc_call(&state, "download_update", json!({})).await
}

#[tauri::command]
pub async fn cancel_update_download(state: State<'_, StudioState>) -> Result<Value, String> {
    rpc_call(&state, "cancel_update_download", json!({})).await
}

#[tauri::command]
pub async fn install_downloaded_update(
    app_handle: AppHandle,
    state: State<'_, StudioState>,
    allow_stop_running_apps: Option<bool>,
) -> Result<Value, String> {
    let val = rpc_call(
        &state,
        "install_downloaded_update",
        json!({ "allowStopRunningApps": allow_stop_running_apps.unwrap_or(false) }),
    )
    .await?;

    if val.get("launched").and_then(Value::as_bool) == Some(true) {
        let handle = app_handle.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(INSTALL_EXIT_DELAY).await;
            if let Some(studio_state) = handle.try_state::<StudioState>() {
                studio_state.set_explicit_quit(true);
            }
            handle.exit(0);
        });
    }

    Ok(val)
}

#[tauri::command]
pub async fn skip_update_version(
    state: State<'_, StudioState>,
    version: Option<String>,
) -> Result<Value, String> {
    rpc_call(&state, "skip_update_version", json!({ "version": version })).await
}

#[tauri::command]
pub async fn open_external_url(url: String) -> Result<(), String> {
    let validated = validate_allowed_external_url(&url)?;
    tokio::task::spawn_blocking(move || shell_execute_open_sta(&validated, None))
        .await
        .map_err(|e| format!("open external URL task failed: {e}"))?
}

#[tauri::command]
pub async fn open_fictil_root_dir(state: State<'_, StudioState>) -> Result<(), String> {
    let root_str = get_configured_fictil_root_str(&state).await?;
    let root_dir = validate_fictil_root_dir_for_open(&root_str)?;
    let dir_str = root_dir.to_string_lossy().into_owned();
    tokio::task::spawn_blocking(move || shell_execute_open_sta(&dir_str, None))
        .await
        .map_err(|e| format!("open fictil root task failed: {e}"))?
}

#[tauri::command]
pub async fn reveal_update_installer(
    state: State<'_, StudioState>,
    file_path: String,
) -> Result<(), String> {
    let root_str = get_configured_fictil_root_str(&state).await?;
    let validated = validate_update_installer_reveal_path(Path::new(&root_str), &file_path)?;
    let path_str = validated.to_string_lossy().into_owned();
    let explorer_exe = resolve_explorer_exe();
    let params = format!("/select,\"{path_str}\"");
    tokio::task::spawn_blocking(move || shell_execute_open_sta(&explorer_exe, Some(&params)))
        .await
        .map_err(|e| format!("reveal installer task failed: {e}"))?
}

#[tauri::command]
pub async fn get_app_permissions(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let aid = require_valid_app_id(&app_id)?;
    rpc_call(&state, "get_app_permissions", json!({ "app_id": aid })).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn update_app_permissions(
    state: State<'_, StudioState>,
    app_id: String,
    isolation_level: Option<String>,
    network_policy: Option<String>,
    allowed_domains: Option<Vec<String>>,
    blocked_domains: Option<Vec<String>>,
    capabilities: Option<Value>,
) -> Result<Value, String> {
    let aid = require_valid_app_id(&app_id)?;
    let mut map = serde_json::Map::new();
    map.insert("appId".into(), json!(aid));
    if let Some(level) = isolation_level {
        map.insert("isolationLevel".into(), json!(level));
    }
    if let Some(policy) = network_policy {
        map.insert("networkPolicy".into(), json!(policy));
    }
    if let Some(domains) = allowed_domains {
        map.insert("allowedDomains".into(), json!(domains));
    }
    if let Some(blocked) = blocked_domains {
        map.insert("blockedDomains".into(), json!(blocked));
    }
    if let Some(caps) = capabilities {
        map.insert("capabilities".into(), caps);
    }
    rpc_call(&state, "update_app_permissions", Value::Object(map)).await
}

#[tauri::command]
pub async fn grant_app_folder(
    state: State<'_, StudioState>,
    app_id: String,
    path: String,
    mode: String,
) -> Result<Value, String> {
    let aid = require_valid_app_id(&app_id)?;
    let trimmed_path = require_non_empty(&path, "path")?;
    let trimmed_mode = require_non_empty(&mode, "mode")?;
    rpc_call(
        &state,
        "grant_app_folder",
        json!({ "appId": aid, "path": trimmed_path, "mode": trimmed_mode }),
    )
    .await
}

#[tauri::command]
pub async fn revoke_app_folder(
    state: State<'_, StudioState>,
    app_id: String,
    path: String,
) -> Result<Value, String> {
    let aid = require_valid_app_id(&app_id)?;
    let trimmed_path = require_non_empty(&path, "path")?;
    rpc_call(
        &state,
        "revoke_app_folder",
        json!({ "appId": aid, "path": trimmed_path }),
    )
    .await
}

#[tauri::command]
pub async fn list_network_audit_events(
    state: State<'_, StudioState>,
    app_id: String,
    limit: Option<usize>,
) -> Result<Value, String> {
    let aid = require_valid_app_id(&app_id)?;
    rpc_call(
        &state,
        "list_network_audit_events",
        json!({ "appId": aid, "limit": limit.unwrap_or(50) }),
    )
    .await
}

#[tauri::command]
pub async fn poll_network_alerts(
    state: State<'_, StudioState>,
    app_id: Option<String>,
) -> Result<Value, String> {
    let mut map = serde_json::Map::new();
    if let Some(raw) = app_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("appId".into(), json!(require_valid_app_id(raw)?));
    }
    rpc_call_no_spawn(&state, "poll_network_alerts", Value::Object(map))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn resolve_network_alert(
    state: State<'_, StudioState>,
    alert_id: Option<String>,
    app_id: String,
    host: String,
    action: String,
) -> Result<Value, String> {
    let aid = require_valid_app_id(&app_id)?;
    let trimmed_host = require_non_empty(&host, "host")?;
    let trimmed_action = require_non_empty(&action, "action")?;
    rpc_call(
        &state,
        "resolve_network_alert",
        json!({
            "alertId": alert_id,
            "appId": aid,
            "host": trimmed_host,
            "action": trimmed_action,
        }),
    )
    .await
}

#[tauri::command]
pub async fn run_security_audit(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let aid = require_valid_app_id(&app_id)?;
    rpc_call(&state, "run_security_audit", json!({ "appId": aid })).await
}

#[tauri::command]
pub async fn get_guard_status(state: State<'_, StudioState>) -> Result<Value, String> {
    rpc_call_no_spawn(&state, "get_guard_status", json!({}))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn install_fictil_guard(state: State<'_, StudioState>) -> Result<Value, String> {
    rpc_call(&state, "install_fictil_guard", json!({})).await
}

#[tauri::command]
pub async fn uninstall_fictil_guard(state: State<'_, StudioState>) -> Result<Value, String> {
    rpc_call(&state, "uninstall_fictil_guard", json!({})).await
}

#[tauri::command]
pub async fn list_toolchains(state: State<'_, StudioState>) -> Result<Value, String> {
    rpc_call(&state, "list_toolchains", json!({})).await
}

#[tauri::command]
pub async fn ensure_toolchain(
    state: State<'_, StudioState>,
    id: String,
    license_accepted: Option<bool>,
) -> Result<Value, String> {
    let trimmed = require_non_empty(&id, "id")?;
    rpc_call(
        &state,
        "ensure_toolchain",
        json!({
            "id": trimmed,
            "license_accepted": license_accepted.unwrap_or(false),
        }),
    )
    .await
}

#[tauri::command]
pub async fn uninstall_toolchain(
    state: State<'_, StudioState>,
    id: String,
    clear_cache: Option<bool>,
) -> Result<Value, String> {
    let trimmed = require_non_empty(&id, "id")?;
    rpc_call(
        &state,
        "uninstall_toolchain",
        json!({
            "id": trimmed,
            "clear_cache": clear_cache.unwrap_or(false),
        }),
    )
    .await
}

#[tauri::command]
pub async fn inspect_portable_exe(
    state: State<'_, StudioState>,
    path: String,
) -> Result<Value, String> {
    let trimmed = require_non_empty(&path, "path")?;
    rpc_call(&state, "inspect_portable_exe", json!({ "path": trimmed })).await
}

#[tauri::command]
pub async fn match_triggers(
    state: State<'_, StudioState>,
    text: Option<String>,
    file_paths: Option<Vec<String>>,
    has_image: Option<bool>,
) -> Result<Value, String> {
    let mut map = serde_json::Map::new();
    if let Some(t) = text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("text".into(), json!(t));
    }
    if let Some(paths) = file_paths.filter(|v| !v.is_empty()) {
        map.insert("filePaths".into(), json!(paths));
    }
    if let Some(img) = has_image {
        map.insert("hasImage".into(), json!(img));
    }
    rpc_call(&state, "match_triggers", Value::Object(map)).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn invoke_trigger(
    state: State<'_, StudioState>,
    app_id: String,
    trigger_id: Option<String>,
    text: Option<String>,
    file_path: Option<String>,
    has_image: Option<bool>,
    open_window: Option<bool>,
    launch: Option<bool>,
) -> Result<Value, String> {
    let aid = require_valid_app_id(&app_id)?;
    let mut map = serde_json::Map::new();
    map.insert("appId".into(), json!(aid));
    if let Some(tid) = trigger_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("triggerId".into(), json!(tid));
    }
    if let Some(t) = text.filter(|s| !s.is_empty()) {
        map.insert("text".into(), json!(t));
    }
    if let Some(fp) = file_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("filePath".into(), json!(fp));
    }
    if let Some(img) = has_image {
        map.insert("hasImage".into(), json!(img));
    }
    if let Some(open) = open_window {
        map.insert("openWindow".into(), json!(open));
    }
    if let Some(do_launch) = launch {
        map.insert("launch".into(), json!(do_launch));
    }
    rpc_call(&state, "invoke_trigger", Value::Object(map)).await
}

#[tauri::command]
pub async fn export_fictil_package(
    state: State<'_, StudioState>,
    app_id: String,
    out_path: String,
) -> Result<Value, String> {
    let aid = require_valid_app_id(&app_id)?;
    let trimmed_path = require_non_empty(&out_path, "out_path")?;
    rpc_call(
        &state,
        "export_fictil_package",
        json!({ "appId": aid, "outPath": trimmed_path }),
    )
    .await
}

#[tauri::command]
pub async fn inspect_fictil_package(
    state: State<'_, StudioState>,
    path: String,
) -> Result<Value, String> {
    let trimmed = require_non_empty(&path, "path")?;
    rpc_call(&state, "inspect_fictil_package", json!({ "path": trimmed })).await
}

#[tauri::command]
pub async fn sync_app_upstream(
    state: State<'_, StudioState>,
    app_id: String,
) -> Result<Value, String> {
    let aid = require_valid_app_id(&app_id)?;
    rpc_call(&state, "sync_app_upstream", json!({ "appId": aid })).await
}

#[tauri::command]
pub async fn create_app_from_prompt(
    state: State<'_, StudioState>,
    prompt: String,
    target_surface: Option<String>,
    name: Option<String>,
) -> Result<Value, String> {
    let trimmed_prompt = require_non_empty(&prompt, "prompt")?;
    let mut map = serde_json::Map::new();
    map.insert("prompt".into(), json!(trimmed_prompt));
    if let Some(surface) = target_surface
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("targetSurface".into(), json!(surface));
    }
    if let Some(n) = name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("name".into(), json!(n));
    }
    rpc_call(&state, "create_app_from_prompt", Value::Object(map)).await
}

#[tauri::command]
pub fn quit_app(app_handle: AppHandle, state: State<'_, StudioState>) {
    state.set_explicit_quit(true);
    app_handle.exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_windows_arg_handles_spaces_quotes_and_trailing_backslashes() {
        assert_eq!(quote_windows_arg("simple"), "simple");
        assert_eq!(quote_windows_arg("Fictil M0 Demo"), "\"Fictil M0 Demo\"");
        assert_eq!(quote_windows_arg("C:\\dir with space\\"), "\"C:\\dir with space\\\\\"");
        assert_eq!(quote_windows_arg("say \"hi\""), "\"say \\\"hi\\\"\"");
    }

    #[test]
    fn render_m0_demo_html_contains_origin_and_local_storage_counter() {
        let html = render_m0_demo_html();
        assert!(html.contains("location.origin"));
        assert!(html.contains("localStorage"));
        assert!(html.contains("Fictil · 软陶"));
    }

    #[test]
    fn build_import_params_validates_all_seven_source_types() {
        let git = build_import_params(
            "git",
            Some(" https://github.com/a/b.git "),
            None,
            None,
            None,
            Some("My App"),
            None,
        )
        .unwrap();
        assert_eq!(git["source_type"], "git");
        assert_eq!(git["url"], "https://github.com/a/b.git");
        assert_eq!(git["name"], "My App");

        let dir = build_import_params(
            "local_dir",
            None,
            Some("D:\\demo"),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(dir["source_type"], "local_dir");
        assert_eq!(dir["path"], "D:\\demo");
        assert!(dir.get("name").is_none());

        let zip = build_import_params(
            "zip",
            None,
            Some("D:\\demo.zip"),
            None,
            None,
            Some("   "),
            None,
        )
        .unwrap();
        assert_eq!(zip["source_type"], "zip");
        assert!(zip.get("name").is_none());

        let tpl = build_import_params(
            "template",
            None,
            None,
            Some("blank-web-vite"),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(tpl["source_type"], "template");
        assert_eq!(tpl["template_id"], "blank-web-vite");

        let recipe = build_import_params(
            "recipe",
            None,
            None,
            None,
            Some(" omni-tools "),
            Some("My Tools"),
            None,
        )
        .unwrap();
        assert_eq!(recipe["source_type"], "recipe");
        assert_eq!(recipe["recipe_id"], "omni-tools");
        assert_eq!(recipe["name"], "My Tools");

        let exe = build_import_params(
            "portable_exe",
            None,
            Some("D:\\tools\\rg.exe"),
            None,
            None,
            Some("Ripgrep"),
            Some(true),
        )
        .unwrap();
        assert_eq!(exe["source_type"], "portable_exe");
        assert_eq!(exe["path"], "D:\\tools\\rg.exe");
        assert_eq!(exe["wrap_cli_with_web_shell"], true);
        assert_eq!(exe["name"], "Ripgrep");

        let pkg = build_import_params(
            "fictil_package",
            None,
            Some("D:\\recipes\\demo.fictil"),
            None,
            None,
            Some("Demo Recipe"),
            None,
        )
        .unwrap();
        assert_eq!(pkg["source_type"], "fictil_package");
        assert_eq!(pkg["path"], "D:\\recipes\\demo.fictil");
        assert_eq!(pkg["name"], "Demo Recipe");

        assert!(build_import_params("git", Some("  "), None, None, None, None, None).is_err());
        assert!(build_import_params("local_dir", None, None, None, None, None, None).is_err());
        assert!(build_import_params("zip", None, Some(""), None, None, None, None).is_err());
        assert!(build_import_params("template", None, None, None, None, None, None).is_err());
        assert!(build_import_params("recipe", None, None, None, None, None, None).is_err());
        assert!(build_import_params("recipe", None, None, None, Some("   "), None, None).is_err());
        assert!(build_import_params("portable_exe", None, Some("   "), None, None, None, None).is_err());
        assert!(build_import_params("fictil_package", None, Some("   "), None, None, None, None).is_err());
        assert!(
            build_import_params("svn", Some("https://example.com"), None, None, None, None, None)
                .is_err()
        );
    }

    #[test]
    fn sanitize_fictil_filename_strips_illegal_windows_chars_and_appends_ext() {
        assert_eq!(sanitize_fictil_filename("My Tool"), "My Tool.fictil");
        assert_eq!(sanitize_fictil_filename("demo.fictil"), "demo.fictil");
        assert_eq!(sanitize_fictil_filename("bad:/\\*?name"), "bad-----name.fictil");
        assert_eq!(sanitize_fictil_filename("   "), "app.fictil");
    }

    #[test]
    fn validate_approval_decision_accepts_only_known_decisions() {
        assert_eq!(validate_approval_decision("allow_once").unwrap(), "allow_once");
        assert_eq!(validate_approval_decision(" trust_session ").unwrap(), "trust_session");
        assert_eq!(validate_approval_decision("deny").unwrap(), "deny");
        assert!(validate_approval_decision("allow_always").is_err());
        assert!(validate_approval_decision("upgrade_to_trusted").is_err());

        assert_eq!(
            validate_onboarding_approval_decision(" upgrade_to_trusted ").unwrap(),
            "upgrade_to_trusted"
        );
        assert_eq!(validate_trust_mode("strict").unwrap(), "strict");
        assert_eq!(validate_trust_mode(" standard ").unwrap(), "standard");
        assert_eq!(validate_trust_mode("trusted").unwrap(), "trusted");
        assert!(validate_trust_mode("unsafe").is_err());
    }

    #[test]
    fn rollback_params_pass_restore_data_explicitly() {
        let keep_data = build_rollback_params("Demo-App_1", "abc123", false).unwrap();
        assert_eq!(keep_data["app_id"], "demo-app_1");
        assert_eq!(keep_data["target_rev"], "abc123");
        assert_eq!(keep_data.get("restore_data"), Some(&json!(false)));

        let restore = build_rollback_params("demo-app_1", "def456", true).unwrap();
        assert_eq!(restore.get("restore_data"), Some(&json!(true)));

        assert!(build_rollback_params("", "abc123", false).is_err());
        assert!(build_rollback_params("   ", "abc123", false).is_err());
        assert!(build_rollback_params("bad/id", "abc123", false).is_err());
        assert!(build_rollback_params("demo-app_1", "", false).is_err());
        assert!(build_rollback_params("demo-app_1", "   ", false).is_err());
    }

    #[test]
    fn require_valid_app_id_normalizes_uppercase_to_lowercase() {
        assert_eq!(require_valid_app_id("  DemoApp_01  ").unwrap(), "demoapp_01");
        assert_eq!(require_valid_app_id("ABC-123").unwrap(), "abc-123");
        assert!(require_valid_app_id("").is_err());
        assert!(require_valid_app_id("bad/id").is_err());
    }

    #[test]
    fn build_companion_message_params_validates_and_filters_optional_fields() {
        let minimal =
            build_companion_message_params("demo_app", " make it warmer ", Some("  "), Some(Value::Null), None)
                .unwrap();
        assert_eq!(minimal["app_id"], "demo_app");
        assert_eq!(minimal["prompt"], "make it warmer");
        assert!(minimal.get("screenshot_png_base64").is_none());
        assert!(minimal.get("picked_element").is_none());
        assert!(minimal.get("include_logs").is_none());

        let full = build_companion_message_params(
            "demo_app",
            "fix button",
            Some("iVBORw0KGgo="),
            Some(json!({ "selector": "#save" })),
            Some(false),
        )
        .unwrap();
        assert_eq!(full["screenshot_png_base64"], "iVBORw0KGgo=");
        assert_eq!(full["picked_element"]["selector"], "#save");
        assert_eq!(full["include_logs"], false);

        assert!(build_companion_message_params("", "hi", None, None, None).is_err());
        assert!(build_companion_message_params("bad/id", "hi", None, None, None).is_err());
        assert!(build_companion_message_params("demo_app", "  ", None, None, None).is_err());
    }

    #[test]
    fn build_install_app_params_normalizes_app_id_and_defaults_both_shortcuts_true() {
        let defaulted = build_install_app_params("Demo01", None, None).unwrap();
        assert_eq!(
            defaulted,
            json!({
                "app_id": "demo01",
                "create_desktop_shortcut": true,
                "create_start_menu_shortcut": true,
            })
        );

        let explicit = build_install_app_params("  Demo01 ", Some(false), Some(false)).unwrap();
        assert_eq!(
            explicit,
            json!({
                "app_id": "demo01",
                "create_desktop_shortcut": false,
                "create_start_menu_shortcut": false,
            })
        );

        let mixed = build_install_app_params("Demo01", Some(false), None).unwrap();
        assert_eq!(
            mixed,
            json!({
                "app_id": "demo01",
                "create_desktop_shortcut": false,
                "create_start_menu_shortcut": true,
            })
        );

        assert!(build_install_app_params("", None, None).is_err());
        assert!(build_install_app_params("bad/id", None, None).is_err());
    }

    #[test]
    fn build_update_shortcuts_params_passes_explicit_booleans() {
        let params = build_update_shortcuts_params("Demo01", false, true).unwrap();
        assert_eq!(
            params,
            json!({
                "app_id": "demo01",
                "create_desktop_shortcut": false,
                "create_start_menu_shortcut": true,
            })
        );

        let both_false = build_update_shortcuts_params("  Demo01 ", false, false).unwrap();
        assert_eq!(
            both_false,
            json!({
                "app_id": "demo01",
                "create_desktop_shortcut": false,
                "create_start_menu_shortcut": false,
            })
        );

        assert!(build_update_shortcuts_params("", false, true).is_err());
        assert!(build_update_shortcuts_params("bad/id", false, true).is_err());
    }

    #[test]
    fn build_send_studio_assistant_message_params_validates_and_normalizes() {
        let minimal =
            build_send_studio_assistant_message_params("  check status ", Some("  "), None, Some(" "))
                .unwrap();
        assert_eq!(minimal, json!({ "prompt": "check status" }));

        let full = build_send_studio_assistant_message_params(
            "diagnose failure",
            Some("  Demo_App01 "),
            Some(true),
            Some("zh-CN"),
        )
        .unwrap();
        assert_eq!(
            full,
            json!({
                "prompt": "diagnose failure",
                "focused_app_id": "demo_app01",
                "attach_diagnostics": true,
                "ui_language": "zh-CN",
            })
        );

        assert!(build_send_studio_assistant_message_params("   ", None, None, None).is_err());
        assert!(
            build_send_studio_assistant_message_params("hi", Some("bad/id"), None, None).is_err()
        );
    }

    #[test]
    fn build_respond_studio_assistant_approval_params_validates_decision_and_id() {
        let ok = build_respond_studio_assistant_approval_params(" apr-1 ", " allow_once ").unwrap();
        assert_eq!(
            ok,
            json!({
                "approval_id": "apr-1",
                "decision": "allow_once",
            })
        );
        assert!(build_respond_studio_assistant_approval_params("  ", "deny").is_err());
        assert!(build_respond_studio_assistant_approval_params("apr-1", "allow_always").is_err());
    }

    #[test]
    fn build_reset_studio_assistant_session_params_validates_optional_app_id() {
        assert_eq!(
            build_reset_studio_assistant_session_params(None).unwrap(),
            json!({})
        );
        assert_eq!(
            build_reset_studio_assistant_session_params(Some("  ")).unwrap(),
            json!({})
        );
        assert_eq!(
            build_reset_studio_assistant_session_params(Some("DemoApp")).unwrap(),
            json!({ "focused_app_id": "demoapp" })
        );
        assert!(build_reset_studio_assistant_session_params(Some("bad/id")).is_err());
    }

    struct ScopedTempDir(PathBuf);

    impl ScopedTempDir {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("fictil-studio-{prefix}-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for ScopedTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn validate_allowed_external_url_enforces_exact_repo_prefix() {
        assert_eq!(
            validate_allowed_external_url("https://github.com/plumbauris/Fictil").unwrap(),
            "https://github.com/plumbauris/Fictil"
        );
        assert_eq!(
            validate_allowed_external_url("https://github.com/plumbauris/Fictil/").unwrap(),
            "https://github.com/plumbauris/Fictil/"
        );
        assert_eq!(
            validate_allowed_external_url("https://github.com/plumbauris/Fictil/releases").unwrap(),
            "https://github.com/plumbauris/Fictil/releases"
        );
        assert_eq!(
            validate_allowed_external_url("https://github.com/plumbauris/Fictil/issues").unwrap(),
            "https://github.com/plumbauris/Fictil/issues"
        );
        assert_eq!(
            validate_allowed_external_url("https://github.com/plumbauris/Fictil/blob/main/LICENSE")
                .unwrap(),
            "https://github.com/plumbauris/Fictil/blob/main/LICENSE"
        );
        assert_eq!(
            validate_allowed_external_url(
                "https://GITHUB.COM/plumbauris/Fictil/releases/tag/v0.2.0"
            )
            .unwrap(),
            "https://github.com/plumbauris/Fictil/releases/tag/v0.2.0"
        );
        assert_eq!(
            validate_allowed_external_url(
                "https://github.com/plumbauris/Fictil/compare/v0.1.0...v0.2.0"
            )
            .unwrap(),
            "https://github.com/plumbauris/Fictil/compare/v0.1.0...v0.2.0"
        );

        let rejected = [
            "",
            "   ",
            "http://github.com/plumbauris/Fictil",
            "HTTPS://github.com/plumbauris/Fictil",
            "https://github.com/plumbauris/Fictil-evil",
            "https://github.com/plumbauris/Fictil-evil/releases",
            "https://github.com/plumbauris/Fictil.evil",
            "https://github.com/plumbauris/fictil",
            "https://github.com/other/Fictil",
            "https://github.com:443/plumbauris/Fictil",
            "https://github.com.evil.com/plumbauris/Fictil",
            "https://user@github.com/plumbauris/Fictil",
            "https://github.com/plumbauris/Fictil/issues?x=a@b",
            "https://github.com/plumbauris/Fictil/../other",
            "https://github.com/plumbauris/Fictil/releases/..",
            "https://github.com/plumbauris/Fictil/%2e%2e/other",
            "https://github.com/plumbauris/Fictil/.%2e/other",
            "https://github.com/plumbauris/Fictil\\releases",
            "https://github.com/plumbauris/Fictil/%5creleases",
            "https://github.com/plumbauris/Fictil\n",
            "https://github.com/plumbauris/Fictil\r\n/releases",
            "https://github.com/plumbauris/Fictil\0",
            "https://github.com/plumbauris/Fictil/releases extra",
            "https://github.com/plumbauris/Fictil/releases\"bad",
            "javascript:alert(1)",
            "file:///C:/Windows/System32/cmd.exe",
        ];
        for bad in rejected {
            assert!(
                validate_allowed_external_url(bad).is_err(),
                "expected URL to be rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn validate_update_installer_reveal_path_enforces_updates_root_and_exe() {
        let tmp = ScopedTempDir::new("reveal");
        let fictil_root = tmp.path().join("Fictil");
        let updates_dir = fictil_root.join("temp").join("updates");
        let version_dir = updates_dir.join("v0.2.0");
        fs::create_dir_all(&version_dir).unwrap();

        let valid_exe = version_dir.join("Fictil-0.2.0-setup.exe");
        fs::write(&valid_exe, b"MZ").unwrap();
        let valid_upper_exe = version_dir.join("Fictil-0.2.0-setup.EXE");
        fs::write(&valid_upper_exe, b"MZ").unwrap();
        let not_exe = version_dir.join("SHA256SUMS.txt");
        fs::write(&not_exe, b"abc").unwrap();

        let outside_exe = tmp.path().join("outside.exe");
        fs::write(&outside_exe, b"MZ").unwrap();

        let resolved = validate_update_installer_reveal_path(
            &fictil_root,
            &valid_exe.to_string_lossy(),
        )
        .unwrap();
        assert_eq!(
            resolved.file_name().and_then(|n| n.to_str()),
            Some("Fictil-0.2.0-setup.exe")
        );
        assert!(
            !resolved.to_string_lossy().starts_with(r"\\?\"),
            "returned path should strip extended verbatim prefix for Explorer"
        );
        assert!(validate_update_installer_reveal_path(
            &fictil_root,
            &valid_upper_exe.to_string_lossy(),
        )
        .is_ok());

        // Verbatim prefix input should also work when pointing inside updates dir.
        let verbatim_input = format!(r"\\?\{}", valid_exe.to_string_lossy());
        assert!(validate_update_installer_reveal_path(&fictil_root, &verbatim_input).is_ok());

        // Rejected cases: empty, control chars, quote, traversal, non-exe, dir, outside, missing.
        assert!(validate_update_installer_reveal_path(&fictil_root, "").is_err());
        assert!(validate_update_installer_reveal_path(&fictil_root, "   ").is_err());
        assert!(validate_update_installer_reveal_path(
            &fictil_root,
            &format!("{}\0", valid_exe.to_string_lossy())
        )
        .is_err());
        assert!(validate_update_installer_reveal_path(
            &fictil_root,
            &format!("{}\n", valid_exe.to_string_lossy())
        )
        .is_err());
        assert!(validate_update_installer_reveal_path(
            &fictil_root,
            &format!("{}\"", valid_exe.to_string_lossy())
        )
        .is_err());
        let traversal = format!(
            "{}\\v0.2.0\\..\\v0.2.0\\Fictil-0.2.0-setup.exe",
            updates_dir.to_string_lossy()
        );
        assert!(validate_update_installer_reveal_path(&fictil_root, &traversal).is_err());
        assert!(validate_update_installer_reveal_path(&fictil_root, &not_exe.to_string_lossy())
            .is_err());
        assert!(validate_update_installer_reveal_path(&fictil_root, &version_dir.to_string_lossy())
            .is_err());
        assert!(validate_update_installer_reveal_path(&fictil_root, &updates_dir.to_string_lossy())
            .is_err());
        assert!(validate_update_installer_reveal_path(&fictil_root, &outside_exe.to_string_lossy())
            .is_err());
        assert!(validate_update_installer_reveal_path(
            &fictil_root,
            &version_dir.join("missing.exe").to_string_lossy()
        )
        .is_err());

        // Reparse point (junction) inside updates dir must be rejected even if it targets inside updates dir.
        #[cfg(windows)]
        {
            let junction_dir = updates_dir.join("junction-link");
            let status = std::process::Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &junction_dir.to_string_lossy(),
                    &version_dir.to_string_lossy(),
                ])
                .output()
                .unwrap();
            assert!(
                status.status.success(),
                "mklink /J failed: {}",
                String::from_utf8_lossy(&status.stderr)
            );
            let via_junction = junction_dir.join("Fictil-0.2.0-setup.exe");
            assert!(
                validate_update_installer_reveal_path(&fictil_root, &via_junction.to_string_lossy())
                    .is_err(),
                "path traversing junction inside updates root must be rejected"
            );
            // Remove junction link safely before dropping temp dir.
            let _ = std::process::Command::new("cmd")
                .args(["/C", "rmdir", &junction_dir.to_string_lossy()])
                .output();
        }
    }
}
