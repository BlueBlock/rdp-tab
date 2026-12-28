//! Native per-platform OS adapters for `RDPTab`.
//!
//! Keeps Win32/COM/CredMan/DWM, macOS Keychain, and Linux Secret Service
//! bindings isolated behind clean cross-platform traits.

pub mod credentials;
pub mod probe;
pub mod theme;

pub use credentials::{CredentialError, CredentialStore, SecretCredential, native_credential_store};
pub use probe::{PlatformCapabilities, probe_platform};
pub use theme::{SystemTheme, apply_native_window_chrome, detect_system_theme};
