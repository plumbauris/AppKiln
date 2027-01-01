use crate::ipc::{build_guard_pipe_sddl, GuardRpcHandler};
use crate::wfp::{
    to_wide_null, WindowsWfpEngine, FICTIL_GUARD_DESCRIPTION, FICTIL_GUARD_DISPLAY_NAME,
    FICTIL_GUARD_PIPE_NAME, FICTIL_GUARD_SERVICE_NAME,
};
use fictil_ipc::IpcServer;
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS, NO_ERROR,
};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
    CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW, StartServiceW,
    SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE, SERVICE_ACCEPT_SHUTDOWN,
    SERVICE_ACCEPT_STOP, SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_DEMAND_START, SERVICE_DESCRIPTIONW,
    SERVICE_ERROR_NORMAL, SERVICE_NO_CHANGE, SERVICE_QUERY_STATUS, SERVICE_RUNNING,
    SERVICE_START, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE,
    SERVICE_STATUS_HANDLE, SERVICE_STOP, SERVICE_STOPPED, SERVICE_STOP_PENDING,
    SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};
use windows::Win32::Storage::FileSystem::DELETE;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStatusReport {
    pub service_name: String,
    pub installed: bool,
    pub running: bool,
    pub state: String,
}

struct ScHandleGuard(SC_HANDLE);

impl Drop for ScHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0 .0.is_null() {
            // SAFETY: valid handle returned by SCM APIs.
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }
}

pub fn query_service_status() -> Result<ServiceStatusReport, String> {
    // Non-admin read-only query against SCM.
    let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
        .map_err(|e| format!("OpenSCManagerW(SC_MANAGER_CONNECT) failed: {e}"))?;
    let scm_guard = ScHandleGuard(scm);

    let svc_name = to_wide_null(FICTIL_GUARD_SERVICE_NAME);
    let svc = match unsafe { OpenServiceW(scm_guard.0, PCWSTR(svc_name.as_ptr()), SERVICE_QUERY_STATUS) } {
        Ok(handle) => ScHandleGuard(handle),
        Err(err) if err.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => {
            return Ok(ServiceStatusReport {
                service_name: FICTIL_GUARD_SERVICE_NAME.to_string(),
                installed: false,
                running: false,
                state: "not_installed".to_string(),
            });
        }
        Err(err) => {
            return Err(format!("OpenServiceW({FICTIL_GUARD_SERVICE_NAME}) failed: {err}"));
        }
    };

    let mut status = SERVICE_STATUS::default();
    unsafe { QueryServiceStatus(svc.0, &mut status) }
        .map_err(|e| format!("QueryServiceStatus failed: {e}"))?;

    let state = service_state_label(status.dwCurrentState);
    Ok(ServiceStatusReport {
        service_name: FICTIL_GUARD_SERVICE_NAME.to_string(),
        installed: true,
        running: status.dwCurrentState == SERVICE_RUNNING,
        state: state.to_string(),
    })
}

pub fn install_and_start_service(
    exe_path: &Path,
    allow_user_sid: Option<&str>,
) -> Result<ServiceStatusReport, String> {
    let bin_cmd = match allow_user_sid.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sid) => format!(
            "\"{}\" --service --allow-user-sid {}",
            exe_path.display(),
            sid
        ),
        None => format!("\"{}\" --service", exe_path.display()),
    };

    let scm = unsafe {
        OpenSCManagerW(
            PCWSTR::null(),
            PCWSTR::null(),
            SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE,
        )
    }
    .map_err(|e| format!("OpenSCManagerW failed (Administrator required): {e}"))?;
    let scm_guard = ScHandleGuard(scm);

    let svc_name = to_wide_null(FICTIL_GUARD_SERVICE_NAME);
    let display_name = to_wide_null(FICTIL_GUARD_DISPLAY_NAME);
    let bin_wide = to_wide_null(&bin_cmd);

    let svc = match unsafe {
        CreateServiceW(
            scm_guard.0,
            PCWSTR(svc_name.as_ptr()),
            PCWSTR(display_name.as_ptr()),
            SERVICE_QUERY_STATUS | SERVICE_START | SERVICE_STOP | SERVICE_CHANGE_CONFIG | DELETE.0,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_DEMAND_START,
            SERVICE_ERROR_NORMAL,
            PCWSTR(bin_wide.as_ptr()),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    } {
        Ok(handle) => ScHandleGuard(handle),
        Err(err) if err.code() == ERROR_SERVICE_EXISTS.to_hresult() => {
            let existing = unsafe {
                OpenServiceW(
                    scm_guard.0,
                    PCWSTR(svc_name.as_ptr()),
                    SERVICE_QUERY_STATUS | SERVICE_START | SERVICE_STOP | SERVICE_CHANGE_CONFIG,
                )
            }
            .map_err(|e| format!("OpenServiceW existing service failed: {e}"))?;
            let guard = ScHandleGuard(existing);
            unsafe {
                ChangeServiceConfigW(
                    guard.0,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_DEMAND_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin_wide.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR(display_name.as_ptr()),
                )
            }
            .map_err(|e| format!("ChangeServiceConfigW failed: {e}"))?;
            guard
        }
        Err(err) => return Err(format!("CreateServiceW failed: {err}")),
    };

    let mut desc_wide = to_wide_null(FICTIL_GUARD_DESCRIPTION);
    let desc = SERVICE_DESCRIPTIONW {
        lpDescription: PWSTR(desc_wide.as_mut_ptr()),
    };
    let _ = unsafe {
        ChangeServiceConfig2W(
            svc.0,
            SERVICE_CONFIG_DESCRIPTION,
            Some((&desc as *const SERVICE_DESCRIPTIONW).cast()),
        )
    };

    match unsafe { StartServiceW(svc.0, None) } {
        Ok(()) => {}
        Err(err) if err.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => {}
        Err(err) => return Err(format!("StartServiceW failed: {err}")),
    }

    wait_for_service_state(svc.0, SERVICE_RUNNING, Duration::from_secs(10))?;
    query_service_status()
}

pub fn stop_and_uninstall_service() -> Result<ServiceStatusReport, String> {
    let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
        .map_err(|e| format!("OpenSCManagerW failed (Administrator required): {e}"))?;
    let scm_guard = ScHandleGuard(scm);

    let svc_name = to_wide_null(FICTIL_GUARD_SERVICE_NAME);
    let svc = match unsafe {
        OpenServiceW(
            scm_guard.0,
            PCWSTR(svc_name.as_ptr()),
            SERVICE_QUERY_STATUS | SERVICE_STOP | DELETE.0,
        )
    } {
        Ok(handle) => ScHandleGuard(handle),
        Err(err) if err.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => {
            return Ok(ServiceStatusReport {
                service_name: FICTIL_GUARD_SERVICE_NAME.to_string(),
                installed: false,
                running: false,
                state: "not_installed".to_string(),
            });
        }
        Err(err) => return Err(format!("OpenServiceW failed: {err}")),
    };

    let mut status = SERVICE_STATUS::default();
    let _ = unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) };
    let _ = wait_for_service_state(svc.0, SERVICE_STOPPED, Duration::from_secs(10));

    unsafe { DeleteService(svc.0) }.map_err(|e| format!("DeleteService failed: {e}"))?;

    Ok(ServiceStatusReport {
        service_name: FICTIL_GUARD_SERVICE_NAME.to_string(),
        installed: false,
        running: false,
        state: "uninstalled".to_string(),
    })
}

fn wait_for_service_state(
    service: SC_HANDLE,
    target: SERVICE_STATUS_CURRENT_STATE,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        let mut status = SERVICE_STATUS::default();
        unsafe { QueryServiceStatus(service, &mut status) }
            .map_err(|e| format!("QueryServiceStatus failed while waiting: {e}"))?;
        if status.dwCurrentState == target {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for service state {}, current={}",
                service_state_label(target),
                service_state_label(status.dwCurrentState)
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn service_state_label(state: SERVICE_STATUS_CURRENT_STATE) -> &'static str {
    match state {
        SERVICE_STOPPED => "stopped",
        SERVICE_START_PENDING => "start_pending",
        SERVICE_STOP_PENDING => "stop_pending",
        SERVICE_RUNNING => "running",
        _ => "unknown",
    }
}

// --- Windows Service Dispatcher Entrypoint ---

struct ServiceRuntimeConfig {
    pipe_name: String,
    allow_user_sid: Option<String>,
}

static SERVICE_CONFIG: OnceLock<ServiceRuntimeConfig> = OnceLock::new();
static SERVICE_SHUTDOWN: OnceLock<CancellationToken> = OnceLock::new();
static SERVICE_STATUS_HANDLE_CELL: OnceLock<isize> = OnceLock::new();

pub fn run_as_windows_service(pipe_name: String, allow_user_sid: Option<String>) -> Result<(), String> {
    let _ = SERVICE_CONFIG.set(ServiceRuntimeConfig {
        pipe_name,
        allow_user_sid,
    });
    let _ = SERVICE_SHUTDOWN.set(CancellationToken::new());

    let mut name_wide = to_wide_null(FICTIL_GUARD_SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name_wide.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];

    // SAFETY: `table` is null-terminated and lives for the duration of the dispatcher call.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
        .map_err(|e| format!("StartServiceCtrlDispatcherW failed: {e}"))
}

unsafe extern "system" fn service_control_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            if let Some(&raw) = SERVICE_STATUS_HANDLE_CELL.get() {
                set_service_status(
                    SERVICE_STATUS_HANDLE(raw as *mut c_void),
                    SERVICE_STOP_PENDING,
                    0,
                );
            }
            if let Some(token) = SERVICE_SHUTDOWN.get() {
                token.cancel();
            }
            NO_ERROR.0
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
        _ => NO_ERROR.0,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let name_wide = to_wide_null(FICTIL_GUARD_SERVICE_NAME);
    let Ok(status_handle) = RegisterServiceCtrlHandlerExW(
        PCWSTR(name_wide.as_ptr()),
        Some(service_control_handler),
        None,
    ) else {
        return;
    };
    let _ = SERVICE_STATUS_HANDLE_CELL.set(status_handle.0 as isize);

    set_service_status(status_handle, SERVICE_START_PENDING, 0);

    let cfg = SERVICE_CONFIG.get();
    let pipe_name = cfg
        .map(|c| c.pipe_name.clone())
        .unwrap_or_else(|| FICTIL_GUARD_PIPE_NAME.to_string());
    let sddl = build_guard_pipe_sddl(cfg.and_then(|c| c.allow_user_sid.as_deref()));
    let shutdown = SERVICE_SHUTDOWN
        .get()
        .cloned()
        .unwrap_or_else(CancellationToken::new);

    let exit_code = match run_service_body(&pipe_name, &sddl, status_handle, shutdown) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("FictilGuard service error: {err}");
            1
        }
    };

    set_service_status(status_handle, SERVICE_STOPPED, exit_code);
}

fn run_service_body(
    pipe_name: &str,
    sddl: &str,
    status_handle: SERVICE_STATUS_HANDLE,
    shutdown: CancellationToken,
) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to build tokio runtime: {e}"))?;

    rt.block_on(async move {
        let engine = WindowsWfpEngine::open()?;
        let backend = Arc::new(Mutex::new(engine));
        let server = IpcServer::bind_with_sddl(pipe_name, sddl)
            .map_err(|e| format!("IpcServer::bind_with_sddl({pipe_name}) failed: {e}"))?;
        let handler = Arc::new(GuardRpcHandler::new(Arc::clone(&backend), shutdown.clone()));

        set_service_status(status_handle, SERVICE_RUNNING, 0);
        let serve_res = server
            .serve(handler, shutdown)
            .await
            .map_err(|e| format!("IpcServer::serve failed: {e}"));

        // Explicitly clear filters before releasing engine handle.
        if let Ok(mut guard) = backend.lock() {
            let _ = crate::wfp::WfpBackend::clear_all(&mut *guard);
        }
        serve_res
    })
}

fn set_service_status(
    handle: SERVICE_STATUS_HANDLE,
    state: SERVICE_STATUS_CURRENT_STATE,
    win32_exit_code: u32,
) {
    let controls_accepted = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: controls_accepted,
        dwWin32ExitCode: win32_exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING {
            3000
        } else {
            0
        },
    };
    // SAFETY: `handle` was obtained from `RegisterServiceCtrlHandlerExW`.
    unsafe {
        let _ = SetServiceStatus(handle, &status);
    }
}

#[allow(dead_code)]
const _ENSURE_NO_CHANGE_USED: u32 = SERVICE_NO_CHANGE;
