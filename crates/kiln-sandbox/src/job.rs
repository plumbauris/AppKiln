use crate::driver::SandboxError;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use std::ptr::{addr_of, null_mut};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_MORE_DATA, HANDLE, STILL_ACTIVE,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject, JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, OpenProcess, ResumeThread, TerminateProcess,
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE, STARTUPINFOW,
};

const INITIAL_PID_CAPACITY: usize = 64;
const MAX_PID_CAPACITY: usize = 4096;

struct OwnedHandle(HANDLE);

// SAFETY: Windows kernel job and process handles are safe to transfer across
// threads and invoke thread-safe query/assign/terminate APIs on; CloseHandle
// runs exclusively in Drop.
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is exclusively owned by this `OwnedHandle`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub struct SpawnedChild {
    pub pid: u32,
    process: OwnedHandle,
}

impl SpawnedChild {
    pub fn try_wait(&self) -> Result<Option<u32>, SandboxError> {
        let mut exit_code: u32 = 0;
        // SAFETY: `self.process.0` is a valid owned process handle.
        unsafe {
            GetExitCodeProcess(self.process.0, &mut exit_code)
                .map_err(|e| SandboxError::Win32(format!("GetExitCodeProcess failed: {e}")))?;
        }
        if exit_code == STILL_ACTIVE.0 as u32 {
            Ok(None)
        } else {
            Ok(Some(exit_code))
        }
    }
}

pub struct JobObjectGuard {
    handle: OwnedHandle,
}

impl JobObjectGuard {
    /// Creates a Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
    /// so every descendant process dies when the job handle is closed.
    pub fn create() -> Result<Self, SandboxError> {
        // SAFETY: Passing `None` creates an anonymous job object with default security.
        let handle = unsafe { CreateJobObjectW(None, None) }
            .map_err(|e| SandboxError::JobObject(format!("CreateJobObjectW failed: {e}")))?;
        let owned = OwnedHandle(handle);

        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        // SAFETY: `owned.0` is a valid job handle and `info` matches the class size.
        unsafe {
            SetInformationJobObject(
                owned.0,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast::<c_void>(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .map_err(|e| SandboxError::JobObject(format!("SetInformationJobObject failed: {e}")))?;
        }

        Ok(Self { handle: owned })
    }

    /// Spawns a child suspended, assigns it to the job object before any user
    /// code executes (eliminating grandchild spawn races), then resumes it.
    pub fn spawn_child(
        &self,
        program: &Path,
        args: &[String],
        cwd: &Path,
        env: &HashMap<String, String>,
        hide_window: bool,
    ) -> Result<SpawnedChild, SandboxError> {
        let mut cmd_line = build_command_line_utf16(program, args)?;
        let env_block = if env.is_empty() {
            None
        } else {
            Some(build_env_block(env)?)
        };
        let cwd_utf16 = if cwd.as_os_str().is_empty() {
            None
        } else {
            Some(to_wide_null(&cwd.to_string_lossy(), "cwd")?)
        };

        let mut flags = CREATE_SUSPENDED;
        if hide_window {
            flags |= CREATE_NO_WINDOW;
        }
        if env_block.is_some() {
            flags |= CREATE_UNICODE_ENVIRONMENT;
        }

        let mut si = STARTUPINFOW::default();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        let mut pi = PROCESS_INFORMATION::default();

        let env_ptr = env_block
            .as_ref()
            .map(|buf| buf.as_ptr().cast::<c_void>())
            .unwrap_or(null_mut());
        let cwd_ptr = cwd_utf16
            .as_ref()
            .map(|buf| PCWSTR(buf.as_ptr()))
            .unwrap_or(PCWSTR::null());

        // SAFETY: All pointers reference valid buffers living across the call.
        // Passing `lpApplicationName = None` lets Windows resolve bare program names via PATH.
        unsafe {
            CreateProcessW(
                PCWSTR::null(),
                PWSTR(cmd_line.as_mut_ptr()),
                None,
                None,
                false,
                flags,
                Some(env_ptr),
                cwd_ptr,
                &si,
                &mut pi,
            )
            .map_err(|e| {
                SandboxError::ProcessSpawn(format!(
                    "CreateProcessW failed for {}: {e}",
                    program.display()
                ))
            })?;
        }

        let process = OwnedHandle(pi.hProcess);
        let thread = OwnedHandle(pi.hThread);

        // SAFETY: Both `self.handle.0` and `process.0` are valid handles.
        if let Err(err) = unsafe { AssignProcessToJobObject(self.handle.0, process.0) } {
            unsafe {
                let _ = TerminateProcess(process.0, 1);
            }
            return Err(SandboxError::JobObject(format!(
                "AssignProcessToJobObject failed for pid {}: {err}",
                pi.dwProcessId
            )));
        }

        // SAFETY: `thread.0` is the suspended primary thread of the newly created process.
        let prev_suspend_count = unsafe { ResumeThread(thread.0) };
        if prev_suspend_count == u32::MAX {
            let last_err = unsafe { GetLastError() };
            unsafe {
                let _ = TerminateProcess(process.0, 1);
            }
            return Err(SandboxError::ProcessSpawn(format!(
                "ResumeThread failed for pid {}: Win32 error {}",
                pi.dwProcessId, last_err.0
            )));
        }

        drop(thread);
        Ok(SpawnedChild {
            pid: pi.dwProcessId,
            process,
        })
    }

    /// Assigns an already-spawned process ID to this job object.
    pub(crate) fn assign_process_id(&self, pid: u32) -> Result<(), SandboxError> {
        // SAFETY: Requests only the rights required by AssignProcessToJobObject.
        let handle = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid) }
            .map_err(|e| {
                SandboxError::JobObject(format!("OpenProcess failed for pid {pid}: {e}"))
            })?;
        let owned = OwnedHandle(handle);
        // SAFETY: Both `self.handle.0` and `owned.0` are valid handles.
        unsafe { AssignProcessToJobObject(self.handle.0, owned.0) }.map_err(|e| {
            SandboxError::JobObject(format!(
                "AssignProcessToJobObject failed for pid {pid}: {e}"
            ))
        })
    }

    /// Queries all active process IDs currently assigned to this job object.
    pub fn list_pids(&self) -> Result<Vec<u32>, SandboxError> {
        let mut capacity = INITIAL_PID_CAPACITY;
        loop {
            let header_bytes = size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
            let total_bytes = header_bytes + capacity * size_of::<usize>();
            let word_count = total_bytes.div_ceil(size_of::<usize>());
            let mut buffer = vec![0usize; word_count];
            let byte_len = (buffer.len() * size_of::<usize>()) as u32;

            // SAFETY: `buffer` is usize-aligned and sized to at least `JOBOBJECT_BASIC_PROCESS_ID_LIST`.
            let res = unsafe {
                QueryInformationJobObject(
                    self.handle.0,
                    JobObjectBasicProcessIdList,
                    buffer.as_mut_ptr().cast::<c_void>(),
                    byte_len,
                    None,
                )
            };

            match res {
                Ok(()) => {
                    let list_ptr = buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
                    // SAFETY: Kernel populated the header and `NumberOfProcessIdsInList` entries.
                    let (assigned, count) = unsafe {
                        (
                            (*list_ptr).NumberOfAssignedProcesses as usize,
                            (*list_ptr).NumberOfProcessIdsInList as usize,
                        )
                    };
                    if assigned > count && capacity < MAX_PID_CAPACITY {
                        capacity = (assigned.max(capacity * 2)).min(MAX_PID_CAPACITY);
                        continue;
                    }
                    // SAFETY: `ProcessIdList` is a trailing flexible array of `usize` PIDs.
                    let pids_ptr = unsafe { addr_of!((*list_ptr).ProcessIdList).cast::<usize>() };
                    let pids = (0..count)
                        .map(|i| unsafe { pids_ptr.add(i).read() as u32 })
                        .collect();
                    return Ok(pids);
                }
                Err(err) if err.code() == ERROR_MORE_DATA.to_hresult() && capacity < MAX_PID_CAPACITY => {
                    capacity = (capacity * 2).min(MAX_PID_CAPACITY);
                }
                Err(err) => {
                    return Err(SandboxError::JobObject(format!(
                        "QueryInformationJobObject failed: {err}"
                    )));
                }
            }
        }
    }

    /// Terminates every process in the job object tree.
    pub fn terminate_tree(&self) -> Result<(), SandboxError> {
        // SAFETY: `self.handle.0` is a valid owned job object handle.
        unsafe {
            TerminateJobObject(self.handle.0, 1)
                .map_err(|e| SandboxError::JobObject(format!("TerminateJobObject failed: {e}")))?;
        }
        Ok(())
    }
}

/// Returns `true` when `pid` refers to a currently running Windows process.
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: Standard read-only limited query open for a process ID.
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let owned = OwnedHandle(handle);
    let mut exit_code: u32 = 0;
    // SAFETY: `owned.0` is a valid process handle opened with query access.
    let ok = unsafe { GetExitCodeProcess(owned.0, &mut exit_code) }.is_ok();
    ok && exit_code == STILL_ACTIVE.0 as u32
}

fn to_wide_null(value: &str, field: &str) -> Result<Vec<u16>, SandboxError> {
    if value.contains('\0') {
        return Err(SandboxError::InvalidConfig(format!(
            "{field} must not contain NUL bytes"
        )));
    }
    Ok(value.encode_utf16().chain(std::iter::once(0)).collect())
}

fn build_command_line_utf16(program: &Path, args: &[String]) -> Result<Vec<u16>, SandboxError> {
    let prog = program.to_string_lossy();
    let mut line = quote_windows_arg(&prog);
    for arg in args {
        line.push(' ');
        line.push_str(&quote_windows_arg(arg));
    }
    to_wide_null(&line, "command line")
}

/// Quotes a single argument using Windows `CommandLineToArgvW` / MSVCRT rules.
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

/// Builds a case-insensitively sorted, double-null-terminated UTF-16 block for `CreateProcessW`.
fn build_env_block(env: &HashMap<String, String>) -> Result<Vec<u16>, SandboxError> {
    let mut entries: Vec<(&str, &str)> = Vec::with_capacity(env.len());
    for (k, v) in env {
        if k.is_empty() || k.contains('\0') || k.contains('=') {
            return Err(SandboxError::InvalidConfig(format!(
                "invalid environment variable key: {k:?}"
            )));
        }
        if v.contains('\0') {
            return Err(SandboxError::InvalidConfig(format!(
                "environment variable {k:?} contains NUL byte"
            )));
        }
        entries.push((k.as_str(), v.as_str()));
    }
    entries.sort_by(|a, b| a.0.to_ascii_uppercase().cmp(&b.0.to_ascii_uppercase()));

    let mut block = Vec::new();
    for (k, v) in entries {
        block.extend(k.encode_utf16());
        block.push(b'=' as u16);
        block.extend(v.encode_utf16());
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_windows_args_with_spaces_quotes_and_trailing_backslashes() {
        assert_eq!(quote_windows_arg("python"), "python");
        assert_eq!(quote_windows_arg(""), "\"\"");
        assert_eq!(quote_windows_arg(r"C:\My Dir\"), "\"C:\\My Dir\\\\\"");
        assert_eq!(quote_windows_arg(r#"a\"b c"#), r#""a\\\"b c""#);
    }

    #[test]
    fn builds_sorted_double_null_terminated_env_block() {
        let mut map = HashMap::new();
        map.insert("z_var".into(), "last".into());
        map.insert("ALPHA".into(), "first".into());
        let block = build_env_block(&map).unwrap();
        let decoded = String::from_utf16(&block).unwrap();
        assert_eq!(decoded, "ALPHA=first\0z_var=last\0\0");

        let mut bad = HashMap::new();
        bad.insert("BAD=KEY".into(), "val".into());
        assert!(build_env_block(&bad).is_err());
    }
}
