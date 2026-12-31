//! Single-instance local IPC handoff (`rdptab open` / `rdptab connect` -> running window).
//!
//! On Windows, binds a per-user local-only Named Pipe (`PIPE_REJECT_REMOTE_CLIENTS`)
//! so opening `.rdp` files or launching `rdptab connect` adds tabs to an already-running
//! `RDPTab` window instead of spawning duplicate processes.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use rdptab_core::HostEntry;
use serde::{Deserialize, Serialize};

/// Maximum JSON payload size accepted over the local IPC pipe (256 KiB).
pub const MAX_IPC_PAYLOAD_BYTES: usize = 256 * 1024;

/// Launch handoff message sent from a secondary `rdptab` CLI invocation to the running GUI.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IpcLaunchMessage {
    /// `.rdp` file paths to import read-only and open as tabs.
    #[serde(default)]
    pub open_rdp_files: Vec<PathBuf>,
    /// Pre-parsed hosts (`rdptab connect ...` or imported `.rdp` entries) to open as tabs.
    #[serde(default)]
    pub connect_hosts: Vec<HostEntry>,
    /// Bring the existing window to the foreground without opening new tabs.
    #[serde(default)]
    pub focus_only: bool,
}

/// Formats a sanitized per-user Windows Named Pipe path.
#[must_use]
pub fn ipc_pipe_name_for_user(username: &str) -> String {
    let mut suffix = String::new();
    for ch in username.chars().take(48) {
        if ch.is_ascii_alphanumeric() {
            suffix.push(ch.to_ascii_lowercase());
        } else {
            suffix.push('_');
        }
    }
    let suffix = suffix.trim_matches('_');
    let suffix = if suffix.is_empty() { "default" } else { suffix };
    format!(r"\\.\pipe\BlueBlock.RDPTab.v1.{suffix}")
}

/// Attempts to deliver `msg` to an already-running `RDPTab` GUI instance.
///
/// Returns `true` if the existing instance accepted the handoff, or `false` if no
/// running instance was listening (caller should start the GUI normally).
pub fn try_handoff_to_running_instance(msg: &IpcLaunchMessage) -> bool {
    #[cfg(windows)]
    {
        windows_impl::try_send_pipe(&current_user_pipe_name(), msg)
    }
    #[cfg(not(windows))]
    {
        let _ = msg;
        false
    }
}

/// Brings a native top-level window to the foreground (restoring it if minimized).
pub fn bring_window_to_foreground(hwnd_raw: isize) {
    #[cfg(windows)]
    {
        windows_impl::bring_to_foreground(hwnd_raw);
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_raw;
    }
}

/// Background single-instance IPC listener owned by the primary GUI window.
pub struct SingleInstanceServer {
    rx: mpsc::Receiver<IpcLaunchMessage>,
    #[cfg(windows)]
    inner: windows_impl::WinPipeServer,
    #[cfg(not(windows))]
    _wake_ui: Arc<dyn Fn() + Send + Sync>,
}

impl std::fmt::Debug for SingleInstanceServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SingleInstanceServer")
            .field("active", &self.is_active())
            .finish()
    }
}

impl SingleInstanceServer {
    /// Starts listening for secondary `rdptab` handoffs and wakes the GUI on receipt.
    pub fn start(wake_ui: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (tx, rx) = mpsc::channel();
        #[cfg(windows)]
        {
            let pipe_name = current_user_pipe_name();
            let inner = windows_impl::WinPipeServer::start(pipe_name, tx, wake_ui);
            Self { rx, inner }
        }
        #[cfg(not(windows))]
        {
            let _ = tx;
            Self {
                rx,
                _wake_ui: wake_ui,
            }
        }
    }

    /// Returns `true` when the IPC listener thread is running.
    #[must_use]
    pub fn is_active(&self) -> bool {
        #[cfg(windows)]
        {
            self.inner.is_active()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Drains the next handoff message from a secondary CLI invocation, if any.
    pub fn try_recv(&self) -> Option<IpcLaunchMessage> {
        self.rx.try_recv().ok()
    }
}

#[cfg(windows)]
fn current_user_pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".to_owned());
    ipc_pipe_name_for_user(&user)
}

#[cfg(windows)]
mod windows_impl {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::thread::JoinHandle;

    use windows::Win32::Foundation::{
        CloseHandle, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_WRITE, HANDLE, HWND,
        INVALID_HANDLE_VALUE,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE, FlushFileBuffers, OPEN_EXISTING,
        PIPE_ACCESS_INBOUND, ReadFile, WriteFile,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
        WaitNamedPipeW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    use windows::core::PCWSTR;

    use super::{IpcLaunchMessage, MAX_IPC_PAYLOAD_BYTES};

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn bring_to_foreground(hwnd_raw: isize) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
        // SAFETY: Valid top-level window handle owned by this process.
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }

    pub fn try_send_pipe(pipe_name: &str, msg: &IpcLaunchMessage) -> bool {
        let Ok(mut payload) = serde_json::to_vec(msg) else {
            return false;
        };
        payload.push(b'\n');
        if payload.len() > MAX_IPC_PAYLOAD_BYTES {
            return false;
        }

        let wide = to_wide_null(pipe_name);
        let handle = open_pipe_client(&wide).or_else(|| {
            // Wait briefly if another secondary instance is mid-handoff.
            // SAFETY: `wide` is a valid NUL-terminated UTF-16 pipe name.
            let waited = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), 500) };
            if waited.as_bool() {
                open_pipe_client(&wide)
            } else {
                None
            }
        });
        let Some(handle) = handle else {
            return false;
        };

        let mut written = 0u32;
        // SAFETY: `handle` is an open writable pipe handle and `payload` stays alive during write.
        let ok = unsafe { WriteFile(handle, Some(&payload), Some(&raw mut written), None) }.is_ok()
            && (written as usize) == payload.len();
        // SAFETY: Flush and close our client handle cleanly.
        unsafe {
            let _ = FlushFileBuffers(handle);
            let _ = CloseHandle(handle);
        }
        ok
    }

    fn open_pipe_client(wide_name: &[u16]) -> Option<HANDLE> {
        // SAFETY: Standard Win32 client connection to an existing local Named Pipe.
        let res = unsafe {
            CreateFileW(
                PCWSTR(wide_name.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        match res {
            Ok(h) if h != INVALID_HANDLE_VALUE => Some(h),
            Err(err) if err.code() == ERROR_PIPE_BUSY.to_hresult() => None,
            _ => None,
        }
    }

    pub struct WinPipeServer {
        pipe_name: String,
        shutdown: Arc<AtomicBool>,
        join: Option<JoinHandle<()>>,
    }

    impl WinPipeServer {
        pub fn start(
            pipe_name: String,
            tx: mpsc::Sender<IpcLaunchMessage>,
            wake_ui: Arc<dyn Fn() + Send + Sync>,
        ) -> Self {
            let shutdown = Arc::new(AtomicBool::new(false));
            let thread_pipe = pipe_name.clone();
            let thread_shutdown = Arc::clone(&shutdown);
            let join = std::thread::Builder::new()
                .name("rdptab-ipc-pipe".to_owned())
                .spawn(move || {
                    run_pipe_server_loop(&thread_pipe, &thread_shutdown, &tx, &wake_ui);
                })
                .ok();
            Self {
                pipe_name,
                shutdown,
                join,
            }
        }

        pub fn is_active(&self) -> bool {
            self.join.is_some() && !self.shutdown.load(Ordering::Acquire)
        }
    }

    impl Drop for WinPipeServer {
        fn drop(&mut self) {
            self.shutdown.store(true, Ordering::Release);
            // Open and immediately close the pipe as a dummy client to unblock `ConnectNamedPipe`.
            let wide = to_wide_null(&self.pipe_name);
            if let Some(h) = open_pipe_client(&wide) {
                // SAFETY: Valid handle just returned by `CreateFileW`.
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    fn run_pipe_server_loop(
        pipe_name: &str,
        shutdown: &AtomicBool,
        tx: &mpsc::Sender<IpcLaunchMessage>,
        wake_ui: &Arc<dyn Fn() + Send + Sync>,
    ) {
        let wide = to_wide_null(pipe_name);
        while !shutdown.load(Ordering::Acquire) {
            // SAFETY: Local-only inbound Named Pipe rejecting any remote SMB clients.
            let pipe = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide.as_ptr()),
                    PIPE_ACCESS_INBOUND,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    0,
                    65536,
                    0,
                    None,
                )
            };
            if pipe == INVALID_HANDLE_VALUE {
                break;
            }

            // SAFETY: Blocks until a local client connects (or Drop wakes it with a dummy open).
            let connected = match unsafe { ConnectNamedPipe(pipe, None) } {
                Ok(()) => true,
                Err(err) => err.code() == ERROR_PIPE_CONNECTED.to_hresult(),
            };

            if connected && !shutdown.load(Ordering::Acquire) {
                let mut data = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let mut read_bytes = 0u32;
                    // SAFETY: Reading bounded chunks from connected pipe handle.
                    let ok =
                        unsafe { ReadFile(pipe, Some(&mut buf), Some(&raw mut read_bytes), None) }
                            .is_ok();
                    if !ok || read_bytes == 0 {
                        break;
                    }
                    let take =
                        (read_bytes as usize).min(MAX_IPC_PAYLOAD_BYTES.saturating_sub(data.len()));
                    data.extend_from_slice(&buf[..take]);
                    if data.len() >= MAX_IPC_PAYLOAD_BYTES {
                        break;
                    }
                }
                if !data.is_empty()
                    && let Ok(msg) = serde_json::from_slice::<IpcLaunchMessage>(&data)
                    && tx.send(msg).is_ok()
                {
                    wake_ui();
                }
            }

            // SAFETY: Always disconnect and close the server pipe instance.
            unsafe {
                let _ = DisconnectNamedPipe(pipe);
                let _ = CloseHandle(pipe);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_name_sanitizes_usernames() {
        assert_eq!(
            ipc_pipe_name_for_user("Alice.Admin-01"),
            r"\\.\pipe\BlueBlock.RDPTab.v1.alice_admin_01"
        );
        assert_eq!(
            ipc_pipe_name_for_user("   "),
            r"\\.\pipe\BlueBlock.RDPTab.v1.default"
        );
    }

    #[test]
    fn ipc_message_round_trips_json() {
        let msg = IpcLaunchMessage {
            open_rdp_files: vec![PathBuf::from("lab.rdp")],
            connect_hosts: vec![HostEntry::from_quick_connect("win-01.example.invalid").unwrap()],
            focus_only: false,
        };
        let encoded = serde_json::to_string(&msg).unwrap();
        let decoded: IpcLaunchMessage = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, msg);
    }

    #[cfg(windows)]
    #[test]
    fn named_pipe_round_trip_delivers_and_shuts_down_cleanly() {
        let unique_user = format!("test_ipc_{}", std::process::id());
        let pipe_name = ipc_pipe_name_for_user(&unique_user);
        let (tx, rx) = mpsc::channel();
        let woken = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let woken_cb = Arc::clone(&woken);
        let server = windows_impl::WinPipeServer::start(
            pipe_name.clone(),
            tx,
            Arc::new(move || {
                woken_cb.store(true, std::sync::atomic::Ordering::Release);
            }),
        );
        // Give the server thread a brief moment to enter `ConnectNamedPipe`.
        std::thread::sleep(std::time::Duration::from_millis(40));

        let msg = IpcLaunchMessage {
            open_rdp_files: vec![PathBuf::from("sample.rdp")],
            connect_hosts: Vec::new(),
            focus_only: false,
        };
        assert!(windows_impl::try_send_pipe(&pipe_name, &msg));
        let received = rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("IPC message should arrive");
        assert_eq!(received, msg);
        assert!(woken.load(std::sync::atomic::Ordering::Acquire));

        // Dropping server must unblock `ConnectNamedPipe` and exit immediately without hanging.
        drop(server);
    }
}
