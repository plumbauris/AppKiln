/// `WM_APP + 1`: asks an existing resident `appkiln-studio.exe` to show/recreate its main window.
pub const STUDIO_WM_SHOW_MAIN: u32 = 0x8001;

/// `WM_APP + 6`: asks an existing resident `appkiln-studio.exe` to exit gracefully.
///
/// Kept distinct from internal `WM_APP_SHUTDOWN` (`WM_APP + 5` = `0x8005`) used by
/// `PillWindowController::shutdown()` during `RunEvent::Exit`.
pub const STUDIO_WM_QUIT: u32 = 0x8006;

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Computes the deterministic `HWND_MESSAGE` window class name bound to `pipe_name`.
pub fn studio_message_window_class(pipe_name: &str) -> String {
    format!("AppKilnStudioMsg_{:016x}", fnv1a_64(pipe_name.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_message_contract_is_deterministic_and_distinct() {
        assert_eq!(STUDIO_WM_SHOW_MAIN, 0x8001);
        assert_eq!(STUDIO_WM_QUIT, 0x8006);
        assert_ne!(STUDIO_WM_SHOW_MAIN, STUDIO_WM_QUIT);

        let a1 = studio_message_window_class(r"\\.\pipe\appkiln-alpha");
        let a2 = studio_message_window_class(r"\\.\pipe\appkiln-alpha");
        let b = studio_message_window_class(r"\\.\pipe\appkiln-beta");
        assert_eq!(a1, a2);
        assert_ne!(a1, b);
        assert!(a1.starts_with("AppKilnStudioMsg_"));
    }
}
