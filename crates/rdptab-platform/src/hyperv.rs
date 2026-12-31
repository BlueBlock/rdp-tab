//! Native Windows Hyper-V VM discovery via WMI (`root\virtualization\v2`).
//!
//! Queries `Msvm_ComputerSystem` directly via Win32 COM/WMI without spawning
//! PowerShell or external executables, returning VM friendly names, GUIDs,
//! power states, and Enhanced Session availability for one-click `VMConnect` tabs.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Power/runtime state reported by Hyper-V `Msvm_ComputerSystem.EnabledState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HyperVVmState {
    /// VM is powered on and running (`EnabledState == 2`).
    Running,
    /// VM is powered off (`EnabledState == 3`).
    Off,
    /// VM is starting (`EnabledState == 10`).
    Starting,
    /// VM is stopping/shutting down (`EnabledState == 4`).
    Stopping,
    /// VM is paused (`EnabledState == 9 | 32768`).
    Paused,
    /// VM state is saved to disk (`EnabledState == 6 | 32769`).
    Saved,
    /// Another Hyper-V transitional or vendor state code.
    Other(u16),
}

impl HyperVVmState {
    /// Maps a raw `Msvm_ComputerSystem.EnabledState` CIM uint16 into [`HyperVVmState`].
    pub const fn from_enabled_state(code: u16) -> Self {
        match code {
            2 => Self::Running,
            3 => Self::Off,
            4 => Self::Stopping,
            6 | 32769 => Self::Saved,
            9 | 32768 => Self::Paused,
            10 => Self::Starting,
            other => Self::Other(other),
        }
    }

    /// Concise display label for UI badges and CLI output.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Off => "Off",
            Self::Starting => "Starting",
            Self::Stopping => "Stopping",
            Self::Paused => "Paused",
            Self::Saved => "Saved",
            Self::Other(_) => "Other",
        }
    }

    /// Returns `true` when the VM is currently powered on or transitioning up.
    pub const fn is_running(self) -> bool {
        matches!(self, Self::Running | Self::Starting)
    }
}

/// Discovered Hyper-V virtual machine metadata ready for `VMConnect` (port `2179`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HyperVVmInfo {
    /// Friendly VM name (`ElementName`).
    pub name: String,
    /// Hyper-V VM GUID (`Name`) passed to `ironrdp-vmconnect`.
    pub vm_id: String,
    /// Current VM power state.
    pub state: HyperVVmState,
    /// Hyper-V host address (`localhost` or remote hostname) queried for this VM.
    pub host: String,
    /// Whether Hyper-V reports Enhanced Session Mode available/allowed for this VM.
    pub enhanced_session_supported: bool,
}

/// Errors encountered while enumerating Hyper-V virtual machines.
#[derive(Debug, Error)]
pub enum HyperVDiscoveryError {
    /// Host OS does not support Windows Hyper-V WMI discovery.
    #[error("Hyper-V VM discovery is only supported on Windows")]
    UnsupportedPlatform,
    /// Target host string contains invalid characters.
    #[error("invalid Hyper-V host address `{0}`")]
    InvalidHost(String),
    /// Hyper-V role/management WMI namespace (`root\\virtualization\\v2`) is not present.
    #[error("Hyper-V is not enabled or installed on `{0}`")]
    HyperVNotInstalled(String),
    /// Current Windows user lacks permission to query Hyper-V (add user to Hyper-V Administrators).
    #[error(
        "access denied querying Hyper-V on `{0}` (requires Hyper-V Administrators or elevation)"
    )]
    AccessDenied(String),
    /// WMI / COM query failed for another reason.
    #[error("Hyper-V WMI query failed on `{host}`: {detail}")]
    QueryFailed {
        /// Queried Hyper-V host.
        host: String,
        /// Underlying diagnostic text.
        detail: String,
    },
}

/// Normalizes a user-supplied Hyper-V host string (`None`, `""`, `"."`, or `"localhost"` -> `"localhost"`).
pub fn normalize_hyperv_host(raw: Option<&str>) -> Result<String, HyperVDiscoveryError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok("localhost".to_owned());
    };
    if trimmed == "." || trimmed.eq_ignore_ascii_case("localhost") {
        return Ok("localhost".to_owned());
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '\\' | '/' | '"' | '\'' | ';' | '\0'))
    {
        return Err(HyperVDiscoveryError::InvalidHost(trimmed.to_owned()));
    }
    Ok(trimmed.to_owned())
}

/// Builds the WMI namespace path (`\\.\root\virtualization\v2` for local, `\\<host>\root\virtualization\v2` for remote).
pub fn wmi_virtualization_namespace(normalized_host: &str) -> String {
    if normalized_host.eq_ignore_ascii_case("localhost") || normalized_host == "." {
        r"\\.\root\virtualization\v2".to_owned()
    } else {
        format!(r"\\{normalized_host}\root\virtualization\v2")
    }
}

/// Sorts discovered Hyper-V VMs with running VMs first, then alphabetically by friendly name.
pub fn sort_discovered_vms(vms: &mut [HyperVVmInfo]) {
    vms.sort_by(|a, b| {
        b.state
            .is_running()
            .cmp(&a.state.is_running())
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.vm_id.cmp(&b.vm_id))
    });
}

/// Enumerates Hyper-V virtual machines on `host` (`None` / `"localhost"` queries the local host).
///
/// Blocking COM/WMI call — run on a background worker thread when invoked from the GUI.
pub fn discover_hyperv_vms(host: Option<&str>) -> Result<Vec<HyperVVmInfo>, HyperVDiscoveryError> {
    let normalized = normalize_hyperv_host(host)?;

    #[cfg(windows)]
    {
        discover_windows_wmi(&normalized)
    }

    #[cfg(not(windows))]
    {
        let _ = normalized;
        Err(HyperVDiscoveryError::UnsupportedPlatform)
    }
}

#[cfg(windows)]
fn discover_windows_wmi(host: &str) -> Result<Vec<HyperVVmInfo>, HyperVDiscoveryError> {
    win_wmi::discover(host)
}

#[cfg(windows)]
mod win_wmi {
    use windows::Win32::Foundation::{E_ACCESSDENIED, RPC_E_CHANGED_MODE};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
        RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
    use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VariantClear, VariantToUInt16};
    use windows::Win32::System::Wmi::{
        IWbemClassObject, IWbemLocator, WBEM_E_ACCESS_DENIED, WBEM_E_INVALID_NAMESPACE,
        WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE, WbemLocator,
    };
    use windows::core::{BSTR, PCWSTR, w};

    use super::{
        HyperVDiscoveryError, HyperVVmInfo, HyperVVmState, sort_discovered_vms,
        wmi_virtualization_namespace,
    };

    struct ComGuard(bool);

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Balances a successful `CoInitializeEx` on this exact thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    struct VariantGuard(VARIANT);

    impl Drop for VariantGuard {
        fn drop(&mut self) {
            // SAFETY: Releases any COM/BSTR resources allocated by `IWbemClassObject::Get`.
            let _ = unsafe { VariantClear(&raw mut self.0) };
        }
    }

    pub(super) fn discover(host: &str) -> Result<Vec<HyperVVmInfo>, HyperVDiscoveryError> {
        // SAFETY: Standard per-thread COM initialization for WMI access.
        let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let _com_guard = if com_hr.is_ok() {
            ComGuard(true)
        } else if com_hr == RPC_E_CHANGED_MODE {
            ComGuard(false)
        } else {
            return Err(HyperVDiscoveryError::QueryFailed {
                host: host.to_owned(),
                detail: format!("COM initialization failed: {com_hr:?}"),
            });
        };

        // SAFETY: Standard in-proc COM activation of Windows' WbemLocator.
        let locator: IWbemLocator =
            unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }.map_err(
                |err| HyperVDiscoveryError::QueryFailed {
                    host: host.to_owned(),
                    detail: err.to_string(),
                },
            )?;

        let namespace = BSTR::from(wmi_virtualization_namespace(host));
        let empty = BSTR::new();
        // SAFETY: Valid BSTR pointers and COM interface on initialized thread.
        let services =
            unsafe { locator.ConnectServer(&namespace, &empty, &empty, &empty, 0, &empty, None) }
                .map_err(|err| map_wmi_error(host, &err))?;

        // SAFETY: Configures standard Windows NTLM/Negotiate impersonation blanket on the WMI proxy.
        let _ = unsafe {
            CoSetProxyBlanket(
                &services,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )
        };

        let query_lang = BSTR::from("WQL");
        let query = BSTR::from(
            "SELECT Name, ElementName, EnabledState, EnhancedSessionModeState \
             FROM Msvm_ComputerSystem WHERE Caption = 'Virtual Machine'",
        );
        // SAFETY: Valid WQL query BSTRs and initialized IWbemServices proxy.
        let enumerator = unsafe {
            services.ExecQuery(
                &query_lang,
                &query,
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
        }
        .map_err(|err| map_wmi_error(host, &err))?;

        let mut vms = Vec::new();
        loop {
            let mut objs: [Option<IWbemClassObject>; 1] = [None];
            let mut returned: u32 = 0;
            // SAFETY: `objs` has length 1 and `returned` is a valid out pointer.
            let next_hr = unsafe { enumerator.Next(WBEM_INFINITE, &mut objs, &raw mut returned) };
            if next_hr.is_err() || returned == 0 {
                break;
            }
            let Some(obj) = objs[0].take() else {
                break;
            };
            if let Some(vm) = parse_vm_object(host, &obj) {
                vms.push(vm);
            }
        }

        sort_discovered_vms(&mut vms);
        Ok(vms)
    }

    fn parse_vm_object(host: &str, obj: &IWbemClassObject) -> Option<HyperVVmInfo> {
        let vm_id = read_wmi_string(obj, w!("Name")).unwrap_or_default();
        if vm_id.trim().is_empty() {
            return None;
        }
        let name = read_wmi_string(obj, w!("ElementName"))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| vm_id.clone());
        let enabled_state = read_wmi_u16(obj, w!("EnabledState")).unwrap_or(0);
        // `EnhancedSessionModeState`: 2 = Allowed and available, 6 = Available.
        let enhanced_raw = read_wmi_u16(obj, w!("EnhancedSessionModeState")).unwrap_or(2);
        Some(HyperVVmInfo {
            name,
            vm_id,
            state: HyperVVmState::from_enabled_state(enabled_state),
            host: host.to_owned(),
            enhanced_session_supported: matches!(enhanced_raw, 2 | 6),
        })
    }

    fn map_wmi_error(host: &str, err: &windows::core::Error) -> HyperVDiscoveryError {
        let code = err.code().0;
        if code == WBEM_E_INVALID_NAMESPACE.0 {
            HyperVDiscoveryError::HyperVNotInstalled(host.to_owned())
        } else if code == WBEM_E_ACCESS_DENIED.0 || code == E_ACCESSDENIED.0 {
            HyperVDiscoveryError::AccessDenied(host.to_owned())
        } else {
            HyperVDiscoveryError::QueryFailed {
                host: host.to_owned(),
                detail: err.to_string(),
            }
        }
    }

    fn read_wmi_string(obj: &IWbemClassObject, prop: PCWSTR) -> Option<String> {
        let mut val = VariantGuard(VARIANT::default());
        // SAFETY: Valid `IWbemClassObject` and writable `VARIANT` out pointer.
        unsafe { obj.Get(prop, 0, &raw mut val.0, None, None) }.ok()?;
        // SAFETY: Checking `vt == VT_BSTR` guarantees the `bstrVal` union arm is active.
        unsafe {
            let inner = &val.0.Anonymous.Anonymous;
            if inner.vt == VT_BSTR {
                Some(inner.Anonymous.bstrVal.display().to_string())
            } else {
                None
            }
        }
    }

    fn read_wmi_u16(obj: &IWbemClassObject, prop: PCWSTR) -> Option<u16> {
        let mut val = VariantGuard(VARIANT::default());
        // SAFETY: Valid `IWbemClassObject` and writable `VARIANT` out pointer.
        unsafe { obj.Get(prop, 0, &raw mut val.0, None, None) }.ok()?;
        // SAFETY: `val.0` is an initialized `VARIANT` owned by `VariantGuard`.
        unsafe { VariantToUInt16(&raw const val.0) }.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_hosts_and_rejects_injection_characters() {
        assert_eq!(normalize_hyperv_host(None).unwrap(), "localhost");
        assert_eq!(normalize_hyperv_host(Some("  ")).unwrap(), "localhost");
        assert_eq!(normalize_hyperv_host(Some(".")).unwrap(), "localhost");
        assert_eq!(
            normalize_hyperv_host(Some("LOCALHOST")).unwrap(),
            "localhost"
        );
        assert_eq!(
            normalize_hyperv_host(Some("hv-node-01.lab.local")).unwrap(),
            "hv-node-01.lab.local"
        );
        assert!(normalize_hyperv_host(Some("bad host")).is_err());
        assert!(normalize_hyperv_host(Some("bad\\host")).is_err());
    }

    #[test]
    fn builds_local_and_remote_wmi_namespaces() {
        assert_eq!(
            wmi_virtualization_namespace("localhost"),
            r"\\.\root\virtualization\v2"
        );
        assert_eq!(
            wmi_virtualization_namespace("hv-01.example.invalid"),
            r"\\hv-01.example.invalid\root\virtualization\v2"
        );
    }

    #[test]
    fn maps_hyperv_enabled_states_and_sorts_running_first() {
        assert_eq!(HyperVVmState::from_enabled_state(2), HyperVVmState::Running);
        assert_eq!(HyperVVmState::from_enabled_state(3), HyperVVmState::Off);
        assert_eq!(
            HyperVVmState::from_enabled_state(32768),
            HyperVVmState::Paused
        );
        assert_eq!(
            HyperVVmState::from_enabled_state(32769),
            HyperVVmState::Saved
        );

        let mut vms = vec![
            HyperVVmInfo {
                name: "Alpha-Off".to_owned(),
                vm_id: "1".to_owned(),
                state: HyperVVmState::Off,
                host: "localhost".to_owned(),
                enhanced_session_supported: true,
            },
            HyperVVmInfo {
                name: "Zeta-Running".to_owned(),
                vm_id: "2".to_owned(),
                state: HyperVVmState::Running,
                host: "localhost".to_owned(),
                enhanced_session_supported: true,
            },
            HyperVVmInfo {
                name: "Beta-Running".to_owned(),
                vm_id: "3".to_owned(),
                state: HyperVVmState::Running,
                host: "localhost".to_owned(),
                enhanced_session_supported: false,
            },
        ];
        sort_discovered_vms(&mut vms);
        assert_eq!(vms[0].name, "Beta-Running");
        assert_eq!(vms[1].name, "Zeta-Running");
        assert_eq!(vms[2].name, "Alpha-Off");
    }
}
