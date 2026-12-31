//! Live multi-tab `IronRDP` session supervisor, configuration builder, and unified
//! [`SessionHandle`] abstraction.

use std::collections::HashSet;
use std::error::Error as _;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ironrdp_client::audio::VolumeMode;
use ironrdp_client::config::{
    ClipboardType, Config, ConfigBuilder, Destination, SspiBackend,
    TransportKind as IronTransportKind,
};
use ironrdp_client::output_channel::output_channel;
use ironrdp_client::rdp::{RdpClient, RdpInputEvent, RdpInputSender, RdpOutputEvent};
use ironrdp_connector::{ConnectorError, ConnectorErrorKind};
use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp_session::SessionError;
use ironrdp_tls::CertificateValidation;
use rdptab_core::{HostEntry, TabId, TransportKind, TrustStore};
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::clipboard::{ClipboardAttachment, ClipboardProxySlot};
use crate::rdpdr::{FolderShareController, FolderShareError, SharedFolderEntry};

use crate::frame::{
    AutoReconnectResponder, DesktopFrameUpdate, DirtyRect, PointerBitmap, RemotePointer,
    SessionCommand, SessionEvent,
};
use crate::input::{InputOp, TabInputState};
use crate::resize::{DEFAULT_RESIZE_DEBOUNCE, ResizeDebouncer, ResizeTarget};
use crate::tls::{TofuContext, build_tofu_cert_callback};

/// Zeroized in-memory credentials passed into a live `IronRDP` session.
///
/// Never logged or persisted by `rdptab-engine`.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SessionCredentials {
    /// Target RDP account username (`user`, `DOMAIN\user`, or `user@domain`).
    pub username: String,
    /// Optional separate Windows domain / workgroup name.
    pub domain: Option<String>,
    /// Secret password, automatically zeroed when dropped.
    pub password: Zeroizing<String>,
    /// Optional separate RD Gateway username (defaults to server username when omitted).
    pub gateway_username: Option<String>,
    /// Optional separate RD Gateway password (defaults to server password when omitted).
    pub gateway_password: Option<Zeroizing<String>>,
}

impl fmt::Debug for SessionCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionCredentials")
            .field("username", &self.username)
            .field("domain", &self.domain)
            .field("password", &"[REDACTED]")
            .field("gateway_username", &self.gateway_username)
            .field(
                "gateway_password",
                &self.gateway_password.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Parameters required to start a live `IronRDP` session for one tab.
pub struct SessionConnectConfig {
    /// Target host settings.
    pub host: HostEntry,
    /// Ephemeral zeroized credentials (required for standard RDP; optional for Windows
    /// Hyper-V `VMConnect` current-user auth).
    pub credentials: Option<SessionCredentials>,
    /// Initial requested remote desktop width in physical pixels.
    pub initial_width: u16,
    /// Initial requested remote desktop height in physical pixels.
    pub initial_height: u16,
    /// Initial display scale factor percentage (`100..=500`).
    pub scale_factor: u32,
    /// Optional local keyboard layout ID (KLID on Windows, e.g. `0x0000_0409`).
    pub keyboard_layout: Option<u32>,
    /// Client hostname reported in RDP Client Core Data (max 15 ASCII chars).
    pub client_name: String,
    /// Maximum cookie-based auto-reconnect attempts (`0` disables auto-reconnect).
    pub auto_reconnect_attempts: u32,
    /// Shared persistent TLS TOFU pin store.
    pub trust_store: Arc<Mutex<TrustStore>>,
    /// Optional path to `known_certs.toml` for atomic saving on `TrustAndPin`.
    pub trust_store_path: Option<PathBuf>,
    /// Optional GUI wake callback triggered whenever a session event is emitted.
    pub wake_ui: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Optional main-thread clipboard attachment built from [`crate::TabClipboard::new`].
    ///
    /// `RDPTab` never allows `RdpClient::run()` to instantiate `WinClipboard` on its
    /// background session thread (which has no Win32 message loop or STA pump and would
    /// race across tabs). Clipboard redirection is only enabled when both `host.clipboard`
    /// is `true` and a main-thread attachment is supplied here.
    pub clipboard: Option<ClipboardAttachment>,
    /// Whether this tab's audio stream should start muted before `RdpClient::run()` begins
    /// (preventing startup audio blips on background or muted tabs; survives reconnects).
    pub initial_audio_muted: bool,
}

impl fmt::Debug for SessionConnectConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionConnectConfig")
            .field("host", &self.host)
            .field("credentials", &self.credentials)
            .field("initial_width", &self.initial_width)
            .field("initial_height", &self.initial_height)
            .field("scale_factor", &self.scale_factor)
            .field("keyboard_layout", &self.keyboard_layout)
            .field("client_name", &self.client_name)
            .field("auto_reconnect_attempts", &self.auto_reconnect_attempts)
            .field("trust_store_path", &self.trust_store_path)
            .field("has_clipboard", &self.clipboard.is_some())
            .field("initial_audio_muted", &self.initial_audio_muted)
            .finish_non_exhaustive()
    }
}

/// Errors encountered while assembling an `IronRDP` session configuration.
#[derive(Debug, Error)]
pub enum SessionConfigError {
    /// Credentials are required before initiating this connection.
    #[error("credentials are required to connect to {0}")]
    MissingCredentials(String),
    /// Requested transport is not supported on the current operating system.
    #[error("{0}")]
    UnsupportedPlatform(String),
    /// `IronRDP`'s `ConfigBuilder` rejected the assembled parameters.
    #[error("invalid IronRDP session configuration: {0}")]
    InvalidConfig(String),
}

/// Live-session control channels owned by [`SessionHandle`].
#[derive(Clone, Debug)]
struct LiveSessionHandle {
    input_sender: RdpInputSender,
    resize_tx: mpsc::Sender<ResizeTarget>,
    cancelled: Arc<AtomicBool>,
    graceful_close_requested: Arc<AtomicBool>,
    clipboard_proxy: Option<ClipboardProxySlot>,
    folder_shares: FolderShareController,
}

/// Control handle for either a live `IronRDP` session or a synthetic Slice 1 demo session.
#[derive(Clone, Debug)]
pub struct SessionHandle {
    inner: SessionHandleInner,
}

#[derive(Clone, Debug)]
enum SessionHandleInner {
    Live(LiveSessionHandle),
    Demo {
        cmd_tx: mpsc::Sender<SessionCommand>,
        folder_shares: FolderShareController,
    },
}

impl SessionHandle {
    pub(crate) fn from_demo(cmd_tx: mpsc::Sender<SessionCommand>) -> Self {
        let (folder_shares, _) = FolderShareController::from_host_folders(&[], None, true);
        Self {
            inner: SessionHandleInner::Demo {
                cmd_tx,
                folder_shares,
            },
        }
    }

    /// Returns `true` when backed by a real `IronRDP` network session.
    pub fn is_live(&self) -> bool {
        matches!(self.inner, SessionHandleInner::Live(_))
    }

    /// Applies high-level keyboard/mouse operations to `state` and enqueues the resulting
    /// `FastPath` PDU batch without desynchronizing `state` if the queue is temporarily full.
    ///
    /// Returns `false` only when the session input queue is currently full (caller may retry).
    pub fn send_input_ops(
        &self,
        state: &mut TabInputState,
        ops: impl IntoIterator<Item = InputOp>,
    ) -> bool {
        match &self.inner {
            SessionHandleInner::Live(live) => {
                let permit = match live.input_sender.try_reserve() {
                    Ok(permit) => permit,
                    Err(mpsc::error::TrySendError::Full(())) => return false,
                    Err(mpsc::error::TrySendError::Closed(())) => return true,
                };
                let events = state.apply(ops);
                if !events.is_empty() {
                    permit.send(RdpInputEvent::FastPath(events));
                }
                true
            }
            SessionHandleInner::Demo { .. } => true,
        }
    }

    /// Releases every held key and mouse button tracked in `state` (called on focus loss or tab switch).
    pub fn release_all_input(&self, state: &mut TabInputState) -> bool {
        match &self.inner {
            SessionHandleInner::Live(live) => {
                let permit = match live.input_sender.try_reserve() {
                    Ok(permit) => permit,
                    Err(mpsc::error::TrySendError::Full(())) => return false,
                    Err(mpsc::error::TrySendError::Closed(())) => return true,
                };
                let events = state.release_all();
                if !events.is_empty() {
                    permit.send(RdpInputEvent::FastPath(events));
                }
                true
            }
            SessionHandleInner::Demo { .. } => true,
        }
    }

    /// Sends a synthetic `Ctrl+Alt+Del` secure attention sequence to the remote host.
    pub fn send_ctrl_alt_del(&self) -> bool {
        match &self.inner {
            SessionHandleInner::Live(live) => live
                .input_sender
                .try_send(RdpInputEvent::FastPath(
                    TabInputState::ctrl_alt_del_sequence(),
                ))
                .is_ok(),
            SessionHandleInner::Demo { .. } => false,
        }
    }

    /// Queues a debounced dynamic remote desktop resize request (`MS-RDPEDISP`).
    pub fn request_resize(&self, width: u16, height: u16, scale_factor: u32) {
        let target = ResizeTarget::sanitized(width, height, scale_factor);
        match &self.inner {
            SessionHandleInner::Live(live) => {
                let _ = live.resize_tx.try_send(target);
            }
            SessionHandleInner::Demo { cmd_tx, .. } => {
                let _ = cmd_tx.try_send(SessionCommand::Resize {
                    width: target.width,
                    height: target.height,
                });
            }
        }
    }

    /// Updates local clipboard sync state (wired for Slice 4 active-tab arbitration).
    pub fn set_clipboard_active(&self, active: bool) {
        if let SessionHandleInner::Demo { cmd_tx, .. } = &self.inner {
            let _ = cmd_tx.try_send(SessionCommand::SetClipboardActive(active));
        }
    }

    /// Updates live per-session audio playback state lock-free without touching other tabs.
    ///
    /// Persists across auto-reconnects, server redirects, and all `IronRDP` audio channels
    /// while keeping ring-buffer pacing and `WaveConfirm` timing intact.
    pub fn set_audio_enabled(&self, enabled: bool) {
        match &self.inner {
            SessionHandleInner::Live(live) => {
                live.input_sender.set_audio_muted(!enabled);
            }
            SessionHandleInner::Demo { cmd_tx, .. } => {
                let _ = cmd_tx.try_send(SessionCommand::SetAudioEnabled(enabled));
            }
        }
    }

    /// Returns `true` when this session's audio playback is currently unmuted.
    pub fn is_audio_enabled(&self) -> bool {
        match &self.inner {
            SessionHandleInner::Live(live) => !live.input_sender.is_audio_muted(),
            SessionHandleInner::Demo { .. } => true,
        }
    }

    /// Sets per-session software audio gain (`0.0..=1.0`, clamped; `NaN` becomes `0.0`),
    /// multiplying remote `VolumePdu` updates without affecting other tabs.
    pub fn set_audio_gain(&self, gain: f32) {
        if let SessionHandleInner::Live(live) = &self.inner {
            live.input_sender.set_audio_gain(gain);
        }
    }

    /// Returns this session's current host-side software audio gain (`0.0..=1.0`).
    pub fn audio_gain(&self) -> f32 {
        match &self.inner {
            SessionHandleInner::Live(live) => live.input_sender.audio_gain(),
            SessionHandleInner::Demo { .. } => 1.0,
        }
    }

    /// Returns a snapshot of every explicitly redirected local folder for this session.
    pub fn shared_folders(&self) -> Vec<SharedFolderEntry> {
        match &self.inner {
            SessionHandleInner::Live(live) => live.folder_shares.list(),
            SessionHandleInner::Demo { folder_shares, .. } => folder_shares.list(),
        }
    }

    /// Returns the number of currently shared local folders for this session.
    pub fn shared_folder_count(&self) -> usize {
        match &self.inner {
            SessionHandleInner::Live(live) => live.folder_shares.count(),
            SessionHandleInner::Demo { folder_shares, .. } => folder_shares.count(),
        }
    }

    /// Explicitly shares and live hot-plugs a local folder into this session (`\\tsclient\<name>`).
    pub fn add_shared_folder(
        &self,
        path: &Path,
        read_only: bool,
    ) -> Result<SharedFolderEntry, FolderShareError> {
        match &self.inner {
            SessionHandleInner::Live(live) => {
                live.folder_shares
                    .add_folder(path, read_only, Some(&live.input_sender))
            }
            SessionHandleInner::Demo { folder_shares, .. } => {
                folder_shares.add_folder(path, read_only, None)
            }
        }
    }

    /// Live unmounts a previously shared local folder from this session.
    pub fn remove_shared_folder(
        &self,
        device_id: u32,
    ) -> Result<SharedFolderEntry, FolderShareError> {
        match &self.inner {
            SessionHandleInner::Live(live) => live
                .folder_shares
                .remove_folder(device_id, Some(&live.input_sender)),
            SessionHandleInner::Demo { folder_shares, .. } => {
                folder_shares.remove_folder(device_id, None)
            }
        }
    }

    /// Requests a graceful RDP disconnect (sends Shutdown Request PDU if active).
    pub fn disconnect_graceful(&self) {
        match &self.inner {
            SessionHandleInner::Live(live) => {
                if let Some(proxy) = &live.clipboard_proxy {
                    proxy.close();
                }
                live.graceful_close_requested.store(true, Ordering::Release);
                live.cancelled.store(true, Ordering::Release);
                live.input_sender.request_graceful_close();
            }
            SessionHandleInner::Demo { cmd_tx, .. } => {
                let _ = cmd_tx.try_send(SessionCommand::Disconnect);
            }
        }
    }

    /// Immediately cancels any in-flight handshake, TLS prompt, or active session.
    pub fn disconnect_immediate(&self) {
        match &self.inner {
            SessionHandleInner::Live(live) => {
                if let Some(proxy) = &live.clipboard_proxy {
                    proxy.close();
                }
                live.graceful_close_requested.store(true, Ordering::Release);
                live.cancelled.store(true, Ordering::Release);
                live.input_sender.request_close();
            }
            SessionHandleInner::Demo { cmd_tx, .. } => {
                let _ = cmd_tx.try_send(SessionCommand::Disconnect);
            }
        }
    }
}

/// Builds a validated `ironrdp_client::config::Config` using the best native backend
/// on the current operating system.
pub fn build_ironrdp_config(
    tab_id: TabId,
    connect: &SessionConnectConfig,
    event_tx: mpsc::Sender<SessionEvent>,
    cancelled: Arc<AtomicBool>,
) -> Result<Config, SessionConfigError> {
    let initial = ResizeTarget::sanitized(
        connect.initial_width,
        connect.initial_height,
        connect.scale_factor,
    );

    let destination = Destination::from_parts(connect.host.address.clone(), connect.host.port);

    let tofu_callback = build_tofu_cert_callback(TofuContext {
        tab_id,
        trust_store: Arc::clone(&connect.trust_store),
        trust_store_path: connect.trust_store_path.clone(),
        session_trusted: Arc::new(Mutex::new(HashSet::new())),
        event_tx,
        cancelled,
        wake_ui: connect.wake_ui.clone(),
    });

    let mut builder = ConfigBuilder::new()
        .with_destination(destination)
        .with_desktop_width(initial.width)
        .with_desktop_height(initial.height)
        .with_desktop_scale_factor(initial.scale_factor)
        .with_certificate_validation(CertificateValidation::Strict)
        .with_certificate_validation_callback(tofu_callback)
        .with_graphics_pipeline(true)
        .with_parallel_graphics(true)
        .with_sound(connect.host.audio)
        // Always use per-stream software volume in multi-tab RDPTab so one tab's remote
        // `VolumePdu` never mutates Windows' process-wide WASAPI `SessionVolume`.
        .with_audio_volume_mode(VolumeMode::Software)
        .with_clipboard(resolve_clipboard_type(
            connect.host.clipboard,
            connect.clipboard.is_some(),
        ))
        // Enable RDPDR with explicit opt-in folder sharing + live drive hot-plug capability
        // (zero drives are announced unless configured in `host.shared_folders` or added live).
        .with_rdpdr(true)
        .with_client_build(client_build_number())
        .with_client_dir("C:\\Windows\\System32\\mstscax.dll")
        .with_client_name(connect.client_name.clone())
        .with_platform(current_platform_type());

    if let Some(klid) = connect.keyboard_layout {
        builder = builder.with_keyboard_layout(klid);
    }

    // Best native SSPI backend per OS:
    // - Windows: native Windows SSPI (`ironrdp-sspi-native` -> Negotiate/Kerberos/NTLM/CredSSP)
    // - macOS/Linux: pure-Rust `sspi`
    #[cfg(windows)]
    {
        builder = builder.with_sspi_backend(SspiBackend::Windows);
    }
    #[cfg(not(windows))]
    {
        builder = builder.with_sspi_backend(SspiBackend::Sspi);
    }

    // Configure transport (Standard TCP/TLS, RD Gateway, or Windows Hyper-V VMConnect).
    builder = apply_transport_config(builder, connect)?;

    // Populate credentials (or validate that current-user VMConnect covers them).
    builder = apply_credentials_config(builder, connect)?;

    builder
        .build()
        .map_err(|err| SessionConfigError::InvalidConfig(err.to_string()))
}

// Returns `Err(UnsupportedPlatform)` on non-Windows targets when Hyper-V VMConnect is requested.
#[allow(clippy::unnecessary_wraps)]
fn apply_transport_config(
    mut builder: ConfigBuilder,
    connect: &SessionConnectConfig,
) -> Result<ConfigBuilder, SessionConfigError> {
    match &connect.host.transport {
        TransportKind::Standard => {
            if let Some(gateway) = &connect.host.gateway {
                let gw_endpoint = normalize_gateway_endpoint(gateway);
                builder = builder.with_transport(IronTransportKind::Gateway {
                    endpoint: gw_endpoint,
                    prefer_direct: false,
                });
            }
        }
        TransportKind::HyperVVmConnect {
            vm_id,
            enhanced_mode,
        } => {
            #[cfg(windows)]
            {
                let mode = if *enhanced_mode {
                    ironrdp_client::config::VmConnectMode::Enhanced
                } else {
                    ironrdp_client::config::VmConnectMode::Basic
                };
                builder = builder.with_vmconnect_mode(vm_id.clone(), mode);
                if connect.credentials.is_none() {
                    builder = builder.with_vmconnect_current_user(true);
                }
            }
            #[cfg(not(windows))]
            {
                let _ = (vm_id, enhanced_mode);
                return Err(SessionConfigError::UnsupportedPlatform(
                    "Hyper-V VMConnect is only supported on Windows".to_owned(),
                ));
            }
        }
    }
    Ok(builder)
}

fn apply_credentials_config(
    mut builder: ConfigBuilder,
    connect: &SessionConnectConfig,
) -> Result<ConfigBuilder, SessionConfigError> {
    if let Some(creds) = &connect.credentials {
        builder = builder
            .with_username(creds.username.clone())
            .with_password(creds.password.as_str().to_owned());
        if let Some(domain) = creds
            .domain
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            builder = builder.with_domain(domain.to_owned());
        } else if let Some(domain) = connect
            .host
            .domain
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            builder = builder.with_domain(domain.to_owned());
        }

        if connect.host.gateway.is_some()
            && matches!(connect.host.transport, TransportKind::Standard)
        {
            let gw_user = creds.gateway_username.clone().unwrap_or_else(|| {
                format_qualified_username(&creds.username, creds.domain.as_deref())
            });
            let gw_pass = creds.gateway_password.as_ref().map_or_else(
                || creds.password.as_str().to_owned(),
                |p| p.as_str().to_owned(),
            );
            builder = builder
                .with_gateway_username(gw_user)
                .with_gateway_password(gw_pass);
        }
    } else {
        let allows_credential_free = cfg!(windows)
            && matches!(
                connect.host.transport,
                TransportKind::HyperVVmConnect { .. }
            );
        if !allows_credential_free {
            return Err(SessionConfigError::MissingCredentials(
                connect.host.endpoint(),
            ));
        }
    }
    Ok(builder)
}

/// Spawns a live supervised `IronRDP` session task on `rt` for `tab_id`.
///
/// The session streams dirty-rect [`DesktopFrameUpdate`]s directly from
/// `RdpOutputEvent::DesktopUpdate`, forwards remote pointer bitmaps and status updates,
/// and applies 250 ms debounced `MS-RDPEDISP` resizes automatically.
pub fn spawn_live_session(
    rt: &tokio::runtime::Handle,
    tab_id: TabId,
    mut connect: SessionConnectConfig,
    event_tx: mpsc::Sender<SessionEvent>,
) -> Result<SessionHandle, SessionConfigError> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let graceful_close_requested = Arc::new(AtomicBool::new(false));
    let wake_ui = connect.wake_ui.clone();
    let initial = ResizeTarget::sanitized(
        connect.initial_width,
        connect.initial_height,
        connect.scale_factor,
    );
    let auto_reconnect_attempts = connect.auto_reconnect_attempts;

    let config = build_ironrdp_config(tab_id, &connect, event_tx.clone(), Arc::clone(&cancelled))?;
    let clipboard_attachment = if connect.host.clipboard {
        connect.clipboard.take()
    } else {
        None
    };

    let (folder_shares, folder_warnings) = FolderShareController::from_host_folders(
        &connect.host.shared_folders,
        wake_ui.clone(),
        false,
    );
    for warning in folder_warnings {
        warn!(tab_id = tab_id.0, "{warning}");
    }

    let (output_tx, output_rx) = output_channel(128);
    let mut client = RdpClient::new(config, output_tx)
        .with_desktop_updates()
        .with_rdpdr_backend_factory(folder_shares.factory());
    let input_sender = client.input_sender();
    let clipboard_proxy = if let Some(attachment) = clipboard_attachment {
        let (factory, proxy) = attachment.bind_and_into_parts(&input_sender);
        client = client.with_cliprdr_backend_factory(factory);
        proxy
    } else {
        None
    };
    if auto_reconnect_attempts > 0 {
        client = client.with_auto_reconnect(auto_reconnect_attempts);
    }
    // Apply initial mute BEFORE `client.run()` starts so background or muted tabs never
    // emit a startup audio blip, and keep it intact across reconnects/redirects.
    input_sender.set_audio_muted(connect.initial_audio_muted);

    let (resize_tx, resize_rx) = mpsc::channel::<ResizeTarget>(16);

    let handle = SessionHandle {
        inner: SessionHandleInner::Live(LiveSessionHandle {
            input_sender: input_sender.clone(),
            resize_tx,
            cancelled: Arc::clone(&cancelled),
            graceful_close_requested: Arc::clone(&graceful_close_requested),
            clipboard_proxy: clipboard_proxy.clone(),
            folder_shares,
        }),
    };

    // Run `RdpClient::run()` on a dedicated per-tab OS thread driving `Handle::block_on`.
    // `RdpClient::run()` is `!Send` on Windows (`ConnectionTimer` / optional OS handles),
    // so driving it with `Handle::block_on` reuses the shared Tokio I/O reactor while
    // isolating blocking TLS TOFU callbacks off Tokio's worker pool. Clipboard factories
    // are always injected from the main STA GUI thread rather than created here.
    let rt_for_client = rt.clone();
    let thread_name = format!("rdptab-rdp-{}", tab_id.0);
    std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            rt_for_client.block_on(client.run());
            if let Some(proxy) = clipboard_proxy {
                proxy.close();
            }
        })
        .map_err(|err| {
            SessionConfigError::InvalidConfig(format!("failed to spawn RDP session thread: {err}"))
        })?;

    // Spawn the per-tab output + resize-debounce supervisor task on the shared runtime.
    rt.spawn(run_supervisor_loop(SupervisorArgs {
        tab_id,
        initial,
        output_rx,
        resize_rx,
        event_tx,
        input_sender,
        cancelled,
        graceful_close_requested,
        wake_ui,
    }));

    Ok(handle)
}

struct SupervisorArgs {
    tab_id: TabId,
    initial: ResizeTarget,
    output_rx: ironrdp_client::output_channel::OutputEventReceiver,
    resize_rx: mpsc::Receiver<ResizeTarget>,
    event_tx: mpsc::Sender<SessionEvent>,
    input_sender: RdpInputSender,
    cancelled: Arc<AtomicBool>,
    graceful_close_requested: Arc<AtomicBool>,
    wake_ui: Option<Arc<dyn Fn() + Send + Sync>>,
}

async fn run_supervisor_loop(mut args: SupervisorArgs) {
    let mut debouncer = ResizeDebouncer::new(args.initial, DEFAULT_RESIZE_DEBOUNCE);
    let mut current_width = args.initial.width;
    let mut current_height = args.initial.height;
    let mut is_live = false;

    loop {
        let resize_deadline = debouncer
            .next_deadline()
            .map(tokio::time::Instant::from_std);

        tokio::select! {
            biased;

            maybe_event = args.output_rx.recv() => {
                let Some(ev) = maybe_event else {
                    break;
                };
                let outgoing = translate_output_event(
                    args.tab_id,
                    ev,
                    &mut current_width,
                    &mut current_height,
                    &mut is_live,
                    &mut debouncer,
                    &args.graceful_close_requested,
                );
                if let Some(session_ev) = outgoing {
                    let is_terminal = matches!(
                        session_ev,
                        SessionEvent::Disconnected { .. } | SessionEvent::Failed { .. }
                    );
                    let send_err = args.event_tx.send(session_ev).await.is_err();
                    if let Some(cb) = &args.wake_ui {
                        cb();
                    }
                    if send_err {
                        args.cancelled.store(true, Ordering::Release);
                        args.input_sender.request_close();
                        break;
                    }
                    if is_terminal {
                        break;
                    }
                }
            }

            maybe_resize = args.resize_rx.recv() => {
                if let Some(target) = maybe_resize {
                    debouncer.request(target, Instant::now());
                }
            }

            () = async {
                match resize_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => {
                if is_live
                    && let Some(target) = debouncer.take_ready(Instant::now())
                {
                    debug!(
                        tab_id = args.tab_id.0,
                        width = target.width,
                        height = target.height,
                        scale = target.scale_factor,
                        "Dispatching debounced Display Control resize"
                    );
                    let _ = args.input_sender.try_send(RdpInputEvent::Resize {
                        width: target.width,
                        height: target.height,
                        scale_factor: target.scale_factor,
                        physical_size: None,
                    });
                }
            }
        }
    }
}

#[allow(clippy::too_many_lines)]
fn translate_output_event(
    tab_id: TabId,
    event: RdpOutputEvent,
    current_width: &mut u16,
    current_height: &mut u16,
    is_live: &mut bool,
    debouncer: &mut ResizeDebouncer,
    graceful_close_requested: &AtomicBool,
) -> Option<SessionEvent> {
    match event {
        RdpOutputEvent::Authentication {
            certificate,
            kerberos,
        } => Some(SessionEvent::AuthInfo {
            tab_id,
            certificate,
            kerberos,
        }),
        RdpOutputEvent::Connected => {
            *is_live = true;
            graceful_close_requested.store(false, Ordering::Release);
            info!(tab_id = tab_id.0, "RDP session connected");
            Some(SessionEvent::Connected {
                tab_id,
                width: *current_width,
                height: *current_height,
            })
        }
        RdpOutputEvent::DesktopSize(size) => {
            *current_width = size.width;
            *current_height = size.height;
            debouncer.record_server_size(size.width, size.height);
            Some(SessionEvent::DesktopSizeChanged {
                tab_id,
                width: size.width,
                height: size.height,
            })
        }
        RdpOutputEvent::DesktopUpdate(update) => {
            let w = update.width().get();
            let h = update.height().get();
            if *current_width != w || *current_height != h {
                *current_width = w;
                *current_height = h;
                debouncer.record_server_size(w, h);
            }
            DesktopFrameUpdate::from_ironrdp(update).map(|frame| SessionEvent::Frame {
                tab_id,
                update: frame,
            })
        }
        RdpOutputEvent::Image {
            buffer,
            width,
            height,
        } => {
            *current_width = width.get();
            *current_height = height.get();
            debouncer.record_server_size(width.get(), height.get());
            let region = DirtyRect::full(width, height);
            DesktopFrameUpdate::new(buffer, width, height, region).map(|frame| {
                SessionEvent::Frame {
                    tab_id,
                    update: frame,
                }
            })
        }
        RdpOutputEvent::PointerDefault => Some(SessionEvent::Pointer {
            tab_id,
            pointer: RemotePointer::Default,
        }),
        RdpOutputEvent::PointerHidden => Some(SessionEvent::Pointer {
            tab_id,
            pointer: RemotePointer::Hidden,
        }),
        RdpOutputEvent::PointerBitmap(ptr) => Some(SessionEvent::Pointer {
            tab_id,
            pointer: RemotePointer::Bitmap(Arc::new(PointerBitmap::from_decoded(&ptr))),
        }),
        RdpOutputEvent::PointerPosition { x, y } => {
            Some(SessionEvent::PointerPosition { tab_id, x, y })
        }
        RdpOutputEvent::NetworkCharacteristics {
            bandwidth_kbps,
            average_rtt_ms,
            ..
        } => Some(SessionEvent::NetworkStats {
            tab_id,
            rtt_ms: average_rtt_ms,
            bandwidth_kbps,
        }),
        RdpOutputEvent::GatewayTransportUsed(via_gateway) => Some(SessionEvent::GatewayStatus {
            tab_id,
            via_gateway,
        }),
        RdpOutputEvent::AutoReconnecting {
            attempt,
            maximum_attempts,
            response,
            ..
        } => {
            *is_live = false;
            Some(SessionEvent::AutoReconnecting {
                tab_id,
                attempt,
                max_attempts: maximum_attempts,
                responder: AutoReconnectResponder::new(response),
            })
        }
        RdpOutputEvent::AutoReconnected => {
            *is_live = true;
            graceful_close_requested.store(false, Ordering::Release);
            Some(SessionEvent::AutoReconnected { tab_id })
        }
        RdpOutputEvent::LogonError(info) => Some(SessionEvent::LogonError {
            tab_id,
            message: format!("{info:?}"),
        }),
        RdpOutputEvent::ServerStatus(status) => Some(SessionEvent::ServerStatus {
            tab_id,
            description: status
                .description()
                .unwrap_or("Preparing remote session")
                .to_owned(),
        }),
        RdpOutputEvent::ConnectionFailure(err) => {
            *is_live = false;
            let (message, auth_error) = classify_connector_error(&err);
            warn!(tab_id = tab_id.0, auth_error, error = %message, "RDP connection failed");
            Some(SessionEvent::Failed {
                tab_id,
                error: message,
                auth_error,
            })
        }
        RdpOutputEvent::Terminated(result) => {
            *is_live = false;
            match result {
                Ok(reason) => Some(SessionEvent::Disconnected {
                    tab_id,
                    reason: reason.to_string(),
                }),
                Err(err) => {
                    if graceful_close_requested.load(Ordering::Acquire)
                        && is_expected_shutdown_error(&err)
                    {
                        Some(SessionEvent::Disconnected {
                            tab_id,
                            reason: "Disconnected by user".to_owned(),
                        })
                    } else {
                        let message = format_error_chain(&err);
                        warn!(tab_id = tab_id.0, error = %message, "RDP session terminated with error");
                        Some(SessionEvent::Failed {
                            tab_id,
                            error: message,
                            auth_error: false,
                        })
                    }
                }
            }
        }
        _ => None,
    }
}

/// Formats an error along with its `.source()` chain (deduplicating repeated messages) so
/// diagnostics surface the underlying protocol/TLS/I/O cause instead of only a top-level wrapper.
fn format_error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut parts = vec![error.to_string()];
    let mut cur = error.source();
    while let Some(src) = cur {
        let msg = src.to_string();
        if !msg.is_empty() && parts.last().is_none_or(|prev| prev != &msg) {
            parts.push(msg);
        }
        if parts.len() >= 4 {
            break;
        }
        cur = src.source();
    }
    parts.join(": ")
}

/// Classifies an `IronRDP` [`ConnectorError`] into a concise message and whether credentials
/// were rejected (signaling the UI to offer re-prompting or forgetting saved OS credentials).
pub fn classify_connector_error(error: &ConnectorError) -> (String, bool) {
    let auth_error = matches!(
        error.kind(),
        ConnectorErrorKind::Credssp(_)
            | ConnectorErrorKind::AccessDenied
            | ConnectorErrorKind::Rdstls(_)
            | ConnectorErrorKind::EntraAuth(_)
    );
    (format_error_chain(error), auth_error)
}

/// Returns `true` when `error` is a benign transport EOF/reset caused by a user-initiated close.
pub fn is_expected_shutdown_error(error: &SessionError) -> bool {
    use std::io::ErrorKind;

    let mut source = error.source();
    while let Some(err) = source {
        if let Some(io) = err.downcast_ref::<std::io::Error>()
            && matches!(
                io.kind(),
                ErrorKind::UnexpectedEof
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::ConnectionReset
                    | ErrorKind::BrokenPipe
            )
        {
            return true;
        }
        source = err.source();
    }
    false
}

/// Resolves the effective `IronRDP` clipboard channel mode.
///
/// Never returns [`ClipboardType::Enable`] unless a caller-owned main-thread clipboard
/// factory was injected, preventing `RdpClient::run()` from creating a non-STA
/// `WinClipboard` without a Win32 message pump on its background session thread.
const fn resolve_clipboard_type(host_enabled: bool, has_factory: bool) -> ClipboardType {
    if host_enabled && has_factory {
        ClipboardType::Enable
    } else {
        ClipboardType::Disable
    }
}

fn normalize_gateway_endpoint(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains(':') {
        trimmed.to_owned()
    } else {
        format!("{trimmed}:443")
    }
}

fn format_qualified_username(username: &str, domain: Option<&str>) -> String {
    match domain.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) if !username.contains('\\') && !username.contains('@') => {
            format!("{d}\\{username}")
        }
        _ => username.to_owned(),
    }
}

fn client_build_number() -> u32 {
    let major: u32 = env!("CARGO_PKG_VERSION_MAJOR").parse().unwrap_or(0);
    let minor: u32 = env!("CARGO_PKG_VERSION_MINOR").parse().unwrap_or(1);
    let patch: u32 = env!("CARGO_PKG_VERSION_PATCH").parse().unwrap_or(0);
    major * 10_000 + minor * 100 + patch
}

const fn current_platform_type() -> MajorPlatformType {
    #[cfg(windows)]
    {
        MajorPlatformType::WINDOWS
    }
    #[cfg(target_os = "macos")]
    {
        MajorPlatformType::MACINTOSH
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        MajorPlatformType::UNIX
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_connect_config(creds: Option<SessionCredentials>) -> SessionConnectConfig {
        SessionConnectConfig {
            host: HostEntry::from_quick_connect("win-01.example.invalid:3389").unwrap(),
            credentials: creds,
            initial_width: 1361,
            initial_height: 769,
            scale_factor: 125,
            keyboard_layout: Some(0x0000_0409),
            client_name: "RDPTAB-TEST".to_owned(),
            auto_reconnect_attempts: 3,
            trust_store: Arc::new(Mutex::new(TrustStore::default())),
            trust_store_path: None,
            wake_ui: None,
            clipboard: None,
            initial_audio_muted: false,
        }
    }

    #[test]
    fn session_credentials_debug_redacts_secrets() {
        let creds = SessionCredentials {
            username: "ops".to_owned(),
            domain: Some("LAB".to_owned()),
            password: Zeroizing::new("secret-rdp-pass".to_owned()),
            gateway_username: Some("LAB\\gwops".to_owned()),
            gateway_password: Some(Zeroizing::new("secret-gw-pass".to_owned())),
        };
        let dbg = format!("{creds:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains("secret-rdp-pass"));
        assert!(!dbg.contains("secret-gw-pass"));
    }

    #[test]
    fn build_ironrdp_config_requires_credentials_for_standard_rdp() {
        let (tx, _rx) = mpsc::channel(4);
        let cfg = sample_connect_config(None);
        let err =
            build_ironrdp_config(TabId(1), &cfg, tx, Arc::new(AtomicBool::new(false))).unwrap_err();
        assert!(matches!(err, SessionConfigError::MissingCredentials(_)));
    }

    #[test]
    fn build_ironrdp_config_enables_strict_tls_egfx_parallel_and_native_sspi() {
        let (tx, _rx) = mpsc::channel(4);
        let creds = SessionCredentials {
            username: "ops".to_owned(),
            domain: Some("LAB".to_owned()),
            password: Zeroizing::new("hunter2".to_owned()),
            gateway_username: None,
            gateway_password: None,
        };
        let cfg = sample_connect_config(Some(creds));
        let built =
            build_ironrdp_config(TabId(1), &cfg, tx, Arc::new(AtomicBool::new(false))).unwrap();

        assert_eq!(built.destination().name(), "win-01.example.invalid");
        assert_eq!(built.destination().port(), 3389);
        assert_eq!(
            built.certificate_validation(),
            CertificateValidation::Strict
        );
        assert!(built.certificate_validation_callback().is_some());
        assert!(built.parallel_graphics_enabled());
        assert_eq!(built.connector().desktop_size.width, 1360);
        assert_eq!(built.connector().desktop_size.height, 769);
        assert!(built.connector().support_dyn_vc_gfx_protocol);
        assert_eq!(built.channels().audio.volume_mode, VolumeMode::Software);
        assert!(matches!(built.channels().clipboard, ClipboardType::Disable));
    }

    #[test]
    fn resolve_clipboard_type_requires_both_host_opt_in_and_factory() {
        assert!(matches!(
            resolve_clipboard_type(false, false),
            ClipboardType::Disable
        ));
        assert!(matches!(
            resolve_clipboard_type(true, false),
            ClipboardType::Disable
        ));
        assert!(matches!(
            resolve_clipboard_type(false, true),
            ClipboardType::Disable
        ));
        assert!(matches!(
            resolve_clipboard_type(true, true),
            ClipboardType::Enable
        ));
    }

    #[test]
    fn build_ironrdp_config_wires_gateway_transport() {
        let (tx, _rx) = mpsc::channel(4);
        let creds = SessionCredentials {
            username: "ops".to_owned(),
            domain: Some("CORP".to_owned()),
            password: Zeroizing::new("pass".to_owned()),
            gateway_username: None,
            gateway_password: None,
        };
        let mut cfg = sample_connect_config(Some(creds));
        cfg.host.gateway = Some("rdgw.example.invalid".to_owned());
        let built =
            build_ironrdp_config(TabId(2), &cfg, tx, Arc::new(AtomicBool::new(false))).unwrap();
        assert!(matches!(
            built.transport(),
            ironrdp_client::config::Transport::Gateway(gw) if gw.endpoint == "rdgw.example.invalid:443"
        ));
    }

    #[test]
    fn normalize_gateway_adds_default_https_port() {
        assert_eq!(
            normalize_gateway_endpoint("gw.example.invalid"),
            "gw.example.invalid:443"
        );
        assert_eq!(
            normalize_gateway_endpoint("gw.example.invalid:8443"),
            "gw.example.invalid:8443"
        );
    }

    #[test]
    fn live_session_cancels_promptly_under_hung_tcp_peer() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        // Bind a loopback listener that accepts TCP and stalls forever without replying.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept_thread = std::thread::spawn(move || {
            let _held_conn = listener.accept();
            std::thread::sleep(std::time::Duration::from_secs(2));
        });

        let mut cfg = sample_connect_config(Some(SessionCredentials {
            username: "tester".to_owned(),
            domain: None,
            password: Zeroizing::new("pass".to_owned()),
            gateway_username: None,
            gateway_password: None,
        }));
        cfg.host.address = "127.0.0.1".to_owned();
        cfg.host.port = port;
        cfg.initial_audio_muted = true;

        let (tx, mut rx) = mpsc::channel(16);
        let handle = spawn_live_session(rt.handle(), TabId(42), cfg, tx).unwrap();

        // Pre-run initial mute and live lock-free gain/mute toggles must take effect immediately.
        assert!(!handle.is_audio_enabled());
        handle.set_audio_enabled(true);
        assert!(handle.is_audio_enabled());
        handle.set_audio_gain(0.5);
        assert!((handle.audio_gain() - 0.5).abs() < 0.01);
        handle.set_audio_gain(f32::NAN);
        assert!(handle.audio_gain().abs() < f32::EPSILON);
        handle.set_audio_enabled(false);
        assert!(!handle.is_audio_enabled());

        // Give the TCP connect a brief moment to stall on X.224 read, then cancel immediately.
        std::thread::sleep(std::time::Duration::from_millis(80));
        let t0 = Instant::now();
        handle.disconnect_immediate();

        let terminal = rt.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                while let Some(ev) = rx.recv().await {
                    if matches!(
                        ev,
                        SessionEvent::Disconnected { .. } | SessionEvent::Failed { .. }
                    ) {
                        return Some(ev);
                    }
                }
                None
            })
            .await
            .ok()
            .flatten()
        });

        assert!(
            t0.elapsed() < std::time::Duration::from_secs(2),
            "hung session took too long to cancel: {:?}",
            t0.elapsed()
        );
        assert!(
            matches!(terminal, Some(SessionEvent::Disconnected { .. })),
            "expected clean Disconnected on immediate cancel, got {terminal:?}"
        );
        drop(accept_thread);
    }

    #[test]
    fn format_error_chain_includes_nested_causes_without_duplicates() {
        #[derive(Debug)]
        struct ChainErr {
            msg: &'static str,
            src: Option<Box<dyn std::error::Error + 'static>>,
        }
        impl fmt::Display for ChainErr {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.msg)
            }
        }
        impl std::error::Error for ChainErr {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                self.src.as_deref()
            }
        }

        let err = ChainErr {
            msg: "[ClientNewLicenseRequest] custom error",
            src: Some(Box::new(ChainErr {
                msg: "[ClientNewLicenseRequest] custom error",
                src: Some(Box::new(ChainErr {
                    msg: "server license request missing certificate",
                    src: None,
                })),
            })),
        };
        assert_eq!(
            format_error_chain(&err),
            "[ClientNewLicenseRequest] custom error: server license request missing certificate"
        );
    }
}
