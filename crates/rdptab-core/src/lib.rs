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

pub use hosts::{
    AuthMode, FolderNode, HostEntry, HostLibrary, HostLibraryError, ScaleMode, TransportKind,
    normalize_folder_path, normalize_tags,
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
