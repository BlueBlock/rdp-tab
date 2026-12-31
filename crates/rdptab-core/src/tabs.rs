//! Tab lifecycle state machine, active-tab clipboard/audio ownership policy,
//! and keyboard grab/chord routing.

use serde::{Deserialize, Serialize};

use crate::hosts::{HostEntry, ScaleMode};

/// Unique monotonic identifier for an open RDP tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TabId(pub u64);

/// Connection lifecycle state of a tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TabStatus {
    /// Waiting for the user to supply credentials in the interactive auth prompt.
    AwaitingCredentials,
    /// Waiting for the user to inspect and approve an untrusted or changed TLS certificate.
    AwaitingTlsTrust,
    /// Initial handshake / TLS / `CredSSP` in progress.
    Connecting,
    /// Session is live and receiving desktop updates.
    Live {
        /// Current remote framebuffer width in pixels.
        width: u16,
        /// Current remote framebuffer height in pixels.
        height: u16,
        /// Optional round-trip latency in milliseconds reported by the server.
        rtt_ms: Option<u32>,
    },
    /// Automatic reconnect attempt in progress.
    Reconnecting {
        /// 1-based retry counter.
        attempt: u32,
    },
    /// Cleanly disconnected; tab stays open for 1-click reconnect.
    Disconnected {
        /// Human-readable reason.
        reason: String,
    },
    /// Unrecoverable connection or auth error.
    Failed {
        /// Human-readable error message.
        error: String,
    },
}

/// Multi-tab clipboard arbitration policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardPolicy {
    /// Only the currently focused tab synchronizes with the host clipboard.
    #[default]
    ActiveTabOnly,
    /// Clipboard synchronization disabled globally.
    Disabled,
}

impl ClipboardPolicy {
    /// Toggles between active-tab-only arbitration and globally disabled clipboard sync.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::ActiveTabOnly => Self::Disabled,
            Self::Disabled => Self::ActiveTabOnly,
        }
    }

    /// Concise UI label describing this global clipboard mode.
    pub const fn label(self) -> &'static str {
        match self {
            Self::ActiveTabOnly => "Active Tab",
            Self::Disabled => "Disabled",
        }
    }
}

/// Preferred per-tab clipboard synchronization direction when enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardDirection {
    /// Clipboard data flows in both directions when this tab owns the clipboard.
    #[default]
    Bidirectional,
    /// Local OS clipboard may be pasted into the remote session, while remote updates are ignored.
    LocalToRemote,
    /// Remote copies may be published to the local OS clipboard, while local clipboard stays private.
    RemoteToLocal,
}

impl ClipboardDirection {
    /// Cycles through bidirectional, local-to-remote, and remote-to-local modes.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::Bidirectional => Self::LocalToRemote,
            Self::LocalToRemote => Self::RemoteToLocal,
            Self::RemoteToLocal => Self::Bidirectional,
        }
    }

    /// Compact toolbar badge label for this direction.
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Bidirectional => "Bi",
            Self::LocalToRemote => "->Rem",
            Self::RemoteToLocal => "<-Rem",
        }
    }

    /// Human-readable description for tooltips.
    pub const fn description(self) -> &'static str {
        match self {
            Self::Bidirectional => "Bidirectional (local <-> remote)",
            Self::LocalToRemote => {
                "Local -> Remote only (blocks remote from overwriting local clipboard)"
            }
            Self::RemoteToLocal => {
                "Remote -> Local only (blocks local clipboard from leaking to remote)"
            }
        }
    }
}

/// Effective resolved clipboard synchronization policy enforced on one tab's native bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TabClipboardPolicy {
    /// Neither direction is permitted (background tab, Tab Wall, or clipboard disabled).
    #[default]
    Disabled,
    /// Local OS clipboard may be offered and served to the remote session.
    LocalToRemote,
    /// Remote clipboard offers may be published to the local OS clipboard.
    RemoteToLocal,
    /// Bidirectional clipboard synchronization is permitted.
    Bidirectional,
}

impl TabClipboardPolicy {
    /// Returns `true` when local OS clipboard contents may be sent to the remote session.
    pub const fn allows_local_to_remote(self) -> bool {
        matches!(self, Self::LocalToRemote | Self::Bidirectional)
    }

    /// Returns `true` when remote clipboard offers may be published to the local OS clipboard.
    pub const fn allows_remote_to_local(self) -> bool {
        matches!(self, Self::RemoteToLocal | Self::Bidirectional)
    }
}

/// Multi-tab audio playback policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioPolicy {
    /// Only the currently focused tab plays audio (unless individually muted or kept playing).
    #[default]
    ActiveTabOnly,
    /// Allow unmuted background tabs to play audio simultaneously.
    AllUnmutedTabs,
    /// Mute all tabs globally.
    Muted,
}

impl AudioPolicy {
    /// Cycles through global multi-tab audio arbitration modes.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::ActiveTabOnly => Self::AllUnmutedTabs,
            Self::AllUnmutedTabs => Self::Muted,
            Self::Muted => Self::ActiveTabOnly,
        }
    }

    /// Concise UI label describing this global audio mode.
    pub const fn label(self) -> &'static str {
        match self {
            Self::ActiveTabOnly => "Active Tab",
            Self::AllUnmutedTabs => "All Tabs",
            Self::Muted => "Muted",
        }
    }
}

/// State tracked for a single open RDP tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct TabModel {
    /// Unique tab identifier.
    pub id: TabId,
    /// Host configuration backing this tab.
    pub host: HostEntry,
    /// Live connection status.
    pub status: TabStatus,
    /// Active scaling mode for this tab.
    pub scale_mode: ScaleMode,
    /// Per-tab audio mute toggle.
    pub muted: bool,
    /// Keep this tab's audio playing in the background when `audio_policy == ActiveTabOnly`.
    #[serde(default)]
    pub audio_keep_playing: bool,
    /// Per-tab clipboard enable toggle.
    pub clipboard_enabled: bool,
    /// Per-tab clipboard direction when active and enabled.
    #[serde(default)]
    pub clipboard_direction: ClipboardDirection,
    /// Whether this tab is using an RD Gateway transport.
    pub via_gateway: bool,
}

/// Logical modifier keys for local shortcut resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    /// Control key held.
    pub ctrl: bool,
    /// Alt / Option key held.
    pub alt: bool,
    /// Shift key held.
    pub shift: bool,
}

/// Local chord keys checked before forwarding input to the remote host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyChord {
    /// `Home` key.
    Home,
    /// Left arrow key.
    ArrowLeft,
    /// Right arrow key.
    ArrowRight,
    /// `Tab` key.
    Tab,
    /// `F11` key.
    F11,
    /// `Enter` key.
    Enter,
    /// Letter `G` (Tab Wall toggle).
    KeyG,
    /// Letter `K` (Quick Switcher).
    KeyK,
    /// Comma `,` (`Ctrl+,` Settings).
    Comma,
    /// Number key `1`..=`9`.
    Digit(u8),
}

/// Local UI action triggered by a key chord (instead of forwarding to remote).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChordAction {
    /// Toggle keyboard grab (capture `Alt+Tab` / `Win` for the remote session).
    ToggleKeyboardGrab,
    /// Switch to the previous tab.
    PreviousTab,
    /// Switch to the next tab.
    NextTab,
    /// Jump to 0-based tab index.
    SelectTabIndex(usize),
    /// Toggle the live GPU Tab Wall overview grid.
    ToggleTabWall,
    /// Toggle per-tab borderless fullscreen.
    ToggleFullscreen,
    /// Open the fuzzy Quick Switcher (`Ctrl+K`).
    OpenQuickSwitcher,
    /// Open the Settings modal (`Ctrl+,`).
    OpenSettings,
}

/// Pure-Rust workspace managing open tabs, active focus, keyboard grab, and
/// multi-tab clipboard/audio ownership.
#[derive(Debug, Clone)]
pub struct TabWorkspace {
    next_id: u64,
    tabs: Vec<TabModel>,
    active_tab: Option<TabId>,
    /// Show the live GPU thumbnail grid instead of a single tab.
    pub tab_wall_open: bool,
    /// Whether the active tab is in borderless fullscreen mode.
    pub fullscreen: bool,
    /// Whether system keys (`Alt+Tab`, `Win`) are currently grabbed for the active tab.
    pub keyboard_grabbed: bool,
    /// Global clipboard arbitration policy.
    pub clipboard_policy: ClipboardPolicy,
    /// Global audio arbitration policy.
    pub audio_policy: AudioPolicy,
}

impl Default for TabWorkspace {
    fn default() -> Self {
        Self::new()
    }
}

impl TabWorkspace {
    /// Creates an empty tabbed workspace with sensible multi-tab defaults.
    pub fn new() -> Self {
        Self {
            next_id: 1,
            tabs: Vec::new(),
            active_tab: None,
            tab_wall_open: false,
            fullscreen: false,
            keyboard_grabbed: false,
            clipboard_policy: ClipboardPolicy::ActiveTabOnly,
            audio_policy: AudioPolicy::ActiveTabOnly,
        }
    }

    /// Opens a new tab for `host`, marks it active, and exits Tab Wall view.
    pub fn open_tab(&mut self, host: HostEntry) -> TabId {
        let id = TabId(self.next_id);
        self.next_id += 1;
        let tab = TabModel {
            id,
            scale_mode: host.scale_mode,
            muted: !host.audio,
            audio_keep_playing: false,
            clipboard_enabled: host.clipboard,
            clipboard_direction: ClipboardDirection::Bidirectional,
            via_gateway: host.gateway.is_some(),
            host,
            status: TabStatus::Connecting,
        };
        self.tabs.push(tab);
        self.active_tab = Some(id);
        self.tab_wall_open = false;
        id
    }

    /// Closes a tab and moves focus to an adjacent tab if it was active.
    pub fn close_tab(&mut self, id: TabId) -> Option<TabModel> {
        let idx = self.tabs.iter().position(|t| t.id == id)?;
        let removed = self.tabs.remove(idx);
        if self.active_tab == Some(id) {
            self.active_tab = if self.tabs.is_empty() {
                self.fullscreen = false;
                self.keyboard_grabbed = false;
                None
            } else {
                let next_idx = idx.min(self.tabs.len() - 1);
                Some(self.tabs[next_idx].id)
            };
        }
        Some(removed)
    }

    /// Focuses an existing tab by [`TabId`] and closes Tab Wall overview.
    pub fn activate(&mut self, id: TabId) -> bool {
        if self.tabs.iter().any(|t| t.id == id) {
            self.active_tab = Some(id);
            self.tab_wall_open = false;
            true
        } else {
            false
        }
    }

    /// Cycles active focus forward (`delta > 0`) or backward (`delta < 0`).
    pub fn cycle_tab(&mut self, delta: isize) -> Option<TabId> {
        if self.tabs.is_empty() {
            return None;
        }
        let len = self.tabs.len();
        let cur = self
            .active_tab
            .and_then(|id| self.tabs.iter().position(|t| t.id == id))
            .unwrap_or(0);
        let next = (cur.cast_signed() + delta)
            .rem_euclid(len.cast_signed())
            .cast_unsigned();
        let id = self.tabs[next].id;
        self.active_tab = Some(id);
        self.tab_wall_open = false;
        Some(id)
    }

    /// Returns all open tabs in tab-strip order.
    pub fn tabs(&self) -> &[TabModel] {
        &self.tabs
    }

    /// Returns the currently focused [`TabId`], if any.
    pub fn active_tab_id(&self) -> Option<TabId> {
        self.active_tab
    }

    /// Returns a reference to a tab by [`TabId`].
    pub fn tab(&self, id: TabId) -> Option<&TabModel> {
        self.tabs.iter().find(|t| t.id == id)
    }

    /// Returns the 0-based strip index of `id`, if open.
    pub fn tab_index(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// Returns a mutable reference to a tab by [`TabId`].
    pub fn tab_mut(&mut self, id: TabId) -> Option<&mut TabModel> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Finds an already-open tab matching `host` (preferring an exact non-empty saved host ID,
    /// falling back to canonical endpoint + transport kind).
    pub fn find_tab_for_host(&self, host: &HostEntry) -> Option<TabId> {
        if !host.id.trim().is_empty()
            && let Some(tab) = self.tabs.iter().find(|t| t.host.id == host.id)
        {
            return Some(tab.id);
        }
        let target_endpoint = host.endpoint().to_ascii_lowercase();
        self.tabs
            .iter()
            .find(|t| {
                t.host.endpoint().to_ascii_lowercase() == target_endpoint
                    && t.host.transport == host.transport
            })
            .map(|t| t.id)
    }

    /// Reorders `from_id` into the slot currently occupied by `to_id` in tab-strip order.
    pub fn move_tab(&mut self, from_id: TabId, to_id: TabId) -> bool {
        if from_id == to_id {
            return false;
        }
        let Some(from_idx) = self.tabs.iter().position(|t| t.id == from_id) else {
            return false;
        };
        let Some(to_idx) = self.tabs.iter().position(|t| t.id == to_id) else {
            return false;
        };
        let moved = self.tabs.remove(from_idx);
        self.tabs.insert(to_idx, moved);
        true
    }

    /// Returns the IDs of every tab other than `keep_id` in strip order.
    pub fn other_tab_ids(&self, keep_id: TabId) -> Vec<TabId> {
        self.tabs
            .iter()
            .filter(|t| t.id != keep_id)
            .map(|t| t.id)
            .collect()
    }

    /// Returns the IDs of every tab strictly to the right of `id` in strip order.
    pub fn tab_ids_to_right(&self, id: TabId) -> Vec<TabId> {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return Vec::new();
        };
        self.tabs[idx + 1..].iter().map(|t| t.id).collect()
    }

    /// Returns the count of tabs with an active or in-progress connection.
    pub fn active_session_count(&self) -> usize {
        self.tabs
            .iter()
            .filter(|t| {
                matches!(
                    t.status,
                    TabStatus::Live { .. } | TabStatus::Connecting | TabStatus::Reconnecting { .. }
                )
            })
            .count()
    }

    /// Returns `true` if `id` is currently permitted to synchronize with the local host clipboard.
    pub fn tab_owns_clipboard(&self, id: TabId) -> bool {
        if self.tab_wall_open || self.clipboard_policy == ClipboardPolicy::Disabled {
            return false;
        }
        let Some(tab) = self.tab(id) else {
            return false;
        };
        tab.host.clipboard && tab.clipboard_enabled && self.active_tab == Some(id)
    }

    /// Resolves the effective directional [`TabClipboardPolicy`] for `id`.
    pub fn tab_clipboard_policy(&self, id: TabId) -> TabClipboardPolicy {
        if !self.tab_owns_clipboard(id) {
            return TabClipboardPolicy::Disabled;
        }
        let Some(tab) = self.tab(id) else {
            return TabClipboardPolicy::Disabled;
        };
        match tab.clipboard_direction {
            ClipboardDirection::Bidirectional => TabClipboardPolicy::Bidirectional,
            ClipboardDirection::LocalToRemote => TabClipboardPolicy::LocalToRemote,
            ClipboardDirection::RemoteToLocal => TabClipboardPolicy::RemoteToLocal,
        }
    }

    /// Returns `true` if `id` is currently permitted to output audio.
    pub fn tab_allows_audio(&self, id: TabId) -> bool {
        let Some(tab) = self.tab(id) else {
            return false;
        };
        if tab.muted {
            return false;
        }
        match self.audio_policy {
            AudioPolicy::ActiveTabOnly => {
                tab.audio_keep_playing || (self.active_tab == Some(id) && !self.tab_wall_open)
            }
            AudioPolicy::AllUnmutedTabs => true,
            AudioPolicy::Muted => false,
        }
    }

    /// Resolves whether a key event should be intercepted as a local `RDPTab` chord
    /// rather than forwarded to the remote Windows session.
    ///
    /// Escape chords (`Ctrl+Alt+Home`, `Ctrl+Alt+Left/Right`, `Ctrl+Alt+G`,
    /// `Ctrl+Alt+Enter`, `Ctrl+Alt+1..9`) always remain reachable even when
    /// `keyboard_grabbed` is active so the user can never get trapped inside a tab.
    pub fn resolve_local_chord(&self, mods: Modifiers, key: KeyChord) -> Option<ChordAction> {
        if mods.ctrl && mods.alt && !mods.shift {
            return match key {
                KeyChord::Home => Some(ChordAction::ToggleKeyboardGrab),
                KeyChord::ArrowLeft => Some(ChordAction::PreviousTab),
                KeyChord::ArrowRight => Some(ChordAction::NextTab),
                KeyChord::KeyG => Some(ChordAction::ToggleTabWall),
                KeyChord::KeyK => Some(ChordAction::OpenQuickSwitcher),
                KeyChord::Enter => Some(ChordAction::ToggleFullscreen),
                KeyChord::Digit(d) if (1..=9).contains(&d) => {
                    Some(ChordAction::SelectTabIndex(usize::from(d - 1)))
                }
                _ => None,
            };
        }

        // When keyboard grab is off, also honor standard non-conflicting desktop shortcuts.
        if !self.keyboard_grabbed {
            if mods.ctrl && !mods.alt {
                match (mods.shift, key) {
                    (false, KeyChord::KeyK) => return Some(ChordAction::OpenQuickSwitcher),
                    (false, KeyChord::Comma) => return Some(ChordAction::OpenSettings),
                    (false, KeyChord::Tab) => return Some(ChordAction::NextTab),
                    (true, KeyChord::Tab) => return Some(ChordAction::PreviousTab),
                    _ => {}
                }
            }
            if !mods.ctrl && !mods.alt && !mods.shift && key == KeyChord::F11 {
                return Some(ChordAction::ToggleFullscreen);
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_host(name: &str) -> HostEntry {
        HostEntry::from_quick_connect(name).unwrap()
    }

    #[test]
    fn clipboard_and_audio_follow_active_tab_only() {
        let mut ws = TabWorkspace::new();
        let t1 = ws.open_tab(sample_host("win-01.example.invalid"));
        let t2 = ws.open_tab(sample_host("win-02.example.invalid"));

        assert_eq!(ws.active_tab_id(), Some(t2));
        assert!(!ws.tab_owns_clipboard(t1));
        assert!(ws.tab_owns_clipboard(t2));
        assert!(!ws.tab_allows_audio(t1));
        assert!(ws.tab_allows_audio(t2));

        // Tab Wall suspends clipboard & active-only audio so thumbnails don't interfere.
        ws.tab_wall_open = true;
        assert!(!ws.tab_owns_clipboard(t2));
        assert!(!ws.tab_allows_audio(t2));

        // Explicit per-tab keep-playing override survives backgrounding and Tab Wall,
        // while explicit per-tab mute and global Muted policy always silence the tab.
        ws.tab_mut(t1).unwrap().audio_keep_playing = true;
        assert!(ws.tab_allows_audio(t1));
        assert!(!ws.tab_allows_audio(t2));

        ws.audio_policy = AudioPolicy::AllUnmutedTabs;
        assert!(ws.tab_allows_audio(t1));
        assert!(ws.tab_allows_audio(t2));

        ws.audio_policy = AudioPolicy::Muted;
        assert!(!ws.tab_allows_audio(t1));
        assert!(!ws.tab_allows_audio(t2));

        ws.audio_policy = AudioPolicy::ActiveTabOnly;
        ws.tab_mut(t1).unwrap().muted = true;
        assert!(!ws.tab_allows_audio(t1));
    }

    #[test]
    fn audio_policy_cycles_through_all_modes() {
        assert_eq!(
            AudioPolicy::ActiveTabOnly.cycle(),
            AudioPolicy::AllUnmutedTabs
        );
        assert_eq!(AudioPolicy::AllUnmutedTabs.cycle(), AudioPolicy::Muted);
        assert_eq!(AudioPolicy::Muted.cycle(), AudioPolicy::ActiveTabOnly);
    }

    #[test]
    fn clipboard_policy_and_direction_gate_inactive_and_disabled_tabs() {
        let mut ws = TabWorkspace::new();
        let t1 = ws.open_tab(sample_host("win-01.example.invalid"));
        let t2 = ws.open_tab(sample_host("win-02.example.invalid"));

        assert_eq!(ws.tab_clipboard_policy(t1), TabClipboardPolicy::Disabled);
        assert_eq!(
            ws.tab_clipboard_policy(t2),
            TabClipboardPolicy::Bidirectional
        );

        ws.tab_mut(t2).unwrap().clipboard_direction = ClipboardDirection::LocalToRemote;
        assert_eq!(
            ws.tab_clipboard_policy(t2),
            TabClipboardPolicy::LocalToRemote
        );
        assert!(ws.tab_clipboard_policy(t2).allows_local_to_remote());
        assert!(!ws.tab_clipboard_policy(t2).allows_remote_to_local());

        // Switching to t1 immediately disables t2 and enables t1.
        assert!(ws.activate(t1));
        assert_eq!(
            ws.tab_clipboard_policy(t1),
            TabClipboardPolicy::Bidirectional
        );
        assert_eq!(ws.tab_clipboard_policy(t2), TabClipboardPolicy::Disabled);

        // Global disable gates all tabs.
        ws.clipboard_policy = ws.clipboard_policy.cycle();
        assert_eq!(ws.clipboard_policy, ClipboardPolicy::Disabled);
        assert_eq!(ws.tab_clipboard_policy(t1), TabClipboardPolicy::Disabled);
        assert_eq!(ws.clipboard_policy.cycle(), ClipboardPolicy::ActiveTabOnly);

        // Per-tab toggle disables only that tab.
        ws.clipboard_policy = ClipboardPolicy::ActiveTabOnly;
        ws.tab_mut(t1).unwrap().clipboard_enabled = false;
        assert_eq!(ws.tab_clipboard_policy(t1), TabClipboardPolicy::Disabled);
    }

    #[test]
    fn escape_chords_work_even_when_keyboard_is_grabbed() {
        let mut ws = TabWorkspace::new();
        ws.keyboard_grabbed = true;
        let ctrl_alt = Modifiers {
            ctrl: true,
            alt: true,
            shift: false,
        };
        let ctrl_only = Modifiers {
            ctrl: true,
            alt: false,
            shift: false,
        };

        assert_eq!(
            ws.resolve_local_chord(ctrl_alt, KeyChord::Home),
            Some(ChordAction::ToggleKeyboardGrab)
        );
        assert_eq!(
            ws.resolve_local_chord(ctrl_alt, KeyChord::ArrowRight),
            Some(ChordAction::NextTab)
        );
        // Ctrl+K is forwarded to remote when grabbed (e.g. VS Code / browser inside RDP).
        assert_eq!(ws.resolve_local_chord(ctrl_only, KeyChord::KeyK), None);

        ws.keyboard_grabbed = false;
        assert_eq!(
            ws.resolve_local_chord(ctrl_only, KeyChord::KeyK),
            Some(ChordAction::OpenQuickSwitcher)
        );
    }

    #[test]
    fn cycle_and_close_preserve_valid_focus() {
        let mut ws = TabWorkspace::new();
        let t1 = ws.open_tab(sample_host("h1.example.invalid"));
        let t2 = ws.open_tab(sample_host("h2.example.invalid"));
        let t3 = ws.open_tab(sample_host("h3.example.invalid"));

        assert_eq!(ws.cycle_tab(1), Some(t1));
        assert_eq!(ws.cycle_tab(-1), Some(t3));
        ws.close_tab(t3);
        assert_eq!(ws.active_tab_id(), Some(t2));
    }

    #[test]
    fn find_reorder_and_bulk_tab_queries_work() {
        let mut ws = TabWorkspace::new();
        let h1 = sample_host("h1.example.invalid");
        let h2 = sample_host("h2.example.invalid");
        let h3 = sample_host("h3.example.invalid");
        let t1 = ws.open_tab(h1.clone());
        let t2 = ws.open_tab(h2);
        let t3 = ws.open_tab(h3);

        assert_eq!(ws.find_tab_for_host(&h1), Some(t1));
        assert_eq!(ws.active_session_count(), 3);
        assert_eq!(ws.tab_ids_to_right(t1), vec![t2, t3]);
        assert_eq!(ws.other_tab_ids(t2), vec![t1, t3]);

        assert!(ws.move_tab(t3, t1));
        let ids: Vec<TabId> = ws.tabs().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![t3, t1, t2]);
        assert!(!ws.move_tab(t1, t1));
    }
}
