//! Native per-platform OS adapters for `RDPTab`.
//!
//! Keeps Win32/COM/CredMan/DWM, macOS Keychain, and Linux Secret Service
//! bindings isolated behind clean cross-platform traits.

pub mod credentials;
pub mod env;
pub mod folder_picker;
pub mod hyperv;
pub mod probe;
pub mod theme;
pub mod update;

pub use credentials::{
    CredentialError, CredentialStore, SecretCredential, native_credential_store,
};
pub use env::{
    attach_parent_console, config_dir, default_username_hint, error_log_path, hosts_library_path,
    keyboard_layout, known_certs_path, local_computer_name, show_fatal_error_dialog,
    write_error_log,
};
pub use folder_picker::{native_folder_picker_available, pick_folder};
pub use hyperv::{
    HyperVDiscoveryError, HyperVVmInfo, HyperVVmState, discover_hyperv_vms, normalize_hyperv_host,
    sort_discovered_vms, wmi_virtualization_namespace,
};
pub use probe::{PlatformCapabilities, probe_platform};
pub use theme::{SystemTheme, apply_native_window_chrome, detect_system_theme};
pub use update::{check_for_updates, install_update, open_release_url};
