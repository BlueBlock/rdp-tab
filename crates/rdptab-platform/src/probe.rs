//! Endpoint capability probes surfaced by `rdptab doctor --json`.

use serde::{Deserialize, Serialize};

use crate::credentials::native_credential_store;
use crate::theme::{SystemTheme, detect_system_theme};

/// Native platform capabilities detected on the local machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformCapabilities {
    /// Target operating system (`windows`, `macos`, `linux`).
    pub os: String,
    /// CPU architecture (`x86_64`, `aarch64`, etc.).
    pub arch: String,
    /// Detected OS Light/Dark theme.
    pub system_theme: SystemTheme,
    /// Backing native credential store.
    pub credential_store: String,
    /// Preferred native H.264 / EGFX decoder path for this OS.
    pub h264_decoder_backend: String,
    /// Whether the native H.264 decoder probed healthy.
    pub h264_decoder_available: bool,
    /// Whether native OS SSPI SSO (Windows CredSSP/Kerberos/NTLM) is available.
    pub native_sspi_available: bool,
    /// Whether Windows Hyper-V Enhanced Session (`vmconnect`) is supported on this OS.
    pub hyperv_vmconnect_supported: bool,
}

/// Probes native OS acceleration, auth, credential store, and theme capabilities.
pub fn probe_platform() -> PlatformCapabilities {
    let cred_store = native_credential_store();

    #[cfg(windows)]
    let (h264_backend, h264_ok, native_sspi, vmconnect) = (
        "Windows Media Foundation (CLSID_MSH264DecoderMFT)".to_owned(),
        probe_windows_h264_mft(),
        probe_windows_sspi(),
        true,
    );

    #[cfg(target_os = "macos")]
    let (h264_backend, h264_ok, native_sspi, vmconnect) = (
        "OpenH264 (VideoToolbox planned upstream)".to_owned(),
        true,
        false,
        false,
    );

    #[cfg(all(not(windows), not(target_os = "macos")))]
    let (h264_backend, h264_ok, native_sspi, vmconnect) = (
        "OpenH264 (VAAPI planned upstream)".to_owned(),
        true,
        false,
        false,
    );

    PlatformCapabilities {
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        system_theme: detect_system_theme(),
        credential_store: cred_store.backend_name().to_owned(),
        h264_decoder_backend: h264_backend,
        h264_decoder_available: h264_ok,
        native_sspi_available: native_sspi,
        hyperv_vmconnect_supported: vmconnect,
    }
}

#[cfg(windows)]
fn probe_windows_h264_mft() -> bool {
    use windows::Win32::Media::MediaFoundation::{CLSID_MSH264DecoderMFT, IMFTransform};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };

    // SAFETY: Standard COM MTA init/instantiate/release probe with balanced `CoUninitialize`.
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED);
        let should_uninit = init.is_ok();
        let created: windows::core::Result<IMFTransform> =
            CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER);
        let ok = created.is_ok();
        drop(created);
        if should_uninit {
            CoUninitialize();
        }
        ok
    }
}

#[cfg(windows)]
fn probe_windows_sspi() -> bool {
    use windows::Win32::Security::Authentication::Identity::{
        EnumerateSecurityPackagesW, FreeContextBuffer, SecPkgInfoW,
    };

    let mut count: u32 = 0;
    let mut pkgs: *mut SecPkgInfoW = std::ptr::null_mut();
    // SAFETY: `EnumerateSecurityPackagesW` allocates `pkgs`, freed below with `FreeContextBuffer`.
    let ok = unsafe { EnumerateSecurityPackagesW(&raw mut count, &raw mut pkgs) }.is_ok();
    if !pkgs.is_null() {
        // SAFETY: Matches allocation from `EnumerateSecurityPackagesW`.
        let _ = unsafe { FreeContextBuffer(pkgs.cast()) };
    }
    ok && count > 0
}
