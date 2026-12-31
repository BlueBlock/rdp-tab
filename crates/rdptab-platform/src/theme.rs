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

/// Applies the embedded PE multi-resolution application icon (Win32 resource ID `1`, with
/// fallback to a sibling `rdptab.ico`) to both `WM_SETICON` (`ICON_BIG` / `ICON_SMALL`) and
/// the window class (`GCLP_HICON` / `GCLP_HICONSM`) at the exact per-window DPI icon sizes.
pub fn apply_native_window_icon(raw_hwnd: isize) {
    #[cfg(windows)]
    {
        windows_theme::apply_icon(raw_hwnd);
    }
    #[cfg(not(windows))]
    {
        let _ = raw_hwnd;
    }
}

/// Stamps Windows Shell taskbar identity and relaunch icon properties onto `raw_hwnd` via
/// `SHGetPropertyStoreForWindow` (`PKEY_AppUserModel_ID`, `RelaunchIconResource`,
/// `RelaunchCommand`, and `RelaunchDisplayNameResource`).
///
/// Must be called while the window is still hidden (before `ShowWindow`) so Windows 11's
/// taskbar binds the exact icon and relaunch metadata when the taskbar button is created.
pub fn apply_native_window_shell_properties(raw_hwnd: isize, app_id: &str) {
    #[cfg(windows)]
    {
        windows_theme::apply_shell_properties(raw_hwnd, app_id);
    }
    #[cfg(not(windows))]
    {
        let _ = (raw_hwnd, app_id);
    }
}

/// Queries Win32 `GetWindowPlacement` to return `(normal_x, normal_y, is_maximized, is_minimized)`.
/// Returns `None` on non-Windows platforms or if the Win32 call fails.
pub fn native_window_placement(raw_hwnd: isize) -> Option<(i32, i32, bool, bool)> {
    #[cfg(windows)]
    {
        windows_theme::query_placement(raw_hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = raw_hwnd;
        None
    }
}

#[cfg(windows)]
mod windows_theme {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicIsize, Ordering};

    use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, PROPERTYKEY, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWM_SYSTEMBACKDROP_TYPE, DWMSBT_MAINWINDOW, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR,
        DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, HGDIOBJ, InvalidateRect};
    use windows::Win32::Storage::EnhancedStorage::{
        PKEY_AppUserModel_ID, PKEY_AppUserModel_RelaunchCommand,
        PKEY_AppUserModel_RelaunchDisplayNameResource, PKEY_AppUserModel_RelaunchIconResource,
    };
    use windows::Win32::System::Com::CoTaskMemAlloc;
    use windows::Win32::System::Com::StructuredStorage::{
        PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::Shell::PropertiesSystem::{
        IPropertyStore, SHGetPropertyStoreForWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GCLP_HBRBACKGROUND, GCLP_HICON, GCLP_HICONSM, GetSystemMetrics, GetWindowPlacement,
        ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_LOADFROMFILE, LR_SHARED, LoadImageW, SM_CXICON,
        SM_CXSMICON, SM_CYICON, SM_CYSMICON, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SendMessageW,
        SetClassLongPtrW, WINDOWPLACEMENT, WM_SETICON,
    };
    use windows::core::{PCWSTR, PWSTR, w};

    use super::SystemTheme;

    static OWNED_BG_BRUSH: AtomicIsize = AtomicIsize::new(0);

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

        // Match the Windows 11 titlebar caption & border to our Obsidian Dark / Slate Light chrome
        // (`COLORREF` is `0x00BBGGRR`: `#101623` -> `0x00231610`, `#090D15` -> `0x00150D09`).
        let (caption_rgb, border_rgb, canvas_rgb) = match theme {
            SystemTheme::Dark => (0x0023_1610_u32, 0x0040_2B20_u32, 0x0015_0D09_u32),
            SystemTheme::Light => (0x00FF_FFFF_u32, 0x00EE_E4DC_u32, 0x00F9_F5F1_u32),
        };
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_CAPTION_COLOR,
                (&raw const caption_rgb).cast::<c_void>(),
                u32::try_from(std::mem::size_of::<u32>()).unwrap_or(4),
            )
        };
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&raw const border_rgb).cast::<c_void>(),
                u32::try_from(std::mem::size_of::<u32>()).unwrap_or(4),
            )
        };

        // Paint the initial client area with the exact canvas color so showing the window
        // before DX12 finishes initializing has zero white flash.
        let brush = unsafe { CreateSolidBrush(COLORREF(canvas_rgb)) };
        if !brush.is_invalid() {
            let new_raw = brush.0 as isize;
            let _ = unsafe { SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, new_raw) };
            let prev = OWNED_BG_BRUSH.swap(new_raw, Ordering::AcqRel);
            if prev != 0 {
                let _ = unsafe { DeleteObject(HGDIOBJ(prev as *mut c_void)) };
            }
            let _ = unsafe { InvalidateRect(Some(hwnd), None, true) };
        }
    }

    fn load_icon_handle(hinstance: HINSTANCE, width: i32, height: i32) -> Option<isize> {
        let res_id = PCWSTR(std::ptr::without_provenance::<u16>(1));
        // SAFETY: Shared PE icon resource lookup (ID 1 embedded by `crates/rdptab/build.rs`).
        if let Ok(handle) = unsafe {
            LoadImageW(
                Some(hinstance),
                res_id,
                IMAGE_ICON,
                width,
                height,
                LR_SHARED,
            )
        } && !handle.is_invalid()
        {
            return Some(handle.0 as isize);
        }

        // Fallback to a sibling `rdptab.ico` installed beside the executable.
        let ico_path = sibling_ico_path()?;
        let wide: Vec<u16> = ico_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is null-terminated UTF-16; `LR_LOADFROMFILE` loads a fresh icon handle.
        if let Ok(handle) = unsafe {
            LoadImageW(
                None,
                PCWSTR(wide.as_ptr()),
                IMAGE_ICON,
                width,
                height,
                LR_LOADFROMFILE,
            )
        } && !handle.is_invalid()
        {
            return Some(handle.0 as isize);
        }

        None
    }

    fn sibling_ico_path() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let candidate = exe.parent()?.join("rdptab.ico");
        candidate.is_file().then_some(candidate)
    }

    pub fn apply_icon(raw_hwnd: isize) {
        if raw_hwnd == 0 {
            return;
        }
        let Ok(hmodule) = (unsafe { GetModuleHandleW(None) }) else {
            return;
        };
        let hinstance = HINSTANCE(hmodule.0);
        let hwnd = HWND(raw_hwnd as *mut c_void);

        // SAFETY: Query per-window DPI and scale system icon metrics accordingly.
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let (big_width, big_height, small_width, small_height) = if dpi >= 96 {
            unsafe {
                (
                    GetSystemMetricsForDpi(SM_CXICON, dpi).max(32),
                    GetSystemMetricsForDpi(SM_CYICON, dpi).max(32),
                    GetSystemMetricsForDpi(SM_CXSMICON, dpi).max(16),
                    GetSystemMetricsForDpi(SM_CYSMICON, dpi).max(16),
                )
            }
        } else {
            unsafe {
                (
                    GetSystemMetrics(SM_CXICON).max(32),
                    GetSystemMetrics(SM_CYICON).max(32),
                    GetSystemMetrics(SM_CXSMICON).max(16),
                    GetSystemMetrics(SM_CYSMICON).max(16),
                )
            }
        };

        if let Some(icon_ptr) = load_icon_handle(hinstance, big_width, big_height) {
            // SAFETY: Setting window and class big icon to a valid `HICON` handle.
            unsafe {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_BIG as usize)),
                    Some(LPARAM(icon_ptr)),
                );
                let _ = SetClassLongPtrW(hwnd, GCLP_HICON, icon_ptr);
            }
        }

        if let Some(icon_ptr) = load_icon_handle(hinstance, small_width, small_height) {
            // SAFETY: Setting window and class small icon to a valid `HICON` handle.
            unsafe {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_SMALL as usize)),
                    Some(LPARAM(icon_ptr)),
                );
                let _ = SetClassLongPtrW(hwnd, GCLP_HICONSM, icon_ptr);
            }
        }
    }

    fn make_propvariant_lpwstr(value: &str) -> Option<PROPVARIANT> {
        let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        let byte_len = wide.len().checked_mul(std::mem::size_of::<u16>())?;
        // SAFETY: `CoTaskMemAlloc` allocates COM-owned memory that `PROPVARIANT::drop`
        // (`PropVariantClear`) frees via `CoTaskMemFree`.
        let mem = unsafe { CoTaskMemAlloc(byte_len) }.cast::<u16>();
        if mem.is_null() {
            return None;
        }
        // SAFETY: `mem` points to `wide.len()` valid `u16` elements and does not overlap `wide`.
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), mem, wide.len());
        }
        Some(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_LPWSTR,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        pwszVal: PWSTR(mem),
                    },
                }),
            },
        })
    }

    fn set_prop_string(store: &IPropertyStore, key: &PROPERTYKEY, value: &str) {
        let Some(propvar) = make_propvariant_lpwstr(value) else {
            return;
        };
        // SAFETY: `propvar` holds a valid `CoTaskMemAlloc`-backed `VT_LPWSTR` that drops
        // cleanly via `PropVariantClear` after `SetValue` copies it.
        let _ = unsafe { store.SetValue(key, &raw const propvar) };
    }

    pub fn apply_shell_properties(raw_hwnd: isize, app_id: &str) {
        if raw_hwnd == 0 {
            return;
        }
        let hwnd = HWND(raw_hwnd as *mut c_void);
        // SAFETY: `hwnd` is a valid top-level window handle on the current thread.
        let Ok(store) = (unsafe { SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd) }) else {
            return;
        };

        set_prop_string(&store, &PKEY_AppUserModel_ID, app_id);
        set_prop_string(
            &store,
            &PKEY_AppUserModel_RelaunchDisplayNameResource,
            "RDPTab",
        );

        if let Ok(exe_path) = std::env::current_exe() {
            let exe_str = exe_path.to_string_lossy();
            let relaunch_cmd = format!("\"{exe_str}\"");
            set_prop_string(&store, &PKEY_AppUserModel_RelaunchCommand, &relaunch_cmd);

            let icon_resource = if let Some(ico_path) = sibling_ico_path() {
                format!("{},0", ico_path.to_string_lossy())
            } else {
                format!("{exe_str},0")
            };
            set_prop_string(
                &store,
                &PKEY_AppUserModel_RelaunchIconResource,
                &icon_resource,
            );
        }

        // SAFETY: Commit commits the in-memory window property store to the shell.
        let _ = unsafe { store.Commit() };
    }

    pub fn query_placement(raw_hwnd: isize) -> Option<(i32, i32, bool, bool)> {
        if raw_hwnd == 0 {
            return None;
        }
        let hwnd = HWND(raw_hwnd as *mut c_void);
        let mut wp = WINDOWPLACEMENT {
            length: u32::try_from(std::mem::size_of::<WINDOWPLACEMENT>()).ok()?,
            ..Default::default()
        };
        // SAFETY: `wp.length` is initialized to the exact `WINDOWPLACEMENT` struct size.
        unsafe { GetWindowPlacement(hwnd, &raw mut wp) }.ok()?;
        let is_maximized = wp.showCmd == SW_SHOWMAXIMIZED.0 as u32;
        let is_minimized = wp.showCmd == SW_SHOWMINIMIZED.0 as u32;
        Some((
            wp.rcNormalPosition.left,
            wp.rcNormalPosition.top,
            is_maximized,
            is_minimized,
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::make_propvariant_lpwstr;

        #[test]
        fn propvariant_lpwstr_allocates_and_drops_cleanly() {
            let pv = make_propvariant_lpwstr("BlueBlock.RDPTab").expect("CoTaskMemAlloc");
            // Explicit drop exercises `PROPVARIANT::drop` -> `PropVariantClear` -> `CoTaskMemFree`.
            drop(pv);
        }
    }
}
