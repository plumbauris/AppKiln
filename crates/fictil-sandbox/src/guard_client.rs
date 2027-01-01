use crate::driver::SandboxError;
use fictil_core::NetworkPolicy;
use fictil_ipc::{current_user_sid_string, IpcClient};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::env;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, ERROR_SERVICE_DOES_NOT_EXIST};
use windows::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE,
    SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STOPPED, SERVICE_STOP_PENDING,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

pub const FICTIL_GUARD_SERVICE_NAME: &str = "FictilGuard";
pub const FICTIL_GUARD_PIPE_NAME: &str = r"\\.\pipe\fictil-guard-v1";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GuardStatus {
    pub installed: bool,
    pub running: bool,
    pub pipe_reachable: bool,
    pub service_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub active_apps: usize,
    pub active_filters: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GuardPolicySpec {
    pub app_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appcontainer_sid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_exe_path: Option<String>,
    pub network_policy: NetworkPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_port: Option<u16>,
    #[serde(default)]
    pub allowed_loopback_ports: Vec<u16>,
}

#[derive(Clone, Debug)]
pub struct FictilGuardClient {
    pipe_name: String,
}

impl Default for FictilGuardClient {
    fn default() -> Self {
        Self::new(FICTIL_GUARD_PIPE_NAME)
    }
}

impl FictilGuardClient {
    pub fn new(pipe_name: impl Into<String>) -> Self {
        Self {
            pipe_name: pipe_name.into(),
        }
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    /// Discovers `fictil-guard.exe` beside the current executable or via `FICTIL_GUARD_BIN`.
    pub fn find_guard_binary() -> Option<PathBuf> {
        if let Ok(override_path) = env::var("FICTIL_GUARD_BIN") {
            let candidate = PathBuf::from(override_path.trim());
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let exe = env::current_exe().ok()?;
        let dir = exe.parent()?;
        let sibling = dir.join("fictil-guard.exe");
        if sibling.is_file() {
            return Some(sibling);
        }
        // During `cargo test` inside `target/debug/deps`, the binary lives one directory up.
        if let Some(parent) = dir.parent() {
            let up = parent.join("fictil-guard.exe");
            if up.is_file() {
                return Some(up);
            }
        }
        None
    }

    /// Non-admin health probe combining SCM status (when using the default service pipe)
    /// and a short Named Pipe `ping`.
    pub async fn query_status(&self) -> GuardStatus {
        let (installed, scm_running, service_state) = if self.pipe_name == FICTIL_GUARD_PIPE_NAME {
            query_scm_guard_state()
        } else {
            (false, false, "custom_pipe".to_string())
        };

        let mut pipe_reachable = false;
        let mut mode = None;
        let mut active_apps = 0usize;
        let mut active_filters = 0usize;

        if let Ok(Ok(mut client)) = tokio::time::timeout(
            Duration::from_millis(500),
            IpcClient::connect_once(&self.pipe_name),
        )
        .await
        {
            if let Ok(Ok(resp)) = tokio::time::timeout(
                Duration::from_millis(500),
                client.call("ping", json!({})),
            )
            .await
            {
                if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                    pipe_reachable = true;
                    mode = resp
                        .pointer("/stats/mode")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    active_apps = resp
                        .pointer("/stats/activeApps")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    active_filters = resp
                        .pointer("/stats/activeFilters")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                }
            }
        }

        GuardStatus {
            installed: installed || pipe_reachable,
            running: scm_running || pipe_reachable,
            pipe_reachable,
            service_state: if pipe_reachable && service_state == "custom_pipe" {
                "running".to_string()
            } else {
                service_state
            },
            mode,
            active_apps,
            active_filters,
            binary_path: Self::find_guard_binary().map(|p| p.display().to_string()),
        }
    }

    pub async fn apply_policy(&self, spec: &GuardPolicySpec) -> Result<usize, SandboxError> {
        let mut client = IpcClient::connect_with_retry(&self.pipe_name, Duration::from_secs(2))
            .await
            .map_err(|e| SandboxError::Win32(format!("FictilGuard connect failed: {e}")))?;
        let payload = serde_json::to_value(spec)
            .map_err(|e| SandboxError::Win32(format!("serialize GuardPolicySpec failed: {e}")))?;
        let resp = client
            .call("apply_policy", payload)
            .await
            .map_err(|e| SandboxError::Win32(format!("FictilGuard apply_policy failed: {e}")))?;
        Ok(resp
            .get("filterCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize)
    }

    pub async fn remove_policy(&self, app_id: &str) -> Result<usize, SandboxError> {
        let mut client = IpcClient::connect_with_retry(&self.pipe_name, Duration::from_secs(2))
            .await
            .map_err(|e| SandboxError::Win32(format!("FictilGuard connect failed: {e}")))?;
        let resp = client
            .call("remove_policy", json!({ "appId": app_id }))
            .await
            .map_err(|e| SandboxError::Win32(format!("FictilGuard remove_policy failed: {e}")))?;
        Ok(resp
            .get("removedFilters")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize)
    }

    pub async fn clear_all(&self) -> Result<usize, SandboxError> {
        let mut client = IpcClient::connect_with_retry(&self.pipe_name, Duration::from_secs(2))
            .await
            .map_err(|e| SandboxError::Win32(format!("FictilGuard connect failed: {e}")))?;
        let resp = client
            .call("clear_all", json!({}))
            .await
            .map_err(|e| SandboxError::Win32(format!("FictilGuard clear_all failed: {e}")))?;
        Ok(resp
            .get("removedFilters")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize)
    }

    /// Triggers a one-time UAC elevation prompt to install and start `FictilGuard`.
    pub async fn install_via_uac(&self, guard_exe: &Path) -> Result<GuardStatus, SandboxError> {
        let sid = current_user_sid_string().ok();
        let params = match sid {
            Some(s) => format!("--install --allow-user-sid {s}"),
            None => "--install".to_string(),
        };
        let exe = guard_exe.to_path_buf();
        tokio::task::spawn_blocking(move || run_elevated_blocking(&exe, &params))
            .await
            .map_err(|e| SandboxError::Win32(format!("install_via_uac join error: {e}")))??;
        Ok(self.query_status().await)
    }

    /// Triggers a one-time UAC elevation prompt to stop and remove `FictilGuard`.
    pub async fn uninstall_via_uac(&self, guard_exe: &Path) -> Result<GuardStatus, SandboxError> {
        let exe = guard_exe.to_path_buf();
        tokio::task::spawn_blocking(move || run_elevated_blocking(&exe, "--uninstall"))
            .await
            .map_err(|e| SandboxError::Win32(format!("uninstall_via_uac join error: {e}")))??;
        Ok(self.query_status().await)
    }
}

struct ScHandleGuard(SC_HANDLE);

impl Drop for ScHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0 .0.is_null() {
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }
}

fn query_scm_guard_state() -> (bool, bool, String) {
    let Ok(scm) = (unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) })
    else {
        return (false, false, "unavailable".to_string());
    };
    let scm_guard = ScHandleGuard(scm);
    let svc_name = encode_wide_null(FICTIL_GUARD_SERVICE_NAME);
    let svc = match unsafe { OpenServiceW(scm_guard.0, PCWSTR(svc_name.as_ptr()), SERVICE_QUERY_STATUS) } {
        Ok(h) => ScHandleGuard(h),
        Err(err) if err.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => {
            return (false, false, "not_installed".to_string());
        }
        Err(_) => return (false, false, "unavailable".to_string()),
    };

    let mut status = SERVICE_STATUS::default();
    if unsafe { QueryServiceStatus(svc.0, &mut status) }.is_err() {
        return (true, false, "unknown".to_string());
    }
    let running = status.dwCurrentState == SERVICE_RUNNING;
    let label = match status.dwCurrentState {
        SERVICE_STOPPED => "stopped",
        SERVICE_START_PENDING => "start_pending",
        SERVICE_STOP_PENDING => "stop_pending",
        SERVICE_RUNNING => "running",
        _ => "unknown",
    };
    (true, running, label.to_string())
}

fn run_elevated_blocking(exe_path: &Path, args: &str) -> Result<(), SandboxError> {
    if !exe_path.is_file() {
        return Err(SandboxError::Win32(format!(
            "fictil-guard binary not found: {}",
            exe_path.display()
        )));
    }
    let verb = encode_wide_null("runas");
    let file = encode_wide_null(&exe_path.to_string_lossy());
    let params = encode_wide_null(args);

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>()).expect("SHELLEXECUTEINFOW fits u32"),
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    // SAFETY: `verb`, `file`, and `params` stay valid across `ShellExecuteExW`.
    if let Err(err) = unsafe { ShellExecuteExW(&mut sei) } {
        if err.code() == ERROR_CANCELLED.to_hresult() {
            return Err(SandboxError::Win32(
                "UAC elevation cancelled by user".to_string(),
            ));
        }
        return Err(SandboxError::Win32(format!("ShellExecuteExW failed: {err}")));
    }

    if !sei.hProcess.is_invalid() && !sei.hProcess.0.is_null() {
        let mut exit_code = 1u32;
        unsafe {
            let _ = WaitForSingleObject(sei.hProcess, INFINITE);
            let _ = GetExitCodeProcess(sei.hProcess, &mut exit_code);
            let _ = CloseHandle(sei.hProcess);
        }
        if exit_code != 0 {
            return Err(SandboxError::Win32(format!(
                "fictil-guard {args} exited with code {exit_code}"
            )));
        }
    }
    Ok(())
}

#[allow(dead_code)]
fn _ensure_state_type_used(_: SERVICE_STATUS_CURRENT_STATE) {}

fn encode_wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn query_status_reports_not_reachable_for_unused_pipe() {
        let client = FictilGuardClient::new(format!(
            r"\\.\pipe\fictil-guard-nonexistent-{}",
            uuid::Uuid::new_v4()
        ));
        let status = client.query_status().await;
        assert!(!status.pipe_reachable);
        assert!(!status.running);
        assert_eq!(status.active_apps, 0);
    }

    #[tokio::test]
    async fn query_status_on_default_pipe_never_requires_admin() {
        let client = FictilGuardClient::default();
        let status = client.query_status().await;
        assert!(!status.service_state.is_empty());
    }
}
