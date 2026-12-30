//! Async multi-session `IronRDP` supervisor, dirty-rect frame contract, TLS TOFU
//! verifier, debounced dynamic resize controller, and `FastPath` input tracker for `RDPTab`.
//!
//! [`DesktopFrameUpdate`] matches `IronRDP`'s `ironrdp_client::rdp::DesktopUpdate`
//! pixel layout (`0x00RRGGBB` `Vec<u32>` + inclusive dirty rectangle) so live
//! `ironrdp-client` sessions upload straight into `rdptab-gpu` `Bgra8Unorm` textures
//! with zero CPU pixel swizzling.

pub mod clipboard;
pub mod demo;
pub mod frame;
pub mod input;
pub mod rdpdr;
pub mod resize;
pub mod session;
pub mod tls;

pub use clipboard::{
    ClipboardAttachment, ClipboardBridge, ClipboardInitError, ClipboardProxySlot,
    ClipboardSyncPolicy, TabClipboard, arbitrate_tab_clipboards, to_native_sync_policy,
};
pub use demo::spawn_demo_session;
pub use ironrdp_client::audio::VolumeMode;
pub use ironrdp_client::rdp::CliprdrBackendFactory;
pub use frame::{
    AutoReconnectResponder, DesktopFrameUpdate, DirtyRect, PointerBitmap, RemotePointer,
    SessionCommand, SessionEvent,
};
pub use input::{
    InputOp, MouseButton, MousePosition, SCANCODE_DELETE, SCANCODE_LALT, SCANCODE_LCTRL, Scancode,
    TabInputState, WheelRotations,
};
pub use ironrdp_client::rdp::CliprdrBackendFactory;
pub use rdpdr::{
    FIRST_FOLDER_DEVICE_ID, FolderShareController, FolderShareError, MAX_SHARED_FOLDERS,
    SharedFolderEntry, SharedFolderStatus, derive_share_name,
};
pub use resize::{
    DEFAULT_RESIZE_DEBOUNCE, MAX_DISPLAY_DIMENSION, MIN_DISPLAY_DIMENSION, ResizeDebouncer,
    ResizeTarget,
};
pub use session::{
    SessionConfigError, SessionConnectConfig, SessionCredentials, SessionHandle,
    build_ironrdp_config, classify_connector_error, is_expected_shutdown_error, spawn_live_session,
};
pub use tls::{
    CertificateSummary, TlsCertPrompt, TlsPromptResponder, TlsTrustDecision, TofuContext,
    build_tofu_cert_callback, inspect_certificate_der,
};
