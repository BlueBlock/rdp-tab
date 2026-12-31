//! Pure-Rust persistent window placement (`window_state.toml`) with
//! multi-monitor visibility validation and atomic disk persistence.

use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::hosts::{HostEntry, HostLibrary, ScaleMode};
use crate::tabs::{AudioPolicy, ClipboardDirection, ClipboardPolicy};

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Minimum restored inner window width in physical pixels.
pub const MIN_WINDOW_WIDTH: u32 = 640;
/// Minimum restored inner window height in physical pixels.
pub const MIN_WINDOW_HEIGHT: u32 = 420;
/// Minimum horizontal overlap required between a restored titlebar and an attached monitor.
const MIN_VISIBLE_TITLEBAR_WIDTH: i64 = 80;
/// Minimum vertical overlap required between a restored titlebar and an attached monitor.
const MIN_VISIBLE_TITLEBAR_HEIGHT: i64 = 24;
/// Titlebar strip height inspected for monitor visibility checks.
const TITLEBAR_CHECK_HEIGHT: i64 = 48;

const fn default_true() -> bool {
    true
}

/// Physical-pixel monitor bounds in virtual desktop coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    /// Left edge X coordinate (may be negative on monitors left of primary).
    pub x: i32,
    /// Top edge Y coordinate (may be negative on monitors above primary).
    pub y: i32,
    /// Monitor width in physical pixels.
    pub width: u32,
    /// Monitor height in physical pixels.
    pub height: u32,
}

impl MonitorRect {
    fn intersects_titlebar(self, wx: i32, wy: i32, ww: u32) -> bool {
        let ml = i64::from(self.x);
        let mt = i64::from(self.y);
        let mr = ml + i64::from(self.width);
        let mb = mt + i64::from(self.height);

        let wl = i64::from(wx);
        let wt = i64::from(wy);
        let wr = wl + i64::from(ww);
        let wb = wt + TITLEBAR_CHECK_HEIGHT;

        let overlap_w = (wr.min(mr) - wl.max(ml)).max(0);
        let overlap_h = (wb.min(mb) - wt.max(mt)).max(0);
        overlap_w >= MIN_VISIBLE_TITLEBAR_WIDTH && overlap_h >= MIN_VISIBLE_TITLEBAR_HEIGHT
    }
}

/// Minimum sidebar width in logical points.
pub const MIN_SIDEBAR_WIDTH: u32 = 200;
/// Default sidebar width in logical points.
pub const DEFAULT_SIDEBAR_WIDTH: u32 = 256;
/// Maximum sidebar width in logical points.
pub const MAX_SIDEBAR_WIDTH: u32 = 440;
/// Maximum number of recent quick-connect targets retained.
pub const MAX_RECENT_QUICK_CONNECTS: usize = 10;
/// Maximum number of previously opened session tabs persisted for startup restore.
pub const MAX_SAVED_SESSION_TABS: usize = 24;

const fn default_auto_reconnect_attempts() -> u32 {
    3
}

/// Sanitized snapshot of one open RDP tab persisted for optional startup restore.
///
/// Stores only a saved `hosts.toml` ID reference (or sanitized ad-hoc `HostEntry`
/// metadata) plus per-tab display/audio/clipboard preferences — never passwords.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSessionTab {
    /// Reference to a saved host in `hosts.toml` when the tab came from the library.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    /// Fallback sanitized host metadata (used for ad-hoc Quick Connect or `.rdp` tabs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<HostEntry>,
    /// Per-tab display scaling mode.
    #[serde(default)]
    pub scale_mode: ScaleMode,
    /// Per-tab audio mute flag.
    #[serde(default)]
    pub muted: bool,
    /// Per-tab background audio override.
    #[serde(default)]
    pub audio_keep_playing: bool,
    /// Per-tab clipboard enable flag.
    #[serde(default = "default_true")]
    pub clipboard_enabled: bool,
    /// Per-tab clipboard sync direction.
    #[serde(default)]
    pub clipboard_direction: ClipboardDirection,
}

impl SavedSessionTab {
    /// Resolves the live [`HostEntry`] for this saved tab, preferring the latest
    /// definition in `library` when `host_id` matches so host edits propagate cleanly.
    #[must_use]
    pub fn resolve_host(&self, library: &HostLibrary) -> Option<HostEntry> {
        if let Some(id) = self.host_id.as_deref().filter(|s| !s.trim().is_empty())
            && let Some(entry) = library.host_by_id(id)
        {
            return Some(entry.clone());
        }
        self.host.clone()
    }
}

/// Persisted GUI window geometry, user preferences, and session-restore state (`window_state.toml`).
///
/// Coordinates and dimensions are stored in physical virtual-desktop pixels so
/// mixed-DPI multi-monitor setups restore cleanly without scaling drift.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowPlacement {
    /// Schema version (currently `1`).
    #[serde(default = "default_version")]
    pub version: u32,
    /// Last non-maximized outer top-left X coordinate in physical pixels.
    pub x: Option<i32>,
    /// Last non-maximized outer top-left Y coordinate in physical pixels.
    pub y: Option<i32>,
    /// Last non-maximized inner width in physical pixels.
    pub width: u32,
    /// Last non-maximized inner height in physical pixels.
    pub height: u32,
    /// Whether the window was maximized when last saved.
    #[serde(default)]
    pub maximized: bool,
    /// Whether the collapsible host sidebar was open.
    #[serde(default = "default_true")]
    pub sidebar_open: bool,
    /// Persisted resizable sidebar width in logical points (`200..=440`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<u32>,
    /// Whether dark mode is active (defaults to `true` across all platforms).
    #[serde(default = "default_true")]
    pub dark_mode: bool,
    /// Prompt before closing the window when live RDP sessions are active (default `true`).
    #[serde(default = "default_true")]
    pub confirm_close_live_tabs: bool,
    /// Reopen previously open RDP session tabs when `RDPTab` starts (default `true`).
    #[serde(default = "default_true")]
    pub restore_sessions_on_startup: bool,
    /// Automatically initiate connection for restored tabs that have saved credentials
    /// (when `false`, restored tabs open paused with a 1-click Reconnect button).
    #[serde(default = "default_true")]
    pub restore_auto_connect: bool,
    /// Default scaling mode applied to new Quick Connect sessions.
    #[serde(default)]
    pub default_scale_mode: ScaleMode,
    /// Default multi-tab audio arbitration policy restored on launch.
    #[serde(default)]
    pub default_audio_policy: AudioPolicy,
    /// Default multi-tab clipboard arbitration policy restored on launch.
    #[serde(default)]
    pub default_clipboard_policy: ClipboardPolicy,
    /// Automatically enable Windows system key grab (`Win`, `Alt+Tab`) when entering fullscreen.
    #[serde(default)]
    pub auto_grab_in_fullscreen: bool,
    /// Maximum cookie-based auto-reconnect attempts on interrupted sessions (`0` disables).
    #[serde(default = "default_auto_reconnect_attempts")]
    pub auto_reconnect_attempts: u32,
    /// Persisted update channel preference (`None` follows current build's prerelease status).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_include_prereleases: Option<bool>,
    /// Explicit user opt-in to check for updates once on startup (default `false` — zero phone-home).
    #[serde(default)]
    pub auto_check_updates: bool,
    /// Optional user-configured local or UNC/SMB folder for LAN custom-build updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_update_dir: Option<String>,
    /// Most recent ad-hoc Quick Connect target strings (hostnames only; zero passwords).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_quick_connects: Vec<String>,
    /// Previously open live RDP tabs recorded on exit for startup restore (zero passwords).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub last_open_tabs: Vec<SavedSessionTab>,
    /// 0-based index of the active tab when `RDPTab` closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active_tab_index: Option<usize>,
}

const fn default_version() -> u32 {
    1
}

impl Default for WindowPlacement {
    fn default() -> Self {
        Self {
            version: 1,
            x: None,
            y: None,
            width: 1360,
            height: 820,
            maximized: false,
            sidebar_open: true,
            sidebar_width: None,
            dark_mode: true,
            confirm_close_live_tabs: true,
            restore_sessions_on_startup: true,
            restore_auto_connect: true,
            default_scale_mode: ScaleMode::FitResize,
            default_audio_policy: AudioPolicy::ActiveTabOnly,
            default_clipboard_policy: ClipboardPolicy::ActiveTabOnly,
            auto_grab_in_fullscreen: false,
            auto_reconnect_attempts: default_auto_reconnect_attempts(),
            update_include_prereleases: None,
            auto_check_updates: false,
            custom_update_dir: None,
            recent_quick_connects: Vec::new(),
            last_open_tabs: Vec::new(),
            last_active_tab_index: None,
        }
    }
}

impl WindowPlacement {
    /// Returns the clamped persisted sidebar width in logical points.
    #[must_use]
    pub fn resolved_sidebar_width(&self) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let w = self
            .sidebar_width
            .unwrap_or(DEFAULT_SIDEBAR_WIDTH)
            .clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH) as f32;
        w
    }

    /// Records an ad-hoc Quick Connect target at the head of recent history (MRU, deduplicated).
    pub fn record_recent_quick_connect(&mut self, raw: &str) {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > 256 {
            return;
        }
        self.recent_quick_connects
            .retain(|existing| !existing.eq_ignore_ascii_case(trimmed));
        self.recent_quick_connects.insert(0, trimmed.to_owned());
        self.recent_quick_connects
            .truncate(MAX_RECENT_QUICK_CONNECTS);
    }
}

/// Validated window placement ready to apply to `winit::window::WindowAttributes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWindowPlacement {
    /// Restored outer position when visible on a currently attached monitor; `None` lets the OS place the window.
    pub position: Option<(i32, i32)>,
    /// Clamped inner width in physical pixels.
    pub width: u32,
    /// Clamped inner height in physical pixels.
    pub height: u32,
    /// Whether to maximize after creating the window.
    pub maximized: bool,
    /// Whether the collapsible host sidebar should open expanded.
    pub sidebar_open: bool,
}

/// Errors loading or persisting `window_state.toml`.
#[derive(Debug, Error)]
pub enum WindowStateError {
    /// Underlying filesystem error.
    #[error("window state I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// TOML parse error.
    #[error("invalid window_state.toml: {0}")]
    Parse(#[from] toml::de::Error),
    /// TOML serialization error.
    #[error("failed to serialize window_state.toml: {0}")]
    Serialize(#[from] toml::ser::Error),
}

impl WindowPlacement {
    /// Loads `window_state.toml` if it exists; returns `Ok(None)` when the file is absent.
    pub fn load_from_file(path: &Path) -> Result<Option<Self>, WindowStateError> {
        match std::fs::read_to_string(path) {
            Ok(raw) => {
                let parsed: Self = toml::from_str(&raw)?;
                Ok(Some(parsed))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(WindowStateError::Io(err)),
        }
    }

    /// Atomically writes `window_state.toml` via a sibling temp file and rename.
    pub fn save_to_file_atomic(&self, path: &Path) -> Result<(), WindowStateError> {
        let content = toml::to_string_pretty(self)?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("window_state.toml");
        let tmp_path =
            path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

        let write_result = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp_path)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(WindowStateError::Io(err));
        }

        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(WindowStateError::Io(err));
        }
        Ok(())
    }

    /// Validates this saved placement against currently attached monitors so unplugging
    /// a secondary display or changing resolution never strands the window off-screen.
    #[must_use]
    pub fn resolve_for_monitors(&self, monitors: &[MonitorRect]) -> ResolvedWindowPlacement {
        let max_w = monitors
            .iter()
            .map(|m| m.width)
            .max()
            .unwrap_or(7680)
            .max(MIN_WINDOW_WIDTH);
        let max_h = monitors
            .iter()
            .map(|m| m.height)
            .max()
            .unwrap_or(4320)
            .max(MIN_WINDOW_HEIGHT);

        let width = self.width.clamp(MIN_WINDOW_WIDTH, max_w);
        let height = self.height.clamp(MIN_WINDOW_HEIGHT, max_h);

        let position = match (self.x, self.y) {
            (Some(x), Some(y)) if monitors.is_empty() => Some((x, y)),
            (Some(x), Some(y)) if monitors.iter().any(|m| m.intersects_titlebar(x, y, width)) => {
                Some((x, y))
            }
            _ => None,
        };

        ResolvedWindowPlacement {
            position,
            width,
            height,
            maximized: self.maximized,
            sidebar_open: self.sidebar_open,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_atomic_save_and_load() {
        let dir = std::env::temp_dir().join(format!("rdptab-winstate-test-{}", std::process::id()));
        let path = dir.join("window_state.toml");
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(WindowPlacement::load_from_file(&path).unwrap(), None);

        let state = WindowPlacement {
            version: 1,
            x: Some(-1800),
            y: Some(120),
            width: 2200,
            height: 1320,
            maximized: true,
            sidebar_open: false,
            sidebar_width: Some(310),
            dark_mode: true,
            confirm_close_live_tabs: true,
            restore_sessions_on_startup: true,
            restore_auto_connect: false,
            default_scale_mode: ScaleMode::SmartScale,
            default_audio_policy: AudioPolicy::AllUnmutedTabs,
            default_clipboard_policy: ClipboardPolicy::ActiveTabOnly,
            auto_grab_in_fullscreen: true,
            auto_reconnect_attempts: 5,
            update_include_prereleases: Some(true),
            auto_check_updates: false,
            custom_update_dir: None,
            recent_quick_connects: vec!["win-01.example.invalid".to_owned()],
            last_open_tabs: vec![SavedSessionTab {
                host_id: Some("srv-01".to_owned()),
                host: None,
                scale_mode: ScaleMode::FitResize,
                muted: false,
                audio_keep_playing: false,
                clipboard_enabled: true,
                clipboard_direction: ClipboardDirection::Bidirectional,
            }],
            last_active_tab_index: Some(0),
        };
        state.save_to_file_atomic(&path).unwrap();
        assert_eq!(
            WindowPlacement::load_from_file(&path).unwrap(),
            Some(state.clone())
        );

        let updated = WindowPlacement {
            maximized: false,
            sidebar_open: true,
            ..state
        };
        updated.save_to_file_atomic(&path).unwrap();
        assert_eq!(
            WindowPlacement::load_from_file(&path).unwrap(),
            Some(updated)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_visible_multi_monitor_and_recovers_from_disconnected_monitor() {
        let dual = [
            MonitorRect {
                x: -2560,
                y: 0,
                width: 2560,
                height: 1440,
            },
            MonitorRect {
                x: 0,
                y: 0,
                width: 3840,
                height: 2160,
            },
        ];

        // Window placed on negative-X left monitor restores its exact coordinates.
        let on_left = WindowPlacement {
            x: Some(-2200),
            y: Some(100),
            width: 1920,
            height: 1080,
            maximized: false,
            sidebar_open: true,
            ..WindowPlacement::default()
        };
        let r1 = on_left.resolve_for_monitors(&dual);
        assert_eq!(r1.position, Some((-2200, 100)));
        assert_eq!((r1.width, r1.height), (1920, 1080));

        // After unplugging the left monitor, saved off-screen coordinates are dropped cleanly.
        let r2 = on_left.resolve_for_monitors(&dual[1..]);
        assert_eq!(r2.position, None);
        assert_eq!((r2.width, r2.height), (1920, 1080));

        // Tiny / absurdly huge saved sizes are safely clamped.
        let extreme = WindowPlacement {
            x: Some(100),
            y: Some(100),
            width: 120,
            height: 99999,
            maximized: true,
            sidebar_open: false,
            ..WindowPlacement::default()
        };
        let r3 = extreme.resolve_for_monitors(&dual[1..]);
        assert_eq!(r3.position, Some((100, 100)));
        assert_eq!((r3.width, r3.height), (MIN_WINDOW_WIDTH, 2160));
        assert!(r3.maximized);
        assert!(!r3.sidebar_open);
    }

    #[test]
    fn saved_session_tab_resolves_latest_library_host_and_falls_back_to_adhoc() {
        let mut lib = HostLibrary::default();
        let mut host = HostEntry::from_quick_connect("win-01.example.invalid").unwrap();
        host.id = "srv-01".to_owned();
        host.name = "Updated Server".to_owned();
        lib.upsert_host(host.clone());

        let by_id = SavedSessionTab {
            host_id: Some("srv-01".to_owned()),
            host: None,
            scale_mode: ScaleMode::FitResize,
            muted: false,
            audio_keep_playing: false,
            clipboard_enabled: true,
            clipboard_direction: ClipboardDirection::Bidirectional,
        };
        assert_eq!(
            by_id.resolve_host(&lib).map(|h| h.name),
            Some("Updated Server".to_owned())
        );

        let adhoc = SavedSessionTab {
            host_id: None,
            host: HostEntry::from_quick_connect("adhoc.example.invalid"),
            scale_mode: ScaleMode::SmartScale,
            muted: true,
            audio_keep_playing: false,
            clipboard_enabled: false,
            clipboard_direction: ClipboardDirection::LocalToRemote,
        };
        assert_eq!(
            adhoc.resolve_host(&lib).map(|h| h.address),
            Some("adhoc.example.invalid".to_owned())
        );
    }
}
