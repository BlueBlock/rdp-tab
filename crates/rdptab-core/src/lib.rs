//! Pure-Rust core models and state machines for `RDPTab`.
//!
//! This crate has zero GUI, network, or OS-framework dependencies so every
//! parser, state transition, trust check, and privacy redactor stays fast and
//! deterministically unit-testable across all platforms.

pub mod hosts;
pub mod rdp_import;
pub mod redact;
pub mod switcher;
pub mod tabs;
pub mod trust;
pub mod update;
pub mod window_state;

pub use hosts::{
    AuthMode, CredentialEntry, FolderNode, HostEntry, HostLibrary, HostLibraryError, ScaleMode,
    TransportKind, normalize_folder_path, normalize_tags,
};
pub use rdp_import::{
    ImportedRdp, RdpDirSnapshot, RdpImportError, RdpScanReport, parse_rdp_bytes,
    scan_rdp_directory, scan_rdp_directory_recursive, snapshot_rdp_directory,
};
pub use redact::{redact_host, redact_path, redact_user};
pub use switcher::{
    SwitcherCandidate, SwitcherItemKind, SwitcherMatch, fuzzy_match_score, rank_switcher_candidates,
};
pub use tabs::{
    AudioPolicy, ChordAction, ClipboardDirection, ClipboardPolicy, KeyChord, Modifiers,
    TabClipboardPolicy, TabId, TabModel, TabStatus, TabWorkspace,
};
pub use trust::{
    CertCheck, CertPin, TrustStore, TrustStoreError, format_fingerprint_colons,
    normalize_fingerprint,
};
pub use update::{
    BuildStamp, DEFAULT_RELEASES_LATEST_URL, DEFAULT_RELEASES_LIST_URL, DEFAULT_RELEASES_PAGE_URL,
    InstallUpdateResult, ParsedHttpUrl, SemVer, UpdateCheckResult, UpdateStatusKind,
    default_feed_url, format_build_stamp_version, is_newer_version, is_same_build_stamp,
    normalize_sha256_hex, normalize_version_str, parse_build_stamp_text,
    parse_github_releases_payload, parse_semver, parse_sha256sums_for_asset, sanitize_msi_filename,
    should_include_prereleases, validate_github_download_url, validate_https_url,
};
pub use window_state::{
    DEFAULT_SIDEBAR_WIDTH, MAX_RECENT_QUICK_CONNECTS, MAX_SAVED_SESSION_TABS, MAX_SIDEBAR_WIDTH,
    MIN_SIDEBAR_WIDTH, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH, MonitorRect, ResolvedWindowPlacement,
    SavedSessionTab, WindowPlacement, WindowStateError,
};
