//! Native OS theme detection and Windows 11 Dark/Light titlebar + Mica chrome.

use serde::{Deserialize, Serialize};

/// Detected OS visual theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemTheme {
    /// Dark mode (default when detection is unavailable).
    #[default]
    Dark,
    /// Light mode.
    Light,
}

/// Detects the current OS light/dark preference.
pub fn detect_system_theme() -> SystemTheme {
    #[cfg(windows)]
    {
        windows_theme::detect()
    }
    #[cfg(not(windows))]
    {
        SystemTheme::Dark
    }
}

/// Applies native window titlebar theme (and Windows 11 Mica backdrop when supported).
///
/// `raw_hwnd` is the platform `HWND` as `isize` on Windows (ignored on non-Windows).
pub fn apply_native_window_chrome(raw_hwnd: isize, theme: SystemTheme) {
    #[cfg(windows)]
    {
        windows_theme::apply_chrome(raw_hwnd, theme);
    }
    #[cfg(not(windows))]
    {
        let _ = (raw_hwnd, theme);
    }
}

#[cfg(windows)]
mod windows_theme {
    use std::ffi::c_void;

    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DWM_SYSTEMBACKDROP_TYPE, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMSBT_MAINWINDOW, DwmSetWindowAttribute,
    };
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW,
    };
    use windows::core::w;

    use super::SystemTheme;

    pub fn detect() -> SystemTheme {
        let mut value: u32 = 0;
        let mut size = u32::try_from(std::mem::size_of::<u32>()).unwrap_or(4);
        // SAFETY: Output buffer is a valid aligned `u32` matching `size`.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut value).cast::<c_void>()),
                Some(&raw mut size),
            )
        };
        if status.is_ok() && value != 0 {
            SystemTheme::Light
        } else {
            SystemTheme::Dark
        }
    }

    pub fn apply_chrome(raw_hwnd: isize, theme: SystemTheme) {
        if raw_hwnd == 0 {
            return;
        }
        let hwnd = HWND(raw_hwnd as *mut c_void);
        let dark: i32 = i32::from(theme == SystemTheme::Dark);
        // SAFETY: `hwnd` is a valid top-level window handle owned by the caller.
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark).cast::<c_void>(),
                u32::try_from(std::mem::size_of::<i32>()).unwrap_or(4),
            )
        };
        let backdrop: DWM_SYSTEMBACKDROP_TYPE = DWMSBT_MAINWINDOW;
        // SAFETY: `DWMWA_SYSTEMBACKDROP_TYPE` is best-effort (Win11 22H2+); errors on Win10 are ignored.
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&raw const backdrop).cast::<c_void>(),
                u32::try_from(std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>()).unwrap_or(4),
            )
        };
    }
}
