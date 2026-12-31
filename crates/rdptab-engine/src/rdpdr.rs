//! Explicit opt-in and live hot-plug `RDPDR` folder sharing (`MS-RDPEFS`).
//!
//! `RDPTab` never redirects all local drives silently (`*`). Instead, each session
//! carries a [`FolderShareController`] initialized strictly from `host.shared_folders`
//! (empty by default) and paired with a dynamic `RdpdrBackendFactory` that advertises
//! drive hot-plug capability so users can mount and unmount individual local folders
//! mid-session via `AddRdpdrDrive` / `RemoveRdpdrDrive`.
//!
//! Each mounted folder is backed by its own native `IronRDP` filesystem backend
//! (`WindowsRdpdrBackend` on Windows, `NixRdpdrBackend` on macOS/Linux) isolated per
//! `device_id`, surviving auto-reconnects with the exact currently-mounted folder set.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ironrdp_client::rdp::{RdpInputEvent, RdpInputSender};
use ironrdp_core::impl_as_any;
use ironrdp_pdu::{PduResult, pdu_other_err};
use ironrdp_rdpdr::pdu::efs::{
    AnyIoCtlCode, DecodedDeviceControlRequest, DeviceControlRequest, NtStatus,
    ServerDeviceAnnounceResponse, ServerDriveIoRequest,
};
use ironrdp_rdpdr::pdu::esc::{ScardCall, ScardIoCtlCode};
use ironrdp_rdpdr::{
    RdpdrBackend, RdpdrBackendFactory, RdpdrBackendFactoryResult, RdpdrBackendProduct, RdpdrDrive,
};
use ironrdp_svc::SvcMessage;
use thiserror::Error;
use tracing::{debug, warn};

/// First `RDPDR` filesystem `device_id` allocated for explicitly shared local folders.
///
/// Sits well above `0` (smartcard) and `1..=26` (Windows logical drive letters) and well
/// below `0x4000_0000` (serial/parallel ports) and `u32::MAX - 1` (printers).
pub const FIRST_FOLDER_DEVICE_ID: u32 = 100;

/// Maximum number of concurrently shared folders per session tab.
pub const MAX_SHARED_FOLDERS: usize = 64;

/// Live mount status of a redirected local folder in an active session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedFolderStatus {
    /// Queued for announcement or waiting for the server's device-announce response.
    Pending,
    /// Server accepted the device announcement (`\\tsclient\<share_name>` is live).
    Mounted,
    /// Server rejected the device announcement with an NTSTATUS reason.
    Rejected(String),
}

/// Snapshot of one explicitly redirected local folder for UI display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFolderEntry {
    /// Unique `RDPDR` device ID for this folder within the session.
    pub device_id: u32,
    /// Sanitized share name exposed remotely under `\\tsclient\<share_name>`.
    pub share_name: String,
    /// Local directory path being shared.
    pub root_path: PathBuf,
    /// Whether writes/deletes from the remote host are blocked (enforced natively on Windows).
    pub read_only: bool,
    /// Current live mount status.
    pub status: SharedFolderStatus,
}

/// Error returned when validating or mutating live `RDPDR` folder shares.
#[derive(Debug, Error)]
pub enum FolderShareError {
    /// Target path does not exist or is not a directory.
    #[error("folder does not exist or is not a directory: {0}")]
    NotADirectory(String),
    /// Native platform backend rejected the root path (e.g. relative, UNC, or `\\?\` path).
    #[error("unsupported folder root path: {0}")]
    InvalidRootPath(String),
    /// Normalized folder path is already shared in this session.
    #[error("folder is already shared in this session")]
    AlreadyShared,
    /// Maximum per-tab shared folder limit was reached.
    #[error("maximum of {MAX_SHARED_FOLDERS} shared folders reached for this session")]
    LimitReached,
    /// Requested `device_id` is not registered in this session.
    #[error("shared folder (device {0}) is no longer active")]
    NotFound(u32),
    /// Active session input channel is closed or full.
    #[error("cannot update shared folders because the session channel is closed or busy")]
    ChannelUnavailable,
}

#[derive(Debug)]
struct FolderShareRegistry {
    next_device_id: u32,
    entries: BTreeMap<u32, SharedFolderEntry>,
}

impl Default for FolderShareRegistry {
    fn default() -> Self {
        Self {
            next_device_id: FIRST_FOLDER_DEVICE_ID,
            entries: BTreeMap::new(),
        }
    }
}

/// Thread-safe per-tab controller for explicit & hot-plugged `RDPDR` local folder shares.
#[derive(Clone)]
pub struct FolderShareController {
    registry: Arc<Mutex<FolderShareRegistry>>,
    wake_ui: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for FolderShareController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.registry.lock().map_or(0, |guard| guard.entries.len());
        f.debug_struct("FolderShareController")
            .field("shared_count", &count)
            .finish_non_exhaustive()
    }
}

impl FolderShareController {
    /// Creates a new controller initialized strictly from explicit `host.shared_folders`.
    ///
    /// Invalid or missing paths are skipped and returned as non-fatal warning messages so
    /// a moved local folder never prevents connecting to a saved host.
    pub fn from_host_folders(
        folders: &[PathBuf],
        wake_ui: Option<Arc<dyn Fn() + Send + Sync>>,
        initial_mounted: bool,
    ) -> (Self, Vec<String>) {
        let controller = Self {
            registry: Arc::new(Mutex::new(FolderShareRegistry::default())),
            wake_ui,
        };
        let mut warnings = Vec::new();
        for path in folders {
            if let Err(err) = controller.register_folder_internal(path, false, initial_mounted) {
                warnings.push(format!("Skipped shared folder {}: {err}", path.display()));
            }
        }
        (controller, warnings)
    }

    /// Returns a sorted snapshot of every currently configured/active folder share.
    pub fn list(&self) -> Vec<SharedFolderEntry> {
        let guard = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.entries.values().cloned().collect()
    }

    /// Returns the number of currently registered shared folders.
    pub fn count(&self) -> usize {
        let guard = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.entries.len()
    }

    /// Validates, registers, and (when `input_sender` is supplied) live hot-plugs a local folder.
    pub fn add_folder(
        &self,
        path: &Path,
        read_only: bool,
        input_sender: Option<&RdpInputSender>,
    ) -> Result<SharedFolderEntry, FolderShareError> {
        let is_demo = input_sender.is_none();
        let entry = self.register_folder_internal(path, read_only, is_demo)?;

        if let Some(sender) = input_sender
            && sender
                .try_send(RdpInputEvent::AddRdpdrDrive {
                    device_id: entry.device_id,
                    name: entry.share_name.clone(),
                })
                .is_err()
        {
            // Roll back registry entry so UI never diverges from the live channel.
            let mut guard = self
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.entries.remove(&entry.device_id);
            return Err(FolderShareError::ChannelUnavailable);
        }

        self.notify_ui();
        Ok(entry)
    }

    /// Removes and (when `input_sender` is supplied) live unmounts a shared folder.
    pub fn remove_folder(
        &self,
        device_id: u32,
        input_sender: Option<&RdpInputSender>,
    ) -> Result<SharedFolderEntry, FolderShareError> {
        let removed = {
            let mut guard = self
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .entries
                .remove(&device_id)
                .ok_or(FolderShareError::NotFound(device_id))?
        };

        if let Some(sender) = input_sender
            && sender
                .try_send(RdpInputEvent::RemoveRdpdrDrive { device_id })
                .is_err()
        {
            // Restore entry on channel failure so user can retry or inspect state honestly.
            let mut guard = self
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.entries.insert(device_id, removed);
            return Err(FolderShareError::ChannelUnavailable);
        }

        self.notify_ui();
        Ok(removed)
    }

    /// Builds a sendable `RdpdrBackendFactory` sharing this controller's live folder registry.
    pub fn factory(&self) -> Box<dyn RdpdrBackendFactory + Send> {
        Box::new(DynamicFolderRdpdrFactory {
            registry: Arc::clone(&self.registry),
            wake_ui: self.wake_ui.clone(),
        })
    }

    fn register_folder_internal(
        &self,
        raw_path: &Path,
        read_only: bool,
        mark_mounted: bool,
    ) -> Result<SharedFolderEntry, FolderShareError> {
        let normalized_path = sanitize_local_folder_path(raw_path);
        if !normalized_path.is_dir() {
            return Err(FolderShareError::NotADirectory(
                normalized_path.display().to_string(),
            ));
        }

        let mut guard = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.entries.len() >= MAX_SHARED_FOLDERS {
            return Err(FolderShareError::LimitReached);
        }

        let target_key = normalize_folder_key(&normalized_path);
        if guard
            .entries
            .values()
            .any(|existing| normalize_folder_key(&existing.root_path) == target_key)
        {
            return Err(FolderShareError::AlreadyShared);
        }

        let used_names: HashSet<String> = guard
            .entries
            .values()
            .map(|e| e.share_name.to_ascii_lowercase())
            .collect();
        let share_name = derive_share_name(&normalized_path, &used_names);
        let device_id = guard.next_device_id;

        // Validate against the native platform backend BEFORE mutating registry state.
        validate_native_folder_root(device_id, &share_name, &normalized_path, read_only)?;

        guard.next_device_id = guard.next_device_id.saturating_add(1);
        let entry = SharedFolderEntry {
            device_id,
            share_name,
            root_path: normalized_path,
            read_only,
            status: if mark_mounted {
                SharedFolderStatus::Mounted
            } else {
                SharedFolderStatus::Pending
            },
        };
        guard.entries.insert(device_id, entry.clone());
        Ok(entry)
    }

    fn notify_ui(&self) {
        if let Some(cb) = &self.wake_ui {
            cb();
        }
    }
}

/// `RdpdrBackendFactory` reading the live [`FolderShareRegistry`] on every connect/reconnect.
struct DynamicFolderRdpdrFactory {
    registry: Arc<Mutex<FolderShareRegistry>>,
    wake_ui: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl RdpdrBackendFactory for DynamicFolderRdpdrFactory {
    fn build_rdpdr_backend(&self) -> RdpdrBackendFactoryResult<RdpdrBackendProduct> {
        let initial_drives = {
            let mut guard = self
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .entries
                .values_mut()
                .map(|entry| {
                    entry.status = SharedFolderStatus::Pending;
                    RdpdrDrive::new(entry.device_id, entry.share_name.clone())
                })
                .collect::<Vec<_>>()
        };

        let backend = DynamicFolderRdpdrBackend {
            registry: Arc::clone(&self.registry),
            wake_ui: self.wake_ui.clone(),
            active_backends: HashMap::new(),
        };

        Ok(RdpdrBackendProduct::new(Box::new(backend), initial_drives).with_drive_hotplug(true))
    }
}

/// Multi-folder `RdpdrBackend` delegating each `device_id` to an isolated native `IronRDP` backend.
struct DynamicFolderRdpdrBackend {
    registry: Arc<Mutex<FolderShareRegistry>>,
    wake_ui: Option<Arc<dyn Fn() + Send + Sync>>,
    active_backends: HashMap<u32, NativeFolderBackend>,
}

impl fmt::Debug for DynamicFolderRdpdrBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynamicFolderRdpdrBackend")
            .field(
                "active_device_ids",
                &self.active_backends.keys().collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl_as_any!(DynamicFolderRdpdrBackend);

impl DynamicFolderRdpdrBackend {
    fn lookup_entry(&self, device_id: u32) -> PduResult<SharedFolderEntry> {
        let guard = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .get(&device_id)
            .cloned()
            .ok_or_else(|| pdu_other_err!("RDPDR folder device is not configured"))
    }

    fn activate_folder(&mut self, device_id: u32, is_restore: bool) -> PduResult<()> {
        if self.active_backends.contains_key(&device_id) {
            return Err(pdu_other_err!("RDPDR folder device is already active"));
        }
        let entry = self.lookup_entry(device_id)?;
        let backend = NativeFolderBackend::open(&entry, is_restore)?;
        self.active_backends.insert(device_id, backend);
        Ok(())
    }

    fn update_entry_status(&self, device_id: u32, status: SharedFolderStatus) {
        let mut guard = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.entries.get_mut(&device_id) {
            entry.status = status;
        }
        drop(guard);
        if let Some(cb) = &self.wake_ui {
            cb();
        }
    }
}

impl RdpdrBackend for DynamicFolderRdpdrBackend {
    fn supports_drive_security(&self) -> bool {
        cfg!(windows)
    }

    fn defers_messages(&self) -> bool {
        cfg!(windows)
    }

    fn reset(&mut self) -> PduResult<()> {
        for backend in self.active_backends.values_mut() {
            backend.reset()?;
        }
        self.active_backends.clear();
        Ok(())
    }

    fn restore_drive(&mut self, device_id: u32) -> PduResult<()> {
        self.activate_folder(device_id, true)
    }

    fn add_drive(&mut self, device_id: u32) -> PduResult<()> {
        self.activate_folder(device_id, false)
    }

    fn remove_drive(&mut self, device_id: u32) -> PduResult<Vec<SvcMessage>> {
        let Some(mut backend) = self.active_backends.remove(&device_id) else {
            return Ok(Vec::new());
        };
        backend.deactivate(device_id)
    }

    fn handle_server_device_announce_response(
        &mut self,
        pdu: ServerDeviceAnnounceResponse,
    ) -> PduResult<()> {
        let device_id = pdu.device_id;
        let code = pdu.result_code;
        if let Some(backend) = self.active_backends.get_mut(&device_id) {
            backend.handle_server_device_announce_response(pdu)?;
        }
        if code == NtStatus::SUCCESS {
            debug!(device_id, "RDPDR shared folder mounted by server");
            self.update_entry_status(device_id, SharedFolderStatus::Mounted);
        } else {
            warn!(
                device_id,
                ?code,
                "Server rejected RDPDR shared folder announcement"
            );
            self.active_backends.remove(&device_id);
            self.update_entry_status(device_id, SharedFolderStatus::Rejected(format!("{code:?}")));
        }
        Ok(())
    }

    fn handle_scard_call(
        &mut self,
        _req: DeviceControlRequest<ScardIoCtlCode>,
        _call: ScardCall,
    ) -> PduResult<Vec<SvcMessage>> {
        Err(pdu_other_err!(
            "smartcard redirection is disabled in RDPTab"
        ))
    }

    fn handle_drive_io_request(&mut self, req: ServerDriveIoRequest) -> PduResult<Vec<SvcMessage>> {
        let device_id = drive_io_request_device_id(&req);
        let backend = self
            .active_backends
            .get_mut(&device_id)
            .ok_or_else(|| pdu_other_err!("RDPDR drive I/O addressed an inactive device"))?;
        backend.handle_drive_io_request(req)
    }

    fn handle_drive_device_control(
        &mut self,
        req: DecodedDeviceControlRequest<AnyIoCtlCode>,
    ) -> PduResult<Vec<SvcMessage>> {
        let device_id = req.request.header.device_id;
        let backend = self
            .active_backends
            .get_mut(&device_id)
            .ok_or_else(|| pdu_other_err!("RDPDR drive IOCTL addressed an inactive device"))?;
        backend.handle_drive_device_control(req)
    }

    fn poll_deferred_messages(&mut self) -> PduResult<Vec<SvcMessage>> {
        let mut messages = Vec::new();
        for backend in self.active_backends.values_mut() {
            messages.extend(backend.poll_deferred_messages()?);
        }
        Ok(messages)
    }
}

enum NativeFolderBackend {
    #[cfg(windows)]
    Windows(ironrdp_rdpdr_native::WindowsRdpdrBackend),
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    Nix(ironrdp_rdpdr_native::backend::NixRdpdrBackend),
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    Unsupported,
}

impl NativeFolderBackend {
    // Windows `RedirectedDrive::new` and `add_drive` can return errors; Unix `NixRdpdrBackend::new` is infallible.
    #[allow(clippy::unnecessary_wraps)]
    fn open(entry: &SharedFolderEntry, is_restore: bool) -> PduResult<Self> {
        #[cfg(windows)]
        {
            let drive = ironrdp_rdpdr_native::RedirectedDrive::new(
                entry.device_id,
                entry.share_name.clone(),
                entry.root_path.clone(),
                entry.read_only,
            )
            .map_err(|err| pdu_other_err!("invalid Windows RDPDR folder root").with_source(err))?;
            let mut backend = ironrdp_rdpdr_native::WindowsRdpdrBackendFactory::new(drive).build();
            if is_restore {
                backend.restore_drive(entry.device_id)?;
            } else {
                backend.add_drive(entry.device_id)?;
            }
            Ok(Self::Windows(backend))
        }

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let _ = is_restore;
            let root = entry.root_path.to_string_lossy().into_owned();
            Ok(Self::Nix(
                ironrdp_rdpdr_native::backend::NixRdpdrBackend::new(root),
            ))
        }

        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            let _ = (entry, is_restore);
            Err(pdu_other_err!(
                "native RDPDR folder redirection is not supported on this platform"
            ))
        }
    }

    fn reset(&mut self) -> PduResult<()> {
        match self {
            #[cfg(windows)]
            Self::Windows(b) => b.reset(),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Self::Nix(b) => b.reset(),
            #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
            Self::Unsupported => Ok(()),
        }
    }

    fn deactivate(&mut self, device_id: u32) -> PduResult<Vec<SvcMessage>> {
        match self {
            #[cfg(windows)]
            Self::Windows(b) => b.remove_drive(device_id),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Self::Nix(b) => {
                let _ = device_id;
                b.reset()?;
                Ok(Vec::new())
            }
            #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
            Self::Unsupported => {
                let _ = device_id;
                Ok(Vec::new())
            }
        }
    }

    fn handle_server_device_announce_response(
        &mut self,
        pdu: ServerDeviceAnnounceResponse,
    ) -> PduResult<()> {
        match self {
            #[cfg(windows)]
            Self::Windows(b) => b.handle_server_device_announce_response(pdu),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Self::Nix(b) => b.handle_server_device_announce_response(pdu),
            #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
            Self::Unsupported => {
                let _ = pdu;
                Ok(())
            }
        }
    }

    fn handle_drive_io_request(&mut self, req: ServerDriveIoRequest) -> PduResult<Vec<SvcMessage>> {
        match self {
            #[cfg(windows)]
            Self::Windows(b) => b.handle_drive_io_request(req),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Self::Nix(b) => b.handle_drive_io_request(req),
            #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
            Self::Unsupported => {
                let _ = req;
                Err(pdu_other_err!("unsupported platform"))
            }
        }
    }

    fn handle_drive_device_control(
        &mut self,
        req: DecodedDeviceControlRequest<AnyIoCtlCode>,
    ) -> PduResult<Vec<SvcMessage>> {
        match self {
            #[cfg(windows)]
            Self::Windows(b) => b.handle_drive_device_control(req),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Self::Nix(b) => b.handle_drive_device_control(req),
            #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
            Self::Unsupported => {
                let _ = req;
                Err(pdu_other_err!("unsupported platform"))
            }
        }
    }

    fn poll_deferred_messages(&mut self) -> PduResult<Vec<SvcMessage>> {
        match self {
            #[cfg(windows)]
            Self::Windows(b) => b.poll_deferred_messages(),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Self::Nix(b) => b.poll_deferred_messages(),
            #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
            Self::Unsupported => Ok(Vec::new()),
        }
    }
}

fn drive_io_request_device_id(req: &ServerDriveIoRequest) -> u32 {
    match req {
        ServerDriveIoRequest::ServerCreateDriveRequest(r) => r.device_io_request.device_id,
        ServerDriveIoRequest::ServerDriveQueryInformationRequest(r) => {
            r.device_io_request.device_id
        }
        ServerDriveIoRequest::DeviceCloseRequest(r) => r.device_io_request.device_id,
        ServerDriveIoRequest::ServerDriveQueryDirectoryRequest(r) => r.device_io_request.device_id,
        ServerDriveIoRequest::ServerDriveNotifyChangeDirectoryRequest(r) => {
            r.device_io_request.device_id
        }
        ServerDriveIoRequest::ServerDriveQueryVolumeInformationRequest(r) => {
            r.device_io_request.device_id
        }
        ServerDriveIoRequest::DeviceControlRequest(r) => r.header.device_id,
        ServerDriveIoRequest::DeviceReadRequest(r) => r.device_io_request.device_id,
        ServerDriveIoRequest::DeviceWriteRequest(r) => r.device_io_request.device_id,
        ServerDriveIoRequest::DeviceFlushBuffersRequest(r) => r.device_io_request.device_id,
        ServerDriveIoRequest::ServerDriveSetInformationRequest(r) => r.device_io_request.device_id,
        ServerDriveIoRequest::ServerDriveLockControlRequest(r) => r.device_io_request.device_id,
        ServerDriveIoRequest::ServerDriveQuerySecurityRequest(r) => r.device_io_request.device_id,
        ServerDriveIoRequest::ServerDriveSetSecurityRequest(r) => r.device_io_request.device_id,
    }
}

fn validate_native_folder_root(
    device_id: u32,
    share_name: &str,
    path: &Path,
    read_only: bool,
) -> Result<(), FolderShareError> {
    #[cfg(windows)]
    {
        ironrdp_rdpdr_native::RedirectedDrive::new(device_id, share_name, path, read_only)
            .map(|_| ())
            .map_err(|err| FolderShareError::InvalidRootPath(err.to_string()))
    }

    #[cfg(not(windows))]
    {
        let _ = (device_id, share_name, read_only);
        if !path.is_absolute() {
            return Err(FolderShareError::InvalidRootPath(
                "shared folder path must be absolute".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Cleans trailing slashes while preserving drive roots (`C:\` or `/`) and strips verbatim `\\?\`.
fn sanitize_local_folder_path(raw: &Path) -> PathBuf {
    let text = raw.to_string_lossy();
    let trimmed = text.trim();
    #[cfg(windows)]
    {
        let without_verbatim = trimmed
            .strip_prefix(r"\\?\")
            .filter(|rest| {
                let bytes = rest.as_bytes();
                bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
            })
            .unwrap_or(trimmed);
        let replaced = without_verbatim.replace('/', "\\");
        let bytes = replaced.as_bytes();
        // Preserve `C:\` root, strip trailing backslashes from subdirectories (`C:\Work\` -> `C:\Work`).
        if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(format!("{replaced}\\"));
        }
        if bytes.len() > 3 {
            let stripped = replaced.trim_end_matches('\\');
            if stripped.len() == 2 && stripped.as_bytes()[1] == b':' {
                return PathBuf::from(format!("{stripped}\\"));
            }
            return PathBuf::from(stripped);
        }
        PathBuf::from(replaced)
    }

    #[cfg(not(windows))]
    {
        if trimmed == "/" {
            PathBuf::from("/")
        } else {
            PathBuf::from(trimmed.trim_end_matches('/'))
        }
    }
}

fn normalize_folder_key(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        s.replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        if s == "/" {
            "/".to_owned()
        } else {
            s.trim_end_matches('/').to_owned()
        }
    }
}

/// Derives a clean, unique, `RDPDR`-safe share name (exposed as `\\tsclient\<name>`)
/// from a local directory path.
pub fn derive_share_name<S: std::hash::BuildHasher>(
    path: &Path,
    used_lower_names: &HashSet<String, S>,
) -> String {
    let full = path.to_string_lossy();
    let trimmed_full = full.trim().trim_end_matches(['/', '\\']);
    let raw_base = {
        let bytes = trimmed_full.as_bytes();
        if trimmed_full.is_empty() {
            "SharedFolder".to_owned()
        } else if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            format!("Drive_{}", char::from(bytes[0]).to_ascii_uppercase())
        } else {
            trimmed_full
                .rsplit(['/', '\\'])
                .find(|seg| !seg.trim().is_empty())
                .map_or_else(|| "SharedFolder".to_owned(), ToOwned::to_owned)
        }
    };

    let sanitized: String = raw_base
        .chars()
        .map(|ch| {
            if ch.is_control()
                || matches!(
                    ch,
                    '\0' | '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                )
            {
                '_'
            } else {
                ch
            }
        })
        .collect();

    let trimmed = sanitized.trim().trim_matches('.').trim();
    let mut base: String = if trimmed.is_empty() {
        "SharedFolder".to_owned()
    } else {
        trimmed.chars().take(48).collect()
    };

    // Never collide with Windows logical drive-letter names (`A:`..`Z:`) if modified later.
    if base.len() == 2 && base.as_bytes()[0].is_ascii_alphabetic() && base.as_bytes()[1] == b':' {
        base = format!("Drive_{}", base.chars().next().unwrap_or('X'));
    }

    if !used_lower_names.contains(&base.to_ascii_lowercase()) {
        return base;
    }

    for suffix in 2u32..1000 {
        let candidate = format!("{base}-{suffix}");
        if !used_lower_names.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    format!("{base}-share")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "rdptab-rdpdr-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn derive_share_name_sanitizes_and_deduplicates() {
        let mut used = HashSet::new();
        let first = derive_share_name(Path::new("C:\\Work\\Exports"), &used);
        assert_eq!(first, "Exports");
        used.insert(first.to_ascii_lowercase());

        let dup = derive_share_name(Path::new("D:\\Backup\\Exports"), &used);
        assert_eq!(dup, "Exports-2");

        let root = derive_share_name(Path::new("C:\\"), &used);
        assert_eq!(root, "Drive_C");

        let dirty = derive_share_name(Path::new("C:\\Work\\a*b?c<d>"), &used);
        assert_eq!(dirty, "a_b_c_d_");

        let unix = derive_share_name(Path::new("/home/ops/Exports/"), &used);
        assert_eq!(unix, "Exports-2");

        let unix_root = derive_share_name(Path::new("/"), &used);
        assert_eq!(unix_root, "SharedFolder");
    }

    #[test]
    fn controller_defaults_to_zero_drives_with_hotplug_enabled() {
        let (controller, warnings) = FolderShareController::from_host_folders(&[], None, false);
        assert_eq!(warnings.len(), 0);
        assert_eq!(controller.count(), 0);

        let factory = controller.factory();
        let product = factory.build_rdpdr_backend().unwrap();
        assert_eq!(product.initial_drives().len(), 0);
        assert!(product.drive_hotplug());
    }

    #[test]
    fn controller_validates_deduplicates_and_survives_reconnect_factory_rebuild() {
        let dir_a = unique_temp_dir("alpha");
        let dir_b = unique_temp_dir("beta");
        let missing = dir_a.join("does-not-exist-xyz");

        let (controller, warnings) =
            FolderShareController::from_host_folders(&[dir_a.clone(), missing], None, false);
        assert_eq!(warnings.len(), 1);
        assert_eq!(controller.count(), 1);

        // Duplicate folder is rejected cleanly.
        assert!(matches!(
            controller.add_folder(&dir_a, false, None),
            Err(FolderShareError::AlreadyShared)
        ));

        // Hot-plugging a second folder updates live state and subsequent reconnect factories.
        let added = controller.add_folder(&dir_b, true, None).unwrap();
        assert!(added.read_only);
        assert_eq!(controller.count(), 2);

        let factory = controller.factory();
        let product = factory.build_rdpdr_backend().unwrap();
        assert_eq!(product.initial_drives().len(), 2);
        assert!(product.drive_hotplug());

        // Removing the hot-plugged folder updates subsequent reconnect products cleanly.
        let removed = controller.remove_folder(added.device_id, None).unwrap();
        assert_eq!(removed.device_id, added.device_id);
        let rebuilt = factory.build_rdpdr_backend().unwrap();
        assert_eq!(rebuilt.initial_drives().len(), 1);

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[cfg(windows)]
    #[test]
    fn real_windows_dynamic_backend_activates_announces_and_removes_folder() {
        let dir = unique_temp_dir("win-live");
        let (controller, warnings) = FolderShareController::from_host_folders(&[], None, false);
        assert_eq!(warnings.len(), 0);

        let factory = controller.factory();
        let product = factory.build_rdpdr_backend().unwrap();
        let (mut backend, initial) = product.into_parts();
        assert_eq!(initial.len(), 0);

        let entry = controller.add_folder(&dir, true, None).unwrap();
        backend.add_drive(entry.device_id).unwrap();
        backend
            .handle_server_device_announce_response(ServerDeviceAnnounceResponse {
                device_id: entry.device_id,
                result_code: NtStatus::SUCCESS,
            })
            .unwrap();
        assert_eq!(controller.list()[0].status, SharedFolderStatus::Mounted);

        let cancel_msgs = backend.remove_drive(entry.device_id).unwrap();
        assert!(cancel_msgs.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
