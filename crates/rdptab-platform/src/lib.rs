//! Native per-platform OS adapters for `RDPTab`.
//!
//! Keeps Win32/COM/CredMan/DWM, macOS Keychain, and Linux Secret Service
//! bindings isolated behind clean cross-platform traits.

pub mod credentials;
pub mod env;
pub mod folder_picker;
pub mod hyperv;
pub mod keyboard_hook;
pub mod probe;
pub mod single_instance;
pub mod theme;
pub mod update;

pub use credentials::{
    CredentialError, CredentialStore, SecretCredential, named_credential_key,
    native_credential_store,
};
pub use env::{
    attach_parent_console, config_dir, default_username_hint, error_log_path, hosts_library_path,
    keyboard_layout, known_certs_path, local_computer_name, set_app_user_model_id,
    show_fatal_error_dialog, window_state_path, write_error_log,
};
pub use folder_picker::{native_folder_picker_available, pick_folder};
pub use hyperv::{
    HyperVDiscoveryError, HyperVVmInfo, HyperVVmState, discover_hyperv_vms, normalize_hyperv_host,
    sort_discovered_vms, wmi_virtualization_namespace,
};
pub use keyboard_hook::{GrabbedKeyEvent, KeyboardGrabHook};
pub use probe::{PlatformCapabilities, probe_platform};
pub use single_instance::{
    IpcLaunchMessage, SingleInstanceServer, bring_window_to_foreground,
    try_handoff_to_running_instance,
};
pub use theme::{
    SystemTheme, apply_native_window_chrome, apply_native_window_icon,
    apply_native_window_shell_properties, detect_system_theme, native_window_placement,
};
pub use update::{
    StagedUpdate, UpdateDownloadProgress, check_for_updates, check_for_updates_with_source,
    install_update, launch_staged_update, open_release_url, resolve_effective_update_dir,
    stage_update,
};
