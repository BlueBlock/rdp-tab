//! Native OS folder picker dialog (Windows `IFileOpenDialog` with `FOS_PICKFOLDERS`).
//!
//! Used to select read-only `.rdp` watch folders and explicit per-host `rdpdr`
//! shared folders without pulling in extra third-party GUI crates.

use std::path::PathBuf;

/// Returns `true` when the current platform provides a native folder picker dialog.
pub const fn native_folder_picker_available() -> bool {
    cfg!(windows)
}

/// Opens a native OS folder selection dialog parented to `owner_hwnd` (when provided).
///
/// Returns `None` if the user cancels or if native dialogs are unavailable on this platform.
pub fn pick_folder(title: &str, owner_hwnd: Option<isize>) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        windows_picker::pick_folder_win32(title, owner_hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = (title, owner_hwnd);
        None
    }
}

#[cfg(windows)]
mod windows_picker {
    use std::ffi::{OsStr, c_void};
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::PathBuf;

    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog,
        IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    struct ComGuard(bool);

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Paired with `CoInitializeEx` returning `S_OK` or `S_FALSE`.
                unsafe { CoUninitialize() };
            }
        }
    }

    pub fn pick_folder_win32(title: &str, owner_hwnd: Option<isize>) -> Option<PathBuf> {
        // SAFETY: Initializes COM STA if not already initialized on this thread.
        let init_hr =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let _com_guard = ComGuard(init_hr.is_ok());

        // SAFETY: Standard in-proc `CLSID_FileOpenDialog` instantiation.
        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }.ok()?;

        let wide_title: Vec<u16> = OsStr::new(title)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide_title` is NUL-terminated UTF-16 valid for the call duration.
        unsafe {
            let current_opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(
                    current_opts
                        | FOS_PICKFOLDERS
                        | FOS_FORCEFILESYSTEM
                        | FOS_PATHMUSTEXIST
                        | FOS_NOCHANGEDIR,
                )
                .ok()?;
            let _ = dialog.SetTitle(PCWSTR(wide_title.as_ptr()));
            let hwnd = owner_hwnd.map_or(HWND::default(), |raw| HWND(raw as *mut c_void));
            if dialog.Show(Some(hwnd)).is_err() {
                return None;
            }
            let item = dialog.GetResult().ok()?;
            let display_name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path_str = display_name.to_string().ok();
            CoTaskMemFree(Some(display_name.0.cast::<c_void>()));
            path_str.filter(|s| !s.is_empty()).map(PathBuf::from)
        }
    }
}
