//! Main-thread native OS clipboard bridge and multi-tab active-tab arbitration.
//!
//! Wraps `ironrdp-cliprdr-native`'s per-platform bridges (`WinClipboard`,
//! `LinuxClipboard`, `MacClipboard`) with [`ClipboardSyncPolicy`] gating so
//! background tabs never contend on `OpenClipboard` or overwrite the local OS
//! clipboard, and switching from Tab A (owning remote data on the OS clipboard)
//! to Tab B never leaks Tab A's remote clipboard into Tab B.

use std::collections::VecDeque;
use std::fmt;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex};

use ironrdp_client::rdp::RdpInputSender;
use ironrdp_cliprdr::backend::{ClipboardMessage, ClipboardMessageProxy, CliprdrBackendFactory};
pub use ironrdp_cliprdr_native::ClipboardSyncPolicy;
use rdptab_core::TabClipboardPolicy;
use thiserror::Error;
use tracing::debug;

const MAX_PENDING_CLIPBOARD_MESSAGES: usize = 64;

/// Converts `rdptab-core`'s pure-Rust [`TabClipboardPolicy`] into `ironrdp-cliprdr-native`'s
/// [`ClipboardSyncPolicy`].
pub const fn to_native_sync_policy(policy: TabClipboardPolicy) -> ClipboardSyncPolicy {
    match policy {
        TabClipboardPolicy::Disabled => ClipboardSyncPolicy::Disabled,
        TabClipboardPolicy::LocalToRemote => ClipboardSyncPolicy::LocalToRemote,
        TabClipboardPolicy::RemoteToLocal => ClipboardSyncPolicy::RemoteToLocal,
        TabClipboardPolicy::Bidirectional => ClipboardSyncPolicy::Bidirectional,
    }
}

/// Failure encountered while initializing the native OS clipboard bridge on the GUI thread.
#[derive(Debug, Error)]
pub enum ClipboardInitError {
    /// Native OS clipboard API returned an error (for example, headless display or denied access).
    #[error("native OS clipboard initialization failed: {0}")]
    Os(String),
}

/// Thread-safe proxy slot allowing a main-thread [`TabClipboard`] to be created before
/// `RdpClient::new()` produces its [`RdpInputSender`], and cleanly detached on session close.
#[derive(Clone, Default)]
pub struct ClipboardProxySlot {
    inner: Arc<Mutex<ProxySlotState>>,
}

#[derive(Default)]
enum ProxySlotState {
    #[default]
    PendingEmpty,
    Pending(VecDeque<ClipboardMessage>),
    Attached(RdpInputSender),
    Closed,
}

impl fmt::Debug for ClipboardProxySlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipboardProxySlot").finish_non_exhaustive()
    }
}

impl ClipboardProxySlot {
    /// Attaches the live `IronRDP` [`RdpInputSender`] and flushes any early messages in order.
    pub(crate) fn attach(&self, sender: &RdpInputSender) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let queued = match std::mem::replace(&mut *guard, ProxySlotState::Attached(sender.clone()))
        {
            ProxySlotState::Pending(q) => Some(q),
            ProxySlotState::Closed => {
                // Already closed before attach; stay closed so no late messages enqueue.
                *guard = ProxySlotState::Closed;
                return;
            }
            ProxySlotState::PendingEmpty | ProxySlotState::Attached(_) => None,
        };
        drop(guard);

        if let Some(messages) = queued {
            for msg in messages {
                if sender.send_clipboard(msg).is_err() {
                    break;
                }
            }
        }
    }

    /// Marks the proxy closed so subsequent OS clipboard callbacks drop silently.
    pub fn close(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = ProxySlotState::Closed;
    }
}

impl ClipboardMessageProxy for ClipboardProxySlot {
    fn send_clipboard_message(&self, message: ClipboardMessage) {
        let sender = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match &mut *guard {
                ProxySlotState::Attached(tx) => Some(tx.clone()),
                ProxySlotState::Closed => None,
                ProxySlotState::PendingEmpty => {
                    let mut q = VecDeque::with_capacity(4);
                    q.push_back(message);
                    *guard = ProxySlotState::Pending(q);
                    return;
                }
                ProxySlotState::Pending(q) => {
                    if q.len() >= MAX_PENDING_CLIPBOARD_MESSAGES {
                        q.pop_front();
                    }
                    q.push_back(message);
                    return;
                }
            }
        };

        if let Some(tx) = sender
            && tx.send_clipboard(message).is_err()
        {
            debug!("Dropping clipboard message after RDP session channel closed");
        }
    }
}

/// Sendable attachment passed into [`crate::SessionConnectConfig`] to bind a main-thread
/// [`TabClipboard`] to a live `IronRDP` session.
pub struct ClipboardAttachment {
    factory: Box<dyn CliprdrBackendFactory + Send>,
    proxy_slot: Option<ClipboardProxySlot>,
}

impl fmt::Debug for ClipboardAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipboardAttachment")
            .field("has_proxy_slot", &self.proxy_slot.is_some())
            .finish_non_exhaustive()
    }
}

impl ClipboardAttachment {
    /// Wraps a raw [`CliprdrBackendFactory`] without a deferred proxy slot (primarily for tests).
    pub fn from_factory(factory: Box<dyn CliprdrBackendFactory + Send>) -> Self {
        Self {
            factory,
            proxy_slot: None,
        }
    }

    /// Binds the deferred proxy slot to `input_sender` and returns the backend factory + slot.
    pub(crate) fn bind_and_into_parts(
        self,
        input_sender: &RdpInputSender,
    ) -> (
        Box<dyn CliprdrBackendFactory + Send>,
        Option<ClipboardProxySlot>,
    ) {
        if let Some(slot) = &self.proxy_slot {
            slot.attach(input_sender);
        }
        (self.factory, self.proxy_slot)
    }
}

/// Platform-neutral interface over a per-tab native clipboard bridge, enabling deterministic
/// unit tests of the 3-phase multi-tab arbitration algorithm without touching the real OS clipboard.
pub trait ClipboardBridge {
    /// Updates the allowed synchronization directions for this tab.
    fn set_sync_policy(&mut self, policy: ClipboardSyncPolicy);

    /// Returns the currently active synchronization policy on this tab.
    fn sync_policy(&self) -> ClipboardSyncPolicy;

    /// Returns `true` when the local OS clipboard currently holds remote data owned by this tab.
    fn owns_os_clipboard(&self) -> bool;

    /// Announces current local OS clipboard contents to the remote session immediately
    /// (bypassing foreground focus suppression when local-to-remote is permitted).
    fn sync_local_clipboard(&mut self);
}

/// Main-thread owner of one tab's native OS clipboard bridge (`WinClipboard` on Windows,
/// `LinuxClipboard` on Linux, `MacClipboard` on macOS).
///
/// Must be created, arbitrated, and dropped on the GUI event-loop thread (STA on Windows,
/// main thread on macOS).
pub struct TabClipboard {
    proxy_slot: ClipboardProxySlot,
    inner: PlatformClipboard,
    /// Enforces main-thread ownership (`!Send` / `!Sync`) consistently across all OS targets.
    _not_send: PhantomData<*const ()>,
}

enum PlatformClipboard {
    #[cfg(windows)]
    Windows(ironrdp_cliprdr_native::WinClipboard),
    #[cfg(target_os = "linux")]
    Linux(ironrdp_cliprdr_native::LinuxClipboard),
    #[cfg(target_os = "macos")]
    Mac(ironrdp_cliprdr_native::MacClipboard),
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    Stub { policy: ClipboardSyncPolicy },
}

impl fmt::Debug for TabClipboard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TabClipboard")
            .field("policy", &self.sync_policy())
            .finish_non_exhaustive()
    }
}

impl Drop for TabClipboard {
    fn drop(&mut self) {
        self.proxy_slot.close();
    }
}

impl TabClipboard {
    /// Creates a new native OS clipboard bridge on the current GUI thread pre-configured with
    /// `initial_policy`, returning both the main-thread owner and the sendable session attachment.
    pub fn new(
        initial_policy: TabClipboardPolicy,
    ) -> Result<(Self, ClipboardAttachment), ClipboardInitError> {
        let native_policy = to_native_sync_policy(initial_policy);
        let proxy_slot = ClipboardProxySlot::default();

        #[cfg(windows)]
        let (inner, factory) = {
            let win_cb =
                ironrdp_cliprdr_native::WinClipboard::with_file_transfer(proxy_slot.clone(), true)
                    .map_err(|err| ClipboardInitError::Os(err.to_string()))?;
            // Apply initial policy immediately so background or disabled tabs never open
            // the OS clipboard during connection setup.
            win_cb.set_sync_policy(native_policy);
            // Active-tab arbitration guarantees at most one tab allows local-to-remote at a
            // time, so local copies while RDPTab is foreground (e.g. password managers or UI
            // copy buttons) can safely sync immediately to the active remote tab.
            win_cb.set_announce_while_active(true);
            let factory = win_cb.backend_factory();
            (PlatformClipboard::Windows(win_cb), factory)
        };

        #[cfg(target_os = "linux")]
        let (inner, factory) = {
            let linux_cb = ironrdp_cliprdr_native::LinuxClipboard::new(proxy_slot.clone())
                .map_err(|err| ClipboardInitError::Os(err.to_string()))?;
            linux_cb.set_sync_policy(native_policy);
            let factory = linux_cb.backend_factory();
            (PlatformClipboard::Linux(linux_cb), factory)
        };

        #[cfg(target_os = "macos")]
        let (inner, factory) = {
            let mut mac_cb = ironrdp_cliprdr_native::MacClipboard::new(proxy_slot.clone())
                .map_err(|err| ClipboardInitError::Os(err.to_string()))?;
            mac_cb.set_sync_policy(native_policy);
            let factory = mac_cb.backend_factory();
            (PlatformClipboard::Mac(mac_cb), factory)
        };

        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        let (inner, factory) = {
            let stub = ironrdp_cliprdr_native::StubClipboard::new();
            let factory = stub.backend_factory();
            (
                PlatformClipboard::Stub {
                    policy: native_policy,
                },
                factory,
            )
        };

        let owner = Self {
            proxy_slot: proxy_slot.clone(),
            inner,
            _not_send: PhantomData,
        };
        let attachment = ClipboardAttachment {
            factory,
            proxy_slot: Some(proxy_slot),
        };
        Ok((owner, attachment))
    }

    /// Drives pasteboard polling on macOS (`NSPasteboard` has no push notification API).
    /// Zero-cost no-op on Windows and Linux.
    pub fn poll(&mut self) {
        #[cfg(target_os = "macos")]
        {
            let PlatformClipboard::Mac(cb) = &mut self.inner;
            cb.poll();
        }
    }

    /// Detaches the underlying `CLIPRDR` message proxy so no further messages are sent.
    pub fn detach(&self) {
        self.proxy_slot.close();
    }
}

impl ClipboardBridge for TabClipboard {
    fn set_sync_policy(&mut self, policy: ClipboardSyncPolicy) {
        match &mut self.inner {
            #[cfg(windows)]
            PlatformClipboard::Windows(cb) => cb.set_sync_policy(policy),
            #[cfg(target_os = "linux")]
            PlatformClipboard::Linux(cb) => cb.set_sync_policy(policy),
            #[cfg(target_os = "macos")]
            PlatformClipboard::Mac(cb) => cb.set_sync_policy(policy),
            #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
            PlatformClipboard::Stub { policy: current } => *current = policy,
        }
    }

    fn sync_policy(&self) -> ClipboardSyncPolicy {
        match &self.inner {
            #[cfg(windows)]
            PlatformClipboard::Windows(cb) => cb.sync_policy(),
            #[cfg(target_os = "linux")]
            PlatformClipboard::Linux(cb) => cb.sync_policy(),
            #[cfg(target_os = "macos")]
            PlatformClipboard::Mac(cb) => cb.sync_policy(),
            #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
            PlatformClipboard::Stub { policy } => *policy,
        }
    }

    fn owns_os_clipboard(&self) -> bool {
        match &self.inner {
            #[cfg(windows)]
            PlatformClipboard::Windows(cb) => cb.owns_os_clipboard(),
            #[cfg(target_os = "linux")]
            PlatformClipboard::Linux(cb) => cb.owns_os_clipboard(),
            #[cfg(target_os = "macos")]
            PlatformClipboard::Mac(cb) => cb.owns_os_clipboard(),
            #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
            PlatformClipboard::Stub { .. } => false,
        }
    }

    fn sync_local_clipboard(&mut self) {
        match &mut self.inner {
            #[cfg(windows)]
            PlatformClipboard::Windows(cb) => cb.sync_local_clipboard(),
            #[cfg(target_os = "linux")]
            PlatformClipboard::Linux(cb) => cb.sync_local_clipboard(),
            #[cfg(target_os = "macos")]
            PlatformClipboard::Mac(cb) => cb.sync_local_clipboard(),
            #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
            PlatformClipboard::Stub { .. } => {}
        }
    }
}

/// Applies multi-tab clipboard arbitration across all open tab bridges in three strict phases:
///
/// 1. **Downgrade / disable first:** Any tab losing permissions (or becoming [`ClipboardSyncPolicy::Disabled`])
///    is updated first so two tabs never overlap as active clipboard owners.
/// 2. **Enable / upgrade:** Newly active or upgraded tabs receive their desired [`ClipboardSyncPolicy`].
/// 3. **Anti-leak local push:** If a tab newly gained `local_to_remote` permission, check
///    [`ClipboardBridge::owns_os_clipboard`] across **every** open tab (including disabled
///    background tabs). Only call [`ClipboardBridge::sync_local_clipboard`] when **no** tab
///    currently owns the local OS clipboard, preventing Remote A's clipboard data from leaking
///    into Remote B upon switching tabs.
///
/// Returns the number of tabs that triggered an immediate `sync_local_clipboard()` push.
pub fn arbitrate_tab_clipboards<B: ClipboardBridge>(
    entries: &mut [(ClipboardSyncPolicy, &mut B)],
) -> usize {
    let prev_l2r: Vec<bool> = entries
        .iter()
        .map(|(_, bridge)| bridge.sync_policy().allows_local_to_remote())
        .collect();

    // If another tab currently owns the local OS clipboard, strip `local_to_remote` from
    // any non-owner tab so fresh `CLIPRDR` handshakes (`RemoteRequestsFormatList`) and
    // auto-reconnects cannot read another remote session's data off the local OS clipboard.
    let os_owner_idx = entries
        .iter()
        .position(|(_, bridge)| bridge.owns_os_clipboard());

    let effective_policies: Vec<ClipboardSyncPolicy> = entries
        .iter()
        .enumerate()
        .map(|(idx, (desired, _))| {
            if os_owner_idx.is_some_and(|owner| owner != idx) {
                strip_local_to_remote(*desired)
            } else {
                *desired
            }
        })
        .collect();

    // Phase 1: Disable / narrow permissions first so no two tabs ever overlap.
    for (idx, (_, bridge)) in entries.iter_mut().enumerate() {
        let current = bridge.sync_policy();
        let effective = effective_policies[idx];
        let narrows_l2r = current.allows_local_to_remote() && !effective.allows_local_to_remote();
        let narrows_r2l = current.allows_remote_to_local() && !effective.allows_remote_to_local();
        if (effective == ClipboardSyncPolicy::Disabled || narrows_l2r || narrows_r2l)
            && current != effective
        {
            bridge.set_sync_policy(effective);
        }
    }

    // Phase 2: Apply remaining upgrades/enables and detect tabs newly gaining local-to-remote.
    let mut newly_l2r_indices = Vec::new();
    for (idx, (_, bridge)) in entries.iter_mut().enumerate() {
        let effective = effective_policies[idx];
        if bridge.sync_policy() != effective {
            bridge.set_sync_policy(effective);
        }
        if !prev_l2r[idx] && effective.allows_local_to_remote() {
            newly_l2r_indices.push(idx);
        }
    }

    if newly_l2r_indices.is_empty() {
        return 0;
    }

    // Phase 3: Push local OS clipboard to newly activated tab ONLY when no tab owns OS clipboard.
    let any_tab_owns_os = entries.iter().any(|(_, bridge)| bridge.owns_os_clipboard());
    if any_tab_owns_os {
        debug!("Skipping local clipboard push on tab switch because another tab owns OS clipboard");
        return 0;
    }

    let mut pushed = 0usize;
    for idx in newly_l2r_indices {
        entries[idx].1.sync_local_clipboard();
        pushed += 1;
    }
    pushed
}

const fn strip_local_to_remote(policy: ClipboardSyncPolicy) -> ClipboardSyncPolicy {
    match policy {
        ClipboardSyncPolicy::Bidirectional | ClipboardSyncPolicy::RemoteToLocal => {
            ClipboardSyncPolicy::RemoteToLocal
        }
        ClipboardSyncPolicy::LocalToRemote | ClipboardSyncPolicy::Disabled => {
            ClipboardSyncPolicy::Disabled
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct MockBridge {
        name: &'static str,
        policy: ClipboardSyncPolicy,
        owns_os: bool,
        sync_calls: usize,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl MockBridge {
        fn new(
            name: &'static str,
            policy: ClipboardSyncPolicy,
            owns_os: bool,
            log: Arc<Mutex<Vec<String>>>,
        ) -> Self {
            Self {
                name,
                policy,
                owns_os,
                sync_calls: 0,
                log,
            }
        }
    }

    impl ClipboardBridge for MockBridge {
        fn set_sync_policy(&mut self, policy: ClipboardSyncPolicy) {
            self.policy = policy;
            self.log
                .lock()
                .unwrap()
                .push(format!("{}:policy={policy:?}", self.name));
        }

        fn sync_policy(&self) -> ClipboardSyncPolicy {
            self.policy
        }

        fn owns_os_clipboard(&self) -> bool {
            self.owns_os
        }

        fn sync_local_clipboard(&mut self) {
            self.sync_calls += 1;
            self.log
                .lock()
                .unwrap()
                .push(format!("{}:sync_local", self.name));
        }
    }

    #[test]
    fn switching_tabs_disables_old_before_enabling_new_and_pushes_local_clipboard() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut tab_a = MockBridge::new(
            "A",
            ClipboardSyncPolicy::Bidirectional,
            false,
            Arc::clone(&log),
        );
        let mut tab_b =
            MockBridge::new("B", ClipboardSyncPolicy::Disabled, false, Arc::clone(&log));

        // Switch active focus from A -> B while local Notepad owns the OS clipboard.
        let pushed = arbitrate_tab_clipboards(&mut [
            (ClipboardSyncPolicy::Disabled, &mut tab_a),
            (ClipboardSyncPolicy::Bidirectional, &mut tab_b),
        ]);

        assert_eq!(pushed, 1);
        assert_eq!(tab_a.policy, ClipboardSyncPolicy::Disabled);
        assert_eq!(tab_b.policy, ClipboardSyncPolicy::Bidirectional);
        assert_eq!(tab_a.sync_calls, 0);
        assert_eq!(tab_b.sync_calls, 1);

        let events = log.lock().unwrap().clone();
        assert_eq!(
            events,
            vec![
                "A:policy=Disabled",
                "B:policy=Bidirectional",
                "B:sync_local",
            ]
        );
    }

    #[test]
    fn switching_tabs_blocks_remote_a_to_remote_b_leak_when_tab_a_owns_os_clipboard() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut tab_a = MockBridge::new(
            "A",
            ClipboardSyncPolicy::Bidirectional,
            true,
            Arc::clone(&log),
        );
        let mut tab_b =
            MockBridge::new("B", ClipboardSyncPolicy::Disabled, false, Arc::clone(&log));

        // Remote A copied onto the local OS clipboard (`tab_a.owns_os == true`).
        // Switching to Tab B disables A, constrains B to `RemoteToLocal` while A owns the OS
        // clipboard (so even a fresh handshake or auto-reconnect cannot read A's remote data),
        // and MUST NOT push A's remote data to B.
        let pushed = arbitrate_tab_clipboards(&mut [
            (ClipboardSyncPolicy::Disabled, &mut tab_a),
            (ClipboardSyncPolicy::Bidirectional, &mut tab_b),
        ]);

        assert_eq!(pushed, 0);
        assert_eq!(tab_a.policy, ClipboardSyncPolicy::Disabled);
        assert_eq!(tab_b.policy, ClipboardSyncPolicy::RemoteToLocal);
        assert_eq!(tab_b.sync_calls, 0);

        // Once a local app (e.g. Notepad) replaces the OS clipboard (`tab_a.owns_os == false`),
        // re-arbitrating upgrades Tab B to `Bidirectional` and pushes the new local clipboard.
        tab_a.owns_os = false;
        let pushed_after_local_copy = arbitrate_tab_clipboards(&mut [
            (ClipboardSyncPolicy::Disabled, &mut tab_a),
            (ClipboardSyncPolicy::Bidirectional, &mut tab_b),
        ]);
        assert_eq!(pushed_after_local_copy, 1);
        assert_eq!(tab_b.policy, ClipboardSyncPolicy::Bidirectional);
        assert_eq!(tab_b.sync_calls, 1);
    }

    #[test]
    fn directional_upgrade_from_remote_to_local_triggers_local_push_when_safe() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut tab_a = MockBridge::new(
            "A",
            ClipboardSyncPolicy::RemoteToLocal,
            false,
            Arc::clone(&log),
        );

        let pushed =
            arbitrate_tab_clipboards(&mut [(ClipboardSyncPolicy::LocalToRemote, &mut tab_a)]);
        assert_eq!(pushed, 1);
        assert_eq!(tab_a.policy, ClipboardSyncPolicy::LocalToRemote);
        assert_eq!(tab_a.sync_calls, 1);

        // Idempotent re-arbitration does NOT re-push redundantly.
        let pushed_again =
            arbitrate_tab_clipboards(&mut [(ClipboardSyncPolicy::LocalToRemote, &mut tab_a)]);
        assert_eq!(pushed_again, 0);
        assert_eq!(tab_a.sync_calls, 1);
    }

    #[test]
    fn tab_clipboard_policy_mapping_covers_all_variants() {
        assert_eq!(
            to_native_sync_policy(TabClipboardPolicy::Disabled),
            ClipboardSyncPolicy::Disabled
        );
        assert_eq!(
            to_native_sync_policy(TabClipboardPolicy::LocalToRemote),
            ClipboardSyncPolicy::LocalToRemote
        );
        assert_eq!(
            to_native_sync_policy(TabClipboardPolicy::RemoteToLocal),
            ClipboardSyncPolicy::RemoteToLocal
        );
        assert_eq!(
            to_native_sync_policy(TabClipboardPolicy::Bidirectional),
            ClipboardSyncPolicy::Bidirectional
        );
    }

    #[cfg(windows)]
    #[test]
    fn real_win_clipboard_pair_supports_independent_gating_without_touching_os_clipboard() {
        let (mut cb_a, _att_a) = TabClipboard::new(TabClipboardPolicy::Bidirectional).unwrap();
        let (mut cb_b, _att_b) = TabClipboard::new(TabClipboardPolicy::Disabled).unwrap();

        assert_eq!(cb_a.sync_policy(), ClipboardSyncPolicy::Bidirectional);
        assert_eq!(cb_b.sync_policy(), ClipboardSyncPolicy::Disabled);
        assert!(!cb_a.owns_os_clipboard());
        assert!(!cb_b.owns_os_clipboard());

        // Switching A -> B cleanly gates A before enabling B.
        let pushed = arbitrate_tab_clipboards(&mut [
            (ClipboardSyncPolicy::Disabled, &mut cb_a),
            (ClipboardSyncPolicy::LocalToRemote, &mut cb_b),
        ]);
        assert_eq!(pushed, 1);
        assert_eq!(cb_a.sync_policy(), ClipboardSyncPolicy::Disabled);
        assert_eq!(cb_b.sync_policy(), ClipboardSyncPolicy::LocalToRemote);
    }
}
