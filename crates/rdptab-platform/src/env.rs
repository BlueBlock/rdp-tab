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

/// Returns the Windows keyboard layout ID (KLID) of the calling thread, such as `0x0000_0409`
/// for US English, or `None` on non-Windows platforms.
pub fn keyboard_layout() -> Option<u32> {
    #[cfg(windows)]
    {
        let mut name = [0u16; 9];
        // SAFETY: `name` has length `KL_NAMELENGTH` (9 UTF-16 code units).
        unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayoutNameW(&mut name)
        }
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
