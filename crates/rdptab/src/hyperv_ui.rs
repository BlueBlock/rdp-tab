//! Non-blocking background Hyper-V VM discovery state and `HostEntry` mapping
//! shared between the collapsible Host Sidebar and the Add/Edit Host modal.

use std::sync::{Arc, mpsc};

use rdptab_core::{AuthMode, HostEntry, ScaleMode, TransportKind};
use rdptab_platform::{HyperVVmInfo, discover_hyperv_vms, normalize_hyperv_host};

type DiscoveryMessage = (String, Result<Vec<HyperVVmInfo>, String>);

/// Background discovery state for Windows Hyper-V virtual machines.
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct HyperVDiscoveryState {
    /// Target Hyper-V host (`localhost` by default, or a remote Hyper-V server).
    pub host_input: String,
    /// Normalized host string that produced the current `vms`/`error` snapshot.
    pub last_queried_host: Option<String>,
    /// Most recently discovered virtual machines (running first, sorted by name).
    pub vms: Vec<HyperVVmInfo>,
    /// Human-readable error or availability note from the last query.
    pub error: Option<String>,
    /// `true` while a background WMI query is currently in flight.
    pub loading: bool,
    pending_rx: Option<mpsc::Receiver<DiscoveryMessage>>,
}

impl Default for HyperVDiscoveryState {
    fn default() -> Self {
        Self {
            host_input: "localhost".to_owned(),
            last_queried_host: None,
            vms: Vec::new(),
            error: None,
            loading: false,
            pending_rx: None,
        }
    }
}

impl HyperVDiscoveryState {
    /// Launches a background WMI query for `host_override` (or `self.host_input` when `None`).
    ///
    /// Never blocks the GUI render thread; invokes `wake_ui` when results are ready.
    pub fn request_refresh(
        &mut self,
        host_override: Option<&str>,
        wake_ui: Arc<dyn Fn() + Send + Sync>,
    ) {
        let raw_target = host_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.host_input.as_str());
        let normalized = match normalize_hyperv_host(Some(raw_target)) {
            Ok(h) => h,
            Err(err) => {
                self.loading = false;
                self.error = Some(err.to_string());
                return;
            }
        };
        if host_override.is_some() {
            self.host_input.clone_from(&normalized);
        }

        let (tx, rx) = mpsc::channel();
        self.pending_rx = Some(rx);
        self.loading = true;
        self.error = None;

        let host_for_thread = normalized;
        let _ = std::thread::Builder::new()
            .name("rdptab-hyperv-wmi".to_owned())
            .spawn(move || {
                let res = discover_hyperv_vms(Some(&host_for_thread)).map_err(|e| e.to_string());
                let _ = tx.send((host_for_thread, res));
                wake_ui();
            });
    }

    /// Polls for completed background Hyper-V discovery results; returns `true` when state changed.
    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.pending_rx else {
            return false;
        };
        match rx.try_recv() {
            Ok((host, Ok(vms))) => {
                self.loading = false;
                self.pending_rx = None;
                self.last_queried_host = Some(host);
                self.vms = vms;
                self.error = None;
                true
            }
            Ok((host, Err(err))) => {
                self.loading = false;
                self.pending_rx = None;
                self.last_queried_host = Some(host);
                self.vms.clear();
                self.error = Some(err);
                true
            }
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.loading = false;
                self.pending_rx = None;
                self.error = Some("Hyper-V discovery worker exited unexpectedly".to_owned());
                true
            }
        }
    }
}

/// Converts a discovered [`HyperVVmInfo`] into a ready-to-connect [`HostEntry`] using
/// Windows `VMConnect` on port `2179` with current-user SSPI host authentication.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn vm_to_host_entry(vm: &HyperVVmInfo) -> HostEntry {
    HostEntry {
        id: String::new(),
        name: vm.name.clone(),
        folder: "Hyper-V".to_owned(),
        address: vm.host.clone(),
        port: 2179,
        username: None,
        domain: None,
        credential_id: None,
        gateway: None,
        auth: AuthMode::SspiSso,
        scale_mode: ScaleMode::FitResize,
        transport: TransportKind::HyperVVmConnect {
            vm_id: vm.vm_id.clone(),
            enhanced_mode: vm.enhanced_session_supported,
        },
        clipboard: true,
        audio: true,
        shared_folders: Vec::new(),
        tags: vec!["hyper-v".to_owned()],
    }
}

#[cfg(test)]
mod tests {
    use rdptab_platform::HyperVVmState;

    use super::*;

    #[test]
    fn maps_discovered_vm_to_vmconnect_host_entry() {
        let vm = HyperVVmInfo {
            name: "Win11-Dev".to_owned(),
            vm_id: "11111111-2222-3333-4444-555555555555".to_owned(),
            state: HyperVVmState::Running,
            host: "localhost".to_owned(),
            enhanced_session_supported: true,
        };
        let entry = vm_to_host_entry(&vm);
        assert_eq!(entry.name, "Win11-Dev");
        assert_eq!(entry.address, "localhost");
        assert_eq!(entry.port, 2179);
        assert_eq!(entry.auth, AuthMode::SspiSso);
        assert_eq!(entry.folder, "Hyper-V");
        assert_eq!(
            entry.transport,
            TransportKind::HyperVVmConnect {
                vm_id: "11111111-2222-3333-4444-555555555555".to_owned(),
                enhanced_mode: true,
            }
        );
    }
}
