//! OS environment helpers: per-user config directory, client hostname,
//! default username hint, and active keyboard layout ID (KLID).

use std::path::PathBuf;

/// Returns the per-user configuration directory for `RDPTab`:
/// - `RDPTAB_CONFIG_DIR` environment override when non-empty
/// - Windows: `%APPDATA%\RDPTab`
/// - macOS: `~/Library/Application Support/RDPTab`
/// - Linux/Unix: `$XDG_CONFIG_HOME/rdptab` or `~/.config/rdptab`
pub fn config_dir() -> Option<PathBuf> {
    if let Some(override_dir) = std::env::var_os("RDPTAB_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(override_dir));
    }
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(|base| PathBuf::from(base).join("RDPTab"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| {
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("RDPTab")
            })
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("rdptab"));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".config").join("rdptab"))
    }
}

/// Returns the default path to `known_certs.toml` (TLS TOFU fingerprint pins).
pub fn known_certs_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("known_certs.toml"))
}

/// Returns the default path to `hosts.toml` (saved host library).
pub fn hosts_library_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("hosts.toml"))
}

/// Returns the default path to `window_state.toml` (saved window size, position, and chrome state).
pub fn window_state_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("window_state.toml"))
}

/// Sets the Windows explicit `AppUserModelID` (`BlueBlock.RDPTab`) before creating any
/// window so the taskbar icon, grouping, and pinning match the installed Start Menu and
/// Desktop shortcuts. No-op on non-Windows platforms.
pub fn set_app_user_model_id(app_id: &str) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
        use windows::core::HSTRING;

        let wide = HSTRING::from(app_id);
        // SAFETY: Standard Win32 shell call accepting a null-terminated UTF-16 string.
        let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(&wide) };
    }
    #[cfg(not(windows))]
    {
        let _ = app_id;
    }
}

/// Returns the per-user crash/startup error log path (`last-error.log`).
pub fn error_log_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|base| PathBuf::from(base).join("RDPTab").join("last-error.log"))
            .or_else(|| config_dir().map(|dir| dir.join("last-error.log")))
    }
    #[cfg(not(windows))]
    {
        config_dir().map(|dir| dir.join("last-error.log"))
    }
}

/// Persists a fatal startup/panic diagnostic to [`error_log_path`] (best-effort; never panics).
pub fn write_error_log(summary: &str) -> Option<PathBuf> {
    let path = error_log_path()?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, summary);
    Some(path)
}

/// Displays a native OS error dialog on Windows when launched interactively from Explorer
/// (skipped when stderr is redirected to a pipe/file so automated scripts and CLI invocations
/// never block on a modal dialog).
pub fn show_fatal_error_dialog(title: &str, message: &str) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows::Win32::Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType};
        use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        use windows::core::HSTRING;

        let stderr_redirected = unsafe { GetStdHandle(STD_ERROR_HANDLE) }.is_ok_and(|h| {
            !h.is_invalid()
                && h != INVALID_HANDLE_VALUE
                && matches!(unsafe { GetFileType(h) }, FILE_TYPE_PIPE | FILE_TYPE_DISK)
        });
        if stderr_redirected {
            return;
        }

        let wide_title = HSTRING::from(title);
        let wide_msg = HSTRING::from(message);
        // SAFETY: Null-terminated UTF-16 HSTRING pointers passed to standard Win32 `MessageBoxW`.
        let _ = unsafe { MessageBoxW(None, &wide_msg, &wide_title, MB_OK | MB_ICONERROR) };
    }
    #[cfg(not(windows))]
    {
        let _ = (title, message);
    }
}

/// Returns a safe client machine name for RDP Client Core Data (`clientName`, max 15 chars).
pub fn local_computer_name() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "rdptab".to_owned());
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(15)
        .collect();
    if cleaned.is_empty() {
        "rdptab".to_owned()
    } else {
        cleaned
    }
}

/// Returns the current OS logon username as a non-authoritative hint for interactive auth prompts.
pub fn default_username_hint() -> Option<String> {
    #[cfg(windows)]
    let candidates = ["USERNAME"];
    #[cfg(not(windows))]
    let candidates = ["USER", "LOGNAME"];

    for var in candidates {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Attaches a GUI-subsystem Windows executable to its parent console (if any) so CLI
/// subcommands invoked via `rdptab.com` or an interactive terminal print to stdout/stderr
/// without ever flashing a console window on Start Menu or Desktop launches.
///
/// Any already-redirected standard handles (pipes or files from shell redirection or
/// `ProcessStartInfo`) are preserved across `AttachConsole` so stdout/stderr capture is
/// never clobbered.
pub fn attach_parent_console() {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
        use windows::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
        use windows::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE,
            STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
        };

        let is_valid_redirected = |h: HANDLE| -> bool {
            !h.is_invalid()
                && h != INVALID_HANDLE_VALUE
                && unsafe { GetFileType(h) } != FILE_TYPE_UNKNOWN
        };

        let slots: [STD_HANDLE; 3] = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
        let saved: [Option<HANDLE>; 3] = slots.map(|id| {
            // SAFETY: Querying standard process handles is always safe.
            unsafe { GetStdHandle(id) }
                .ok()
                .filter(|&h| is_valid_redirected(h))
        });

        // If every standard handle is already redirected to a valid pipe/file, no console
        // attachment is needed.
        if saved.iter().all(Option::is_some) {
            return;
        }

        // SAFETY: Best-effort attach to parent console; Explorer launches fail harmlessly.
        if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok() {
            for (id, orig) in slots.into_iter().zip(saved) {
                if let Some(handle) = orig {
                    // SAFETY: Restoring the original inherited pipe/file handle captured
                    // immediately prior to `AttachConsole`.
                    let _ = unsafe { SetStdHandle(id, handle) };
                }
            }
        }
    }
}

/// Returns the Windows keyboard layout ID (KLID) of the calling thread, such as `0x0000_0409`
/// for US English, or `None` on non-Windows platforms.
pub fn keyboard_layout() -> Option<u32> {
    #[cfg(windows)]
    {
        let mut name = [0u16; 9];
        // SAFETY: `name` has length `KL_NAMELENGTH` (9 UTF-16 code units).
        unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayoutNameW(&mut name) }
            .ok()?;
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        u32::from_str_radix(&String::from_utf16_lossy(&name[..len]), 16).ok()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computer_name_is_nonempty_and_bounded() {
        let name = local_computer_name();
        assert_ne!(name, "");
        assert!(name.len() <= 15);
        assert!(name.is_ascii());
    }

    #[test]
    fn known_certs_path_ends_with_expected_filename() {
        if let Some(path) = known_certs_path() {
            assert_eq!(
                path.file_name().and_then(|s| s.to_str()),
                Some("known_certs.toml")
            );
        }
    }
}
