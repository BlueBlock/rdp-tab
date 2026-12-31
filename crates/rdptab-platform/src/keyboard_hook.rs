//! Focused-only Windows `WH_KEYBOARD_LL` keyboard grab hook.
//!
//! While **Grab Keys** is active and the `RDPTab` window holds foreground focus,
//! intercepts Windows shell keys (`Win`, `Alt+Tab`, `Alt+Esc`, `Ctrl+Esc`,
//! `Alt+Space`, `PrintScreen`, `Apps/Menu`) and forwards their PC/AT Set-1
//! scancodes directly into the active remote RDP session. Local escape chords
//! (`Ctrl+Alt+*`) are never swallowed so the user can always ungrab or switch tabs.
//!
//! When inactive (default) or on non-Windows platforms, zero hooks are installed.

use std::sync::{Arc, mpsc};

/// Low-level grabbed system key event translated into a PC/AT Set-1 scancode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrabbedKeyEvent {
    /// PC/AT Set-1 scancode byte (without `0xE0` prefix).
    pub scancode: u8,
    /// Whether this scancode uses the `0xE0` extended prefix.
    pub extended: bool,
    /// `true` on key down, `false` on key up.
    pub pressed: bool,
    /// `true` when this event represents Left or Right Windows (`Super`) key.
    pub is_win_key: bool,
}

/// Bit positions for tracking currently intercepted shell keys so key-UP always
/// matches key-DOWN even if `Alt` or `Ctrl` is released first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterceptedKey {
    /// Stable tracking bit (`0..7`).
    pub bit: u8,
    /// PC/AT Set-1 scancode byte.
    pub scancode: u8,
    /// Extended `0xE0` prefix flag.
    pub extended: bool,
    /// Whether this key is a Windows logo (`Super`) key.
    pub is_win_key: bool,
}

/// Pure decision function determining whether a Win32 virtual key should be
/// intercepted while `RDPTab` holds focused keyboard grab.
///
/// Never intercepts `Ctrl+Alt+*` chords so local escape shortcuts (`Ctrl+Alt+Home`,
/// `Ctrl+Alt+Arrow`, `Ctrl+Alt+G`, `Ctrl+Alt+Enter`, `Ctrl+Alt+1..9`) stay reachable.
#[must_use]
pub const fn classify_shell_key(
    vk: u32,
    ctrl_down: bool,
    alt_down: bool,
) -> Option<InterceptedKey> {
    // Always let Ctrl+Alt+* pass straight through to winit/Windows.
    if ctrl_down && alt_down {
        return None;
    }

    match vk {
        // VK_LWIN
        0x5B => Some(InterceptedKey {
            bit: 0,
            scancode: 0x5B,
            extended: true,
            is_win_key: true,
        }),
        // VK_RWIN
        0x5C => Some(InterceptedKey {
            bit: 1,
            scancode: 0x5C,
            extended: true,
            is_win_key: true,
        }),
        // VK_APPS (Context Menu key)
        0x5D => Some(InterceptedKey {
            bit: 2,
            scancode: 0x5D,
            extended: true,
            is_win_key: false,
        }),
        // VK_TAB with Alt held (Alt+Tab / Alt+Shift+Tab)
        0x09 if alt_down => Some(InterceptedKey {
            bit: 3,
            scancode: 0x0F,
            extended: false,
            is_win_key: false,
        }),
        // VK_ESCAPE with Alt or Ctrl held (Alt+Esc / Ctrl+Esc)
        0x1B if alt_down || ctrl_down => Some(InterceptedKey {
            bit: 4,
            scancode: 0x01,
            extended: false,
            is_win_key: false,
        }),
        // VK_SPACE with Alt held (Alt+Space window menu)
        0x20 if alt_down => Some(InterceptedKey {
            bit: 5,
            scancode: 0x39,
            extended: false,
            is_win_key: false,
        }),
        // VK_SNAPSHOT (PrintScreen)
        0x2C => Some(InterceptedKey {
            bit: 6,
            scancode: 0x37,
            extended: true,
            is_win_key: false,
        }),
        _ => None,
    }
}

/// Maps a tracked bit index back to its [`InterceptedKey`] metadata for key-UP release.
#[must_use]
pub const fn intercepted_key_for_vk(vk: u32) -> Option<InterceptedKey> {
    match vk {
        0x5B => Some(InterceptedKey {
            bit: 0,
            scancode: 0x5B,
            extended: true,
            is_win_key: true,
        }),
        0x5C => Some(InterceptedKey {
            bit: 1,
            scancode: 0x5C,
            extended: true,
            is_win_key: true,
        }),
        0x5D => Some(InterceptedKey {
            bit: 2,
            scancode: 0x5D,
            extended: true,
            is_win_key: false,
        }),
        0x09 => Some(InterceptedKey {
            bit: 3,
            scancode: 0x0F,
            extended: false,
            is_win_key: false,
        }),
        0x1B => Some(InterceptedKey {
            bit: 4,
            scancode: 0x01,
            extended: false,
            is_win_key: false,
        }),
        0x20 => Some(InterceptedKey {
            bit: 5,
            scancode: 0x39,
            extended: false,
            is_win_key: false,
        }),
        0x2C => Some(InterceptedKey {
            bit: 6,
            scancode: 0x37,
            extended: true,
            is_win_key: false,
        }),
        _ => None,
    }
}

/// Managed low-level OS keyboard grab hook.
///
/// Only installs a Win32 `WH_KEYBOARD_LL` hook while [`Self::set_active`] is given
/// `Some(hwnd)`, uninstalling cleanly whenever unfocused, ungrabbed, or dropped.
pub struct KeyboardGrabHook {
    rx: mpsc::Receiver<GrabbedKeyEvent>,
    #[cfg(windows)]
    inner: windows_impl::WinHookController,
    #[cfg(not(windows))]
    _wake_ui: Arc<dyn Fn() + Send + Sync>,
}

impl std::fmt::Debug for KeyboardGrabHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyboardGrabHook")
            .field("supported", &Self::is_supported())
            .field("active", &self.is_active())
            .finish()
    }
}

impl KeyboardGrabHook {
    /// Creates an inactive keyboard grab controller.
    pub fn new(wake_ui: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (tx, rx) = mpsc::sync_channel(128);
        #[cfg(windows)]
        {
            Self {
                rx,
                inner: windows_impl::WinHookController::new(tx, wake_ui),
            }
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

    /// Returns `true` on platforms where OS-level system key capture is implemented.
    #[must_use]
    pub const fn is_supported() -> bool {
        cfg!(windows)
    }

    /// Returns `true` when the OS hook is currently installed and active.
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

    /// Activates system key capture for `Some(target_hwnd)` or deactivates it on `None`.
    pub fn set_active(&mut self, target_hwnd: Option<isize>) {
        #[cfg(windows)]
        {
            self.inner.set_active(target_hwnd);
        }
        #[cfg(not(windows))]
        {
            let _ = target_hwnd;
        }
    }

    /// Drains the next captured system key event without blocking.
    pub fn try_recv(&self) -> Option<GrabbedKeyEvent> {
        self.rx.try_recv().ok()
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::sync::atomic::{AtomicIsize, AtomicU8, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::JoinHandle;

    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetForegroundWindow, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT,
        LLKHF_ALTDOWN, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetWindowsHookExW,
        UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN,
        WM_SYSKEYUP,
    };

    use super::{GrabbedKeyEvent, classify_shell_key, intercepted_key_for_vk};

    struct HookDispatch {
        tx: mpsc::SyncSender<GrabbedKeyEvent>,
        wake_ui: Arc<dyn Fn() + Send + Sync>,
    }

    static TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
    static INTERCEPTED_MASK: AtomicU8 = AtomicU8::new(0);
    static DISPATCH: Mutex<Option<HookDispatch>> = Mutex::new(None);

    struct RunningHookThread {
        thread_id: u32,
        join: JoinHandle<()>,
    }

    pub struct WinHookController {
        tx: mpsc::SyncSender<GrabbedKeyEvent>,
        wake_ui: Arc<dyn Fn() + Send + Sync>,
        active_hwnd: Option<isize>,
        thread: Option<RunningHookThread>,
    }

    impl WinHookController {
        pub fn new(
            tx: mpsc::SyncSender<GrabbedKeyEvent>,
            wake_ui: Arc<dyn Fn() + Send + Sync>,
        ) -> Self {
            Self {
                tx,
                wake_ui,
                active_hwnd: None,
                thread: None,
            }
        }

        pub fn is_active(&self) -> bool {
            self.active_hwnd.is_some() && self.thread.is_some()
        }

        pub fn set_active(&mut self, target_hwnd: Option<isize>) {
            let normalized = target_hwnd.filter(|&h| h != 0);
            if self.active_hwnd == normalized {
                return;
            }
            match normalized {
                Some(hwnd) => {
                    if let Ok(mut guard) = DISPATCH.lock() {
                        *guard = Some(HookDispatch {
                            tx: self.tx.clone(),
                            wake_ui: Arc::clone(&self.wake_ui),
                        });
                    }
                    INTERCEPTED_MASK.store(0, Ordering::Release);
                    TARGET_HWND.store(hwnd, Ordering::Release);
                    if self.thread.is_none() {
                        self.thread = spawn_hook_thread();
                    }
                    self.active_hwnd = if self.thread.is_some() {
                        Some(hwnd)
                    } else {
                        TARGET_HWND.store(0, Ordering::Release);
                        None
                    };
                }
                None => {
                    self.stop();
                }
            }
        }

        fn stop(&mut self) {
            TARGET_HWND.store(0, Ordering::Release);
            INTERCEPTED_MASK.store(0, Ordering::Release);
            self.active_hwnd = None;
            if let Some(running) = self.thread.take() {
                // SAFETY: `running.thread_id` belongs to our hook message-loop thread
                // which already initialized its Win32 message queue before reporting its ID.
                let _ =
                    unsafe { PostThreadMessageW(running.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
                let _ = running.join.join();
            }
            if let Ok(mut guard) = DISPATCH.lock() {
                *guard = None;
            }
        }
    }

    impl Drop for WinHookController {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn spawn_hook_thread() -> Option<RunningHookThread> {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Option<u32>>(1);
        let join = std::thread::Builder::new()
            .name("rdptab-kbd-hook".to_owned())
            .spawn(move || {
                // Force creation of this thread's Win32 message queue before signaling ready.
                let mut msg = MSG::default();
                // SAFETY: Standard Win32 message-queue initialization call.
                let _ = unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_NOREMOVE) };

                // SAFETY: Installs a low-level keyboard hook serviced by this thread's message pump.
                let hook =
                    unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) };
                let Ok(hook_handle) = hook else {
                    let _ = ready_tx.send(None);
                    return;
                };

                // SAFETY: `GetCurrentThreadId` is always safe to call.
                let tid = unsafe { GetCurrentThreadId() };
                let _ = ready_tx.send(Some(tid));

                // Pump messages until `WM_QUIT` arrives from `WinHookController::stop`.
                loop {
                    // SAFETY: `msg` is a valid stack `MSG` buffer; returns <= 0 on `WM_QUIT` or error.
                    let ret = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
                    if ret.0 <= 0 {
                        break;
                    }
                }

                // SAFETY: Uninstall the hook created on this thread before exiting.
                let _ = unsafe { UnhookWindowsHookEx(hook_handle) };
            })
            .ok()?;

        if let Ok(Some(thread_id)) = ready_rx.recv() {
            Some(RunningHookThread { thread_id, join })
        } else {
            let _ = join.join();
            None
        }
    }

    unsafe extern "system" fn ll_keyboard_proc(
        code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let target = TARGET_HWND.load(Ordering::Acquire);
        if code == HC_ACTION.cast_signed() && target != 0 && lparam.0 != 0 {
            // SAFETY: `GetForegroundWindow` is safe to call inside a low-level hook.
            let fg = unsafe { GetForegroundWindow() };
            if fg.0 as isize == target {
                // SAFETY: When `code == HC_ACTION`, Windows guarantees `lparam` points to `KBDLLHOOKSTRUCT`.
                let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
                let msg = u32::try_from(wparam.0).unwrap_or(0);
                let is_down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                let is_up = matches!(msg, WM_KEYUP | WM_SYSKEYUP);

                if is_down {
                    // SAFETY: `GetAsyncKeyState` is non-blocking and safe inside `WH_KEYBOARD_LL`.
                    let ctrl_down =
                        (unsafe { GetAsyncKeyState(i32::from(VK_CONTROL.0)) } & (1 << 15)) != 0;
                    let alt_down = (info.flags.0 & LLKHF_ALTDOWN.0) != 0;
                    if let Some(hit) = classify_shell_key(info.vkCode, ctrl_down, alt_down) {
                        INTERCEPTED_MASK.fetch_or(1u8 << hit.bit, Ordering::AcqRel);
                        emit_grabbed_event(GrabbedKeyEvent {
                            scancode: hit.scancode,
                            extended: hit.extended,
                            pressed: true,
                            is_win_key: hit.is_win_key,
                        });
                        return LRESULT(1);
                    }
                } else if is_up && let Some(hit) = intercepted_key_for_vk(info.vkCode) {
                    let mask = 1u8 << hit.bit;
                    if (INTERCEPTED_MASK.fetch_and(!mask, Ordering::AcqRel) & mask) != 0 {
                        emit_grabbed_event(GrabbedKeyEvent {
                            scancode: hit.scancode,
                            extended: hit.extended,
                            pressed: false,
                            is_win_key: hit.is_win_key,
                        });
                        return LRESULT(1);
                    }
                }
            }
        }

        // SAFETY: Forward non-intercepted events cleanly down the hook chain.
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    fn emit_grabbed_event(event: GrabbedKeyEvent) {
        // Non-blocking `try_lock` + `try_send` ensures the Win32 low-level hook
        // never stalls the OS input pipeline under any circumstance.
        if let Ok(guard) = DISPATCH.try_lock()
            && let Some(dispatch) = guard.as_ref()
            && dispatch.tx.try_send(event).is_ok()
        {
            (dispatch.wake_ui)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_key_classifier_captures_win_and_alt_tab_but_never_escape_chords() {
        // Left/Right Win captured when not Ctrl+Alt.
        let lwin = classify_shell_key(0x5B, false, false).unwrap();
        assert_eq!(
            (lwin.scancode, lwin.extended, lwin.is_win_key),
            (0x5B, true, true)
        );

        let rwin = classify_shell_key(0x5C, false, false).unwrap();
        assert_eq!(
            (rwin.scancode, rwin.extended, rwin.is_win_key),
            (0x5C, true, true)
        );

        // Alt+Tab captured, plain Tab NOT captured.
        assert!(classify_shell_key(0x09, false, true).is_some());
        assert!(classify_shell_key(0x09, false, false).is_none());

        // Alt+Space & Ctrl+Esc & PrintScreen captured.
        assert!(classify_shell_key(0x20, false, true).is_some());
        assert!(classify_shell_key(0x1B, true, false).is_some());
        assert!(classify_shell_key(0x2C, false, false).is_some());

        // Ctrl+Alt+* escape chords are NEVER swallowed.
        assert!(classify_shell_key(0x24, true, true).is_none()); // Ctrl+Alt+Home
        assert!(classify_shell_key(0x09, true, true).is_none()); // Ctrl+Alt+Tab
        assert!(classify_shell_key(0x5B, true, true).is_none()); // Ctrl+Alt+Win
        assert!(classify_shell_key(0x1B, true, true).is_none()); // Ctrl+Alt+Esc
    }
}
