//! Pure-Rust core models and state machines for `RDPTab`.
//!
//! This crate has zero GUI, network, or OS-framework dependencies so every
//! parser, state transition, trust check, and privacy redactor stays fast and
//! deterministically unit-testable across all platforms.

pub mod hosts;
pub mod rdp_import;
pub mod redact;
pub mod tabs;
pub mod trust;

pub use hosts::{AuthMode, HostEntry, HostLibrary, ScaleMode, TransportKind};
pub use rdp_import::{ImportedRdp, RdpImportError, RdpScanReport, parse_rdp_bytes, scan_rdp_directory};
pub use redact::{redact_host, redact_path, redact_user};
pub use tabs::{
    AudioPolicy, ClipboardPolicy, ChordAction, KeyChord, Modifiers, TabId, TabModel, TabStatus,
    TabWorkspace,
};
pub use trust::{
    CertCheck, CertPin, TrustStore, TrustStoreError, format_fingerprint_colons,
    normalize_fingerprint,
};
